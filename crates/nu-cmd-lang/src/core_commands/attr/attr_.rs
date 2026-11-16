use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Attr;

impl Command for Attr {
    fn name(&self) -> &str {
        "attr"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr")
            .category(Category::Core)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various attributes for custom commands."
    }

    fn extra_description(&self) -> &str {
        "\
            You must use one of the following subcommands. \
            Using this command as-is will only produce this help message.\
        "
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
                description: "Mark a command's category with `@category`.",
                example: "@category math
def double [] { $in * 2 }
3 | double",
                result: Some(Value::test_int(6)),
            },
            Example {
                description: "Add search terms with `@search-terms`.",
                example: r#"@search-terms upper shout
def yell [] { $in | str uppercase }
"hi" | yell"#,
                result: Some(Value::test_string("HI")),
            },
            Example {
                description: "Attach a runnable example with `@example`.",
                example: r#"@example "double 2" { 2 | double } --result 4
def double [] { $in * 2 }
2 | double"#,
                result: Some(Value::test_int(4)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Attr)
    }
}
