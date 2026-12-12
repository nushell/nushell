use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Into;

impl Command for Into {
    fn name(&self) -> &str {
        "into"
    }

    fn signature(&self) -> Signature {
        Signature::build("into")
            .category(Category::Conversions)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Commands to convert data from one type to another."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    #[allow(clippy::approx_constant)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Convert a numeric string to an integer.",
                "'42' | into int",
                42,
            ),
            Example::with_result("Convert an integer to a string.", "42 | into string", "42"),
            Example::with_result(
                "Convert a numeric string to a float.",
                "'3.14' | into float",
                3.14,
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
