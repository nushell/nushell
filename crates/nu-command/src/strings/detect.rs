use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Detect;

impl Command for Detect {
    fn name(&self) -> &str {
        "detect"
    }

    fn signature(&self) -> Signature {
        Signature::build("detect")
            .category(Category::Strings)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for detecting things."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    #[allow(clippy::approx_constant)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result("Detect an integer from a string.", "'42' | detect type", 42),
            Example::with_result(
                "Detect a float from a string.",
                "'3.14' | detect type",
                3.14,
            ),
            Example::with_result(
                "Detect columns in a table of space-separated values.",
                "'a b\n1 2' | detect columns",
                vec![test_record! { "a" => "1", "b" => "2" }],
            ),
        ]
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
}
