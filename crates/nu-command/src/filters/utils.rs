use itertools::Itertools;
use nu_engine::{CallExt, ClosureEval};
use nu_protocol::{
    FloatRange, InsertPosition, IntRange, IntoPipelineData, PipelineData, Range, ShellError,
    Signals, Span, Spanned, Value,
    ast::CellPath,
    engine::{Call, Closure, EngineState, Stack},
    shell_error::eval_block_with_input::EvalBlockWithInputError,
};
#[cfg(feature = "os")]
use nu_protocol::{PipelineExecutionData, process::check_exit_status_future};
use std::{collections::HashSet, ops::Bound};

/// Wraps an error a closure raised while running on one input value, so the error reports as
/// itself with a `source value` label at `span`, the input value's span.
///
/// An input that is already an error is not labeled: the closure most likely re-raised it.
/// See [`EvalBlockWithInputError::wrap`] for the errors that are never wrapped.
pub fn wrap_error_with_input(error: ShellError, input_is_error: bool, span: Span) -> ShellError {
    if input_is_error {
        return error;
    }
    EvalBlockWithInputError::wrap(error, span, EvalBlockWithInputError::SOURCE_VALUE)
}

/// Iterates over `output`. If an external produces it and fails, its error is the last item.
///
/// Iterating over [`PipelineData`] directly ignores such a failure.
pub fn into_iter_with_exit_status_error(
    output: PipelineData,
    head: Span,
) -> impl Iterator<Item = Value> + use<> {
    #[cfg(feature = "os")]
    {
        let PipelineExecutionData { body, exit, .. } = output.into();
        // Read the output before waiting for the exit status. An external that fills a pipe
        // nobody reads never exits.
        let error = std::iter::once_with(|| check_exit_status_future(exit).err()).flatten();
        body.into_iter()
            .chain(error.map(move |error| Value::error(error, head)))
    }
    #[cfg(not(feature = "os"))]
    output.into_iter()
}

/// Like [`Iterator::skip`], but an item that holds an error is kept, since skipping it would lose
/// the error (or the `exit`) it carries.
pub fn skip_keeping_errors(
    iter: impl Iterator<Item = Value>,
    n: usize,
) -> impl Iterator<Item = Value> {
    iter.enumerate()
        .filter_map(move |(index, value)| (index >= n || value.is_error()).then_some(value))
}

/// Takes the item to report out of `items`, if any of them holds an error: an `exit` if there is
/// one, because that has to end the script, or else the first error.
pub fn take_error(items: &mut Vec<Value>) -> Option<Value> {
    let holds_exit = |item: &Value| matches!(item, Value::Error { error, .. } if error.is_exit());
    let index = items
        .iter()
        .position(holds_exit)
        .or_else(|| items.iter().position(Value::is_error))?;
    Some(items.swap_remove(index))
}

/// Makes a list out of `items`, unless one of them holds an error, which is returned instead.
///
/// This is for commands that group stream items. An error buried in a list wouldn't be noticed by
/// whatever collects the stream, and it would disappear with the list if the list were dropped.
/// The other items are lost with the group, which only a consumer that recovers from the error
/// can notice, since anything else stops at it.
pub fn list_or_error(mut items: Vec<Value>, span: Span) -> Value {
    take_error(&mut items).unwrap_or_else(|| Value::list(items, span))
}

/// What a predicate or key `closure` returns for `value`. A closure that returns an error fails
/// just like one that raises it.
pub fn closure_result(
    closure: &mut ClosureEval,
    value: &Value,
    span: Span,
) -> Result<Value, ShellError> {
    closure
        .run_with_value(value.clone())
        .and_then(|data| data.into_value(span))
        .and_then(Value::unwrap_error)
}

/// Takes items for as long as `keep_taking` accepts what `closure` returns for them, then up to
/// `include` more, counting the one that stopped it.
///
/// An item that holds an error is always taken, and a closure that fails has its error take the
/// item's place and stops the taking, so that neither one goes missing. Nothing is pulled from
/// `iter` once the taking is over, since that item would be dropped along with any error in it.
pub fn take_by_closure(
    mut iter: impl Iterator<Item = Value>,
    mut closure: ClosureEval,
    head: Span,
    keep_taking: fn(&Value) -> bool,
    include: usize,
) -> impl Iterator<Item = Value> {
    // How many more items to take, once the closure has stopped the taking.
    let mut remaining = None;

    std::iter::from_fn(move || {
        match &mut remaining {
            Some(0) => return None,
            Some(left) => {
                *left -= 1;
                return iter.next();
            }
            None => {}
        }

        let value = iter.next()?;
        if value.is_error() {
            return Some(value);
        }

        match closure_result(&mut closure, &value, head) {
            Ok(cond) if keep_taking(&cond) => Some(value),
            Ok(_) => {
                remaining = Some(include.saturating_sub(1));
                (include > 0).then_some(value)
            }
            Err(error) => {
                remaining = Some(include);
                Some(Value::error(error, head))
            }
        }
    })
}

/// Drops leading items for as long as `keep_skipping` accepts what `closure` returns for them.
///
/// An item that holds an error is kept, without ending the skipping, and a closure that fails has
/// its error take the item's place and ends the skipping, so that neither one goes missing.
pub fn skip_by_closure(
    iter: impl Iterator<Item = Value>,
    mut closure: ClosureEval,
    head: Span,
    keep_skipping: fn(&Value) -> bool,
) -> impl Iterator<Item = Value> {
    let mut skipping = true;

    iter.filter_map(move |value| {
        if !skipping || value.is_error() {
            return Some(value);
        }

        match closure_result(&mut closure, &value, head) {
            Ok(cond) if keep_skipping(&cond) => None,
            result => {
                skipping = false;
                Some(result.map_or_else(|error| Value::error(error, head), |_| value))
            }
        }
    })
}

/// Recursively sort the keys of records in a `Value` tree, and give each sequence of numbers
/// one form.
///
/// This ensures that two equal values produce the same serialized representation, even if
/// their record fields appear in different orders. Lists and nested records are traversed
/// recursively. A range with an end equals the list it counts through, so the two share a form,
/// which stays small however many items the range counts through. An int range, and a list
/// of two or more ints with one nonzero step between them, become the inclusive range from the
/// first item to the last. A float range, and a list of two or more floats that one counts
/// through, become the float range through their first, second and last items (see
/// [`float_range_key`]). Any other range keeps its own form.
pub fn sort_attributes(val: Value, signals: &Signals) -> Value {
    let span = val.span();
    match val {
        Value::Record { val, .. } => {
            let sorted = val
                .into_owned()
                .into_iter()
                .sorted_by(|a, b| a.0.cmp(&b.0))
                .collect_vec();

            let record = sorted
                .into_iter()
                .map(|(k, v)| (k, sort_attributes(v, signals)))
                .collect();

            Value::record(record, span)
        }
        Value::List { vals, .. } => {
            let vals = vals
                .into_iter()
                .map(|val| sort_attributes(val, signals))
                .collect_vec();
            int_list_as_range(&vals, span)
                .or_else(|| float_list_as_range(&vals, span, signals))
                .unwrap_or_else(|| Value::list(vals, span))
        }
        Value::Range { val, .. } => match *val {
            range if !range.is_bounded() => Value::range(range, span),
            Range::IntRange(range) => int_range_key(range, span),
            Range::FloatRange(range) => float_range_key(range, span, signals),
        },
        other => other,
    }
}

/// The form [`sort_attributes`] gives a bounded int range: its list when it has fewer than two
/// items, otherwise the inclusive range from its first item to its last, so `1..<4` and `1..3`
/// get the same form.
fn int_range_key(range: IntRange, span: Span) -> Value {
    let last = range
        .item_count()
        .checked_sub(1)
        .and_then(|last| range.item(last));
    match (range.item(0), range.item(1), last) {
        (Some(first), Some(next), Some(last)) => {
            Value::range(Range::new_int(first, next, Bound::Included(last)), span)
        }
        (first, ..) => Value::list(
            first
                .map(|first| Value::int(first, span))
                .into_iter()
                .collect(),
            span,
        ),
    }
}

/// The range a list of ints counts through, in the form [`int_range_key`] gives it, or `None`
/// unless the list has two or more ints with one nonzero step between them.
fn int_list_as_range(vals: &[Value], span: Span) -> Option<Value> {
    let mut ints = vals.iter().map(|val| match val {
        Value::Int { val, .. } => Some(*val),
        _ => None,
    });
    let first = ints.next()??;
    let next = ints.next()??;
    let step = next.checked_sub(first).filter(|step| *step != 0)?;
    let mut last = next;
    for int in ints {
        let int = int?;
        if int.checked_sub(last) != Some(step) {
            return None;
        }
        last = int;
    }
    Some(Value::range(
        Range::new_int(first, next, Bound::Included(last)),
        span,
    ))
}

/// The most items [`float_range_key`] reads into memory, for a float range that no range through
/// its first, second and last items counts.
const FLOAT_RANGE_KEY_MAX_ITEMS: u64 = 100_000;

/// The form [`sort_attributes`] gives a bounded float range: the form [`float_list_as_range`]
/// gives its list. That is the range through its first, second and last items, when it counts
/// through the same items. It usually has the same start, step and count, and then it does.
/// Otherwise both ranges are counted through, with `signals`, without keeping their items:
/// iteration can snap an item off the start, as `0.00000000001..3` counts 0.0, 1.0, 2.0 and
/// 3.0. Any other range becomes its list, as does a range with fewer than two items. A range
/// with more than [`FLOAT_RANGE_KEY_MAX_ITEMS`] keeps its own form instead, so it isn't read
/// into memory, though then it differs from the list it counts through.
fn float_range_key(range: FloatRange, span: Span, signals: &Signals) -> Value {
    let count = range.item_count().unwrap_or(0);
    let last = count.checked_sub(1).and_then(|last| range.item(last));
    if let (Some(first), Some(next), Some(last)) = (range.item(0), range.item(1), last) {
        let key = FloatRange::from(Range::new_float(first, next, Bound::Included(last)));
        let same_items = (key.start() == range.start()
            && key.step() == range.step()
            && key.item_count() == Some(count))
            || key
                .into_range_iter(signals.clone())
                .eq(range.into_range_iter(signals.clone()));
        if same_items {
            return Value::range(Range::FloatRange(key), span);
        }
    }
    if count > FLOAT_RANGE_KEY_MAX_ITEMS {
        return Value::range(Range::FloatRange(range), span);
    }
    let items = Range::FloatRange(range).into_range_iter(span, signals.clone());
    Value::list(items.collect(), span)
}

/// The float range a list of floats counts through, in the form [`float_range_key`] gives it,
/// or `None` unless the list has two or more floats, rising from the first to the second, and
/// the range through its first, second and last floats counts through exactly them.
fn float_list_as_range(vals: &[Value], span: Span, signals: &Signals) -> Option<Value> {
    let float = |val: &Value| match val {
        Value::Float { val, .. } => Some(*val),
        _ => None,
    };
    let [first, next, ..] = vals else {
        return None;
    };
    let (first, next, last) = (float(first)?, float(next)?, float(vals.last()?)?);
    if !(first.is_finite() && next.is_finite() && last.is_finite() && first < next) {
        return None;
    }
    let range = FloatRange::from(Range::new_float(first, next, Bound::Included(last)));
    let counts_them = range.item_count() == Some(vals.len() as u64)
        && range
            .into_range_iter(signals.clone())
            .zip(vals)
            .all(|(item, val)| float(val) == Some(item));
    counts_them.then(|| Value::range(Range::FloatRange(range), span))
}

/// Serialize a `Value` to a NUON string for use as a hash-map key.
///
/// Values go through [`sort_attributes`] first, so that equal values, such as records with
/// different field ordering or a range and the list it counts through, produce the same key.
/// This is used by the set operation commands (`union`, `intersect`, `difference`) and by `uniq`
/// for deduplication across all `Value` types.
pub fn value_to_key(
    engine_state: &EngineState,
    value: &Value,
    head: Span,
) -> Result<String, ShellError> {
    let signals = engine_state.signals();
    let value = sort_attributes(value.clone(), signals);
    // Ctrl-C cuts short the counting that picks the form of a float range or list, so a form
    // picked then must not become a key.
    signals.check(&head)?;
    nuon::to_nuon(
        engine_state,
        &value,
        nuon::ToNuonConfig::default().span(Some(head)),
    )
}

/// Extract and validate the `other` list argument for set operations.
///
/// Used by `union`, `intersect`, and `difference` to parse their required
/// list argument with a consistent error message.
pub fn extract_other_list(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    head: Span,
) -> Result<Vec<Value>, ShellError> {
    let other: Value = call.req(engine_state, stack, 0)?;
    let other_type = other.get_type();
    let other_span = other.span();
    other.into_list().map_err(|_| ShellError::UnsupportedInput {
        msg: "Expected a list from `other` argument".into(),
        input: other_type.to_string(),
        msg_span: head,
        input_span: other_span,
    })
}

pub fn boolean_fold(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
    accumulator: bool,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    let closure: Closure = call.req(engine_state, stack, 0)?;

    let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;

    for value in input {
        engine_state.signals().check(&head)?;
        // A closure that returns an error fails just like one that raises it.
        let pred = closure_result(&mut closure, &value, head)?.is_true();

        if pred == accumulator {
            return Ok(Value::bool(accumulator, head).into_pipeline_data());
        }
    }

    Ok(Value::bool(!accumulator, head).into_pipeline_data())
}

/// A cell path made case-insensitive with [`CellPath::make_insensitive`], so `a` and `a!`
/// hash and compare equal, like [`CellPath::eq_ignore_casing`].
#[derive(PartialEq, Hash)]
pub(crate) struct CellPathKey(CellPath);

impl Eq for CellPathKey {}

/// Pushes `column` onto `out` unless an equal path, ignoring casing, is already there.
pub(crate) fn push_unique_cell_path(
    out: &mut Vec<CellPath>,
    seen: &mut HashSet<CellPathKey>,
    column: CellPath,
) {
    let mut key = column.clone();
    key.make_insensitive();
    if seen.insert(CellPathKey(key)) {
        out.push(column);
    }
}

/// Parse mutually exclusive `--first`, `--before`, and `--after` column position flags.
pub(crate) fn parse_column_position(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<Option<InsertPosition>, ShellError> {
    let after: Option<Value> = call.get_flag(engine_state, stack, "after")?;
    let before: Option<Value> = call.get_flag(engine_state, stack, "before")?;
    let first = call.has_flag(engine_state, stack, "first")?;

    match (after, before, first) {
        (None, None, false) => Ok(None),
        (Some(v), None, false) => Ok(Some(InsertPosition::After(Spanned {
            span: v.span(),
            item: v.coerce_into_string()?,
        }))),
        (None, Some(v), false) => Ok(Some(InsertPosition::Before(Spanned {
            span: v.span(),
            item: v.coerce_into_string()?,
        }))),
        (None, None, true) => Ok(Some(InsertPosition::First)),
        _ => Err(ShellError::IncompatibleParametersSingle {
            msg: "Use only one of `--first`, `--before`, or `--after`".to_string(),
            span: call.head,
        }),
    }
}
