use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Scope;

impl Command for Scope {
    fn name(&self) -> &str {
        "scope"
    }

    fn signature(&self) -> Signature {
        Signature::build("scope")
            .category(Category::Core)
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .allow_variants_without_examples(true)
    }

    fn description(&self) -> &str {
        "Commands for getting info about what is in scope."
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
            Example::with_result(
                "Look up a command's category with `scope commands`.",
                r#"scope commands | where name == "scope commands" | get category | first"#,
                "core",
            ),
            Example::with_result(
                "Find aliases in scope with `scope aliases`.",
                "alias ll = ls -l; scope aliases | where name == ll | get expansion | first",
                "ls -l",
            ),
            Example::with_result(
                "Inspect a variable with `scope variables`.",
                r#"let x = 1; scope variables | where name == "$x" | get value.0"#,
                1,
            ),
        ]
    }
}
