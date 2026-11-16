use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Semver;

impl Command for Semver {
    fn name(&self) -> &str {
        "semver"
    }

    fn signature(&self) -> Signature {
        Signature::build("semver")
            .category(Category::Filters)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with semantic versions."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Bump the major version.",
                example: "'1.2.3' | semver bump major | to text",
                result: Some(Value::test_string("2.0.0")),
            },
            Example {
                description: "Bump the minor version.",
                example: "'1.2.3' | semver bump minor | to text",
                result: Some(Value::test_string("1.3.0")),
            },
            Example {
                description: "Bump the patch version.",
                example: "'1.2.3' | semver bump patch | to text",
                result: Some(Value::test_string("1.2.4")),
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
        nu_test_support::test().examples(Semver)
    }
}
