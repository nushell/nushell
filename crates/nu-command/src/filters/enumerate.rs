use nu_engine::command_prelude::*;
use nu_protocol::{Effect, Follows};

#[derive(Clone)]
pub struct Enumerate;

impl Command for Enumerate {
    fn name(&self) -> &str {
        "enumerate"
    }

    fn description(&self) -> &str {
        "Enumerate the elements in a stream."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["itemize"]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("enumerate")
            .effect(Effect::Const)
            .follows(Follows::Enumerate)
            .input_output_types(vec![(Type::Any, Type::table())])
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Add an index to each element of a list.",
                example: "[a, b, c] | enumerate ",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "index" =>  Value::test_int(0),
                        "item" =>   Value::test_string("a"),
                    }),
                    Value::test_record(record! {
                        "index" =>  Value::test_int(1),
                        "item" =>   Value::test_string("b"),
                    }),
                    Value::test_record(record! {
                        "index" =>  Value::test_int(2),
                        "item" =>   Value::test_string("c"),
                    }),
                ])),
            },
            Example {
                description: "Use the index and item of each row in a closure.",
                example: r#"'abc' | split chars | enumerate | each {|row| $"($row.index):($row.item)" }"#,
                result: Some(Value::test_list(vec![
                    Value::test_string("0:a"),
                    Value::test_string("1:b"),
                    Value::test_string("2:c"),
                ])),
            },
            Example {
                description: "Extract the index column from an enumerated table.",
                example: "[[name]; [sam] [bob]] | enumerate | get index",
                result: Some(Value::test_list(vec![
                    Value::test_int(0),
                    Value::test_int(1),
                ])),
            },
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

        Ok(input
            .into_iter()
            .enumerate()
            .map(move |(idx, x)| {
                // An error stays a stream item: nothing would notice it inside a record.
                if x.is_error() {
                    return x;
                }

                Value::record(
                    record! {
                        "index" => Value::int(idx as i64, head),
                        "item" => x,
                    },
                    head,
                )
            })
            .into_pipeline_data_with_metadata(head, engine_state.signals().clone(), metadata))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Enumerate)
    }
}
