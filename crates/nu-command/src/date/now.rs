use nu_engine::command_prelude::*;
use nu_protocol::Effect;

#[derive(Clone)]
pub struct DateNow;

impl Command for DateNow {
    fn name(&self) -> &str {
        "date now"
    }

    fn signature(&self) -> Signature {
        Signature::build("date now")
            .effect(Effect::Reads)
            .input_output_types(vec![(Type::Nothing, Type::Date)])
            .category(Category::Date)
    }

    fn description(&self) -> &str {
        "Get the current date."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["present", "current-time"]
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        Ok(Value::date(nu_protocol::DateTime::now(), head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                // Any value produced by `date now` humanizes to "now".
                description: "Confirm that the current time humanizes as now.",
                example: "date now | date humanize",
                result: Some(Value::test_string("now")),
            },
            Example {
                description: "Report the current UTC offset.",
                example: "date now | date to-timezone UTC | format date '%z'",
                result: Some(Value::test_string("+0000")),
            },
            Example {
                description: "Subtract a fixed date to get the time elapsed since then.",
                example: "(date now) - 2019-05-01 | describe",
                result: Some(Value::test_string("duration")),
            },
            Example {
                description: "Format the current date in a custom format.",
                example: r#"date now | format date "%Y-%m-%d" | str length"#,
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Format the current date according to the RFC 3339 standard.",
                example: r#"date now | format date "%+" | str contains "T""#,
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DateNow)
    }
}
