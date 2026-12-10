//! The preview of a command: only what the hint line above the panel does not already say, which
//! is its usage and the first line of what it is for. That leaves, in order, its examples (with
//! the result as a table where one is known), the rest of its description, and extra prose.
//!
//! An external with no `extern` of its own, and a command without examples of its own, take
//! theirs from a tldr page on disk.
//!
//! The help for a place in a command, [`at`], is what a flag or an argument folds under its own
//! preview: the examples of the command that use it.

use super::{
    HelpAt, HelpFor, Slot,
    preview::{Preview, after_first_line, draw, example_summary, quiet, wrap},
    tldr,
};
use crate::syntax_highlight::highlight_syntax;
use nu_ansi_term::Style;
use nu_parser::cursor;
use nu_protocol::{
    CustomExample, DeclId, Flag, ShellError, Signature, Type, Value,
    ast::{Expr, Traverse},
    engine::{CommandType, EngineState, Stack, StateWorkingSet},
};
use reedline::StyledText;
use std::ops::{ControlFlow, Range};

const FOLDED_ROWS: usize = 12;
const UNFOLDED_ROWS: usize = 80;
const RESULT_ROWS: usize = 6;
const PROSE_ROWS: usize = 12;
const COMPOSED_EXAMPLES: usize = 6;
const FOLDED_EXAMPLES: usize = 2;

pub(super) type RowMap = Vec<(Range<usize>, String)>;

struct Sample {
    description: String,
    code: String,
    result: Option<Value>,
    about: Vec<String>,
}

impl From<CustomExample> for Sample {
    fn from(ex: CustomExample) -> Self {
        Self {
            description: ex.description,
            code: ex.example,
            result: ex.result,
            about: ex.about.unwrap_or_default(),
        }
    }
}

/// Accumulates spaced visual blocks and tracks row ranges of clickable examples.
#[derive(Default)]
struct BlockList {
    rows: Vec<String>,
    spans: Vec<(usize, usize, String)>,
}

impl BlockList {
    fn push(&mut self, block: Vec<String>, code: Option<&str>) {
        if block.is_empty() {
            return;
        }
        if !self.rows.is_empty() {
            self.rows.push(String::new());
        }
        let (start, len) = (self.rows.len(), block.len());
        self.rows.extend(block);
        if let Some(c) = code {
            self.spans.push((start, len, c.to_owned()));
        }
    }

    fn into_parts(mut self, limit: usize, offset: usize, blank: bool) -> (Vec<String>, RowMap) {
        if blank && !self.rows.is_empty() {
            self.rows.insert(0, String::new());
        }
        self.rows.truncate(limit);
        let (len, shift) = (self.rows.len(), usize::from(blank));
        let map = self
            .spans
            .into_iter()
            .filter_map(|(s, blen, code)| {
                let s = s + shift;
                (s < len).then(|| (offset + s..offset + (s + blen).min(len), code))
            })
            .collect();
        (self.rows, map)
    }
}

#[derive(Debug, Default)]
pub(super) struct Typed<'a> {
    pub(super) input: Option<&'a str>,
    pub(super) args: Vec<&'a str>,
}

pub(super) struct Composed {
    pub(super) rows: Vec<String>,
    pub(super) summary: String,
    pub(super) map: RowMap,
}

enum Subject {
    Flag(Vec<String>),
    Positional(DeclId, usize, String),
    Command,
}

pub(super) fn command(
    engine_state: &EngineState,
    stack: &Stack,
    decl_id: DeclId,
    width: usize,
    typed: &Typed,
) -> Result<(Preview, RowMap), ShellError> {
    let decl = engine_state.get_decl(decl_id);
    let mut examples = samples(engine_state, stack, decl_id);
    rank(engine_state, &mut examples, decl.name(), typed);
    layout(
        engine_state,
        stack,
        width,
        "",
        examples,
        &prose(decl.description(), decl.extra_description()),
    )
}

pub(super) fn external(
    engine_state: &EngineState,
    stack: &Stack,
    name: &str,
    width: usize,
) -> Result<(Preview, RowMap), ShellError> {
    let Some(page) = tldr::page_in(name, engine_state, stack) else {
        return Ok(Default::default());
    };
    let exs = page.examples.into_iter().map(Sample::from).collect();
    layout(engine_state, stack, width, &page.summary, exs, "")
}

fn rank<S: std::borrow::Borrow<Sample>>(
    engine_state: &EngineState,
    samples: &mut [S],
    name: &str,
    typed: &Typed,
) {
    let name: Vec<&str> = name.split(' ').collect();
    let (flags, words): (Vec<&str>, Vec<&str>) = typed
        .args
        .iter()
        .copied()
        .filter(|a| *a != "-")
        .partition(|a| a.starts_with('-'));
    let piped = typed.input.map(|inp| shape_of(engine_state, inp));
    samples.sort_by_cached_key(|s| {
        let s = s.borrow();
        let args = arguments(&s.code, &name);
        let written = flags
            .iter()
            .filter(|f| args.iter().any(|a| writes_flag(a, f)))
            .count()
            + words.iter().filter(|w| args.contains(w)).count();
        let fits = match (
            &piped,
            super::examples::split_input(&s.code, name[0]).map(|(i, _)| i),
        ) {
            (Some(p), Some(inp)) => {
                1 + usize::from(p.is_some() && *p == shape_of(engine_state, inp))
            }
            (None, None) => 1,
            _ => 0,
        };
        std::cmp::Reverse(2 * written + fits)
    });
}

fn shape_of(engine_state: &EngineState, text: &str) -> Option<&'static str> {
    let mut ws = StateWorkingSet::new(engine_state);
    Some(
        match nu_parser::parse(&mut ws, None, text.as_bytes(), false).output_type() {
            Type::Table(_) => "rows",
            Type::List(inner) if matches!(*inner, Type::Record(_) | Type::Table(_)) => "rows",
            Type::List(_) => "list",
            Type::Record(_) => "record",
            Type::String | Type::Glob => "text",
            Type::Int | Type::Float | Type::Number | Type::Filesize | Type::Duration => "number",
            _ => return None,
        },
    )
}

fn samples(engine_state: &EngineState, stack: &Stack, decl_id: DeclId) -> Vec<Sample> {
    let decl = engine_state.get_decl(decl_id);
    let mut about = decl.examples_about().into_iter();
    let mut out: Vec<Sample> = decl
        .examples()
        .into_iter()
        .map(|ex| Sample {
            about: about.next().unwrap_or_default(),
            description: if same_words(ex.description, decl.description()) {
                String::new()
            } else {
                ex.description.to_owned()
            },
            code: ex.example.to_owned(),
            result: ex.result,
        })
        .collect();
    if out.is_empty()
        && matches!(
            decl.command_type(),
            CommandType::External | CommandType::Custom | CommandType::Alias
        )
        && let Some(page) = tldr::page_in(decl.name(), engine_state, stack)
    {
        out = page.examples.into_iter().map(Sample::from).collect();
    }
    out
}

pub(super) fn at(
    engine_state: &EngineState,
    stack: &Stack,
    at: &HelpAt,
    value: &str,
    width: usize,
    alone: bool,
    typed: &Typed,
) -> Result<Option<Composed>, ShellError> {
    let (samples, sig, command) = match &at.command {
        HelpFor::Decl(id) => {
            let d = engine_state.get_decl(*id);
            (
                samples(engine_state, stack, *id),
                Some(d.signature()),
                d.name().to_owned(),
            )
        }
        HelpFor::External(name) => {
            let exs = tldr::page_in(name, engine_state, stack)
                .map(|p| p.examples)
                .unwrap_or_default();
            (
                exs.into_iter().map(Sample::from).collect(),
                None,
                name.clone(),
            )
        }
    };
    let find_flag = |n: &str| sig.as_ref().and_then(|s| flag_named(s, n));
    let subject = match &at.slot {
        Slot::FlagName if value.starts_with('-') => Subject::Flag(
            find_flag(value).map_or_else(|| vec![value.to_owned()], |f| flag_forms(f, value)),
        ),
        Slot::FlagValue(n) => {
            find_flag(n).map_or(Subject::Command, |f| Subject::Flag(flag_forms(f, n)))
        }
        Slot::Positional(idx) => match (
            &at.command,
            sig.as_ref().and_then(|s| s.get_positional(*idx)),
        ) {
            (HelpFor::Decl(id), Some(a)) => Subject::Positional(*id, *idx, a.name.clone()),
            _ => Subject::Command,
        },
        Slot::FlagName => Subject::Command,
    };

    let cmd_words: Vec<&str> = command.split(' ').collect();
    let using: Vec<&Sample> = samples
        .iter()
        .filter(|s| match (!s.about.is_empty(), &subject) {
            (true, Subject::Flag(forms)) => s.about.iter().any(|ab| {
                forms
                    .iter()
                    .any(|f| ab == f || ab.trim_start_matches('-') == f.trim_start_matches('-'))
            }),
            (true, Subject::Positional(_, _, name)) => s.about.iter().any(|ab| ab == name),
            (false, Subject::Flag(forms)) => arguments(&s.code, &cmd_words)
                .iter()
                .any(|arg| forms.iter().any(|f| writes_flag(arg, f))),
            (false, Subject::Positional(id, idx, _)) => {
                positionals_given(engine_state, &s.code, *id) > *idx
            }
            (_, Subject::Command) => true,
        })
        .collect();

    let (mut shown, label) = match &subject {
        Subject::Flag(forms) => (using, Some(forms[0].as_str())),
        Subject::Positional(_, _, name) if using.len() < samples.len() => {
            (using, Some(name.as_str()))
        }
        _ if alone => (samples.iter().collect(), None),
        _ => (Vec::new(), None),
    };
    rank(engine_state, &mut shown, &command, typed);

    let dim = quiet(engine_state, stack);
    let mut list = BlockList::default();
    for sample in shown.iter().take(COMPOSED_EXAMPLES) {
        list.push(
            render_sample(engine_state, stack, width, dim, sample)?,
            Some(&sample.code),
        );
    }
    if shown.len() > COMPOSED_EXAMPLES {
        list.rows.push(
            dim.paint(format!("+{} more", shown.len() - COMPOSED_EXAMPLES))
                .to_string(),
        );
    }
    let (rows, map) = list.into_parts(usize::MAX, 0, false);
    Ok((!rows.is_empty()).then(|| Composed {
        rows,
        summary: example_summary(shown.len(), false, label),
        map,
    }))
}

fn flag_named<'a>(sig: &'a Signature, name: &str) -> Option<&'a Flag> {
    let bare = name.trim_start_matches('-');
    sig.named.iter().find(|f| {
        f.long_name() == Some(bare)
            || (bare.chars().count() == 1 && f.short.is_some_and(|s| bare.starts_with(s)))
    })
}

fn flag_forms(flag: &Flag, first: &str) -> Vec<String> {
    let dashed = |s: &str| {
        if s.starts_with('-') {
            s.to_owned()
        } else if s.chars().count() == 1 {
            format!("-{s}")
        } else {
            format!("--{s}")
        }
    };
    let mut forms = vec![dashed(first)];
    for f in flag
        .long_name()
        .map(|l| format!("--{l}"))
        .into_iter()
        .chain(flag.short.map(|s| format!("-{s}")))
    {
        if !forms.contains(&f) {
            forms.push(f);
        }
    }
    forms
}

fn writes_flag(arg: &str, form: &str) -> bool {
    match form.strip_prefix("--") {
        Some(long) => arg
            .strip_prefix("--")
            .is_some_and(|r| r.split('=').next() == Some(long)),
        None => {
            let s = form.trim_start_matches('-');
            arg.strip_prefix('-').is_some_and(|r| {
                !r.starts_with('-') && r.split('=').next().is_some_and(|l| l.contains(s))
            })
        }
    }
}

fn arguments<'a>(code: &'a str, name: &[&str]) -> Vec<&'a str> {
    code.lines()
        .flat_map(|line| {
            let words: Vec<&str> = cursor::words(line.as_bytes())
                .into_iter()
                .filter_map(|(r, _)| line.get(r))
                .collect();
            let pos = words.windows(name.len()).position(|w| {
                w.iter()
                    .zip(name)
                    .all(|(a, b)| a.trim_start_matches('^') == *b)
            });
            pos.map_or(&[][..], |at| &words[at + name.len()..])
                .iter()
                .copied()
                .take_while(|w| !matches!(*w, "|" | ";"))
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn args_of<'a>(element: &'a str, name: &str) -> Vec<&'a str> {
    arguments(element, &name.split(' ').collect::<Vec<_>>())
}

fn positionals_given(engine_state: &EngineState, code: &str, decl_id: DeclId) -> usize {
    let mut ws = StateWorkingSet::new(engine_state);
    let block = nu_parser::parse(&mut ws, None, code.as_bytes(), false);
    let sig = engine_state.get_decl(decl_id).signature();
    block
        .find_map(&ws, &|expr| match &expr.expr {
            Expr::Call(call) if call.decl_id == decl_id => {
                let mut words = call
                    .positional_iter()
                    .map(|a| String::from_utf8_lossy(ws.get_span_contents(a.span)));
                let mut count = 0;
                while let Some(word) = words.next() {
                    if word == "--" {
                        return ControlFlow::Break(Some(count + words.count()));
                    }
                    if word == "-" {
                        continue;
                    }
                    let (name, attached) = word
                        .split_once('=')
                        .map_or((&*word, false), |(n, _)| (n, true));
                    match flag_named(&sig, name).filter(|_| name.starts_with('-')) {
                        Some(flag) if flag.arg.is_some() && !attached => {
                            words.next();
                        }
                        Some(_) => {}
                        None => count += 1,
                    }
                }
                ControlFlow::Break(Some(count))
            }
            _ => ControlFlow::Continue(()),
        })
        .unwrap_or(0)
}

fn same_words(example: &str, description: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches('.').to_lowercase();
    let first = description.lines().next().unwrap_or_default();
    !example.trim().is_empty() && norm(example) == norm(first)
}

fn prose(description: &str, extra: &str) -> String {
    [after_first_line(description), extra.trim()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn layout(
    engine_state: &EngineState,
    stack: &Stack,
    width: usize,
    blurb: &str,
    examples: Vec<Sample>,
    prose_text: &str,
) -> Result<(Preview, RowMap), ShellError> {
    let dim = quiet(engine_state, stack);
    let (mut top, mut rest) = (BlockList::default(), BlockList::default());
    if !blurb.is_empty() {
        top.push(wrap(blurb, width, Some(dim)), None);
    }
    let mut hidden = 0;
    for (i, sample) in examples.iter().enumerate() {
        let block = render_sample(engine_state, stack, width, dim, sample)?;
        let room = top.rows.len() + usize::from(!top.rows.is_empty()) + block.len() <= FOLDED_ROWS;
        if i < FOLDED_EXAMPLES && hidden == 0 && (i == 0 || room) {
            top.push(block, Some(&sample.code));
        } else {
            hidden += 1;
            rest.push(block, Some(&sample.code));
        }
    }
    let mut prose_rows = wrap(prose_text, width, None);
    if prose_rows.len() > PROSE_ROWS {
        prose_rows.truncate(PROSE_ROWS - 1);
        prose_rows.push(dim.paint("…").to_string());
    }
    if top.rows.is_empty() {
        top.push(prose_rows, None);
    } else {
        rest.push(prose_rows, None);
    }

    let (rows, mut map) = top.into_parts(FOLDED_ROWS + 2, 0, false);
    let blank = !rows.is_empty() && !rest.rows.is_empty();
    let (more, more_map) =
        rest.into_parts(UNFOLDED_ROWS.saturating_sub(rows.len()), rows.len(), blank);
    map.extend(more_map);
    Ok((
        Preview {
            rows,
            more,
            summary: example_summary(hidden, true, None),
            ..Preview::default()
        },
        map,
    ))
}

fn render_sample(
    engine_state: &EngineState,
    stack: &Stack,
    width: usize,
    dim: Style,
    sample: &Sample,
) -> Result<Vec<String>, ShellError> {
    let mut rows = wrap(&sample.description, width, Some(dim));
    for line in sample.code.lines() {
        let mut text = highlight_syntax(engine_state, stack, line, 0).text;
        for found in cursor::placeholders(line) {
            let s = style_at(&text, found.start).underline();
            text.style_range(found.start, found.end, s);
        }
        rows.extend(wrap(&text.render_simple(), width, None));
    }
    if let Some(res) = &sample.result {
        let drawn = draw(
            engine_state,
            stack,
            res.clone(),
            width.saturating_sub(2),
            RESULT_ROWS,
        )?;
        rows.extend(drawn.into_iter().map(|r| format!("  {r}")));
    }
    Ok(rows)
}

fn style_at(text: &StyledText, at: usize) -> Style {
    let mut end = 0;
    for (style, piece) in &text.buffer {
        end += piece.len();
        if at < end {
            return *style;
        }
    }
    Style::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_deduping_prose_and_fold_summaries() {
        let (engine, _, _) = super::super::preview::test_engine("");
        let mk = |code: &str| Sample {
            description: String::new(),
            code: code.into(),
            result: None,
            about: Vec::new(),
        };
        let all = || {
            vec![
                mk("'a b' | split row ' '"),
                mk("[[a]; [1]] | sort-by a"),
                mk("[[a]; [1]] | sort-by a --reverse"),
            ]
        };

        let mut s1 = all();
        rank(
            &engine,
            &mut s1,
            "sort-by",
            &Typed {
                input: Some("ls"),
                args: vec![],
            },
        );
        assert_eq!(s1[2].code, "'a b' | split row ' '");

        let mut s2 = all();
        rank(
            &engine,
            &mut s2,
            "sort-by",
            &Typed {
                input: Some("ls"),
                args: vec!["--reverse"],
            },
        );
        assert_eq!(s2[0].code, "[[a]; [1]] | sort-by a --reverse");

        let mut s3 = vec![
            mk("[{a: 1}] | where a > 1"),
            mk("ls | where type == file"),
            mk("ls | where name =~ 'Car'"),
        ];
        rank(
            &engine,
            &mut s3,
            "where",
            &Typed {
                input: Some("ls"),
                args: vec!["name", "=~", "'.*_test'"],
            },
        );
        assert_eq!(s3[0].code, "ls | where name =~ 'Car'");

        assert!(same_words(
            "Filter rows of a table.",
            "Filter rows of a table.\nMore."
        ));
        assert!(same_words(
            "filter rows of a table",
            "Filter rows of a table."
        ));
        assert!(!same_words("Filter rows", "Filter rows of a table.") && !same_words("", ""));
        assert_eq!(
            (prose("First.", ""), prose("First.\nSecond.", "More.")),
            ("".into(), "Second.\n\nMore.".into())
        );
        assert_eq!(example_summary(4, true, None), "4 more examples");
        assert_eq!(example_summary(1, true, None), "1 more example");
        assert_eq!(example_summary(0, true, None), "");
    }
}
