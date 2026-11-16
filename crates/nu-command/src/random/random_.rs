use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Random;

impl Command for Random {
    fn name(&self) -> &str {
        "random"
    }

    fn signature(&self) -> Signature {
        Signature::build("random")
            .category(Category::Random)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Generate a random value."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["generate", "generator"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "A boolean bias of 0 always produces false.",
                example: "random bool --bias 0.0",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "A boolean bias of 1 always produces true.",
                example: "random bool --bias 1.0",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Generate an integer from a range with a single value.",
                example: "random int 5..5",
                result: Some(Value::test_int(5)),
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
        nu_test_support::test().examples(Random)
    }
}
