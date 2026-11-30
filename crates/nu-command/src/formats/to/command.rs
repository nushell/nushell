use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct To;

impl Command for To {
    fn name(&self) -> &str {
        "to"
    }

    fn description(&self) -> &str {
        "Translate structured data to various formats."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("to")
            .effect(Effect::Const)
            .category(Category::Formats)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert a list to compact JSON text.",
                example: "[1 2 3] | to json -r",
                result: Some(Value::test_string("[1,2,3]")),
            },
            Example {
                description: "Convert a record to TOML text.",
                example: "{a: 1} | to toml",
                result: Some(Value::test_string("a = 1\n")),
            },
            Example {
                description: "Convert a table to CSV text.",
                example: "[[a b]; [1 2]] | to csv",
                result: Some(Value::test_string("a,b\n1,2\n")),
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
        nu_test_support::test().examples(To)
    }
}
