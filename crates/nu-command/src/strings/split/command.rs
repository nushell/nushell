use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct Split;

impl Command for Split {
    fn name(&self) -> &str {
        "split"
    }

    fn signature(&self) -> Signature {
        Signature::build("split")
            .effect(Effect::Const)
            .category(Category::Strings)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Split contents across desired subcommand (like row, column) via the separator."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split a comma-separated string into rows.",
                example: "'a,b,c' | split row ','",
                result: Some(Value::test_list(vec![
                    Value::test_string("a"),
                    Value::test_string("b"),
                    Value::test_string("c"),
                ])),
            },
            Example {
                description: "Split a sentence into words.",
                example: "'hello world' | split words",
                result: Some(Value::test_list(vec![
                    Value::test_string("hello"),
                    Value::test_string("world"),
                ])),
            },
            Example {
                description: "Split a string into individual characters.",
                example: "'a1b2' | split chars",
                result: Some(Value::test_list(vec![
                    Value::test_string("a"),
                    Value::test_string("1"),
                    Value::test_string("b"),
                    Value::test_string("2"),
                ])),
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
        nu_test_support::test().examples(Split)
    }
}
