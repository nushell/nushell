//! The one closure contract shared by every hook: `tui bind`, menu actions,
//! `tui button`, `--on-select`, and the `tui run` refresh closure.
//!
//! A hook receives the current state record (the same shape `tui run`
//! returns) as `$in`, and as its first parameter when it declares one. What
//! it returns decides what happens:
//!
//! - `null` (or no output): nothing changes.
//! - a record with an `action` field: `{action: submit, selected: ...}` ends
//!   the TUI with that value; `{action: quit}` quits; `{action: select,
//!   index: 7}` moves a list's highlight (`id` names the list, `data`
//!   replaces the data list first).
//! - anything else: it replaces the shared data list, so every table, log,
//!   and tree that shows the outer pipeline's data redraws.

use nu_engine::ClosureEvalOnce;
use nu_protocol::engine::{Closure, EngineState, Stack};
use nu_protocol::{IntoPipelineData, PipelineData, Record, ShellError, Span, Value};

#[derive(Debug, Clone)]
pub enum HookOutcome {
    Nothing,
    Data(Value),
    Submit(Value),
    Quit,
    /// Move the highlight of list `id` (the focused or first list when
    /// `None`) to row `index`, after replacing the data list with `data`.
    Select {
        id: Option<String>,
        index: usize,
        data: Option<Value>,
    },
    Error(String),
}

/// Whether the closure declares a positional parameter. Hooks and source
/// closures pass their argument both as `$in` and, when declared, as `$row`.
///
/// Fails when the closure's block is not available in this engine state,
/// which happens for a closure parsed after the running job was spawned.
/// The error is only ever formatted into preview text, so the label span
/// is left unknown.
pub fn closure_arity(engine_state: &EngineState, closure: &Closure) -> Result<usize, ShellError> {
    Ok(block_arity(
        engine_state.get_closure_block(closure, Span::unknown())?,
    ))
}

/// How many positional parameters the closure's block declares.
fn block_arity(block: &nu_protocol::ast::Block) -> usize {
    block.signature.required_positional.len() + block.signature.optional_positional.len()
}

/// Run `closure` with `input` as `$in` (and as the first argument when the
/// closure declares one) and return its output.
pub fn call_closure(
    engine_state: &EngineState,
    stack: &Stack,
    closure: Closure,
    input: Value,
) -> Result<PipelineData, ShellError> {
    let span = input.span();
    let mut eval = ClosureEvalOnce::try_new(engine_state, stack, closure, span)?;
    let arity = block_arity(eval.block());
    if arity > 0 {
        eval = eval.add_arg(input.clone())?;
    }
    eval.run_with_input(input.into_pipeline_data())
}

/// Run a hook closure with the state record and interpret its output.
pub fn run_hook(
    engine_state: &EngineState,
    stack: &Stack,
    closure: Closure,
    state: Value,
) -> HookOutcome {
    let span = state.span();
    match call_closure(engine_state, stack, closure, state).and_then(|data| data.into_value(span)) {
        Ok(value) => interpret(value),
        Err(err) => HookOutcome::Error(err.to_string()),
    }
}

/// Map a hook's return value onto an outcome.
pub fn interpret(value: Value) -> HookOutcome {
    match &value {
        Value::Nothing { .. } => HookOutcome::Nothing,
        Value::Record { val, .. } => {
            let action = val
                .get("action")
                .and_then(|v| v.as_str().ok())
                .map(str::to_ascii_lowercase);
            match action.as_deref() {
                Some("submit") => HookOutcome::Submit(
                    val.get("selected")
                        .cloned()
                        .unwrap_or_else(|| Value::nothing(Span::unknown())),
                ),
                Some("quit") => HookOutcome::Quit,
                Some("select") => select_outcome(val),
                _ => HookOutcome::Data(value),
            }
        }
        _ => HookOutcome::Data(value),
    }
}

/// `{action: select, index, id?, data?}`. A missing or mistyped field is an
/// error rather than a fall-through to data, so a typo can't replace the
/// rows. `data: null` counts as absent: replacing the data stops a piped
/// stream.
fn select_outcome(val: &Record) -> HookOutcome {
    let index = match val.get("index") {
        None => return HookOutcome::Error("select needs an index".into()),
        Some(v) => match v.as_int().map(usize::try_from) {
            Ok(Ok(index)) => index,
            Ok(Err(_)) => return HookOutcome::Error("select index can't be negative".into()),
            Err(_) => {
                return HookOutcome::Error(format!(
                    "select index must be an int, not {}",
                    v.get_type()
                ));
            }
        },
    };
    let id = match val.get("id") {
        None | Some(Value::Nothing { .. }) => None,
        Some(Value::String { val, .. }) => Some(val.clone()),
        Some(other) => {
            return HookOutcome::Error(format!(
                "select id must be a string, not {}",
                other.get_type()
            ));
        }
    };
    let data = val
        .get("data")
        .filter(|v| !matches!(v, Value::Nothing { .. }))
        .cloned();
    HookOutcome::Select { id, index, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_a_no_op() {
        assert!(matches!(
            interpret(Value::test_nothing()),
            HookOutcome::Nothing
        ));
    }

    #[test]
    fn action_records_end_the_tui() {
        let mut r = Record::new();
        r.insert("action", Value::test_string("submit"));
        r.insert("selected", Value::test_int(3));
        match interpret(Value::test_record(r)) {
            HookOutcome::Submit(v) => assert_eq!(v, Value::test_int(3)),
            other => panic!("expected submit, got {other:?}"),
        }
        let mut r = Record::new();
        r.insert("action", Value::test_string("quit"));
        assert!(matches!(
            interpret(Value::test_record(r)),
            HookOutcome::Quit
        ));
    }

    #[test]
    fn select_records_move_a_highlight() {
        let mut r = Record::new();
        r.insert("action", Value::test_string("select"));
        r.insert("index", Value::test_int(2));
        r.insert("id", Value::test_string("t"));
        r.insert("data", Value::test_nothing());
        match interpret(Value::test_record(r)) {
            HookOutcome::Select { id, index, data } => {
                assert_eq!((id.as_deref(), index, data), (Some("t"), 2, None));
            }
            other => panic!("expected select, got {other:?}"),
        }
    }

    #[test]
    fn bad_select_records_are_errors_not_data() {
        for (key, value) in [
            ("index", Value::test_int(-1)),
            ("index", Value::test_string("2")),
            ("id", Value::test_int(1)),
        ] {
            let mut r = Record::new();
            r.insert("action", Value::test_string("select"));
            r.insert("index", Value::test_int(0));
            r.insert(key, value);
            assert!(
                matches!(interpret(Value::test_record(r)), HookOutcome::Error(_)),
                "{key}"
            );
        }
        let mut r = Record::new();
        r.insert("action", Value::test_string("select"));
        assert!(matches!(
            interpret(Value::test_record(r)),
            HookOutcome::Error(_)
        ));
    }

    #[test]
    fn other_values_replace_data() {
        let list = Value::test_list(vec![Value::test_int(1)]);
        assert!(matches!(interpret(list), HookOutcome::Data(_)));
    }
}
