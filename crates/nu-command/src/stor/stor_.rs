use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Stor;

impl Command for Stor {
    fn name(&self) -> &str {
        "stor"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor")
            .category(Category::Database)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with the in-memory sqlite database."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Open the in-memory sqlite database and inspect its type.",
                example: "stor open | describe",
                result: Some(Value::test_string("SQLiteDatabase")),
            },
            Example {
                description: "Run a query against the in-memory database without any tables.",
                example: "stor open | query db 'select 6 * 7 as answer' | to nuon",
                result: Some(Value::test_string("[[answer]; [42]]")),
            },
            Example {
                description: "Read a single value from a query result.",
                example: "stor open | query db 'select 6 * 7 as answer' | get answer.0",
                result: Some(Value::test_int(42)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Stor)
    }
}
