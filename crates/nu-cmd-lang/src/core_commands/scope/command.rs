use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct Scope;

impl Command for Scope {
    fn name(&self) -> &str {
        "scope"
    }

    fn signature(&self) -> Signature {
        Signature::build("scope")
            .effect(Effect::Reads)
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
            Example {
                description: "Look up a command's category with `scope commands`.",
                example: r#"scope commands | where name == "scope commands" | get category | first"#,
                result: Some(Value::test_string("core")),
            },
            Example {
                description: "Find aliases in scope with `scope aliases`.",
                example: "alias ll = ls -l; scope aliases | where name == ll | get expansion | first",
                result: Some(Value::test_string("ls -l")),
            },
            Example {
                description: "Inspect a variable with `scope variables`.",
                example: r#"let x = 1; scope variables | where name == "$x" | get value.0"#,
                result: Some(Value::test_int(1)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Scope)
    }
}
