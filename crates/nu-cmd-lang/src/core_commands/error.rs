use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Error;

impl Command for Error {
    fn name(&self) -> &str {
        "error"
    }

    fn signature(&self) -> Signature {
        Signature::build("error")
            .category(Category::Core)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with errors."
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

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Raise a custom error with `error make`.",
                example: r#"error make {msg: "my custom error"}"#,
                result: None,
            },
            Example {
                description: "Catch an error and turn it into a value.",
                example: r#"try { error make {msg: "boom"} } catch { "caught" }"#,
                result: Some(Value::test_string("caught")),
            },
            Example {
                description: "Read the message of a caught error.",
                example: r#"try { error make {msg: "boom"} } catch {|err| $err.msg }"#,
                result: Some(Value::test_string("boom")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Error)
    }
}
