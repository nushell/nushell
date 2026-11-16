use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Bits;

impl Command for Bits {
    fn name(&self) -> &str {
        "bits"
    }

    fn signature(&self) -> Signature {
        Signature::build("bits")
            .category(Category::Bits)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with bits."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Apply a bitwise AND to two numbers.",
                example: "2 | bits and 3",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Apply a bitwise OR to two numbers.",
                example: "2 | bits or 3",
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "Apply a bitwise XOR to two numbers.",
                example: "2 | bits xor 3",
                result: Some(Value::test_int(1)),
            },
        ]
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
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Bits)
    }
}
