use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct RecordCommand;

impl Command for RecordCommand {
    fn name(&self) -> &str {
        "record"
    }

    fn signature(&self) -> Signature {
        Signature::build("record")
            .category(Category::Filters)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with records."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Trim a field with a closure.",
                "{name: ' alice '} | record apply {name: {str trim}}",
                test_record! { "name" => "alice" },
            ),
            Example::with_result(
                "Increment every value in a record.",
                "{a: 1, b: 2} | record each {|key, value| {$key: ($value + 1)}}",
                test_record! { "a" => 2, "b" => 3 },
            ),
            Example::with_result(
                "Keep only the fields that match a condition.",
                "{a: 1, b: 2, c: 3} | record where value > 1",
                test_record! { "b" => 2, "c" => 3 },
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
