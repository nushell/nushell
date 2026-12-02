use crate::date::utils::parse_date_from_string;
use nu_engine::command_prelude::*;
use nu_protocol::DateTime;
use nu_protocol::Effect;

#[derive(Clone)]
pub struct DateHumanize;

impl Command for DateHumanize {
    fn name(&self) -> &str {
        "date humanize"
    }

    fn signature(&self) -> Signature {
        Signature::build("date humanize")
            .effect(Effect::Reads)
            .input_output_types(vec![
                (Type::Date, Type::String),
                (Type::String, Type::String),
                (
                    Type::List(Box::new(Type::Date)),
                    Type::List(Box::new(Type::String)),
                ),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::String)),
                ),
            ])
            .allow_variants_without_examples(true)
            .category(Category::Date)
    }

    fn description(&self) -> &str {
        "Print a 'humanized' format for the date, relative to now."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "relative",
            "now",
            "today",
            "tomorrow",
            "yesterday",
            "weekday",
            "weekday_name",
            "timezone",
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        input.map(move |value| helper(value, head), engine_state.signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Describe a time two days from now.",
                example: "(date now) + 2day | date humanize",
                result: Some(Value::test_string("in 2 days")),
            },
            Example {
                description: "Describe a time three hours ago.",
                example: "(date now) - 3hr | date humanize",
                result: Some(Value::test_string("3 hours ago")),
            },
            Example {
                description: "A date in the past is described in the past tense.",
                example: r#""2021-10-22 20:00:12 +01:00" | date humanize | str ends-with 'ago'"#,
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Humanize a list of datetimes.",
                example: "[2021-10-22T20:00:12+01:00, 2021-10-23T20:00:00+01:00] | date humanize | all { str ends-with 'ago' }",
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

fn helper(value: Value, head: Span) -> Value {
    let span = value.span();
    match value {
        Value::Nothing { .. } => Value::string(humanize_date(DateTime::now()), head),
        Value::String { val, .. } => {
            let dt = parse_date_from_string(&val, span);
            match dt {
                Ok(x) => Value::string(humanize_date(x), head),
                Err(e) => e,
            }
        }
        Value::Date { val, .. } => Value::string(humanize_date(val), head),
        _ => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "date, string (that represents datetime), or nothing".into(),
                wrong_type: value.get_type().to_string(),
                dst_span: head,
                src_span: span,
            },
            head,
        ),
    }
}

fn humanize_date(dt: DateTime) -> String {
    nu_protocol::human_time_from_now(&dt).to_string()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DateHumanize)
    }
}
