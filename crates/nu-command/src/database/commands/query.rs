use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Query;

impl Command for Query {
    fn name(&self) -> &str {
        "query"
    }

    fn signature(&self) -> Signature {
        Signature::build("query")
            .category(Category::Database)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for querying databases."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Run a SQL query against the in-memory SQLite database.",
                example: r#"stor open | query db "SELECT 1 AS one""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "one" => Value::test_int(1),
                })])),
            },
            Example {
                description: "Select several columns in one query.",
                example: r#"stor open | query db "SELECT 1 AS one, 2 AS two""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "one" => Value::test_int(1),
                    "two" => Value::test_int(2),
                })])),
            },
            Example {
                description: "Pass a named parameter to the query.",
                example: r#"stor open | query db "SELECT :n AS n" -p {n: 42}"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "n" => Value::test_int(42),
                })])),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> std::result::Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Query)
    }
}
