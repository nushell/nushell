use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct ExportCommand;

impl Command for ExportCommand {
    fn name(&self) -> &str {
        "export"
    }

    fn signature(&self) -> Signature {
        Signature::build("export")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Export definitions or environment variables from a module."
    }

    fn extra_description(&self) -> &str {
        "This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html"
    }

    fn command_type(&self) -> CommandType {
        CommandType::Keyword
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
                description: "Export a definition from a module.",
                example: r#"module utils { export def my-command [] { "hello" } }; use utils my-command; my-command"#,
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Export an environment variable from a module.",
                example: r#"module utils { export-env { $env.MY_FLAG = "on" } }; use utils; $env.MY_FLAG"#,
                result: Some(Value::test_string("on")),
            },
            Example {
                description: "Export an alias from a module.",
                example: "module utils { export alias double = math abs }; use utils double; -7 | double",
                result: Some(Value::test_int(7)),
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["module"]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ExportCommand)
    }
}
