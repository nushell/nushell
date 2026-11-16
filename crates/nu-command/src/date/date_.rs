use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct Date;

impl Command for Date {
    fn name(&self) -> &str {
        "date"
    }

    fn signature(&self) -> Signature {
        Signature::build("date")
            .effect(Effect::Const)
            .category(Category::Date)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Date-related commands."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "time",
            "now",
            "today",
            "tomorrow",
            "yesterday",
            "weekday",
            "weekday_name",
            "timezone",
        ]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Describe the current time relative to now.",
                example: "date now | date humanize",
                result: Some(Value::test_string("now")),
            },
            Example {
                description: "Convert a UTC timestamp to another time zone and format it.",
                example: "'2024-01-01T00:00:00+00:00' | into datetime | date to-timezone 'Asia/Tokyo' | format date '%Y-%m-%d %H:%M'",
                result: Some(Value::test_string("2024-01-01 09:00")),
            },
            Example {
                description: "Look up the fixed offset for a time zone.",
                example: "date list-timezone | where timezone == 'UTC' | get offset.0",
                result: Some(Value::test_string("+00:00")),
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
        nu_test_support::test().examples(Date)
    }
}
