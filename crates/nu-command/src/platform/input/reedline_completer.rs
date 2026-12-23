use nu_engine::ClosureEval;
use nu_protocol::{
    PipelineData, ShellError, Span, Value,
    engine::{Closure, EngineState, Stack},
};
use reedline::{Completer, CompletionResult, Suggestion};

/// Adapts the closure given to `input --completer` to reedline's [`Completer`] trait.
///
/// Reedline calls the completer from inside `read_line`, so it owns its evaluation state
/// ([`ClosureEval`] keeps an owned `EngineState` clone). Environment changes made by the closure
/// do not propagate back out.
pub struct ClosureCompleter {
    closure_eval: ClosureEval,
    span: Span,
}

impl ClosureCompleter {
    pub fn try_new(
        engine_state: &EngineState,
        stack: &Stack,
        closure: Closure,
        span: Span,
    ) -> Result<Self, ShellError> {
        // Reedline owns the terminal while the closure runs, so externals must neither write
        // over the prompt nor compete for keystrokes.
        let stack = stack.clone().suppress_output().suppress_stdin();
        Ok(Self {
            closure_eval: ClosureEval::try_new(engine_state, &stack, closure, span)?,
            span,
        })
    }

    fn try_complete(&mut self, line: &str, pos: usize) -> Result<Vec<Suggestion>, ShellError> {
        let vals = self
            .closure_eval
            .add_arg(Value::string(line, self.span))?
            .add_arg(Value::int(pos as i64, self.span))?
            .run_with_input(PipelineData::empty())?
            .into_value(self.span)?
            .into_list()?;
        Ok(to_suggestions(vals, line, pos))
    }
}

impl Completer for ClosureCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        // A completer must not fail mid-edit; on error, offer no completions.
        CompletionResult::fresh(self.try_complete(line, pos).unwrap_or_default())
    }
}

/// Converts the closure's output to suggestions, dropping values that are neither a string nor a
/// record with a `value`.
///
/// A suggestion replaces the word before the cursor, unless its record has a `span`. Spans are
/// clamped to the cursor, as in the shell's own menus: reedline misplaces the cursor, and can
/// panic, when a replacement reaches past it.
fn to_suggestions(vals: Vec<Value>, line: &str, pos: usize) -> Vec<Suggestion> {
    let word_start = line[..pos]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());

    vals.into_iter()
        .filter_map(|val| match val {
            Value::String { val, .. } => Some(Suggestion {
                value: val,
                span: reedline::Span::new(word_start, pos),
                ..Suggestion::default()
            }),
            Value::Record { val, .. } => {
                let span = val.get("span").and_then(|v| v.as_record().ok());
                let get_pos = |col: &str| {
                    span.and_then(|s| s.get(col))
                        .and_then(|v| v.as_int().ok())
                        .map(|i| (i.max(0) as usize).min(pos))
                };
                let start = get_pos("start").unwrap_or(word_start);
                let end = get_pos("end").unwrap_or(pos).max(start);
                Some(Suggestion {
                    value: val.get("value")?.coerce_string().ok()?,
                    description: val.get("description").and_then(|v| v.coerce_string().ok()),
                    span: reedline::Span::new(start, end),
                    ..Suggestion::default()
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::record;

    /// The value and span of each suggestion made from `val` with the cursor at `pos`.
    fn suggest(val: Value, line: &str, pos: usize) -> Vec<(String, usize, usize)> {
        to_suggestions(vec![val], line, pos)
            .into_iter()
            .map(|s| (s.value, s.span.start, s.span.end))
            .collect()
    }

    fn with_span(start: i64, end: i64) -> Value {
        Value::test_record(record! {
            "value" => Value::test_string("new"),
            "span" => Value::test_record(record! {
                "start" => Value::test_int(start),
                "end" => Value::test_int(end),
            }),
        })
    }

    #[test]
    fn value_without_span_replaces_the_word_before_the_cursor() {
        let string = Value::test_string("checkout");
        let record = Value::test_record(record! { "value" => string.clone() });
        for val in [string, record] {
            let suggested = suggest(val, "git chk main", 7);
            assert_eq!(suggested, [("checkout".into(), 4, 7)]);
        }
    }

    #[test]
    fn word_starts_after_multibyte_whitespace() {
        let val = Value::test_string("bar");
        assert_eq!(suggest(val, "foo\u{3000}ba", 8), [("bar".into(), 6, 8)]);
    }

    #[test]
    fn record_span_overrides_the_word() {
        assert_eq!(suggest(with_span(1, 3), "a b c", 5), [("new".into(), 1, 3)]);
    }

    #[test]
    fn record_span_stops_at_the_cursor() {
        assert_eq!(suggest(with_span(0, 4), "abcd", 3), [("new".into(), 0, 3)]);
        assert_eq!(suggest(with_span(4, 4), "abcd", 3), [("new".into(), 3, 3)]);
    }

    /// `reedline::Span::new` panics when the end is before the start.
    #[test]
    fn reversed_record_span_is_empty() {
        assert_eq!(suggest(with_span(3, 1), "abcd", 4), [("new".into(), 3, 3)]);
    }

    #[test]
    fn record_without_value_is_dropped() {
        let val = Value::test_record(record! { "description" => Value::test_string("x") });
        assert_eq!(suggest(val, "a", 1), []);
    }
}
