//! Previews of suggestions: what a command takes, what a directory holds, how a file begins,
//! what a variable is. Each is a value drawn as a Nushell table the width it is given, the
//! panel framing the rows.
//!
//! A custom completer may say what to preview with a `preview` key in the record of a
//! suggestion: a value, or a closure that returns one and is called only once the suggestion
//! is selected. Its `help` key, of the same kind, is what shows once the preview is unfolded,
//! as does the description past its first line, which the hint line does not show.
//!
//! What is offered as a flag or an argument of a command also folds the command's help for that
//! place under its preview: what the flag or the parameter is, and the examples that use it.

use super::{
    Detail, ENV_VAR_SOURCE, HelpFor, catch_completion_panic, command_help, command_help::RowMap,
    kind_name, report, sources,
};
use crate::status_line::StatusStyles;
use nu_ansi_term::Style;
use nu_engine::{ClosureEvalOnce, eval_ir_call, eval_variable};
use nu_protocol::{
    Config, DeclId, ExamplesMode, Filesize, FilesizeFormatter, PipelineData, Record, ShellError,
    Span, SuggestionKind, TrimStrategy, Value,
    engine::{CommandType, EngineState, Stack, StateWorkingSet},
    ir, record,
};
use nu_table::{NuTable, TableTheme, TextStyle, string_wrap};
use reedline::Suggestion;
use std::{
    fs,
    io::{BufRead, BufReader},
    ops::Range,
    path::Path,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const FRAME_COLUMNS: u16 = 4;
pub(super) const ROWS: usize = 200;
const HEAD: u64 = 64 * 1024;
const PARSED: u64 = 256 * 1024;
const THEME: &str = "light";
const NARROWEST_COLUMN: usize = 6;
const COLUMN_FRAME: usize = 3;

/// Structured preview of a suggestion: initial `rows`, optional `more` rows behind a fold, a
/// short `summary` label for the fold footer, and optional clickable example replacements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Preview {
    pub(crate) rows: Vec<String>,
    pub(crate) more: Vec<String>,
    pub(crate) summary: String,
    pub(crate) picks: Vec<(Range<usize>, Suggestion)>,
}

impl Preview {
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.more.is_empty()
    }

    pub(crate) fn is_foldable(&self) -> bool {
        !self.more.is_empty()
    }

    pub(crate) fn fold_label(&self) -> Option<&str> {
        (!self.summary.is_empty() && self.is_foldable()).then_some(self.summary.as_str())
    }

    /// Fold an auxiliary help section (`section_rows` + `map`) underneath `self`, inserting a
    /// titled divider rule when `self` already has content of its own.
    fn fold_section(
        &mut self,
        examples: &mut RowMap,
        section_rows: Vec<String>,
        map: RowMap,
        section_summary: String,
        rule_fn: impl FnOnce(&str) -> String,
    ) {
        if section_rows.is_empty() {
            return;
        }
        if !self.is_empty() {
            self.more.push(rule_fn(&section_summary));
        }
        let at = self.rows.len() + self.more.len();
        examples.extend(map.into_iter().map(|(r, c)| (at + r.start..at + r.end, c)));
        self.more.extend(section_rows);
        if !section_summary.is_empty() {
            if !self.summary.is_empty() {
                self.summary.push_str(" · ");
            }
            self.summary.push_str(&section_summary);
        }
    }
}

impl From<Vec<String>> for Preview {
    fn from(rows: Vec<String>) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }
}

pub(super) fn inner_width(width: u16) -> usize {
    usize::from(width.saturating_sub(FRAME_COLUMNS)).max(8)
}

pub(super) fn after_first_line(text: &str) -> &str {
    text.split_once('\n').map_or("", |(_, rest)| rest.trim())
}

pub(super) fn example_summary(count: usize, more: bool, using: Option<&str>) -> String {
    if count == 0 {
        return String::new();
    }
    let mid = if more { " more" } else { "" };
    let noun = if count == 1 { "example" } else { "examples" };
    using.map_or_else(
        || format!("{count}{mid} {noun}"),
        |l| format!("{count}{mid} {noun} using {l}"),
    )
}

pub(super) fn quiet(engine_state: &EngineState, stack: &Stack) -> Style {
    StatusStyles::text_style(engine_state, stack, &stack.get_config(engine_state))
}

fn rule(engine_state: &EngineState, stack: &Stack, title: &str, cols: usize) -> String {
    let title = cut(title, cols.saturating_sub(5));
    let fill = cols.saturating_sub(title.width() + 3);
    quiet(engine_state, stack)
        .paint(format!("─ {title} {}", "─".repeat(fill)))
        .to_string()
}

fn command_of(engine_state: &EngineState, detail: &Detail) -> Option<String> {
    match (&detail.kind, detail.help_at.as_deref()) {
        (Some(SuggestionKind::Command(_, Some(id))), _) => {
            Some(engine_state.get_decl(*id).name().to_owned())
        }
        (_, Some(at)) => Some(match &at.command {
            HelpFor::Decl(id) => engine_state.get_decl(*id).name().to_owned(),
            HelpFor::External(name) => name.clone(),
        }),
        _ => None,
    }
}

/// Evaluate `$env.config.completions.previewers` closure for `item`'s kind if configured.
fn previewed_by_config(
    engine_state: &EngineState,
    stack: &Stack,
    item: &Suggestion,
    detail: &Detail,
    width: usize,
) -> Result<Option<Vec<String>>, ShellError> {
    let config = stack.get_config(engine_state);
    let Some(kind) = &detail.kind else {
        return Ok(None);
    };
    let (name, of) = kind_name(kind);
    let Some(previewer) = of
        .as_deref()
        .and_then(|k| config.completions.previewers.get(k))
        .or_else(|| config.completions.previewers.get(name))
    else {
        return Ok(None);
    };
    let span = Span::unknown();
    let display = item.display_value();
    let path = matches!(kind, SuggestionKind::File | SuggestionKind::Directory)
        .then(|| engine_state.cwd(Some(stack)).ok())
        .flatten()
        .map(|cwd| nu_path::expand_path_with(display, cwd, true));
    let opt_str = |s: Option<&str>| s.map_or(Value::nothing(span), |s| Value::string(s, span));
    let arg = Value::record(
        record! {
            "value" => Value::string(&item.value, span),
            "display" => Value::string(display, span),
            "kind" => Value::string(of.unwrap_or_else(|| name.to_owned()), span),
            "description" => opt_str(item.description.as_deref()),
            "path" => opt_str(path.as_ref().and_then(|p| p.to_str())),
            "width" => Value::int(i64::try_from(width).unwrap_or(i64::MAX), span),
        },
        span,
    );
    let value = ClosureEvalOnce::try_new(engine_state, stack, previewer.clone(), span)?
        .add_arg(arg)?
        .run_with_input(PipelineData::empty())?
        .into_value(span)?;
    Ok(match value {
        Value::Nothing { .. } => None,
        Value::String { val, .. } => Some(val.lines().map(str::to_owned).collect()),
        Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => Some(
            vals.iter()
                .filter_map(|v| v.as_str().ok().map(str::to_owned))
                .collect(),
        ),
        other => Some(draw(engine_state, stack, other, width, ROWS)?),
    })
}

/// Build the structured [`Preview`] for `item` within `width` columns (including frame).
pub(crate) fn preview(
    engine_state: &EngineState,
    stack: &Stack,
    item: &Suggestion,
    width: u16,
    place: Option<(&str, usize)>,
) -> Preview {
    let detail = item.data_ref::<Detail>();
    let cols = inner_width(width);
    let mode = stack.get_config(engine_state).completions.examples;
    let made = catch_completion_panic(|| -> Result<(Preview, RowMap), ShellError> {
        let Some(detail) = detail else {
            return Ok(Default::default());
        };
        let name = item.display_value();
        let command = command_of(engine_state, detail);
        let element =
            place.and_then(|(line, cur)| line.get(super::examples::command_at(line, cur)));
        let typed = command_help::Typed {
            input: detail.input.as_deref(),
            args: element
                .zip(command.as_deref())
                .map(|(el, c)| command_help::args_of(el, c))
                .unwrap_or_default(),
        };

        let (mut out, mut examples) =
            primary_preview(engine_state, stack, item, detail, name, cols, mode, &typed)?;

        let own_help = matches!(&detail.kind, Some(SuggestionKind::Command(_, Some(_))));
        let mut extra = match &detail.help {
            Some(help) => custom_rows(engine_state, stack, help, cols)?,
            None => Vec::new(),
        };
        if let Some(rest) = item
            .description
            .as_deref()
            .filter(|_| !own_help)
            .map(after_first_line)
            && !rest.is_empty()
        {
            if !extra.is_empty() {
                extra.push(String::new());
            }
            extra.extend(draw(
                engine_state,
                stack,
                Value::string(rest, Span::unknown()),
                cols,
                ROWS,
            )?);
        }
        if !extra.is_empty() {
            if !out.more.is_empty() {
                out.more.push(String::new());
            }
            out.more.extend(extra);
        }

        if mode != ExamplesMode::Off
            && let Some(at) = &detail.help_at
            && let Some(c) = command_help::at(
                engine_state,
                stack,
                at,
                item.value.trim(),
                cols,
                out.is_empty(),
                &typed,
            )?
        {
            out.fold_section(&mut examples, c.rows, c.map, c.summary, |t| {
                rule(engine_state, stack, t, cols)
            });
        }
        if mode == ExamplesMode::Shown && !out.more.is_empty() {
            out.rows.extend(std::mem::take(&mut out.more));
            out.summary.clear();
        }
        Ok((out, examples))
    });

    let (mut out, examples) = match made {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            report(format!("a preview failed: {err}"));
            return Preview::default();
        }
        Err(_) => return Preview::default(),
    };
    if let Some((line, cursor)) = place {
        let head = detail.and_then(|d| command_of(engine_state, d));
        out.picks = examples
            .into_iter()
            .map(|(r, code)| {
                (
                    r,
                    super::examples::take_into(&code, head.as_deref(), line, cursor),
                )
            })
            .collect();
    }
    out
}

#[expect(clippy::too_many_arguments)]
fn primary_preview(
    engine_state: &EngineState,
    stack: &Stack,
    item: &Suggestion,
    detail: &Detail,
    name: &str,
    width: usize,
    mode: ExamplesMode,
    typed: &command_help::Typed,
) -> Result<(Preview, RowMap), ShellError> {
    if let Some(custom) = &detail.preview {
        let rows = if detail.kind == Some(SuggestionKind::CellPath)
            && let Value::Record { val, .. } = custom
            && let Some(doc) = sources::config_section_for_member(
                name,
                &val.columns().map(String::as_str).collect::<Vec<_>>(),
            ) {
            draw(
                engine_state,
                stack,
                Value::string(doc, Span::unknown()),
                width,
                ROWS,
            )?
        } else {
            custom_rows(engine_state, stack, custom, width)?
        };
        return Ok((Preview::from(rows), RowMap::new()));
    }
    if let Some(rows) = previewed_by_config(engine_state, stack, item, detail, width)? {
        return Ok((Preview::from(rows), RowMap::new()));
    }
    let plain = |rows: Vec<String>| (Preview::from(rows), RowMap::new());
    Ok(match &detail.kind {
        Some(SuggestionKind::Command(_, Some(id))) => {
            if mode == ExamplesMode::Off {
                Default::default()
            } else {
                command_help::command(engine_state, stack, *id, width, typed)?
            }
        }
        Some(SuggestionKind::Command(_, None)) => {
            command_help::external(engine_state, stack, name, width)?
        }
        Some(SuggestionKind::Directory | SuggestionKind::File) => {
            plain(path_rows(engine_state, stack, name, width)?)
        }
        Some(SuggestionKind::Variable) => plain(variable_rows(engine_state, stack, name, width)?),
        Some(SuggestionKind::Value(_)) if detail.source.as_deref() == Some(ENV_VAR_SOURCE) => {
            match stack.get_env_var(engine_state, name) {
                Some(val) => plain(draw(engine_state, stack, val.clone(), width, ROWS)?),
                None => Default::default(),
            }
        }
        _ => Default::default(),
    })
}

/// Truncate `text` to at most `cols` terminal columns, appending `…` when clipped.
pub(crate) fn cut(text: &str, cols: usize) -> String {
    if text.width() <= cols {
        return text.to_owned();
    }
    let (mut out, mut used) = (String::new(), 0);
    for g in text.graphemes(true) {
        let w = g.width();
        if used + w + 1 > cols {
            break;
        }
        out.push_str(g);
        used += w;
    }
    if cols > 0 {
        out.push('…');
    }
    out
}

fn custom_rows(
    engine_state: &EngineState,
    stack: &Stack,
    custom: &Value,
    width: usize,
) -> Result<Vec<String>, ShellError> {
    let span = Span::unknown();
    let value = match custom {
        Value::Closure { val, .. } => {
            ClosureEvalOnce::try_new(engine_state, stack, (**val).clone(), span)?
                .run_with_input(PipelineData::empty())?
                .into_value(span)?
        }
        v => v.clone(),
    };
    draw(engine_state, stack, value, width, ROWS)
}

fn variable_rows(
    engine_state: &EngineState,
    stack: &Stack,
    name: &str,
    width: usize,
) -> Result<Vec<String>, ShellError> {
    let Some(var_id) = StateWorkingSet::new(engine_state).find_variable(name.as_bytes()) else {
        return Ok(Vec::new());
    };
    draw(
        engine_state,
        stack,
        eval_variable(engine_state, stack, var_id, Span::unknown())?,
        width,
        ROWS,
    )
}

fn path_rows(
    engine_state: &EngineState,
    stack: &Stack,
    name: &str,
    width: usize,
) -> Result<Vec<String>, ShellError> {
    let Ok(cwd) = engine_state.cwd(Some(stack)) else {
        return Ok(Vec::new());
    };
    let path = nu_path::expand_path_with(name.trim_end_matches(['/', '\\']), cwd, true);
    if path.is_dir() {
        let span = Span::unknown();
        let list = entries(&path)
            .into_iter()
            .map(|(is_dir, entry_name, size)| {
                let sz = if is_dir {
                    Value::nothing(span)
                } else {
                    Value::filesize(i64::try_from(size).unwrap_or(i64::MAX), span)
                };
                Value::record(
                    record! {
                        "name" => Value::string(entry_name, span),
                        "type" => Value::string(if is_dir { "dir" } else { "file" }, span),
                        "size" => sz,
                    },
                    span,
                )
            })
            .collect();
        return draw(engine_state, stack, Value::list(list, span), width, ROWS);
    }
    let Some(meta) = fs::metadata(&path).ok().filter(fs::Metadata::is_file) else {
        return Ok(Vec::new());
    };
    let mut rows = draw(engine_state, stack, file_record(&meta), width, ROWS)?;
    let room = ROWS.saturating_sub(rows.len() + 1);
    if room >= 3 {
        rows.push(String::new());
        let body = match parsed(engine_state, stack, &path, &meta) {
            Some(val) => draw(engine_state, stack, val, width, room)?,
            None => file(&path, width),
        };
        rows.extend(body.into_iter().take(room));
    }
    Ok(rows)
}

fn file_record(metadata: &fs::Metadata) -> Value {
    let span = Span::unknown();
    let mut rec = Record::new();
    rec.push("type", Value::string("file", span));
    rec.push(
        "size",
        Value::filesize(i64::try_from(metadata.len()).unwrap_or(i64::MAX), span),
    );
    if let Ok(modified) = metadata.modified()
        && let Some(dt) = nu_protocol::DateTime::from_system_time(modified)
    {
        rec.push("modified", Value::date(dt, span));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode();
        let perms: String = "rwxrwxrwx"
            .chars()
            .enumerate()
            .map(|(bit, ch)| if mode & (0o400 >> bit) != 0 { ch } else { '-' })
            .collect();
        rec.push("permissions", Value::string(perms, span));
    }
    Value::record(rec, span)
}

fn parsed(
    engine_state: &EngineState,
    stack: &Stack,
    path: &Path,
    metadata: &fs::Metadata,
) -> Option<Value> {
    if metadata.len() > PARSED {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let fmt = match ext.as_str() {
        "json" | "toml" | "csv" | "tsv" | "nuon" => ext.as_str(),
        "yaml" | "yml" => "yaml",
        _ => return None,
    };
    let text = fs::read_to_string(path).ok()?;
    let decl_id = builtin(engine_state, &format!("from {fmt}"))?;
    let span = Span::unknown();
    let mut stack = stack.clone().collect_value();
    eval_ir_call(
        engine_state,
        &mut stack,
        ir::Call::build(decl_id, span),
        PipelineData::value(Value::string(text, span), None),
    )
    .ok()?
    .into_value(span)
    .ok()
}

fn builtin(engine_state: &EngineState, name: &str) -> Option<DeclId> {
    let id = engine_state.find_decl(name.as_bytes(), &[])?;
    (engine_state.get_decl(id).command_type() == CommandType::Builtin).then_some(id)
}

pub(super) fn wrap(text: &str, width: usize, style: Option<Style>) -> Vec<String> {
    text.lines()
        .flat_map(|line| {
            string_wrap(line.trim_end(), width, true)
                .lines()
                .map(|row| match style {
                    Some(s) if !row.is_empty() => s.paint(row).to_string(),
                    _ => row.to_owned(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn draw(
    engine_state: &EngineState,
    stack: &Stack,
    value: Value,
    width: usize,
    rows: usize,
) -> Result<Vec<String>, ShellError> {
    if let Value::String { val, .. } = &value {
        let mut wrapped = wrap(val, width, None);
        wrapped.truncate(rows);
        return Ok(wrapped);
    }
    let trim = TrimStrategy::Truncate {
        suffix: Some("…".into()),
    };
    let total = match &value {
        Value::List { vals, .. } => vals.len(),
        Value::Record { val, .. } => val.len(),
        _ => 1,
    };
    let mut keep = total.min(rows).max(1);
    loop {
        let hidden = total.saturating_sub(keep);
        let mut lines = table_lines(engine_state, stack, first(&value, keep), width, &trim)?;
        let extra = usize::from(hidden > 0);
        if lines.len() + extra <= rows || keep == 1 {
            if lines.iter().all(|l| l.trim().is_empty()) {
                return Ok(Vec::new());
            }
            if hidden > 0 {
                lines.push(format!("… {hidden} more"));
            }
            lines.truncate(rows);
            return Ok(lines);
        }
        keep = keep.saturating_sub(lines.len() + extra - rows).max(1);
    }
}

fn first(value: &Value, count: usize) -> Value {
    let span = Span::unknown();
    match value {
        Value::List { vals, .. } => Value::list(vals.iter().take(count).cloned().collect(), span),
        Value::Record { val, .. } => Value::record(
            val.iter()
                .take(count)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            span,
        ),
        v => v.clone(),
    }
}

/// Proportionally cap wide text columns (water-filling down from widest) so side-by-side table
/// columns fit within `width` instead of eliding trailing columns.
fn fit_columns(value: Value, width: usize, config: &Config) -> Value {
    let Value::List { vals, .. } = &value else {
        return value;
    };
    let Some(cols) = vals
        .first()
        .and_then(|r| r.as_record().ok())
        .map(|r| r.columns().cloned().collect::<Vec<_>>())
    else {
        return value;
    };
    let cell = |r: &Value, c: &str| r.as_record().ok()?.get(c).cloned();
    if vals.iter().any(|r| {
        cols.iter()
            .any(|c| matches!(cell(r, c), Some(Value::List { .. } | Value::Record { .. })))
    }) {
        return value;
    }

    let bounds: Vec<(usize, usize)> = cols
        .iter()
        .map(|col| {
            let (mut max_w, mut text_only) = (col.width(), true);
            for v in vals.iter().filter_map(|r| cell(r, col)) {
                max_w = max_w.max(v.to_abbreviated_string(config).width());
                text_only &= matches!(v, Value::String { .. } | Value::Nothing { .. });
            }
            (
                max_w,
                if text_only {
                    max_w.min(col.width().max(NARROWEST_COLUMN))
                } else {
                    max_w
                },
            )
        })
        .collect();

    let room = width.saturating_sub(cols.len() * COLUMN_FRAME);
    if bounds.iter().map(|(w, _)| *w).sum::<usize>() <= room {
        return value;
    }
    let max_col = bounds.iter().map(|(w, _)| *w).max().unwrap_or(0);
    let Some(level) = (0..=max_col).rev().find(|&lvl| {
        bounds
            .iter()
            .map(|&(w, min)| lvl.clamp(min, w))
            .sum::<usize>()
            <= room
    }) else {
        return value;
    };

    let rows = vals
        .iter()
        .map(|row| {
            let Ok(rec) = row.as_record() else {
                return row.clone();
            };
            let cut_rec: Record = rec
                .iter()
                .map(|(col, v)| {
                    let cap = cols
                        .iter()
                        .position(|n| n == col)
                        .map_or(usize::MAX, |i| level.clamp(bounds[i].1, bounds[i].0));
                    let v = match v {
                        Value::String { val, .. } if val.width() > cap => {
                            Value::string(cut(val, cap), v.span())
                        }
                        _ => v.clone(),
                    };
                    (col.clone(), v)
                })
                .collect();
            Value::record(cut_rec, row.span())
        })
        .collect();
    Value::list(rows, value.span())
}

fn table_lines(
    engine_state: &EngineState,
    stack: &Stack,
    value: Value,
    width: usize,
    trim: &TrimStrategy,
) -> Result<Vec<String>, ShellError> {
    let span = Span::unknown();
    let value = fit_columns(value, width, &stack.get_config(engine_state));
    let table = builtin(engine_state, "table").ok_or(ShellError::NotFound { span })?;
    let mut stack = stack.clone().collect_value();
    let mut config = (*stack.get_config(engine_state)).clone();
    config.table.trim = trim.clone();
    stack.config = Some(Arc::new(config));
    let mut call = ir::Call::build(table, span);
    call.add_named(
        &mut stack,
        "width",
        "",
        span,
        Value::int(i64::try_from(width).unwrap_or(i64::MAX), span),
    )
    .add_named(&mut stack, "index", "", span, Value::bool(false, span))
    .add_named(&mut stack, "expand", "", span, Value::bool(true, span))
    .add_named(&mut stack, "theme", "", span, Value::string(THEME, span));
    let drawn = eval_ir_call(
        engine_state,
        &mut stack,
        call,
        PipelineData::value(value, None),
    )?
    .collect_string("", &stack.get_config(engine_state))?;
    Ok(drawn.lines().map(str::to_owned).collect())
}

/// Plain-text preview of the directory or file at `path`, stripped of ANSI styling.
pub fn preview_path(path: &Path, width: u16) -> Vec<String> {
    let width = usize::from(width).max(16);
    let raw = if path.is_dir() {
        directory(path, width)
    } else if path.is_file() {
        file(path, width)
    } else {
        return Vec::new();
    };
    raw.iter()
        .map(|row| nu_utils::strip_ansi_unlikely(row).into_owned())
        .collect()
}

fn entries(dir: &Path) -> Vec<(bool, String, u64)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(bool, String, u64)> = read
        .filter_map(Result::ok)
        .take(ROWS * 4)
        .map(|e| {
            let m = e.metadata().ok();
            (
                m.as_ref().is_some_and(fs::Metadata::is_dir),
                e.file_name().to_string_lossy().into_owned(),
                m.as_ref().map_or(0, fs::Metadata::len),
            )
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.truncate(ROWS);
    out
}

fn format_size(bytes: u64) -> String {
    FilesizeFormatter::new()
        .unit(nu_protocol::FilesizeUnitFormat::Metric)
        .precision(1)
        .format(Filesize::new(i64::try_from(bytes).unwrap_or(i64::MAX)))
        .to_string()
}

fn directory(dir: &Path, width: usize) -> Vec<String> {
    let rows = entries(dir);
    if rows.is_empty() {
        return Vec::new();
    }
    let mut tbl = NuTable::new(rows.len() + 1, 3);
    for (col, name) in ["name", "type", "size"].into_iter().enumerate() {
        tbl.insert((0, col), name.to_owned());
    }
    for (r, (is_dir, name, size)) in rows.into_iter().enumerate() {
        let cells = [
            name,
            if is_dir { "dir" } else { "file" }.into(),
            if is_dir {
                String::new()
            } else {
                format_size(size)
            },
        ];
        for (c, cell) in cells.into_iter().enumerate() {
            tbl.insert((r + 1, c), cell.replace(['\n', '\r'], " "));
        }
    }
    tbl.set_theme(TableTheme::rounded());
    tbl.set_structure(false, true, false);
    tbl.set_header_style(TextStyle::default_header());
    tbl.set_trim(TrimStrategy::Truncate {
        suffix: Some("…".into()),
    });
    tbl.draw(width)
        .map(|d| d.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn file(file: &Path, width: usize) -> Vec<String> {
    let Ok(handle) = fs::File::open(file) else {
        return Vec::new();
    };
    BufReader::new(std::io::Read::take(handle, HEAD))
        .lines()
        .take(ROWS)
        .map(|l| {
            l.ok().map(|s| {
                nu_utils::strip_ansi_unlikely(&s.replace('\t', "    "))
                    .chars()
                    .take(width)
                    .collect()
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) fn test_engine(source: &str) -> (EngineState, Stack, Value) {
    static BASE: std::sync::OnceLock<EngineState> = std::sync::OnceLock::new();
    let mut engine = BASE
        .get_or_init(
            || nu_command::add_shell_command_context(nu_cmd_lang::create_default_context()),
        )
        .clone();
    engine.completion = Default::default();
    let mut stack = Stack::new();
    stack.add_env_var(
        "PWD".into(),
        Value::string(
            std::env::current_dir().expect("cwd").to_string_lossy(),
            Span::unknown(),
        ),
    );
    if source.is_empty() {
        return (engine, stack, Value::nothing(Span::unknown()));
    }
    let mut ws = StateWorkingSet::new(&engine);
    let block = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    engine.merge_delta(ws.render()).expect("merge_delta");
    let out = nu_engine::eval_block::<nu_protocol::debugger::WithoutDebug>(
        &engine,
        &mut stack,
        &block,
        PipelineData::empty(),
    );
    (
        engine,
        stack,
        out.expect("eval")
            .body
            .into_value(Span::unknown())
            .expect("value"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completions::custom_completions::map_value_completions;
    use crate::completions::{Detail, HelpAt, HelpFor, Kinds, SemanticSuggestion, Slot, SpanClamp};
    use nu_protocol::Type;

    /// `item` as the editor shows it under the default config.
    fn shown(item: SemanticSuggestion) -> Suggestion {
        let config = Config::default();
        item.into_suggestion(&Kinds::new(&config), &config)
    }

    fn custom_items(vals: Value) -> Vec<Suggestion> {
        let Value::List { vals, .. } = vals else {
            panic!("expected list")
        };
        map_value_completions(
            vals.into_iter(),
            reedline::Span::new(0, 0),
            SpanClamp::within(""),
        )
        .into_iter()
        .map(shown)
        .collect()
    }

    fn cmd_preview(
        engine: &EngineState,
        stack: &Stack,
        name: &str,
        input: Option<&str>,
        width: u16,
    ) -> Preview {
        let id = engine.find_decl(name.as_bytes(), &[]).expect("decl");
        let decl = engine.get_decl(id);
        let item = Suggestion {
            value: name.into(),
            description: Some(decl.description().into()),
            ..Default::default()
        }
        .with_data(Detail {
            kind: Some(SuggestionKind::Command(decl.command_type(), Some(id))),
            input: input.map(Arc::from),
            ..Default::default()
        });
        preview(engine, stack, &item, width, None)
    }

    fn slot_preview(
        engine: &EngineState,
        stack: &Stack,
        name: &str,
        value: &str,
        slot: Slot<String>,
    ) -> Preview {
        let id = engine.find_decl(name.as_bytes(), &[]).expect("decl");
        let kind = if value.starts_with('-') {
            SuggestionKind::Flag
        } else {
            SuggestionKind::Value(Type::String)
        };
        let help_at = Some(Arc::new(HelpAt {
            command: HelpFor::Decl(id),
            slot,
        }));
        let item = Suggestion {
            value: value.into(),
            ..Default::default()
        }
        .with_data(Detail {
            kind: Some(kind),
            help_at,
            ..Detail::default()
        });
        preview(engine, stack, &item, 70, None)
    }

    fn plain_all(p: &Preview) -> String {
        nu_utils::strip_ansi_string_unlikely(
            p.rows
                .iter()
                .chain(&p.more)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    #[test]
    fn table_fitting_examples_modes_and_command_layout() {
        let (cfg, span) = (Config::default(), Span::unknown());
        let row = record! {
            "commit" => Value::string("0123456789abcdef0123456789abcdef01234567", span),
            "subject" => Value::string("a fairly long subject that goes on", span),
            "n" => Value::int(1, span),
        };
        let tbl = Value::list(vec![Value::test_record(row)], span);
        let rec = fit_columns(tbl.clone(), 50, &cfg).as_list().unwrap()[0]
            .as_record()
            .unwrap()
            .clone();
        let col_w = |key: &str| {
            rec.get(key)
                .map_or(0, |c| c.to_abbreviated_string(&cfg).width())
        };
        assert!(
            col_w("commit") + col_w("subject") + col_w("n") + 9 <= 50
                && col_w("commit").abs_diff(col_w("subject")) <= 1
        );
        assert_eq!(fit_columns(tbl.clone(), 200, &cfg), tbl);

        let (eng, st, empty) = test_engine("[]");
        assert!(
            draw(&eng, &st, empty, 40, ROWS).is_ok()
                && draw(&eng, &st, Value::nothing(span), 40, ROWS)
                    .unwrap()
                    .is_empty()
        );

        let ls_mode = |mode: &str| {
            let (e, s, _) = test_engine(&format!("$env.config.completions.examples = '{mode}'"));
            cmd_preview(&e, &s, "ls", None, 80)
        };
        let (folded, shown, off) = (ls_mode("folded"), ls_mode("shown"), ls_mode("off"));
        assert!(!folded.more.is_empty() && folded.summary.ends_with("examples"));
        assert!(shown.more.is_empty() && shown.rows.len() >= folded.rows.len() + folded.more.len());
        assert!(off.more.is_empty() && off.summary.is_empty() && off.picks.is_empty());

        let decl = eng.get_decl(eng.find_decl(b"where", &[]).unwrap());
        let wp = cmd_preview(&eng, &st, "where", None, 60);
        let all = plain_all(&wp);
        assert!(
            wp.rows
                .join("\n")
                .contains(decl.examples().remove(0).description)
                && wp.is_foldable()
        );
        assert!(
            !all.contains(decl.description().lines().next().unwrap())
                && !all.contains("where {flags}")
        );

        let plain = plain_all(&cmd_preview(&eng, &st, "str substring", Some(""), 80));
        for hdr in ["parameter", "input", "output"] {
            assert!(
                !plain
                    .lines()
                    .any(|l| l.split_whitespace().next() == Some(hdr))
            );
        }
    }

    #[test]
    fn custom_records_lazy_closures_previewers_and_config_markdown() {
        let (eng, st, vals) = test_engine(
            "[{value: main, description: \"the default\\nnames the trunk\", \
              preview: {branch: main, commits: 12}, help: \"merged from topics\"}, {value: other}]",
        );
        let items = custom_items(vals);
        let p = preview(&eng, &st, &items[0], 60, None);
        let more = p.more.join("\n");
        assert!(p.rows.join("\n").contains("commits") && more.contains("merged from topics"));
        assert!(more.contains("names the trunk") && !more.contains("the default"));
        assert!(preview(&eng, &st, &items[1], 60, None).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let (eng2, st2, lazy) = test_engine(&format!(
            "[{{value: a, preview: {{|| 'a' | save --append '{0}'; {{ran: a}} }}}}, \
              {{value: b, preview: {{|| 'b' | save --append '{0}'; {{ran: b}} }}}}]",
            log.display()
        ));
        let lazy_items = custom_items(lazy);
        assert!(
            !log.exists()
                && preview(&eng2, &st2, &lazy_items[1], 60, None)
                    .rows
                    .join("\n")
                    .contains("ran")
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), "b");

        let (mut cfg_eng, cfg_st, closure) =
            test_engine(r#"{|item| $"seen ($item.display), a ($item.kind)" }"#);
        let Value::Closure { val, .. } = closure else {
            panic!("closure")
        };
        let mut cfg = cfg_eng.get_config().as_ref().clone();
        cfg.completions.previewers.insert("file".into(), *val);
        cfg_eng.set_config(cfg);
        let (_, _, fvals) = test_engine("[{value: Cargo.toml, kind: file}]");
        assert_eq!(
            preview(&cfg_eng, &cfg_st, &custom_items(fvals)[0], 60, None).rows,
            ["seen Cargo.toml, a file"]
        );

        let mut cfg_stack = st.clone();
        cfg_stack.add_env_var(
            "config".into(),
            nu_protocol::IntoValue::into_value(eng.get_config().as_ref().clone(), Span::unknown()),
        );
        let err_sugg = crate::CompletionEngine::new(&eng, &cfg_stack)
            .fetch_completions_at("$env.config.display_e", 21)
            .into_iter()
            .find(|s| s.suggestion.value == "display_errors")
            .unwrap();
        assert!(matches!(
            err_sugg.detail.preview,
            Some(Value::Record { .. })
        ));
        let md = preview(&eng, &cfg_stack, &shown(err_sugg), 80, None)
            .rows
            .join("\n");
        assert!(
            md.contains("# $env.config.display_errors.exit_code") && md.contains("Default: false")
        );

        // A command's preview is its help: what is piped into it is not run through it.
        let lp = cmd_preview(&eng, &st, "length", Some("[1 2 3]"), 60);
        assert!(lp.rows != ["3"] && plain_all(&lp).contains("length"));
        assert!(
            plain_all(&cmd_preview(
                &eng,
                &st,
                "select",
                Some("[[a b]; [1 2]]"),
                60
            ))
            .contains("select")
        );
    }

    #[test]
    fn placeholders_scoped_slots_tldr_and_filesystem_previews() {
        let (eng, mut st, _) = test_engine(
            r#"@example "Create a branch" "git checkout -b <branch>"
               @example "Create a branch from a ref" "git checkout --branch <branch> <ref>"
               @example "Go back" "git checkout -"
               @example "Restore a file" "git checkout -- <file>"
               extern "git checkout" [--branch(-b): string, target?: string, file?: string]"#,
        );
        st.add_env_var(
            "HOME".into(),
            Value::string("/nonexistent", Span::unknown()),
        );
        let raw = cmd_preview(&eng, &st, "git checkout", None, 60)
            .rows
            .join("\n");
        let underlined = raw
            .split("\u{1b}[")
            .skip(1)
            .filter_map(|s| s.split_once('m'))
            .any(|(p, t)| p.split(';').any(|c| c == "4") && t.starts_with("<branch>"));
        assert!(underlined, "{raw:?}");

        for (val, slot, expected) in [
            ("-b", Slot::FlagName, "2 examples using -b"),
            ("--branch", Slot::FlagName, "2 examples using --branch"),
            ("main", Slot::Positional(0), "2 examples using target"),
            ("main", Slot::Positional(1), ""),
            (
                "x",
                Slot::FlagValue("branch".into()),
                "2 examples using --branch",
            ),
        ] {
            assert_eq!(
                slot_preview(&eng, &st, "git checkout", val, slot).summary,
                expected
            );
        }

        let (s_eng, s_st, _) = test_engine(
            r#"@example "Make a branch" "tool -b <name>" --for [-b]
               @example "Listing rest" "tool -b x --list" --for [--list]
               extern tool [-b: string, --list]"#,
        );
        let stxt = plain_all(&slot_preview(&s_eng, &s_st, "tool", "-b", Slot::FlagName));
        assert!(stxt.contains("Make a branch") && !stxt.contains("Listing rest"));

        let (bare, mut tst, _) = test_engine("extern \"git checkout\" []");
        let home = tempfile::tempdir().unwrap();
        let pdir = home.path().join(".cache/tldr/pages/common");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            pdir.join("git-checkout.md"),
            "> Checkout.\n\n- Go back:\n\n`git checkout -`\n",
        )
        .unwrap();
        tst.add_env_var(
            "HOME".into(),
            Value::string(home.path().to_string_lossy(), Span::unknown()),
        );
        tst.add_env_var(
            "XDG_CACHE_HOME".into(),
            Value::string(
                home.path().join(".cache").to_string_lossy(),
                Span::unknown(),
            ),
        );
        let tldr_rows = cmd_preview(&bare, &tst, "git checkout", None, 60)
            .rows
            .join("\n");
        assert!(tldr_rows.contains("Go back") && tldr_rows.contains("git checkout"));

        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(
            dir.path().join("data.json"),
            r#"{"name": "nu", "stars": 3}"#,
        )
        .unwrap();
        fs::write(dir.path().join("notes.txt"), "first line\nsecond line\n").unwrap();
        fs::write(dir.path().join("blob"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
        let mut fst = st.clone();
        fst.add_env_var(
            "PWD".into(),
            Value::string(dir.path().to_string_lossy(), Span::unknown()),
        );
        let file_item = |n: &str| {
            Suggestion {
                value: n.into(),
                ..Default::default()
            }
            .with_data(Detail {
                kind: Some(SuggestionKind::File),
                ..Default::default()
            })
        };
        let json = preview(&eng, &fst, &file_item("data.json"), 60, None)
            .rows
            .join("\n");
        assert!(json.contains("nu") && json.contains("stars") && json.contains("size"));
        assert!(
            preview(&eng, &fst, &file_item("notes.txt"), 60, None)
                .rows
                .join("\n")
                .contains("second line")
        );
        assert!(file(&dir.path().join("blob"), 60).is_empty());
        let listing = directory(dir.path(), 60).join("\n");
        assert!(listing.find("sub").unwrap() < listing.find("data.json").unwrap());
        assert_eq!(
            (format_size(999), format_size(2_300)),
            ("999 B".into(), "2.3 kB".into())
        );
    }
}
