use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Bytes;

impl Command for Bytes {
    fn name(&self) -> &str {
        "bytes"
    }

    fn signature(&self) -> Signature {
        Signature::build("bytes")
            .category(Category::Bytes)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with byte data."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Count the bytes in a binary value.",
                "0x[01 02 03] | bytes length",
                3,
            ),
            Example::with_result(
                "Reverse a binary value.",
                "0x[01 02 03] | bytes reverse",
                Value::test_binary(vec![0x03, 0x02, 0x01]),
            ),
            Example::with_result(
                "Select a range of bytes.",
                "0x[01 02 03] | bytes at 1..2",
                Value::test_binary(vec![0x02, 0x03]),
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
