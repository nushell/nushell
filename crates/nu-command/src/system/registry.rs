use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Registry;

impl Command for Registry {
    fn name(&self) -> &str {
        "registry"
    }

    fn signature(&self) -> Signature {
        Signature::build("registry")
            .category(Category::System)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for interacting with the system registry (Windows only)."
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
    ) -> std::result::Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example::plain(
                "Query the current user's environment variables from the registry.",
                "registry query --hkcu environment",
            ),
            Example::plain(
                "Query machine-wide environment variables from the registry.",
                r"registry query --hklm 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'",
            ),
            Example::plain(
                "Read a value without expanding `%VAR%` placeholders.",
                "registry query --hkcu environment --no-expand | where name == Path",
            ),
        ]
    }
}
