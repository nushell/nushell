use crate::date::{TIME_ZONE_NAMES, time_zone_named};
use nu_engine::command_prelude::*;
use nu_protocol::Effect;

#[derive(Clone)]
pub struct DateListTimezones;

impl Command for DateListTimezones {
    fn name(&self) -> &str {
        "date list-timezone"
    }

    fn signature(&self) -> Signature {
        Signature::build("date list-timezone")
            .effect(Effect::Const)
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    vec![
                        ("timezone".to_string(), Type::String),
                        ("offset".to_string(), Type::String),
                    ]
                    .into(),
                ),
            )])
            .category(Category::Date)
    }

    fn description(&self) -> &str {
        "List supported time zones and their current offsets."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["UTC", "GMT", "tz"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let now = jiff::Timestamp::now();
        Ok(TIME_ZONE_NAMES
            .iter()
            .filter_map(move |name| {
                let time_zone = time_zone_named(name)?;
                let offset = nu_protocol::DateTime::new(now, time_zone.to_offset(now))
                    .format("%:z")
                    .ok()?;
                Some(Value::record(
                    record! {
                        "timezone" => Value::string(*name, head),
                        "offset" => Value::string(offset, head),
                    },
                    head,
                ))
            })
            .into_pipeline_data(head, engine_state.signals().clone()))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "date list-timezone | where timezone =~ Shanghai",
                description: "Show time zone(s) that contains 'Shanghai'.",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "timezone" => Value::test_string("Asia/Shanghai"),
                    "offset" => Value::test_string("+08:00"),
                })])),
            },
            Example {
                example: "date list-timezone | where timezone == 'UTC' | get offset.0",
                description: "Show the offset of UTC.",
                result: Some(Value::test_string("+00:00")),
            },
            Example {
                example: "date list-timezone | where timezone == 'Asia/Tokyo' | get offset.0",
                description: "Show the offset of a time zone without daylight saving time.",
                result: Some(Value::test_string("+09:00")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DateListTimezones)
    }
}
