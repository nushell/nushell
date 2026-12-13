use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Split;

impl Command for Split {
    fn name(&self) -> &str {
        "split"
    }

    fn signature(&self) -> Signature {
        Signature::build("split")
            .category(Category::Strings)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Split contents across desired subcommand (like row, column) via the separator."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Split a comma-separated string into rows.",
                "'a,b,c' | split row ','",
                ["a", "b", "c"],
            ),
            Example::with_result(
                "Split a sentence into words.",
                "'hello world' | split words",
                ["hello", "world"],
            ),
            Example::with_result(
                "Split a string into individual characters.",
                "'a1b2' | split chars",
                ["a", "1", "b", "2"],
            ),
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
