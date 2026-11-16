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
            Example {
                description: "Trim a field with a closure.",
                example: "{name: ' alice '} | record apply {name: {str trim}}",
                result: Some(Value::test_record(record! {
                    "name" => Value::test_string("alice"),
                })),
            },
            Example {
                description: "Increment every value in a record.",
                example: "{a: 1, b: 2} | record each {|key, value| {$key: ($value + 1)}}",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(2),
                    "b" => Value::test_int(3),
                })),
            },
            Example {
                description: "Keep only the fields that match a condition.",
                example: "{a: 1, b: 2, c: 3} | record where value > 1",
                result: Some(Value::test_record(record! {
                    "b" => Value::test_int(2),
                    "c" => Value::test_int(3),
                })),
            },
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(RecordCommand)
    }
}
