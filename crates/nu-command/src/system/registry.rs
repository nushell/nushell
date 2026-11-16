use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Registry;

impl Command for Registry {
    fn name(&self) -> &str {
        "registry"
    }

    fn signature(&self) -> Signature {
        Signature::build("registry")
            .category(Category::System)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for interacting with the system registry (Windows only)."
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
    ) -> std::result::Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Query the current user's environment variables from the registry.",
                example: "registry query --hkcu environment",
                result: None,
            },
            Example {
                description: "Query machine-wide environment variables from the registry.",
                example: r"registry query --hklm 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'",
                result: None,
            },
            Example {
                description: "Read a value without expanding `%VAR%` placeholders.",
                example: "registry query --hkcu environment --no-expand | where name == Path",
                result: None,
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Registry)
    }
}
