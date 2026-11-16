use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct ConfigUseColors;

impl Command for ConfigUseColors {
    fn name(&self) -> &str {
        "config use-colors"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Env)
            .input_output_type(Type::Nothing, Type::Bool)
    }

    fn description(&self) -> &str {
        "Get the configuration for color output."
    }

    fn extra_description(&self) -> &str {
        r#"Use this command instead of checking `$env.config.use_ansi_coloring` to properly handle the "auto" setting, including environment variables that influence its behavior."#
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["ansi"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let use_ansi_coloring = stack
            .get_config(engine_state)
            .use_ansi_coloring
            .get(engine_state);
        Ok(PipelineData::value(
            Value::bool(use_ansi_coloring, call.head),
            None,
        ))
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Check the type of the color output setting.",
                example: "config use-colors | describe",
                result: Some(Value::test_string("bool")),
            },
            Example {
                description: "Disabling ANSI coloring makes this report false.",
                example: "$env.config.use_ansi_coloring = false; config use-colors",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "Enabling ANSI coloring makes this report true.",
                example: "$env.config.use_ansi_coloring = true; config use-colors",
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ConfigUseColors)
    }
}
