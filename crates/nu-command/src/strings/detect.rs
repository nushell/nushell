use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Detect;

impl Command for Detect {
    fn name(&self) -> &str {
        "detect"
    }

    fn signature(&self) -> Signature {
        Signature::build("detect")
            .category(Category::Strings)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for detecting things."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    #[allow(clippy::approx_constant)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Detect an integer from a string.",
                example: "'42' | detect type",
                result: Some(Value::test_int(42)),
            },
            Example {
                description: "Detect a float from a string.",
                example: "'3.14' | detect type",
                result: Some(Value::test_float(3.14)),
            },
            Example {
                description: "Detect columns in a table of space-separated values.",
                example: "'a b\n1 2' | detect columns",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "a" => Value::test_string("1"),
                    "b" => Value::test_string("2"),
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
        nu_test_support::test().examples(Detect)
    }
}
