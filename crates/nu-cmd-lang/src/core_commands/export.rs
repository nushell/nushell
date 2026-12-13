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
            Example::with_result(
                "Export a definition from a module.",
                r#"module utils { export def my-command [] { "hello" } }; use utils my-command; my-command"#,
                "hello",
            ),
            Example::with_result(
                "Export an environment variable from a module.",
                r#"module utils { export-env { $env.MY_FLAG = "on" } }; use utils; $env.MY_FLAG"#,
                "on",
            ),
            Example::with_result(
                "Export an alias from a module.",
                "module utils { export alias double = math abs }; use utils double; -7 | double",
                7,
            ),
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["module"]
    }
}
