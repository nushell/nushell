use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Term;

impl Command for Term {
    fn name(&self) -> &str {
        "term"
    }

    fn signature(&self) -> Signature {
        Signature::build("term")
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Commands for querying information about the terminal."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "See the terminal subcommands.",
                example: r#"term | str contains "term size""#,
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Show the type of the record returned by `term size`.",
                example: "term size | describe",
                result: Some(Value::test_string("record<columns: int, rows: int>")),
            },
            Example {
                description: "Ask how wide the terminal is in cells.",
                example: "(term size).columns",
                result: None,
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
        nu_test_support::test().examples(Term)
    }
}
