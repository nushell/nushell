use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct Into;

impl Command for Into {
    fn name(&self) -> &str {
        "into"
    }

    fn signature(&self) -> Signature {
        Signature::build("into")
            .effect(Effect::Const)
            .category(Category::Conversions)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Commands to convert data from one type to another."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    #[allow(clippy::approx_constant)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert a numeric string to an integer.",
                example: "'42' | into int",
                result: Some(Value::test_int(42)),
            },
            Example {
                description: "Convert an integer to a string.",
                example: "42 | into string",
                result: Some(Value::test_string("42")),
            },
            Example {
                description: "Convert a numeric string to a float.",
                example: "'3.14' | into float",
                result: Some(Value::test_float(3.14)),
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
        nu_test_support::test().examples(Into)
    }
}
