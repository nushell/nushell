use nu_engine::command_prelude::*;
use nu_protocol::IntRange;

#[derive(Clone)]
pub struct Slice;

impl Command for Slice {
    fn name(&self) -> &str {
        "slice"
    }

    fn signature(&self) -> Signature {
        Signature::build("slice")
            .follows(Follows::Input)
            .input_output_types(vec![(
                Type::List(Box::new(Type::Any)),
                Type::List(Box::new(Type::Any)),
            )])
            .required("rows", SyntaxShape::Range, "Range of rows to return.")
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Return only the selected rows."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["filter", "head", "tail", "range"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[0,1,2,3,4,5] | slice 4..5",
                description: "Get the last 2 items.",
                result: Some(Value::list(
                    vec![Value::test_int(4), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | slice (-2)..",
                description: "Get the last 2 items.",
                result: Some(Value::list(
                    vec![Value::test_int(4), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | slice (-3)..-2",
                description: "Get the next to last 2 items.",
                result: Some(Value::list(
                    vec![Value::test_int(3), Value::test_int(4)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[a b c d e f] | slice 0..2..5",
                description: "Get every other item. The rows are the ones `0..2..5 | each` counts through.",
                result: Some(Value::test_list(vec![
                    Value::test_string("a"),
                    Value::test_string("c"),
                    Value::test_string("e"),
                ])),
            },
            Example {
                example: "[a b c d e] | slice 1..3 | reverse",
                description: "Get items 3 down to 1. Ranges count up, so take them in order and reverse them.",
                result: Some(Value::test_list(vec![
                    Value::test_string("d"),
                    Value::test_string("c"),
                    Value::test_string("b"),
                ])),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let metadata = input.take_metadata();
        let range: IntRange = call.req(engine_state, stack, 0)?;

        // only collect the input if we have any negative indices
        if range.is_relative() {
            let values = input.into_iter().collect_values()?;
            let values = range.slice_window(values.len()).select(values).collect();
            Ok(Value::list(values, head).into_pipeline_data())
        } else {
            // Without negative ends, the window doesn't depend on the length.
            let window = range.slice_window(usize::MAX);
            if window.span.is_empty() {
                Ok(PipelineData::value(Value::list(vec![], head), None))
            } else {
                // Like `window.select`, but an item that holds an error is kept, since dropping
                // it would lose the error (or the `exit`) it carries. Take before filtering, so
                // that a kept error doesn't take the place of an item in the range.
                let iter = input
                    .into_iter()
                    .take(window.span.end)
                    .enumerate()
                    .filter_map(move |(position, value)| {
                        (window.contains(position) || value.is_error()).then_some(value)
                    });
                Ok(iter.into_pipeline_data(head, engine_state.signals().clone()))
            }
        }
        .map(|x| x.set_metadata(metadata))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Slice)
    }
}
