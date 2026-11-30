use super::time_zone_from_text;
use jiff::{Span as JiffSpan, Unit, ZonedDateTimeDifference, tz::TimeZone};
use nu_engine::command_prelude::*;
use nu_protocol::{DateTime, shell_error::generic::GenericError};

/// The units `date diff` measures, largest first, each with the record field it fills.
const UNITS: [(Unit, &str); 10] = [
    (Unit::Year, "year"),
    (Unit::Month, "month"),
    (Unit::Week, "week"),
    (Unit::Day, "day"),
    (Unit::Hour, "hour"),
    (Unit::Minute, "minute"),
    (Unit::Second, "second"),
    (Unit::Millisecond, "millisecond"),
    (Unit::Microsecond, "microsecond"),
    (Unit::Nanosecond, "nanosecond"),
];

/// The names in [`UNITS`], for the flags' completions.
static UNIT_NAMES: [&str; UNITS.len()] = {
    let mut names = [""; UNITS.len()];
    let mut index = 0;
    while index < UNITS.len() {
        names[index] = UNITS[index].1;
        index += 1;
    }
    names
};

#[derive(Clone)]
pub struct DateDiff;

impl Command for DateDiff {
    fn name(&self) -> &str {
        "date diff"
    }

    fn signature(&self) -> Signature {
        Signature::build("date diff")
            .input_output_types(vec![(Type::Date, Type::record())])
            .required(
                "other",
                SyntaxShape::DateTime,
                "The date to measure from. The result is negative when it is later than the input.",
            )
            .param(
                Flag::new("largest")
                    .short('l')
                    .arg(SyntaxShape::String)
                    .desc("The largest unit in the result (default: year).")
                    .completion(Completion::new_list(&UNIT_NAMES)),
            )
            .param(
                Flag::new("smallest")
                    .short('s')
                    .arg(SyntaxShape::String)
                    .desc(
                        "The smallest unit in the result (default: nanosecond). The time left \
                         over is dropped.",
                    )
                    .completion(Completion::new_list(&UNIT_NAMES)),
            )
            .named(
                "time-zone",
                SyntaxShape::String,
                "The time zone to count days, months and years in: an IANA name, 'local', or an \
                 offset such as '+05:30' (default: the input's time zone or offset).",
                Some('z'),
            )
            .category(Category::Date)
    }

    fn description(&self) -> &str {
        "Get the calendar difference between two dates, in years, months, days and smaller units."
    }

    fn extra_description(&self) -> &str {
        "The result is a record with an int for each unit from --largest down to --smallest. \
         `week` appears only when --largest or --smallest is week. Adding the result to `other` \
         gives the input, less any time smaller than --smallest, which is dropped. Days, months and years are counted in one time zone, so a day is a \
         calendar day even when daylight saving time makes it 23 or 25 hours long. Use \
         `$input - $other` for the exact duration."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["difference", "span", "between", "since", "until", "elapsed"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let other: DateTime = call.req(engine_state, stack, 0)?;
        let largest = unit_flag(
            call.get_flag(engine_state, stack, "largest")?,
            Unit::Year,
            head,
        )?;
        let smallest = unit_flag(
            call.get_flag(engine_state, stack, "smallest")?,
            Unit::Nanosecond,
            head,
        )?;
        if smallest.item > largest.item {
            return Err(ShellError::IncorrectValue {
                msg: "--smallest is larger than --largest".into(),
                val_span: smallest.span,
                call_span: head,
            });
        }
        let zone = call
            .get_flag::<Spanned<String>>(engine_state, stack, "time-zone")?
            .map(|name| {
                time_zone_from_text(&name.item).map_err(|_| ShellError::TypeMismatch {
                    err_message: "invalid time zone".into(),
                    span: name.span,
                })
            })
            .transpose()?;

        let input_span = input.span().unwrap_or(head);
        let date = match input.into_value(head)? {
            Value::Date { val, .. } => val,
            value => {
                return Err(ShellError::OnlySupportsThisInputType {
                    exp_input_type: "date".into(),
                    wrong_type: value.get_type().to_string(),
                    dst_span: head,
                    src_span: input_span,
                });
            }
        };

        let span = difference(date, other, zone, largest.item, smallest.item).map_err(|error| {
            ShellError::Generic(GenericError::new(
                "Can't measure the difference between these dates",
                error.to_string(),
                head,
            ))
        })?;
        let record = UNITS
            .iter()
            .filter(|(unit, _)| (smallest.item..=largest.item).contains(unit))
            .filter(|(unit, _)| {
                *unit != Unit::Week || largest.item == Unit::Week || smallest.item == Unit::Week
            })
            .map(|&(unit, name)| (name.to_string(), Value::int(unit_value(&span, unit), head)))
            .collect();
        Ok(Value::record(record, head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        let record = |fields: &[(&str, i64)]| {
            Some(Value::test_record(
                fields
                    .iter()
                    .map(|&(name, value)| (name.to_string(), Value::test_int(value)))
                    .collect(),
            ))
        };
        vec![
            Example {
                description: "Get the difference between two dates.",
                example: "2023-05-07T04:08:45+12:00 | date diff 2019-05-10T09:59:12+12:00",
                result: record(&[
                    ("year", 3),
                    ("month", 11),
                    ("day", 26),
                    ("hour", 18),
                    ("minute", 9),
                    ("second", 33),
                    ("millisecond", 0),
                    ("microsecond", 0),
                    ("nanosecond", 0),
                ]),
            },
            Example {
                description: "Count only days and hours.",
                example: "2025-03-01T00:00:00Z | date diff 2025-01-15T12:00:00Z --largest day --smallest hour",
                result: record(&[("day", 44), ("hour", 12)]),
            },
            Example {
                description: "Count weeks and days.",
                example: "2025-03-01 | date diff 2025-01-01 --largest week --smallest day",
                result: record(&[("week", 8), ("day", 3)]),
            },
            Example {
                description: "The difference is negative when the input is the earlier date.",
                example: "2025-01-01 | date diff 2025-03-01 --smallest day",
                result: record(&[("year", 0), ("month", -2), ("day", 0)]),
            },
            Example {
                description: "Count days in New York, where the day clocks moved forward is a calendar day, not 23 hours.",
                example: "2025-03-09T12:00:00-04:00 | date diff 2025-03-08T12:00:00-05:00 --time-zone America/New_York --largest day --smallest hour",
                result: record(&[("day", 1), ("hour", 0)]),
            },
            Example {
                description: "At a fixed offset, the same two dates are 23 hours apart.",
                example: "2025-03-09T12:00:00-04:00 | date diff 2025-03-08T12:00:00-05:00 --largest day --smallest hour",
                result: record(&[("day", 0), ("hour", 23)]),
            },
        ]
    }
}

/// The unit a `--largest` or `--smallest` flag names, or `default` at `head` when the flag isn't
/// given.
fn unit_flag(
    name: Option<Spanned<String>>,
    default: Unit,
    head: Span,
) -> Result<Spanned<Unit>, ShellError> {
    let Some(name) = name else {
        return Ok(default.into_spanned(head));
    };
    UNITS
        .iter()
        .find(|(_, unit_name)| *unit_name == name.item)
        .map(|&(unit, _)| unit.into_spanned(name.span))
        .ok_or_else(|| ShellError::InvalidValue {
            valid: format!("one of {}", UNIT_NAMES.join(", ")),
            actual: name.item,
            span: name.span,
        })
}

/// `date` minus `other` in units from `largest` down to `smallest`, truncating what is left.
/// The calendar units are counted in `zone`, or in `date`'s own time zone or offset when there
/// is no `zone`; `other` is moved to that zone first, since jiff only counts calendar units
/// between dates in one zone. The span is measured forward from `other`, so adding it to `other`
/// gives `date`.
fn difference(
    date: DateTime,
    other: DateTime,
    zone: Option<TimeZone>,
    largest: Unit,
    smallest: Unit,
) -> Result<JiffSpan, jiff::Error> {
    let date = date.to_zoned();
    let date = match zone {
        Some(zone) => date.with_time_zone(zone),
        None => date,
    };
    let other = other
        .timestamp()
        .to_zoned_datetime(date.time_zone().clone());
    other.until(
        ZonedDateTimeDifference::new(&date)
            .largest(largest)
            .smallest(smallest),
    )
}

/// The amount of `unit` in `span`.
fn unit_value(span: &JiffSpan, unit: Unit) -> i64 {
    match unit {
        Unit::Year => span.get_years().into(),
        Unit::Month => span.get_months().into(),
        Unit::Week => span.get_weeks().into(),
        Unit::Day => span.get_days().into(),
        Unit::Hour => span.get_hours().into(),
        Unit::Minute => span.get_minutes(),
        Unit::Second => span.get_seconds(),
        Unit::Millisecond => span.get_milliseconds(),
        Unit::Microsecond => span.get_microseconds(),
        Unit::Nanosecond => span.get_nanoseconds(),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DateDiff)
    }
}
