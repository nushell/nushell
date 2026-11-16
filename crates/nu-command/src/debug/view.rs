use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct View;

impl Command for View {
    fn name(&self) -> &str {
        "view"
    }

    fn signature(&self) -> Signature {
        Signature::build("view")
            .category(Category::Debug)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for viewing debug information."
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
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "View the compiled IR of a closure.",
                example: "view ir {|| 1 + 1 } | lines | first",
                result: Some(Value::test_string(
                    "# 2 registers, 5 instructions, 0 bytes of data",
                )),
            },
            Example {
                description: "View the files parsed into the current engine state.",
                example: "view files | columns | to nuon",
                result: Some(Value::test_string("[filename, start, end, size]")),
            },
            Example {
                description: "View the source of a span from the last parsed file.",
                example: "let files = (view files | last); view span $files.start $files.end | str contains 'view span'",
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
        nu_test_support::test().examples(View)
    }
}
