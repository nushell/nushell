//! The preview of a command: only what the hint line above the panel does not already say, which
//! is its usage and the first line of what it is for. That leaves its examples, with the result
//! as a table where one is known, and the rest of its description.
//!
//! The help for a place in a command, [`at`], is what a flag or an argument shows under its own
//! preview: the examples of the command that use it.

use super::{
    HelpAt, Slot,
    preview::{Canvas, add_block, after_first_line, wrap},
};
use crate::syntax_highlight::highlight_syntax;
use nu_ansi_term::Style;
use nu_parser::cursor;
use nu_protocol::{
    DeclId, Example, ExamplesMode, Flag, ShellError, Signature, Type, Value,
    ast::{Expr, Traverse},
    engine::{EngineState, StateWorkingSet},
};
use reedline::{PanelPreview, StyledText};
use std::{collections::HashSet, ops::ControlFlow};

const FOLDED_ROWS: usize = 12;
const UNFOLDED_ROWS: usize = 80;
const RESULT_ROWS: usize = 6;
const PROSE_ROWS: usize = 12;
const COMPOSED_EXAMPLES: usize = 6;
const FOLDED_EXAMPLES: usize = 2;

/// An example of a command, whose description says more than the command's own.
pub(super) struct Sample {
    pub(super) description: String,
    pub(super) code: String,
    pub(super) result: Option<Value>,
    about: Vec<String>,
}

/// The examples of a command that use what is offered.
pub(super) struct Examples {
    samples: Vec<Sample>,
    /// The flag or parameter they use, unless they are all there are.
    using: Option<String>,
}

impl Examples {
    pub(super) fn summary(&self) -> String {
        let count = count_examples(self.samples.len());
        match &self.using {
            Some(using) => format!("{count} using {using}"),
            None => count,
        }
    }

    pub(super) fn draw(&self, canvas: &Canvas) -> Result<Vec<String>, ShellError> {
        let mut lines = Vec::new();
        for sample in self.samples.iter().take(COMPOSED_EXAMPLES) {
            add_block(&mut lines, sample.draw(canvas)?);
        }
        if let Some(left) = self.samples.len().checked_sub(COMPOSED_EXAMPLES + 1) {
            let more = format!("+{} more", left + 1);
            lines.push(canvas.quiet().paint(more).to_string());
        }
        Ok(lines)
    }
}

fn count_examples(count: usize) -> String {
    let noun = if count == 1 { "example" } else { "examples" };
    format!("{count} {noun}")
}

/// The preview of the command `decl_id`, given `input`: its examples, then its description. Where
/// `mode` folds them it is as high as the first few examples, and says how many there are to
/// scroll through.
pub(super) fn command(
    canvas: &Canvas,
    decl_id: DeclId,
    input: Option<&str>,
    mode: ExamplesMode,
) -> Result<PanelPreview, ShellError> {
    let decl = canvas.engine_state.get_decl(decl_id);
    let mut examples = match mode {
        ExamplesMode::Off => Vec::new(),
        _ => samples(canvas.engine_state, decl_id),
    };
    let line = input.unwrap_or_default();
    rank(canvas.engine_state, &mut examples, decl.name(), input, line);

    let mut out = PanelPreview::default();
    // The first of them that are shown until the preview is scrolled, and the rows they take.
    let (mut first, mut rows) = (0, 0);
    for (index, sample) in examples.iter().enumerate() {
        add_block(&mut out.lines, sample.draw(canvas)?);
        let fits = index < FOLDED_EXAMPLES && out.lines.len() <= FOLDED_ROWS;
        if index == 0 || first == index && fits {
            (first, rows) = (index + 1, out.lines.len());
        }
        if out.lines.len() >= UNFOLDED_ROWS {
            break;
        }
    }
    let text = prose(decl.description(), decl.extra_description());
    let mut prose = wrap(&text, canvas.width, None);
    if prose.len() > PROSE_ROWS {
        prose.truncate(PROSE_ROWS - 1);
        prose.push(canvas.quiet().paint("…").to_string());
    }
    add_block(&mut out.lines, prose);
    out.lines.truncate(UNFOLDED_ROWS);
    if mode == ExamplesMode::Folded && first > 0 {
        out = out.with_max_rows(rows.min(FOLDED_ROWS + 2));
        if first < examples.len() {
            out = out.with_footer(count_examples(examples.len()));
        }
    }
    Ok(out)
}

/// Put the examples first that take the kind of input the line has, or none where it has none,
/// and of those the ones that share the most words with `line`: after `ls`, the ones that `ls`
/// begins.
fn rank(
    engine_state: &EngineState,
    samples: &mut [Sample],
    name: &str,
    input: Option<&str>,
    line: &str,
) {
    let head = name.split(' ').next().unwrap_or(name);
    let piped = input.map(|input| shape_of(engine_state, input));
    let words_of = |text: &str| -> HashSet<Vec<u8>> {
        let words = cursor::words(text.as_bytes()).into_iter();
        words
            .filter(|(_, word)| word.iter().any(u8::is_ascii_alphanumeric))
            .map(|(_, word)| word.to_vec())
            .collect()
    };
    let said = words_of(line);
    samples.sort_by_cached_key(|sample| {
        let fits = match (&piped, input_of(&sample.code, head)) {
            (Some(piped), Some(input)) => {
                1 + usize::from(piped.is_some() && *piped == shape_of(engine_state, input))
            }
            (None, None) => 1,
            _ => 0,
        };
        let shared = words_of(&sample.code).intersection(&said).count();
        std::cmp::Reverse((fits, shared))
    });
}

/// What the first line of `code` pipes into the command `head`, if it pipes anything.
fn input_of<'a>(code: &'a str, head: &str) -> Option<&'a str> {
    let (input, _) = piped_into(code, head)?;
    Some(input).filter(|input| !input.is_empty())
}

/// `code` before and after the bar that its first line pipes something into the command `head`
/// with, if it pipes anything.
fn piped_into<'a>(code: &'a str, head: &str) -> Option<(&'a str, &'a str)> {
    let line = code.lines().next()?;
    let (pipe, _) = cursor::words(line.as_bytes())
        .into_iter()
        .find(|(pipe, word)| {
            *word == b"|"
                && line
                    .get(pipe.end..)
                    .and_then(|after| after.split_whitespace().next())
                    == Some(head)
        })?;
    Some((code[..pipe.start].trim(), code[pipe.end..].trim_start()))
}

/// The examples of `decl_id` to take in place of `typed`, which `input` is piped into: those that
/// fit first, each without what it pipes in where the line has an input of its own.
pub(super) fn to_take(
    engine_state: &EngineState,
    decl_id: DeclId,
    input: Option<&str>,
    typed: &str,
) -> impl Iterator<Item = Sample> {
    let name = engine_state.get_decl(decl_id).name().to_owned();
    let mut samples = samples(engine_state, decl_id);
    let line = format!("{} {typed}", input.unwrap_or_default());
    rank(engine_state, &mut samples, &name, input, &line);
    let piped = input.is_some();
    samples.into_iter().map(move |sample| {
        let head = name.split(' ').next().unwrap_or(&name);
        match piped_into(&sample.code, head).filter(|_| piped) {
            Some((_, rest)) => Sample {
                code: rest.to_owned(),
                ..sample
            },
            None => sample,
        }
    })
}

fn shape_of(engine_state: &EngineState, text: &str) -> Option<&'static str> {
    let mut ws = StateWorkingSet::for_editing(engine_state);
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

fn samples(engine_state: &EngineState, decl_id: DeclId) -> Vec<Sample> {
    let decl = engine_state.get_decl(decl_id);
    let sample = |ex: Example, about: &[String]| Sample {
        about: about.to_vec(),
        description: if same_words(ex.description, decl.description()) {
            String::new()
        } else {
            ex.description.to_owned()
        },
        code: ex.example.to_owned(),
        result: ex.result,
    };
    match decl.custom_examples() {
        [] => decl
            .examples()
            .into_iter()
            .map(|ex| sample(ex, &[]))
            .collect(),
        custom => (custom.iter())
            .map(|ex| sample(ex.to_example(), &ex.about))
            .collect(),
    }
}

/// The examples of the command `at` names that use `value`, or what `value` is for. Where nothing
/// else is shown, `alone`, and there is no telling them apart, all of them.
pub(super) fn at(
    engine_state: &EngineState,
    at: &HelpAt,
    value: &str,
    input: Option<&str>,
    alone: bool,
) -> Option<Examples> {
    let decl = engine_state.get_decl(at.command);
    let signature = decl.signature();
    let mut examples = samples(engine_state, at.command);

    let flag = match &at.slot {
        Slot::FlagName if value.starts_with('-') => {
            Some(flag_forms(flag_named(&signature, value), value))
        }
        Slot::FlagValue(name) => {
            flag_named(&signature, name).map(|flag| flag_forms(Some(flag), name))
        }
        _ => None,
    };
    let positional = match &at.slot {
        Slot::Positional(index) => signature
            .get_positional(*index)
            .map(|arg| (*index, arg.name.clone())),
        _ => None,
    };
    let using = match (flag, positional) {
        (Some(forms), _) => {
            let words: Vec<&str> = decl.name().split(' ').collect();
            examples.retain(|sample| {
                if sample.about.is_empty() {
                    let args = arguments(&sample.code, &words);
                    return args
                        .iter()
                        .any(|arg| forms.iter().any(|form| writes_flag(arg, form)));
                }
                sample.about.iter().any(|about| {
                    let bare = about.trim_start_matches('-');
                    forms
                        .iter()
                        .any(|form| form.trim_start_matches('-') == bare)
                })
            });
            forms.into_iter().next()
        }
        (None, Some((index, name))) => {
            let uses = |sample: &Sample| {
                if sample.about.is_empty() {
                    positionals_given(engine_state, &sample.code, at.command) > index
                } else {
                    sample.about.contains(&name)
                }
            };
            if examples.iter().all(uses) {
                None
            } else {
                examples.retain(uses);
                Some(name)
            }
        }
        (None, None) => None,
    };
    if examples.is_empty() || (using.is_none() && !alone) {
        return None;
    }
    let line = input.unwrap_or_default();
    rank(engine_state, &mut examples, decl.name(), input, line);
    Some(Examples {
        samples: examples,
        using,
    })
}

fn flag_named<'a>(sig: &'a Signature, name: &str) -> Option<&'a Flag> {
    let bare = name.trim_start_matches('-');
    sig.named.iter().find(|f| {
        f.long_name() == Some(bare)
            || (bare.chars().count() == 1 && f.short.is_some_and(|s| bare.starts_with(s)))
    })
}

/// The ways to write `flag`, as `first` writes it first.
fn flag_forms(flag: Option<&Flag>, first: &str) -> Vec<String> {
    let first = match first {
        dashed if dashed.starts_with('-') => dashed.to_owned(),
        short if short.chars().count() == 1 => format!("-{short}"),
        long => format!("--{long}"),
    };
    let long = flag.and_then(Flag::long_name).map(|l| format!("--{l}"));
    let short = flag.and_then(|flag| flag.short).map(|s| format!("-{s}"));
    let mut forms = vec![first];
    forms.extend(long.into_iter().chain(short));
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

fn positionals_given(engine_state: &EngineState, code: &str, decl_id: DeclId) -> usize {
    let mut ws = StateWorkingSet::for_editing(engine_state);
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

impl Sample {
    fn draw(&self, canvas: &Canvas) -> Result<Vec<String>, ShellError> {
        let mut lines = wrap(&self.description, canvas.width, Some(canvas.quiet()));
        for line in self.code.lines() {
            let mut text = highlight_syntax(canvas.engine_state, canvas.stack, line, 0).text;
            for found in cursor::placeholders(line) {
                let style = style_at(&text, found.start).underline();
                text.style_range(found.start, found.end, style);
            }
            lines.extend(wrap(&text.render_simple(), canvas.width, None));
        }
        if let Some(result) = &self.result {
            let indented = Canvas {
                width: canvas.width.saturating_sub(2),
                ..*canvas
            };
            let drawn = indented.draw(result.clone(), RESULT_ROWS)?;
            lines.extend(drawn.into_iter().map(|line| format!("  {line}")));
        }
        Ok(lines)
    }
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
    use super::{super::preview::test_engine, *};

    #[test]
    fn examples_that_take_the_input_of_the_line_come_first() {
        let (engine, _, _) = test_engine("");
        let ranked = |input: Option<&str>| {
            let codes = [
                "sort-by a",
                "'a b' | sort-by a",
                "[[a]; [1]] | sort-by b",
                "ls | sort-by size",
            ];
            let mut samples = codes.map(|code| Sample {
                description: String::new(),
                code: code.into(),
                result: None,
                about: Vec::new(),
            });
            let line = input.unwrap_or_default();
            rank(&engine, &mut samples, "sort-by", input, line);
            samples.map(|sample| sample.code)[0].clone()
        };
        assert_eq!(ranked(Some("[[b]; [2]]")), "[[a]; [1]] | sort-by b");
        assert_eq!(ranked(Some("ls")), "ls | sort-by size");
        assert_eq!(ranked(Some("'x'")), "'a b' | sort-by a");
        assert_eq!(ranked(None), "sort-by a");
    }

    #[test]
    fn an_example_that_repeats_the_description_says_it_once() {
        let description = "Filter rows of a table.\nMore.";
        assert!(same_words("filter rows of a table", description));
        assert!(!same_words("Filter rows", description) && !same_words("", ""));
        assert_eq!(prose("First.\nSecond.", "More."), "Second.\n\nMore.");
    }
}
