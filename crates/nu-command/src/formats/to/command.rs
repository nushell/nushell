use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct To;

impl Command for To {
    fn name(&self) -> &str {
        "to"
    }

    fn description(&self) -> &str {
        "Translate structured data to various formats."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("to")
            .category(Category::Formats)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Convert a list to compact JSON text.",
                "[1 2 3] | to json -r",
                "[1,2,3]",
            ),
            Example::with_result(
                "Convert a record to TOML text.",
                "{a: 1} | to toml",
                "a = 1\n",
            ),
            Example::with_result(
                "Convert a table to CSV text.",
                "[[a b]; [1 2]] | to csv",
                "a,b\n1,2\n",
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
