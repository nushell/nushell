use crate::math::utils::ensure_bounded;
use nu_engine::command_prelude::*;
use nu_protocol::Range;

#[derive(Clone)]
pub struct Reverse;

impl Command for Reverse {
    fn name(&self) -> &str {
        "reverse"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("reverse")
            .follows(Follows::Input)
            .input_output_types(vec![
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Any)),
                ),
                // Takes a range itself, so an int range reverses without being collected.
                (Type::Range, Type::List(Box::new(Type::Any))),
            ])
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Reverses the input list, table or range."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["convert, inverse, flip"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[0,1,2,3] | reverse",
                description: "Reverse a list.",
                result: Some(Value::test_list(vec![
                    Value::test_int(3),
                    Value::test_int(2),
                    Value::test_int(1),
                    Value::test_int(0),
                ])),
            },
            Example {
                example: "1..4 | reverse",
                description: "Reverse a range.",
                result: Some(Value::test_list(vec![
                    Value::test_int(4),
                    Value::test_int(3),
                    Value::test_int(2),
                    Value::test_int(1),
                ])),
            },
            Example {
                example: "[{a: 1} {a: 2}] | reverse",
                description: "Reverse a table.",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "a" => Value::test_int(1),
                    }),
                ])),
            },
            Example::with_result(
                "Reverse the characters of a string.",
                r#""abc" | split chars | reverse | str join """#,
                "cba",
            ),
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let metadata = input.take_metadata();
        if let PipelineData::Value(Value::Range { val, .. }, ..) = &input {
            let span = input.span().unwrap_or(head);
            ensure_bounded(val, span, head)?;
            // An int range gives its items from the last one back, without collecting them. A
            // float range is collected below, so each item is the one iterating it gives.
            if let Range::IntRange(range) = **val {
                let iter = (0..range.item_count())
                    .rev()
                    .filter_map(move |index| range.item(index))
                    .map(move |item| Value::int(item, span));
                return Ok(iter.into_pipeline_data_with_metadata(
                    head,
                    engine_state.signals().clone(),
                    metadata,
                ));
            }
        }
        let values = input.into_iter_strict(head)?.collect_values()?;
        let iter = values.into_iter().rev();
        Ok(iter.into_pipeline_data_with_metadata(head, engine_state.signals().clone(), metadata))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Reverse)
    }
}
