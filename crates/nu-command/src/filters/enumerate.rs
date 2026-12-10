use nu_engine::command_prelude::*;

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
            .follows(Follows::Enumerate)
            .input_output_types(vec![(Type::Any, Type::table())])
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Add an index to each element of a list.",
                "[a, b, c] | enumerate ",
                vec![
                    test_record! { "index" => 0, "item" => "a" },
                    test_record! { "index" => 1, "item" => "b" },
                    test_record! { "index" => 2, "item" => "c" },
                ],
            ),
            Example::with_result(
                "Use the index and item of each row in a closure.",
                r#"'abc' | split chars | enumerate | each {|row| $"($row.index):($row.item)" }"#,
                ["0:a", "1:b", "2:c"],
            ),
            Example::with_result(
                "Extract the index column from an enumerated table.",
                "[[name]; [sam] [bob]] | enumerate | get index",
                [0, 1],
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
