use nu_config::ConfigFileKind;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct ConfigNu;

impl Command for ConfigNu {
    fn name(&self) -> &str {
        "config nu"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Env)
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .switch(
                "default",
                "Print the internal default `config.nu` file instead.",
                Some('d'),
            )
            .switch(
                "doc",
                "Print a commented `config.nu` with documentation instead.",
                Some('s'),
            )
    }

    fn description(&self) -> &str {
        "Edit nu configurations."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Open the user's config.nu in the default editor.",
                example: "config nu",
                result: None,
            },
            Example {
                description: "Read the first line of the commented config.nu documentation.",
                example: "config nu --doc | lines | first",
                result: Some(Value::test_string("# Nushell Config File Documentation")),
            },
            Example {
                description: "Read the first line of the built-in config.nu that loads before the user's.",
                example: "config nu --default | lines | first",
                result: Some(Value::test_string("# Built-in default config file.")),
            },
            Example {
                description: "Check that the built-in config.nu mentions the version setting.",
                example: "config nu --default | str contains 'version'",
                result: Some(Value::test_bool(true)),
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
        super::config_::handle_call(ConfigFileKind::Config, engine_state, stack, call)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ConfigNu)
    }
}
