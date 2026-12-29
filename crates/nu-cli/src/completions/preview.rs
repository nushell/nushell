//! Previews of suggestions: what a command takes, what a directory holds, how a file begins,
//! what a variable is. Each is a value drawn as a Nushell table the width it is given, the
//! panel framing the rows.
//!
//! A custom completer may say what to preview with a `preview` key in the record of a
//! suggestion: a value, or a closure that returns one and is called only once the suggestion
//! is selected. Its `help` key, of the same kind, shows under that, as does the description past
//! its first line, which the hint line does not show, and the examples of a command that use the
//! flag or the argument that is offered.
//!
//! A preview runs what the user wrote and reads files, so the editor has only [`Previews`], which
//! makes them on a thread of its own.

use super::{
    Detail, SuggestionKind, catch_completion_panic, command_help,
    completer::isolated_stack,
    host::{LatestSlot, lock, stop_after, stopped_by},
    kind_name,
    on_demand::{OnDemand, Wait, with_modules},
    report, sources,
    tables::RUN_LIMIT,
};
use crate::status_line::StatusStyles;
use nu_ansi_term::Style;
use nu_completion::{Stop, WeakStop};
use nu_engine::{ClosureEvalOnce, eval_ir_call, eval_variable};
use nu_protocol::{
    Config, DeclId, ExamplesMode, PipelineData, Record, ShellError, Span, TrimStrategy, Value,
    engine::{Closure, CommandType, EngineState, Stack, StateWorkingSet},
    ir, record,
};
use nu_table::string_wrap;
use reedline::{PanelPreview, RepaintSignal, Suggestion};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How long the editor waits for a preview before it paints without it.
const PATIENCE: Duration = Duration::from_millis(50);
const ROWS: usize = 200;
const HEAD: u64 = 64 * 1024;
const PARSED: u64 = 256 * 1024;
const THEME: &str = "light";
const NARROWEST_COLUMN: usize = 6;
const COLUMN_FRAME: usize = 3;

/// The previews of a panel. The editor waits [`PATIENCE`] for the one it asks for, goes on
/// without it, and is told by [`Late`] once it is made. Asking for another stops the last, and
/// one that isn't made in [`RUN_LIMIT`] is stopped.
pub(crate) struct Previews {
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
    on_demand: Arc<OnDemand>,
    worker: LatestSlot,
    asked: Option<Asked>,
    late: Late,
}

/// The preview asked for last. Its run ends with it.
struct Asked {
    item: Suggestion,
    width: u16,
    run: WeakStop,
    answer: Arc<Answer>,
    /// What to show until the answer is there: the preview the same suggestion had in the last
    /// list, if it had one.
    meanwhile: Option<PanelPreview>,
}

/// A preview, on its way from the thread that makes it to the editor.
struct Answer {
    state: Mutex<Making>,
    made: Condvar,
    late: Late,
}

enum Making {
    Started,
    /// The editor went on, and is to be told.
    Left,
    Made(Option<PanelPreview>),
}

/// Tells the editor that a preview it went on without is made.
#[derive(Clone)]
pub(crate) struct Late {
    arrived: Arc<AtomicBool>,
    repaint: RepaintSignal,
}

impl Late {
    pub(crate) fn new(repaint: RepaintSignal) -> Self {
        Self {
            arrived: Arc::default(),
            repaint,
        }
    }

    fn arrive(&self) {
        self.arrived.store(true, Ordering::Release);
        self.repaint.request_repaint();
    }

    /// Whether a preview arrived since this was last asked.
    pub(crate) fn take(&self) -> bool {
        self.arrived.swap(false, Ordering::Acquire)
    }
}

impl Answer {
    fn new(late: Late) -> Self {
        Self {
            state: Mutex::new(Making::Started),
            made: Condvar::new(),
            late,
        }
    }

    /// Settle on `preview`, unless something was settled on already.
    fn make(&self, preview: Option<PanelPreview>) {
        let mut state = lock(&self.state);
        if matches!(*state, Making::Made(_)) {
            return;
        }
        let before = std::mem::replace(&mut *state, Making::Made(preview));
        drop(state);
        self.made.notify_all();
        if matches!(before, Making::Left) {
            self.late.arrive();
        }
    }

    /// The preview, if it is made in `patience`, or what to show `meanwhile`.
    fn wait(
        &self,
        patience: Duration,
        meanwhile: impl FnOnce() -> Option<PanelPreview>,
    ) -> Option<PanelPreview> {
        let (mut state, _) = self
            .made
            .wait_timeout_while(lock(&self.state), patience, |state| {
                !matches!(state, Making::Made(_))
            })
            .unwrap_or_else(PoisonError::into_inner);
        if let Making::Made(preview) = &*state {
            return preview.clone();
        }
        *state = Making::Left;
        drop(state);
        meanwhile()
    }
}

impl Asked {
    fn is(&self, item: &Suggestion, width: u16) -> bool {
        let detail = |item: &Suggestion| item.data_ref::<Detail>().map(std::ptr::from_ref);
        self.width == width
            && self.item.value == item.value
            && self.item.description == item.description
            && detail(&self.item) == detail(item)
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(run) = self.run.upgrade() {
            run.stop();
        }
    }
}

impl Previews {
    pub(crate) fn new(engine_state: Arc<EngineState>, stack: &Stack, late: Late) -> Self {
        Self {
            on_demand: OnDemand::of_session(&engine_state),
            stack: isolated_stack(&engine_state, Arc::new(stack.clone()), true),
            engine_state,
            worker: LatestSlot::new("completion preview"),
            asked: None,
            late,
        }
    }

    /// The preview of `item` in `width` columns, `…` while it is being made, or none.
    pub(crate) fn of(&mut self, item: &Suggestion, width: u16) -> Option<PanelPreview> {
        let last = self.asked.take_if(|asked| !asked.is(item, width));
        let (asked, patience) = match self.asked.take() {
            Some(asked) => (asked, Duration::ZERO),
            None => (self.ask(item, width, last), PATIENCE),
        };
        let asked = self.asked.insert(asked);
        let waiting = || PanelPreview::new(vec!["…".into()]);
        asked.answer.wait(patience, || {
            Some(asked.meanwhile.clone().unwrap_or_else(waiting))
        })
    }

    fn ask(&self, item: &Suggestion, width: u16, last: Option<Asked>) -> Asked {
        let (run, answer) = (Stop::default(), Arc::new(Answer::new(self.late.clone())));
        let asked = Asked {
            item: item.clone(),
            width,
            run: run.downgrade(),
            answer: Arc::clone(&answer),
            meanwhile: last
                .filter(|last| last.item.value == item.value)
                .and_then(|last| last.answer.wait(Duration::ZERO, || last.meanwhile.clone())),
        };
        // The suggestion may name a command of a module that was loaded to complete the line.
        let engine_state = with_modules(Some(&self.on_demand), &self.engine_state, "", Wait::No);
        let (stack, item) = (Arc::clone(&self.stack), item.clone());
        self.worker.submit(move || {
            if run.is_stopped() {
                return;
            }
            let expired = Arc::clone(&answer);
            let _ = stop_after(RUN_LIMIT, &run, move |run| {
                let said = format!("stopped after {} s", RUN_LIMIT.as_secs());
                expired.make(Some(PanelPreview::new(vec![said])));
                run.stop();
            });
            let mut engine_state = EngineState::clone(&engine_state);
            engine_state.set_editor_owned_output(true);
            stopped_by(&mut engine_state, &run);
            let canvas = Canvas {
                engine_state: &engine_state,
                stack: &stack,
                width: usize::from(width).max(8),
            };
            let made = match catch_completion_panic(|| canvas.preview(&item)) {
                _ if run.is_stopped() => return,
                Ok(Ok(preview)) => Some(preview),
                Ok(Err(err)) => {
                    report(format!("a preview failed: {err}"));
                    None
                }
                Err(_) => None,
            };
            answer.make(made.filter(|preview| !preview.is_empty()));
        });
        asked
    }
}

/// What a preview is made from, and the columns it is drawn in.
#[derive(Clone, Copy)]
pub(super) struct Canvas<'a> {
    pub(super) engine_state: &'a EngineState,
    pub(super) stack: &'a Stack,
    pub(super) width: usize,
}

/// Add `block` to `lines`, a blank line after what they hold.
pub(super) fn add_block(lines: &mut Vec<String>, block: Vec<String>) {
    if !lines.is_empty() && !block.is_empty() {
        lines.push(String::new());
    }
    lines.extend(block);
}

pub(super) fn after_first_line(text: &str) -> &str {
    text.split_once('\n').map_or("", |(_, rest)| rest.trim())
}

impl Canvas<'_> {
    /// The style of what is said beside the content.
    pub(super) fn quiet(&self) -> Style {
        StatusStyles::text_style(self.engine_state, self.stack, &self.config())
    }

    fn config(&self) -> Arc<Config> {
        self.stack.get_config(self.engine_state)
    }

    fn rule(&self, title: &str) -> String {
        let title = cut(title, self.width.saturating_sub(5));
        let fill = self.width.saturating_sub(title.width() + 3);
        self.quiet()
            .paint(format!("─ {title} {}", "─".repeat(fill)))
            .to_string()
    }

    /// The preview of `item`: what it is, then its help, the rest of its description, and the
    /// examples that use it.
    fn preview(&self, item: &Suggestion) -> Result<PanelPreview, ShellError> {
        let Some(detail) = item.data_ref::<Detail>() else {
            return Ok(PanelPreview::default());
        };
        let mode = self.config().completions.examples;
        let command = match &detail.kind {
            Some(SuggestionKind::Command(_, id)) => *id,
            _ => None,
        };
        let mut out = match (self.content(item, detail)?, command) {
            (Some(lines), _) => PanelPreview::new(lines),
            (None, Some(id)) => command_help::command(self, id, detail.input.as_deref(), mode)?,
            (None, None) => PanelPreview::default(),
        };
        if let Some(help) = &detail.help {
            add_block(&mut out.lines, self.custom(help)?);
        }
        if command.is_none()
            && let Some(description) = &item.description
        {
            add_block(
                &mut out.lines,
                wrap(after_first_line(description), self.width, None),
            );
        }
        if mode != ExamplesMode::Off
            && let Some(at) = &detail.help_at
            && let Some(examples) = command_help::at(
                self.engine_state,
                at,
                item.value.trim(),
                detail.input.as_deref(),
                out.is_empty(),
            )
        {
            let summary = examples.summary();
            // Below what is shown first, they are scrolled to unless they are to be shown too.
            let alone = out.is_empty();
            if !alone {
                let rows = out.lines.len();
                out.lines.push(self.rule(&summary));
                if mode == ExamplesMode::Folded {
                    out = out.with_max_rows(rows);
                }
            }
            if alone || mode == ExamplesMode::Folded {
                out = out.with_footer(summary);
            }
            out.lines.extend(examples.draw(self)?);
        }
        Ok(out)
    }

    /// What `item` itself is: what its completer says, then what `completions.previewers` says,
    /// then what there is to show of one of its kind.
    fn content(
        &self,
        item: &Suggestion,
        detail: &Detail,
    ) -> Result<Option<Vec<String>>, ShellError> {
        let name = item.display_value();
        if let Some(custom) = &detail.preview {
            if detail.kind == Some(SuggestionKind::CellPath)
                && let Value::Record { val, .. } = custom
                && let Some(doc) = sources::config_section_for_member(
                    name,
                    &val.columns().map(String::as_str).collect::<Vec<_>>(),
                )
            {
                return Ok(Some(wrap(&doc, self.width, None)));
            }
            return self.custom(custom).map(Some);
        }
        if let Some(lines) = self.previewer(item, detail)? {
            return Ok(Some(lines));
        }
        match &detail.kind {
            Some(SuggestionKind::Directory | SuggestionKind::File) => self.path(name),
            Some(SuggestionKind::Variable) => self.variable(name),
            Some(SuggestionKind::Value(_)) if detail.is_env_var() => self
                .stack
                .get_env_var(self.engine_state, name)
                .map(|value| self.draw(value.clone(), ROWS))
                .transpose(),
            _ => Ok(None),
        }
    }

    /// What the closure of `$env.config.completions.previewers` for the kind of `item` gives.
    fn previewer(
        &self,
        item: &Suggestion,
        detail: &Detail,
    ) -> Result<Option<Vec<String>>, ShellError> {
        let config = self.config();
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
            .then(|| self.engine_state.cwd(Some(self.stack)).ok())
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
                "width" => Value::int(i64::try_from(self.width).unwrap_or(i64::MAX), span),
            },
            span,
        );
        Ok(match self.run(previewer, Some(arg))? {
            Value::Nothing { .. } => None,
            Value::String { val, .. } => Some(val.lines().map(str::to_owned).collect()),
            Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => {
                Some(vals.iter().filter_map(|v| v.coerce_string().ok()).collect())
            }
            other => Some(self.draw(other, ROWS)?),
        })
    }

    fn run(&self, closure: &Closure, arg: Option<Value>) -> Result<Value, ShellError> {
        let span = Span::unknown();
        let mut eval =
            ClosureEvalOnce::try_new(self.engine_state, self.stack, closure.clone(), span)?;
        if let Some(arg) = arg {
            eval = eval.add_arg(arg)?;
        }
        eval.run_with_input(PipelineData::empty())?.into_value(span)
    }

    /// What a completer gave as `preview` or `help`: a value, or a closure that gives it.
    fn custom(&self, custom: &Value) -> Result<Vec<String>, ShellError> {
        let value = match custom {
            Value::Closure { val, .. } => self.run(val, None)?,
            value => value.clone(),
        };
        self.draw(value, ROWS)
    }

    fn variable(&self, name: &str) -> Result<Option<Vec<String>>, ShellError> {
        StateWorkingSet::new(self.engine_state)
            .find_variable(name.as_bytes())
            .map(|id| {
                let value = eval_variable(self.engine_state, self.stack, id, Span::unknown())?;
                self.draw(value, ROWS)
            })
            .transpose()
    }

    fn path(&self, name: &str) -> Result<Option<Vec<String>>, ShellError> {
        let Ok(cwd) = self.engine_state.cwd(Some(self.stack)) else {
            return Ok(None);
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
            return self.draw(Value::list(list, span), ROWS).map(Some);
        }
        let Some(meta) = fs::metadata(&path).ok().filter(fs::Metadata::is_file) else {
            return Ok(None);
        };
        let mut lines = self.draw(file_record(&meta), ROWS)?;
        let room = ROWS.saturating_sub(lines.len() + 1);
        let mut body = match self.parsed(&path, &meta) {
            Some(value) => self.draw(value, room)?,
            None => file(&path, self.width),
        };
        body.truncate(room);
        add_block(&mut lines, body);
        Ok(Some(lines))
    }

    /// The value the file at `path` holds, where its name says how it is written.
    fn parsed(&self, path: &Path, metadata: &fs::Metadata) -> Option<Value> {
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
        let decl_id = self.builtin(&format!("from {fmt}"))?;
        let span = Span::unknown();
        let mut stack = self.stack.clone().collect_value();
        eval_ir_call(
            self.engine_state,
            &mut stack,
            ir::Call::build(decl_id, span),
            PipelineData::value(Value::string(text, span), None),
        )
        .ok()?
        .into_value(span)
        .ok()
    }

    fn builtin(&self, name: &str) -> Option<DeclId> {
        let id = self.engine_state.find_decl(name.as_bytes(), &[])?;
        (self.engine_state.get_decl(id).command_type() == CommandType::Builtin).then_some(id)
    }

    /// `value` as text or as a table, in at most `rows` lines, saying how much is left out.
    pub(super) fn draw(&self, value: Value, rows: usize) -> Result<Vec<String>, ShellError> {
        if let Value::String { val, .. } = &value {
            let mut wrapped = wrap(val, self.width, None);
            wrapped.truncate(rows);
            return Ok(wrapped);
        }
        let total = match &value {
            Value::List { vals, .. } => vals.len(),
            Value::Record { val, .. } => val.len(),
            _ => 1,
        };
        let mut keep = total.min(rows).max(1);
        loop {
            let hidden = total.saturating_sub(keep);
            let mut lines = self.table(first(&value, keep))?;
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

    /// The lines that Nushell's own `table` draws `value` in.
    fn table(&self, value: Value) -> Result<Vec<String>, ShellError> {
        let span = Span::unknown();
        let table = self.builtin("table").ok_or(ShellError::NotFound { span })?;
        let mut stack = self.stack.clone().collect_value();
        let mut config = Config::clone(&self.config());
        let value = fit_columns(value, self.width, &config);
        config.table.trim = TrimStrategy::Truncate {
            suffix: Some("…".into()),
        };
        stack.config = Some(Arc::new(config));
        let mut call = ir::Call::build(table, span);
        for (name, value) in [
            (
                "width",
                Value::int(i64::try_from(self.width).unwrap_or(i64::MAX), span),
            ),
            ("index", Value::bool(false, span)),
            ("expand", Value::bool(true, span)),
            ("theme", Value::string(THEME, span)),
        ] {
            call.add_named(&mut stack, name, "", span, value);
        }
        let drawn = eval_ir_call(
            self.engine_state,
            &mut stack,
            call,
            PipelineData::value(value, None),
        )?
        .collect_string("", &stack.get_config(self.engine_state))?;
        Ok(drawn.lines().map(str::to_owned).collect())
    }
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

/// What the directory at `path` holds, or how the file there begins, as plain text.
pub fn preview_path(path: &Path, width: u16) -> Vec<String> {
    let width = usize::from(width).max(16);
    if path.is_dir() {
        return entries(path)
            .into_iter()
            .map(|(is_dir, name, _)| cut(&(name + if is_dir { "/" } else { "" }), width))
            .collect();
    }
    if path.is_file() {
        file(path, width)
    } else {
        Vec::new()
    }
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

fn file(file: &Path, width: usize) -> Vec<String> {
    let Ok(handle) = fs::File::open(file) else {
        return Vec::new();
    };
    BufReader::new(std::io::Read::take(handle, HEAD))
        .lines()
        .take(ROWS)
        .map(|l| {
            l.ok().map(|s| {
                cut(
                    &nu_utils::strip_ansi_unlikely(&s.replace('\t', "    ")),
                    width,
                )
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

#[cfg(test)]
/// An engine with every command, its stack, and what `source` gives when it is run there.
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
    use crate::completions::{
        HelpAt, Kinds, SemanticSuggestion, Slot, SpanClamp,
        custom_completions::{Spacing, map_value_completions},
    };
    use nu_protocol::Type;
    use nu_utils::time::Instant;

    /// `item` as the editor shows it under the default config.
    fn shown(item: SemanticSuggestion) -> Suggestion {
        let config = Config::default();
        item.into_suggestion(&Kinds::new(&config), &config)
    }

    /// The suggestions a completer that returned `rows` makes.
    fn rows(rows: Value) -> Vec<Suggestion> {
        let rows = rows.into_list().expect("a list").into_iter();
        map_value_completions(
            rows,
            reedline::Span::new(0, 0),
            SpanClamp::within(""),
            Spacing::Inferred,
        )
        .into_iter()
        .map(shown)
        .collect()
    }

    fn suggestion(value: &str, detail: Detail) -> Suggestion {
        Suggestion {
            value: value.into(),
            ..Default::default()
        }
        .with_data(detail)
    }

    /// The preview of `item` on a canvas of 70 columns.
    fn previewed(engine_state: &EngineState, stack: &Stack, item: &Suggestion) -> PanelPreview {
        let canvas = Canvas {
            engine_state,
            stack,
            width: 70,
        };
        canvas.preview(item).expect("a preview")
    }

    /// What [`previewed`] shows, without its colors, and its footer.
    fn drawn(engine_state: &EngineState, stack: &Stack, item: &Suggestion) -> (String, String) {
        let preview = previewed(engine_state, stack, item);
        let lines = nu_utils::strip_ansi_string_unlikely(preview.lines.join("\n"));
        (lines, preview.footer.unwrap_or_default())
    }

    fn command(engine_state: &EngineState, name: &str) -> Suggestion {
        let id = engine_state.find_decl(name.as_bytes(), &[]).expect("decl");
        let kind = SuggestionKind::Command(engine_state.get_decl(id).command_type(), Some(id));
        let detail = Detail {
            kind: Some(kind),
            ..Default::default()
        };
        suggestion(name, detail)
    }

    fn at_slot(
        engine_state: &EngineState,
        name: &str,
        value: &str,
        slot: Slot<String>,
    ) -> Suggestion {
        let id = engine_state.find_decl(name.as_bytes(), &[]).expect("decl");
        let detail = Detail {
            kind: Some(SuggestionKind::Value(Type::String)),
            help_at: Some(Arc::new(HelpAt { command: id, slot })),
            ..Default::default()
        };
        suggestion(value, detail)
    }

    /// Ask for the preview of `item` until it is made.
    fn made(previews: &mut Previews, item: &Suggestion) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let lines = previews.of(item, 60).map_or(Vec::new(), |made| made.lines);
            if lines != ["…"] {
                return lines;
            }
            assert!(Instant::now() < deadline, "no preview of {}", item.value);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_editor_goes_on_without_a_slow_preview_and_is_told_of_it() {
        let dir = tempfile::tempdir().expect("a directory");
        let log = dir.path().join("log");
        let (engine_state, stack, items) = test_engine(&format!(
            "[{{value: endless, preview: {{|| loop {{ sleep 10ms }} }}}},
              {{value: slow, preview: {{|| sleep 300ms; 'slow' | save --append '{0}'; 'made' }}}},
              {{value: never, preview: {{|| 'never' | save --append '{0}' }}}}]",
            log.display()
        ));
        let (items, late) = (rows(items), Late::new(RepaintSignal::default()));
        let mut previews = Previews::new(Arc::new(engine_state), &stack, late.clone());
        let started = Instant::now();
        for item in [&items[0], &items[1], &items[1]] {
            let preview = previews.of(item, 60).expect("something to show meanwhile");
            assert_eq!(preview.lines, ["…"], "{}", item.value);
        }
        assert!(started.elapsed() < Duration::from_millis(280));
        // `slow` is made only once the closure asked for before it is stopped.
        while !late.take() {
            assert!(started.elapsed() < Duration::from_secs(9), "never told");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(made(&mut previews, &items[1]), ["made"]);
        // The closure of a suggestion that isn't selected isn't run.
        assert_eq!(fs::read_to_string(&log).expect("a log"), "slow");
    }

    #[test]
    fn a_command_of_a_module_loaded_to_complete_the_line_has_a_preview() {
        let dir = tempfile::tempdir().expect("a directory");
        let module = "# Drive the tool\n# Slowly, or `--fast`\nexport extern tool [--fast]\n";
        fs::write(dir.path().join("tool-completions.nu"), module).expect("written");
        let (engine_state, stack, _) = test_engine("");
        let base = Arc::new(engine_state);
        let on_demand = OnDemand::of_session(&base);
        on_demand.index_now(&[dir.path()]);
        let loaded = with_modules(Some(&on_demand), &base, "tool ", Wait::Yes);
        let late = Late::new(RepaintSignal::default());
        let mut previews = Previews::new(base, &stack, late);
        let lines = made(&mut previews, &command(&loaded, "tool")).join("\n");
        assert!(lines.contains("--fast"), "{lines}");
    }

    #[test]
    fn a_preview_is_what_the_completer_says_then_help_and_the_rest_of_the_description() {
        let (engine_state, stack, items) = test_engine(
            "[{value: main, description: \"the default\\nnames the trunk\",
               preview: {branch: main, commits: 12}, help: \"merged from topics\"},
              {value: other}]",
        );
        let items = rows(items);
        let (lines, _) = drawn(&engine_state, &stack, &items[0]);
        let at = |text: &str| {
            lines
                .find(text)
                .unwrap_or_else(|| panic!("{text}: {lines}"))
        };
        assert!(at("commits") < at("merged from") && at("merged from") < at("names the trunk"));
        assert!(!lines.contains("the default"), "{lines}");
        assert_eq!(drawn(&engine_state, &stack, &items[1]).0, "");
    }

    #[test]
    fn a_previewer_of_the_config_previews_its_kind() {
        let (mut engine_state, stack, previewer) =
            test_engine(r#"{|item| $"seen ($item.display), a ($item.kind)" }"#);
        let mut config = Config::clone(engine_state.get_config());
        let previewer = previewer.into_closure().expect("a closure");
        config
            .completions
            .previewers
            .insert("file".into(), previewer);
        engine_state.set_config(config);
        let (_, _, items) = test_engine("[{value: Cargo.toml, kind: file}]");
        let (lines, _) = drawn(&engine_state, &stack, &rows(items)[0]);
        assert_eq!(lines, "seen Cargo.toml, a file");
    }

    #[test]
    fn a_setting_shows_what_the_default_config_says_of_it() {
        let (engine_state, mut stack, _) = test_engine("");
        let config = Config::clone(engine_state.get_config());
        let config = nu_protocol::IntoValue::into_value(config, Span::unknown());
        stack.add_env_var("config".into(), config);
        let loaded = crate::Loaded::for_line(&engine_state, &stack, "");
        let setting = crate::CompletionEngine::new(&loaded, &stack)
            .fetch_completions_at("$env.config.display_e", 21)
            .into_iter()
            .find(|item| item.suggestion.value == "display_errors")
            .expect("the setting");
        let (lines, _) = drawn(&engine_state, &stack, &shown(setting));
        assert!(lines.contains("# $env.config.display_errors.exit_code"));
        assert!(lines.contains("Default: false"));
    }

    #[test]
    fn examples_follow_their_setting() {
        let drawn = |mode: &str| {
            let (engine_state, stack, _) =
                test_engine(&format!("$env.config.completions.examples = '{mode}'"));
            previewed(&engine_state, &stack, &command(&engine_state, "where"))
        };
        let [folded, shown, off] = ["folded", "shown", "off"].map(drawn);
        // Folded, all that is shown otherwise is there to be scrolled to.
        assert_eq!(folded.lines, shown.lines);
        assert!(folded.max_rows.is_some_and(|rows| rows < shown.lines.len()));
        let count = folded.footer.expect("how many there are");
        assert!(count.ends_with(" examples"), "{count}");
        assert!(shown.lines.ends_with(&off.lines) && shown.lines.len() > off.lines.len());
        assert!(!off.is_empty());
        for whole in [shown, off] {
            assert_eq!((whole.max_rows, whole.footer), (None, None));
        }
    }

    #[test]
    fn an_argument_shows_the_examples_that_use_it() {
        let (engine_state, stack, _) = test_engine(
            r#"@example "Create a branch" "git checkout -b <branch>"
               @example "Create a branch from a ref" "git checkout --branch <branch> <ref>"
               @example "Go back" "git checkout -"
               extern "git checkout" [--branch(-b): string, target?: string, file?: string]
               @example "Make a branch" "tool -b <name>" --for [-b]
               @example "List the rest" "tool -b x --list" --for [--list]
               extern tool [-b: string, --list]"#,
        );
        let drawn = |command, value, slot| {
            let item = at_slot(&engine_state, command, value, slot);
            drawn(&engine_state, &stack, &item)
        };
        for (value, slot, footer) in [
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
            assert_eq!(drawn("git checkout", value, slot).1, footer, "{value}");
        }
        let (lines, _) = drawn("tool", "-b", Slot::FlagName);
        assert!(lines.contains("Make a branch") && !lines.contains("List the rest"));

        let canvas = Canvas {
            engine_state: &engine_state,
            stack: &stack,
            width: 60,
        };
        let lines = canvas
            .preview(&command(&engine_state, "git checkout"))
            .expect("a preview")
            .lines
            .join("\n");
        let underlined = lines
            .split("\u{1b}[")
            .filter_map(|part| part.split_once('m'))
            .any(|(style, text)| {
                style.split(';').any(|code| code == "4") && text.starts_with("<branch>")
            });
        assert!(underlined, "{lines:?}");
    }

    #[test]
    fn paths_show_what_they_hold() {
        let (engine_state, mut stack, _) = test_engine("");
        let dir = tempfile::tempdir().expect("a directory");
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("sub")).expect("made");
        fs::write(path("data.json"), r#"{"name": "nu", "stars": 3}"#).expect("written");
        fs::write(path("notes.txt"), "first line\nsecond line\n").expect("written");
        fs::write(path("blob"), [0xff, 0xfe, 0x00, 0x80]).expect("written");
        let cwd = Value::test_string(dir.path().to_string_lossy());
        stack.add_env_var("PWD".into(), cwd);
        for (name, held) in [
            ("data.json", &["size", "stars", "nu"][..]),
            ("notes.txt", &["size", "first line\nsecond line"]),
            (".", &["sub", "data.json"]),
        ] {
            let detail = Detail {
                kind: Some(SuggestionKind::File),
                ..Default::default()
            };
            let (lines, _) = drawn(&engine_state, &stack, &suggestion(name, detail));
            assert!(held.iter().all(|text| lines.contains(text)), "{lines}");
        }
        assert_eq!(preview_path(&path("blob"), 60), Vec::<String>::new());
        assert_eq!(
            preview_path(dir.path(), 60),
            ["sub/", "blob", "data.json", "notes.txt"]
        );
    }

    #[test]
    fn wide_text_columns_share_the_width() {
        let table = Value::test_list(vec![Value::test_record(record! {
            "commit" => Value::test_string("0123456789abcdef0123456789abcdef01234567"),
            "subject" => Value::test_string("a fairly long subject that goes on"),
            "n" => Value::test_int(1),
        })]);
        let config = Config::default();
        assert_eq!(fit_columns(table.clone(), 200, &config), table);
        let fitted = fit_columns(table, 50, &config).into_list().expect("a list");
        let row = fitted[0].as_record().expect("a record");
        let widths: Vec<_> = row
            .values()
            .map(|cell| cell.to_abbreviated_string(&config).width())
            .collect();
        assert_eq!(widths, [20, 20, 1]);
    }
}
