//! Completing from the data the line before the cursor holds.
//!
//! Where what is before the cursor only holds values (its literals, its variables and their cell
//! paths), [`evaluate`] reads them within a row/cell budget, and completion takes columns, keys
//! and operand values from what they hold. Nothing on the line is run: a line that calls a
//! command or a program is not read (see [`nu_parser::flow::runs_something`]).

use super::{
    Candidates, Context, Order, Origin, SemanticSuggestion, Trace,
    completer::Operand,
    quote::{Quote, Spelling, quote},
    tables::{Given, LeftOut},
    trace::{Outcome, Role},
};
use nu_completion::completions_of;
use nu_engine::eval_block;
use nu_protocol::{
    DateTime, PipelineData, Record, ShellError, Span, SuggestionKind, Type, Value,
    ast::{Block, Comparison},
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};
use nu_utils::time::Instant;
use std::{borrow::Cow, collections::HashMap, sync::Arc};

const ROWS: usize = 2_000;
const CELLS: usize = 100_000;
const COLUMNS: usize = 200;
const TEXT: usize = 200;
const DISTINCT: usize = 50;
const POOL: usize = 1_000;
const GIVES_BYTES: &str = "it gives bytes, not data";

const SPANS_OF_TIME: &[(&str, i64)] = &[
    ("1hr", 3_600),
    ("1day", 86_400),
    ("1wk", 604_800),
    ("4wk", 2_419_200),
    ("52wk", 31_449_600),
];

/// The values `span` before the cursor holds, recording what came of reading them in `ctx.trace`.
pub(crate) fn evaluate(ctx: &Context, span: Span) -> Option<Arc<Value>> {
    let started = Instant::now();
    if let Some(trace) = &ctx.trace {
        trace.open("evaluation", Role::Fallback);
    }
    let text = String::from_utf8_lossy(ctx.working_set.get_span_contents(span));
    let text = match ctx.feed() {
        Some(feed) if starts_with_in(&text) => {
            format!(
                "{} | {text}",
                String::from_utf8_lossy(ctx.working_set.get_span_contents(feed))
            )
        }
        _ => text.into_owned(),
    };
    let (outcome, data) = read_text(
        ctx.working_set.permanent_state,
        &ctx.stack,
        ctx.trace.as_ref(),
        &with_prelude(ctx, &text),
    );
    if let Some(trace) = &ctx.trace {
        let count = data.as_deref().map_or(0, |d| rows(d).len());
        trace.close(outcome, count, count, started.elapsed());
    }
    data
}

fn starts_with_in(text: &str) -> bool {
    text.trim_start()
        .strip_prefix("$in")
        .is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-')))
}

fn with_prelude(ctx: &Context, text: &str) -> String {
    let reads = |hay: &str, name: &str| {
        let var = format!("${name}");
        hay.match_indices(&var).any(|(at, _)| {
            !hay[at + var.len()..]
                .starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'))
        })
    };
    let (mut wanted, mut declared) = (text.to_owned(), Vec::new());
    for span in ctx.prelude().iter().rev() {
        let stmt = String::from_utf8_lossy(ctx.working_set.get_span_contents(*span));
        if stmt
            .split_whitespace()
            .nth(1)
            .map(|n| n.trim_end_matches(':'))
            .is_some_and(|name| reads(&wanted, name))
        {
            wanted.push('\n');
            wanted.push_str(&stmt);
            declared.push(stmt.into_owned());
        }
    }
    declared.reverse();
    declared.push(text.to_owned());
    declared.join("; ")
}

/// The values `text` holds, for a request that stands on its own.
pub(crate) fn evaluate_text(
    engine_state: &EngineState,
    stack: &Stack,
    text: &str,
) -> Option<Arc<Value>> {
    read_text(engine_state, stack, None, text).1
}

/// Read the values `text` holds, unless reading them would run something, and say what came of
/// it.
fn read_text(
    engine_state: &EngineState,
    stack: &Stack,
    trace: Option<&Trace>,
    text: &str,
) -> (Outcome, Option<Arc<Value>>) {
    let note = |reason: String| {
        if let Some(trace) = trace {
            trace.note(reason);
        }
    };
    let mut ws = StateWorkingSet::for_editing(engine_state);
    let block = nu_parser::parse(&mut ws, None, text.as_bytes(), false);
    if !ws.parse_errors.is_empty() || !ws.compile_errors.is_empty() {
        note("it does not parse on its own".into());
        return (Outcome::Refused, None);
    }
    if let Some(reason) = nu_parser::flow::runs_something(&ws, &block) {
        note(reason);
        return (Outcome::Refused, None);
    }
    let mut state = engine_state.clone();
    if let Err(err) = state.merge_delta(ws.render()) {
        note(err.to_string());
        return (Outcome::Declined, None);
    }
    match give(&state, stack.clone(), &block) {
        Ok(value) => (Outcome::Ran, Some(value)),
        Err(err) => {
            note(err);
            (Outcome::Declined, None)
        }
    }
}

fn give(state: &EngineState, mut stack: Stack, block: &Block) -> Result<Arc<Value>, String> {
    let said = |error: ShellError| {
        use miette::Diagnostic;
        error
            .labels()
            .into_iter()
            .flatten()
            .find_map(|l| l.label().map(str::to_owned))
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| error.to_string())
    };
    match eval_block::<WithoutDebug>(state, &mut stack, block, PipelineData::empty())
        .map_err(said)?
        .body
    {
        PipelineData::ByteStream(..) => Err(GIVES_BYTES.into()),
        data => within_bounds(data)
            .map(|(value, ..)| Arc::new(value))
            .map_err(said),
    }
}

/// What a source's `data` gives, within the bounds of [`within_bounds`].
pub(crate) fn bounded(data: PipelineData) -> Result<Given, ShellError> {
    let (value, left_out, cells) = within_bounds(data)?;
    Ok(Given::new(value, left_out, cells))
}

/// What `data` gives within the bounds, what they leave out of the rows it offers, and how many
/// cells of the budget it holds: [`ROWS`] rows of a stream, which is not read to its end (it may
/// have none), and then [`CELLS`], [`ROWS`], [`COLUMNS`] and [`TEXT`] of the value. The rows it
/// offers are bounded as rows: those of a list, or the `completions` of an answer written as a
/// completer gives it. What such an answer says beside them, its `options` among it, has a tenth
/// of the cells to itself, so that neither leaves out the other. A row of a stream that is an
/// error is the error of all of it.
fn within_bounds(data: PipelineData) -> Result<(Value, LeftOut, usize), ShellError> {
    let span = Span::unknown();
    let (value, unread) = match data {
        PipelineData::ListStream(stream, _) => {
            let mut rows = stream.into_iter();
            let kept = rows
                .by_ref()
                .take(ROWS)
                .map(|row| match row {
                    Value::Error { error, .. } => Err(*error),
                    row => Ok(row),
                })
                .collect::<Result<_, _>>()?;
            (Value::list(kept, span), rows.next().is_some())
        }
        data => (data.into_value(span)?, false),
    };
    let mut budget = CELLS;
    let (value, more) = match value {
        Value::Record {
            val, internal_span, ..
        } if completions_of(&val).is_some() => {
            let mut answer = val.into_owned();
            let rows = answer.remove("completions").unwrap_or_default();
            let mut beside = CELLS / 10;
            let mut answer = clip_fields(answer, &mut beside);
            budget -= CELLS / 10 - beside;
            let (rows, more) = rows_within(rows, &mut budget);
            answer.push("completions", rows);
            (Value::record(answer, internal_span), more)
        }
        rows => rows_within(rows, &mut budget),
    };
    let left_out = match more {
        _ if unread => LeftOut::Unread,
        0 => LeftOut::Nothing,
        more => LeftOut::Rows(more),
    };
    Ok((value, left_out, CELLS - budget))
}

/// `rows` within `budget`, and how many of them it leaves out: the items of a list past it.
fn rows_within(rows: Value, budget: &mut usize) -> (Value, usize) {
    match rows {
        Value::List {
            vals,
            internal_span,
            ..
        } => {
            *budget = budget.saturating_sub(1);
            let (kept, more) = clip_items(vals.into_owned(), budget);
            (Value::list(kept, internal_span), more)
        }
        other => (clip(other, budget), 0),
    }
}

fn clip(value: Value, budget: &mut usize) -> Value {
    let span = value.span();
    *budget = budget.saturating_sub(1);
    match value {
        Value::String { val, .. } if val.chars().count() > TEXT => {
            Value::string(val.chars().take(TEXT).collect::<String>(), span)
        }
        Value::List { vals, .. } => Value::list(clip_items(vals.into_owned(), budget).0, span),
        Value::Record { val, .. } => Value::record(clip_fields(val.into_owned(), budget), span),
        Value::Error { .. }
        | Value::Binary { .. }
        | Value::Closure { .. }
        | Value::Custom { .. } => Value::nothing(span),
        other => other,
    }
}

/// The first [`ROWS`] of `items` within `budget`, and how many of them are left out.
fn clip_items(items: Vec<Value>, budget: &mut usize) -> (Vec<Value>, usize) {
    let (mut kept, mut items) = (Vec::new(), items.into_iter());
    while kept.len() < ROWS && *budget > 0 {
        let Some(item) = items.next() else { break };
        kept.push(clip(item, budget));
    }
    (kept, items.len())
}

/// The first [`COLUMNS`] fields of `record` within `budget`.
fn clip_fields(record: Record, budget: &mut usize) -> Record {
    let mut kept = Record::new();
    for (key, item) in record.into_iter().take(COLUMNS) {
        if *budget == 0 {
            break;
        }
        kept.push(key, clip(item, budget));
    }
    kept
}

pub(crate) fn rows(data: &Value) -> &[Value] {
    match data {
        Value::List { vals, .. } => vals,
        other => std::slice::from_ref(other),
    }
}

/// A value as it is written after an operator.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Written {
    Text(String),
    Literal(String),
}

impl Written {
    fn of(value: &Value, operator: Comparison) -> Option<Self> {
        use Comparison::*;
        let text = matches!(
            operator,
            RegexMatch | NotRegexMatch | StartsWith | NotStartsWith | EndsWith | NotEndsWith
        );
        let ordered = matches!(
            operator,
            LessThan | LessThanOrEqual | GreaterThan | GreaterThanOrEqual
        );
        let equal = matches!(operator, Equal | NotEqual | In | NotIn);
        match value {
            Value::String { val, .. } if equal || text => Some(Self::Text(val.clone())),
            Value::Int { val, .. } if equal || ordered => Some(Self::Literal(val.to_string())),
            Value::Float { val, .. } if (equal || ordered) && val.is_finite() => {
                Some(Self::Literal(format!("{val:?}")))
            }
            Value::Bool { val, .. } if equal => Some(Self::Literal(val.to_string())),
            Value::Filesize { val, .. } if equal || ordered => {
                Some(Self::Literal(format!("{}b", val.get())))
            }
            Value::Duration { val, .. } if equal || ordered => {
                Some(Self::Literal(format!("{val}ns")))
            }
            Value::Nothing { .. } if equal => Some(Self::Literal("null".into())),
            _ => None,
        }
    }

    fn haystack(&self) -> &str {
        match self {
            Self::Text(t) | Self::Literal(t) => t,
        }
    }
}

fn value_suggestion(
    value: &str,
    ty: Type,
    rows_count: Option<usize>,
    ctx: &Context,
) -> SemanticSuggestion {
    let mut item = ctx.offer(value, SuggestionKind::Value(ty));
    if let Some(n) = rows_count {
        item.detail.origin = Origin::Derived;
        item = item.described(format!("{n} row{}", if n == 1 { "" } else { "s" }));
    }
    item
}

/// What a cell of type `ty` is where it holds something: `string` for `oneof<string, nothing>`.
pub(crate) fn when_held(ty: &Type) -> &Type {
    match ty {
        Type::OneOf(types) => {
            let mut held = types.iter().filter(|ty| **ty != Type::Nothing);
            match (held.next(), held.next()) {
                (Some(only), None) => only,
                _ => ty,
            }
        }
        _ => ty,
    }
}

/// The values that a column of type `ty` can hold and that can be listed, `words` being those its
/// text is declared to be of.
fn listed(ty: &Type, words: &[String]) -> Vec<Value> {
    let span = Span::unknown();
    match ty {
        Type::Bool => [true, false].map(|b| Value::bool(b, span)).into(),
        Type::String => words.iter().map(|word| Value::string(word, span)).collect(),
        Type::OneOf(types) => types.iter().flat_map(|ty| listed(ty, words)).collect(),
        _ => Vec::new(),
    }
}

/// The values to compare the column of `operand` with: those the rows piped in hold, most frequent
/// first, or, where reading the rows would run something, those its type and its command tell of.
pub(crate) fn operands(operand: &Operand, ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let (members, operator) = (operand.members.as_slice(), operand.comparison);
    let data = ctx.prior.and_then(|span| evaluate(ctx, span));
    let ty = (ctx.rows.filter(|_| data.is_none())).and_then(|rows| rows.follow_cell_path(members));
    let ty = ty.as_deref().map(when_held);
    let cells: Vec<Cow<Value>> = match (&data, ty) {
        (Some(data), _) => (rows(data).iter())
            .filter_map(|row| row.follow_cell_path(members).ok())
            .collect(),
        (None, Some(ty)) => (listed(ty, &operand.words).into_iter())
            .map(Cow::Owned)
            .collect(),
        (None, None) => return candidates,
    };
    let moments: Vec<DateTime> = cells
        .iter()
        .filter_map(|cell| cell.as_date().ok())
        .collect();
    if !moments.is_empty() || ty == Some(&Type::Date) {
        return relative_dates(data.is_some().then_some(&moments), operator, ctx);
    }

    let (mut seen, mut counted) = (
        HashMap::<Written, usize>::new(),
        Vec::<(Written, Type, usize)>::new(),
    );
    for cell in &cells {
        let Some(written) = Written::of(cell, operator) else {
            continue;
        };
        match seen.get(&written) {
            Some(&at) => counted[at].2 += 1,
            None => {
                seen.insert(written.clone(), counted.len());
                counted.push((written, cell.get_type(), 1));
            }
        }
    }
    // Many distinct numbers are measurements (sizes, times, counts): a few of them are noise, and
    // what is offered is the units to write one in, where the type has any.
    let wall = counted.len() > DISTINCT
        && counted
            .iter()
            .any(|(written, ..)| matches!(written, Written::Literal(_)));
    counted.sort_by_key(|(.., count)| std::cmp::Reverse(*count));

    let typed = ctx.prefix_str();
    let inside = Quote::opened_by(&typed);
    let needle = inside
        .map_or(&*typed, |_| &typed[1..])
        .trim_end_matches(['"', '\'', '`']);
    candidates.needle = Some(needle.to_owned());
    candidates.order = Order::RankedThenGiven;
    candidates.typos = false;
    if let Some(ty) = counted.first().map(|(_, ty, _)| ty).or(ty) {
        // A measure to begin with, where no value the rows hold is one to go on from.
        let number = if needle.is_empty() && (wall || data.is_none()) {
            "1"
        } else {
            needle
        };
        push_units(&mut candidates, ty, number, ctx);
        if !candidates.items.is_empty() {
            candidates.order = Order::Given;
        }
    }
    if wall {
        return candidates;
    }
    let shown = if needle.is_empty() { DISTINCT } else { POOL };
    let spelling = Spelling {
        inside: inside.or(Some(Quote::Single)),
        ..Spelling::default()
    };
    for (written, ty, count) in counted.into_iter().take(shown) {
        let value = match &written {
            Written::Text(t) => quote(t, spelling),
            Written::Literal(l) => Cow::Borrowed(l.as_str()),
        };
        let held = value_suggestion(&value, ty, data.is_some().then_some(count), ctx);
        // A value the column holds may be one a unit was put to: it is offered once, as the
        // value that is held, which says of how many rows it is.
        match candidates
            .items
            .iter_mut()
            .find(|(_, unit)| unit.suggestion.value == held.suggestion.value)
        {
            Some((_, unit)) => *unit = held,
            None => candidates.push_as(written.haystack(), held),
        }
    }
    candidates
}

/// Dates some time ago to compare with, and how many of `moments` compare so, where they are known.
fn relative_dates(
    moments: Option<&Vec<DateTime>>,
    operator: Comparison,
    ctx: &Context,
) -> Candidates {
    use Comparison::*;
    let now = DateTime::now();
    let spans = matches!(operator, OlderThan | NewerThan);
    let newer = matches!(operator, GreaterThan | GreaterThanOrEqual | NewerThan);
    let older = matches!(operator, LessThan | LessThanOrEqual | OlderThan);
    let mut candidates = Candidates {
        order: Order::RankedThenGiven,
        typos: false,
        needle: Some(ctx.prefix_str().into_owned()),
        ..Candidates::default()
    };
    if !newer && !older {
        return candidates;
    }
    let ty = if spans { Type::Duration } else { Type::Date };
    for (written, seconds) in SPANS_OF_TIME {
        let Some(since) = now.checked_sub_nanos(seconds.saturating_mul(1_000_000_000)) else {
            continue;
        };
        let within = |moment: &&DateTime| match newer {
            true => **moment > since,
            false => **moment < since,
        };
        let count = moments.map(|moments| moments.iter().filter(within).count());
        let value = if spans {
            (*written).to_owned()
        } else {
            format!("(date now) - {written}")
        };
        candidates.push_as(&value, value_suggestion(&value, ty.clone(), count, ctx));
    }
    candidates
}

/// Spans of time that can follow `(date now) - `, or duration units for a number being written.
pub(crate) fn durations(ctx: &Context) -> Candidates {
    let needle = ctx.prefix_str().into_owned();
    let mut candidates = Candidates {
        order: Order::Given,
        typos: false,
        needle: Some(needle.clone()),
        ..Candidates::default()
    };
    if needle.is_empty() {
        for &(written, _) in SPANS_OF_TIME {
            candidates.push_as(
                written,
                value_suggestion(written, Type::Duration, None, ctx),
            );
        }
    } else {
        push_units(&mut candidates, &Type::Duration, &needle, ctx);
    }
    candidates
}

fn number_being_written(needle: &str) -> Option<(&str, &str)> {
    let digits = needle
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(needle.len());
    (digits > 0 && needle.starts_with(|c: char| c.is_ascii_digit()))
        .then(|| needle.split_at(digits))
}

/// Offer `needle`'s numeric prefix with each matching unit of `ty` (`1kb`, `1mb`, `1gb`, …).
pub(crate) fn push_units(candidates: &mut Candidates, ty: &Type, needle: &str, ctx: &Context) {
    const SIZES: &[&str] = &["kb", "mb", "gb", "tb", "b", "kib", "mib", "gib"];
    const TIMES: &[&str] = &["sec", "min", "hr", "day", "wk", "ms"];
    let units = match ty {
        Type::Filesize => SIZES,
        Type::Duration => TIMES,
        _ => return,
    };
    let Some((number, unit)) = number_being_written(needle) else {
        return;
    };
    let unit = unit.to_ascii_lowercase();
    for name in units.iter().filter(|n| n.starts_with(unit.as_str())) {
        let value = format!("{number}{name}");
        candidates.push_as(&value, value_suggestion(&value, ty.clone(), None, ctx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::offered;
    use nu_protocol::record;
    use std::sync::OnceLock;

    fn engine() -> EngineState {
        static BASE: OnceLock<EngineState> = OnceLock::new();
        let mut eng = BASE
            .get_or_init(|| {
                nu_command::add_shell_command_context(nu_cmd_lang::create_default_context())
            })
            .clone();
        eng.completion = Default::default();
        eng
    }

    /// Why the values of `source` are not read: it would run something.
    fn refusal(engine: &EngineState, source: &str) -> Option<String> {
        let mut ws = StateWorkingSet::new(engine);
        let block = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "{source}: {:?}",
            ws.parse_errors
        );
        nu_parser::flow::runs_something(&ws, &block)
    }

    /// A line is read for the values it holds, and never run: what calls a command or a program,
    /// assigns or redirects is not read at all, however harmless the command.
    #[test]
    fn a_line_is_read_for_its_values_and_never_run() {
        let eng = engine();
        let stack = Stack::new();
        assert_eq!(
            evaluate_text(&eng, &stack, "{a: 1, b: {c: 2}}.b").as_deref(),
            Some(&Value::test_record(record! { "c" => Value::test_int(2) }))
        );
        assert_eq!(evaluate_text(&eng, &stack, "[1 2 3] | length"), None);

        for ok in [
            "{a: 1, b: {c: 2}}",
            "[[a b]; [1 2]]",
            "$env.PATH",
            "1 + 2",
            "let rows = [[a]; [1]]; $rows",
            "const rows = [[a]; [1]]; $rows.a",
        ] {
            assert_eq!(refusal(&eng, ok), None, "{ok}");
        }
        for bad in [
            "ls",
            "rm foo",
            "[1 2 3] | length",
            "open Cargo.toml",
            "^ls",
            "ls out> out.txt",
            "mut x = 1; $x = 2",
            "let rows = (ls); $rows",
            "{a: (date now)}",
        ] {
            assert!(refusal(&eng, bad).is_some(), "{bad}");
        }
    }

    /// What is read is clipped to the bounds: so many rows of a stream, cells and characters.
    #[test]
    fn what_is_read_is_clipped() {
        let span = Span::unknown();
        let rows_of = |v: &Value| match v {
            Value::List { vals, .. } => vals.len(),
            _ => 0,
        };
        let many = Value::list(
            (0..ROWS * 2).map(|i| Value::int(i as i64, span)).collect(),
            span,
        );
        // However the rows are given, that some are left out is said.
        for answer in [
            many.clone(),
            Value::test_record(record! { "completions" => many.clone() }),
        ] {
            let given = bounded(PipelineData::value(answer, None)).expect("rows");
            assert_eq!(rows_of(offered(&given.value)), ROWS);
            assert_eq!(
                given.left_out_notice("brews").as_deref(),
                Some("brews: the first 2000 of 4000 rows are offered")
            );
        }
        // An answer keeps the rows it offers, though more fields than are kept come before them.
        let mut fields: Record = (0..COLUMNS)
            .map(|i| (i.to_string(), Value::test_int(0)))
            .collect();
        fields.push("completions", Value::test_list(vec![]));
        let given = bounded(PipelineData::value(Value::test_record(fields), None)).expect("rows");
        assert!(rows(offered(&given.value)).is_empty());
        assert_eq!(given.left_out, LeftOut::Nothing);

        // Neither the rows of an answer nor what it says beside them leaves out the other.
        let wide = Value::test_list(vec![many; CELLS / ROWS + 1]);
        let answer = record! { "completions" => wide.clone(), "options" => wide };
        let given = bounded(PipelineData::value(Value::test_record(answer), None)).expect("rows");
        let answer = given.value.as_record().expect("an answer");
        for field in ["completions", "options"] {
            assert!(
                answer.get(field).is_some_and(|kept| rows_of(kept) > 0),
                "{field}"
            );
        }

        let table = (0..100)
            .map(|_| Value::list((0..100).map(|i| Value::int(i, span)).collect(), span))
            .collect();
        let cells: usize = rows(&clip(Value::list(table, span), &mut 1_000))
            .iter()
            .map(rows_of)
            .sum();
        assert!(cells > 0 && cells < 1_000, "{cells}");
        assert_eq!(
            clip(Value::string("x".repeat(TEXT * 2), span), &mut 10)
                .as_str()
                .unwrap()
                .len(),
            TEXT
        );
        assert!(matches!(
            clip(Value::binary(vec![0; 1 << 20], span), &mut 10),
            Value::Nothing { .. }
        ));
    }
}
