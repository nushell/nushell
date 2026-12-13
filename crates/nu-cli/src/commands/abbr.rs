use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Abbreviations;

impl Command for Abbreviations {
    fn name(&self) -> &str {
        "abbr"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Abbreviations related commands."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["alias", "shorthand"]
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

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "See the abbreviation subcommands.",
                example: r#"abbr | str contains "abbr list""#,
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Look up an abbreviation defined in the config.",
                example: r#"$env.config.abbreviations = {gco: "git checkout"}; abbr list | where name == gco | get expansion | first"#,
                result: Some(Value::test_string("git checkout")),
            },
            Example {
                description: "Count the configured abbreviations.",
                example: r#"$env.config.abbreviations = {gco: "git checkout", gs: "git status"}; abbr list | length"#,
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "See the columns of `abbr list`.",
                example: r#"$env.config.abbreviations = {ll: "ls -l"}; abbr list | columns"#,
                result: Some(Value::test_list(vec![
                    Value::test_string("name"),
                    Value::test_string("expansion"),
                ])),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Abbreviations)
    }
}
