use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct DateNow;

impl Command for DateNow {
    fn name(&self) -> &str {
        "date now"
    }

    fn signature(&self) -> Signature {
        Signature::build("date now")
            .input_output_types(vec![(Type::Nothing, Type::Date)])
            .category(Category::Date)
    }

    fn description(&self) -> &str {
        "Get the current date."
    }

    fn extra_description(&self) -> &str {
        "The date is in the system time zone. When the system names its zone, through the TZ \
         environment variable or /etc/localtime, the date keeps it, so `format date '%Z'` prints \
         its abbreviation and arithmetic follows its daylight saving time changes. Otherwise the \
         date has only the zone's current offset."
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
        let now = nu_protocol::DateTime::from_zoned_keep_zone(&jiff::ZonedDateTime::now());
        Ok(Value::date(now, head).into_pipeline_data())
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
            Example {
                description: "Get the name of the system time zone.",
                example: "date now | format date '%:Q'",
                result: None,
            },
        ]
    }
}
