use nu_config::ConfigFileKind;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct ConfigEnv;

impl Command for ConfigEnv {
    fn name(&self) -> &str {
        "config env"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Env)
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .switch(
                "default",
                "Print the internal default `env.nu` file instead.",
                Some('d'),
            )
            .switch(
                "doc",
                "Print a commented `env.nu` with documentation instead.",
                Some('s'),
            )
        // TODO: Signature narrower than what run actually supports theoretically
    }

    fn description(&self) -> &str {
        "Edit nu environment configurations."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Open the user's env.nu in the default editor.",
                example: "config env",
                result: None,
            },
            Example {
                description: "Read the first line of the commented env.nu documentation.",
                example: "config env --doc | lines | first",
                result: Some(Value::test_string(
                    "# Nushell Environment Config File Documentation",
                )),
            },
            Example {
                description: "Read the first line of the built-in env.nu that loads before the user's.",
                example: "config env --default | lines | first",
                result: Some(Value::test_string("# Built-in default environment file.")),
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
        super::config_::handle_call(ConfigFileKind::Env, engine_state, stack, call)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ConfigEnv)
    }
}
