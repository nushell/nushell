use jiff::{civil, tz::Offset};
use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use nu_protocol::{DateTime, ParsedDate};
use nu_protocol::{FromValue, shell_error::generic::GenericError};
use num_traits::Zero;

const NANOSECONDS_IN_DAY: i64 = 1_000_000_000i64 * 60i64 * 60i64 * 24i64;

#[derive(Clone)]
pub struct SeqDate;

impl Command for SeqDate {
    fn name(&self) -> &str {
        "seq date"
    }

    fn description(&self) -> &str {
        "Print sequences of dates."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("seq date")
            .effect(Effect::Const)
            .input_output_types(vec![(Type::Nothing, Type::List(Box::new(Type::String)))])
            .named(
                "output-format",
                SyntaxShape::String,
                "Prints dates in this format (defaults to %Y-%m-%d).",
                Some('o'),
            )
            .named(
                "input-format",
                SyntaxShape::String,
                "Give argument dates in this format (defaults to %Y-%m-%d).",
                Some('i'),
            )
            .named(
                "begin-date",
                SyntaxShape::String,
                "Beginning date range.",
                Some('b'),
            )
            .named("end-date", SyntaxShape::String, "Ending date.", Some('e'))
            .named(
                "increment",
                SyntaxShape::OneOf(vec![SyntaxShape::Duration, SyntaxShape::Int]),
                "Increment dates by this duration (defaults to days if integer).",
                Some('n'),
            )
            .named(
                "days",
                SyntaxShape::Int,
                "Number of days to print (ignored if periods is used).",
                Some('d'),
            )
            .named(
                "periods",
                SyntaxShape::Int,
                "Number of periods to print.",
                Some('p'),
            )
            .switch("reverse", "Print dates in reverse.", Some('r'))
            .category(Category::Generators)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Return a list of the next 10 days in the YYYY-MM-DD format",
                example: "seq date --days 10 | length",
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Return the previous 10 days in the YYYY-MM-DD format",
                example: "(seq date --days 10 --reverse | first) == (date now | format date '%Y-%m-%d')",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Return the previous 10 days, starting today, in the MM/DD/YYYY format",
                example: "seq date --days 10 -o '%m/%d/%Y' --reverse | first | str length",
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Return the first 10 days in January, 2020",
                example: "seq date --begin-date '2020-01-01' --end-date '2020-01-10' --increment 1day",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01"),
                        Value::test_string("2020-01-02"),
                        Value::test_string("2020-01-03"),
                        Value::test_string("2020-01-04"),
                        Value::test_string("2020-01-05"),
                        Value::test_string("2020-01-06"),
                        Value::test_string("2020-01-07"),
                        Value::test_string("2020-01-08"),
                        Value::test_string("2020-01-09"),
                        Value::test_string("2020-01-10"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Return the first 10 days in January, 2020 using --days flag",
                example: "seq date --begin-date '2020-01-01' --days 10 --increment 1day",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01"),
                        Value::test_string("2020-01-02"),
                        Value::test_string("2020-01-03"),
                        Value::test_string("2020-01-04"),
                        Value::test_string("2020-01-05"),
                        Value::test_string("2020-01-06"),
                        Value::test_string("2020-01-07"),
                        Value::test_string("2020-01-08"),
                        Value::test_string("2020-01-09"),
                        Value::test_string("2020-01-10"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Return the first five 5-minute periods starting January 1, 2020",
                example: "seq date --begin-date '2020-01-01' --periods 5 --increment 5min --output-format '%Y-%m-%d %H:%M:%S'",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01 00:00:00"),
                        Value::test_string("2020-01-01 00:05:00"),
                        Value::test_string("2020-01-01 00:10:00"),
                        Value::test_string("2020-01-01 00:15:00"),
                        Value::test_string("2020-01-01 00:20:00"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "print every fifth day between January 1st 2020 and January 31st 2020",
                example: "seq date --begin-date '2020-01-01' --end-date '2020-01-31' --increment 5day",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01"),
                        Value::test_string("2020-01-06"),
                        Value::test_string("2020-01-11"),
                        Value::test_string("2020-01-16"),
                        Value::test_string("2020-01-21"),
                        Value::test_string("2020-01-26"),
                        Value::test_string("2020-01-31"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "increment defaults to days if no duration is supplied",
                example: "seq date --begin-date '2020-01-01' --end-date '2020-01-31' --increment 5",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01"),
                        Value::test_string("2020-01-06"),
                        Value::test_string("2020-01-11"),
                        Value::test_string("2020-01-16"),
                        Value::test_string("2020-01-21"),
                        Value::test_string("2020-01-26"),
                        Value::test_string("2020-01-31"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "print every six hours starting January 1st, 2020 until January 3rd, 2020",
                example: "seq date --begin-date '2020-01-01' --end-date '2020-01-03' --increment 6hr --output-format '%Y-%m-%d %H:%M:%S'",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01 00:00:00"),
                        Value::test_string("2020-01-01 06:00:00"),
                        Value::test_string("2020-01-01 12:00:00"),
                        Value::test_string("2020-01-01 18:00:00"),
                        Value::test_string("2020-01-02 00:00:00"),
                        Value::test_string("2020-01-02 06:00:00"),
                        Value::test_string("2020-01-02 12:00:00"),
                        Value::test_string("2020-01-02 18:00:00"),
                        Value::test_string("2020-01-03 00:00:00"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Parse the begin date with a custom input format",
                example: "seq date --input-format '%m/%d/%Y' --begin-date '01/01/2020' --days 3",
                result: Some(Value::list(
                    vec![
                        Value::test_string("2020-01-01"),
                        Value::test_string("2020-01-02"),
                        Value::test_string("2020-01-03"),
                    ],
                    Span::test_data(),
                )),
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
        let output_format: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "output-format")?;
        let input_format: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "input-format")?;
        let begin_date: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "begin-date")?;
        let end_date: Option<Spanned<String>> = call.get_flag(engine_state, stack, "end-date")?;

        let increment = match call.get_flag::<Value>(engine_state, stack, "increment")? {
            Some(increment) => {
                let span = increment.span();
                match increment {
                    Value::Int { val, .. } => Some(
                        val.checked_mul(NANOSECONDS_IN_DAY)
                            .ok_or_else(|| {
                                ShellError::Generic(GenericError::new(
                                    "increment is too large",
                                    "increment is too large",
                                    span,
                                ))
                            })?
                            .into_spanned(span),
                    ),
                    Value::Duration { val, .. } => Some(val.into_spanned(span)),
                    _ => None,
                }
            }
            None => None,
        };

        let days: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "days")?;
        let periods: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "periods")?;
        let reverse = call.has_flag(engine_state, stack, "reverse")?;

        let out_format = match output_format {
            Some(s) => Some(Value::string(s.item, s.span)),
            _ => None,
        };

        let in_format = match input_format {
            Some(s) => Some(Value::string(s.item, s.span)),
            _ => None,
        };

        let begin = match begin_date {
            Some(s) => Some(s.item),
            _ => None,
        };

        let end = match end_date {
            Some(s) => Some(s.item),
            _ => None,
        };

        let inc = match increment {
            Some(i) => Value::int(i.item, i.span),
            _ => Value::int(NANOSECONDS_IN_DAY, call.head),
        };

        let day_count = days.map(|i| Value::int(i.item, i.span));

        let period_count = periods.map(|i| Value::int(i.item, i.span));

        let mut rev = false;
        if reverse {
            rev = reverse;
        }

        Ok(run_seq_dates(
            out_format,
            in_format,
            begin,
            end,
            inc,
            day_count,
            period_count,
            rev,
            call.head,
        )?
        .into_pipeline_data())
    }
}

/// Reads `s` with `format` as a wall-clock date and time; a date alone is midnight, minutes
/// left out after an hour are 0, and an offset in the text is ignored. The wall-clock time is
/// returned as a date at UTC, which `seq date` steps through without time zones.
pub fn parse_date_string(s: &str, format: &str) -> Result<DateTime, &'static str> {
    ParsedDate::parse(s, format)
        .and_then(|parsed| parsed.to_wall_clock())
        .map_err(|_| "Failed to parse date.")
}

fn error_out_of_range(msg: &'static str, span: Span) -> ShellError {
    ShellError::Generic(GenericError::new("Value is out of range", msg, span))
}

fn error_large_days(span: Span) -> ShellError {
    error_out_of_range("The number of days is too large or too small", span)
}

fn error_large_increment(span: Span) -> ShellError {
    error_out_of_range("The period increment is too large or too small", span)
}

#[allow(clippy::too_many_arguments)]
pub fn run_seq_dates(
    output_format: Option<Value>,
    input_format: Option<Value>,
    beginning_date: Option<String>,
    ending_date: Option<String>,
    increment: Value,
    day_count: Option<Value>,
    period_count: Option<Value>,
    reverse: bool,
    call_span: Span,
) -> Result<Value, ShellError> {
    // if cannot convert , it will return error
    let increment_span = increment.span();
    let mut step_size: i64 = i64::from_value(increment)?;

    let now = jiff::ZonedDateTime::now().datetime();
    let today = if step_size % NANOSECONDS_IN_DAY == 0 {
        now.date().to_datetime(civil::Time::midnight())
    } else {
        now
    };
    let today = DateTime::from_civil(today, Offset::UTC).unwrap_or(DateTime::UNIX_EPOCH);

    if step_size == 0 {
        return Err(ShellError::Generic(GenericError::new(
            "Increment cannot be 0",
            "Increment cannot be 0",
            increment_span,
        )));
    }

    // The sign of the step gets flipped below, and `i64::MIN` has no positive counterpart.
    if step_size == i64::MIN {
        return Err(error_large_increment(increment_span));
    }

    let in_format = match input_format {
        Some(i) => match i.coerce_into_string() {
            Ok(v) => v,
            Err(e) => {
                return Err(ShellError::Generic(
                    GenericError::new_internal(e.to_string(), "")
                        .with_help("error with input_format as_string"),
                ));
            }
        },
        _ => "%Y-%m-%d".to_string(),
    };

    let out_format = match output_format {
        Some(o) => match o.coerce_into_string() {
            Ok(v) => v,
            Err(e) => {
                return Err(ShellError::Generic(
                    GenericError::new_internal(e.to_string(), "")
                        .with_help("error with output_format as_string"),
                ));
            }
        },
        _ => "%Y-%m-%d".to_string(),
    };

    let start_date = match beginning_date {
        Some(d) => match parse_date_string(&d, &in_format) {
            Ok(nd) => nd,
            Err(e) => {
                return Err(ShellError::Generic(GenericError::new(
                    e.to_string(),
                    "Failed to parse date",
                    call_span,
                )));
            }
        },
        _ => today,
    };

    let mut end_date = match ending_date {
        Some(d) => match parse_date_string(&d, &in_format) {
            Ok(nd) => nd,
            Err(e) => {
                return Err(ShellError::Generic(GenericError::new(
                    e.to_string(),
                    "Failed to parse date",
                    call_span,
                )));
            }
        },
        _ => today,
    };

    let mut return_empty = false;
    let (mut days_to_output, days_to_output_span) = match day_count {
        Some(i) => {
            let days = i.as_int()?;
            return_empty = days.is_zero() && period_count.is_none();
            (days, Some(i.span()))
        }
        None => (0, None),
    };

    let (mut periods_to_output, periods_to_output_span) = match period_count {
        Some(i) => {
            let periods = i.as_int()?;
            return_empty = periods.is_zero();
            (periods, Some(i.span()))
        }
        None => (0, None),
    };

    if return_empty {
        return Ok(Value::list(Vec::new(), call_span));
    }

    // Make the signs opposite if we're created dates in reverse direction
    if reverse {
        step_size = -step_size;
        // --days is ignored when --periods is set, so only flip it when it's used
        if periods_to_output == 0 {
            let span = days_to_output_span.unwrap_or(call_span);
            days_to_output = days_to_output
                .checked_neg()
                .ok_or_else(|| error_large_days(span))?;
        }
        let span = periods_to_output_span.unwrap_or(call_span);
        periods_to_output = periods_to_output
            .checked_neg()
            .ok_or_else(|| error_large_increment(span))?;
    }

    // --days is ignored when --periods is set
    if periods_to_output != 0 {
        end_date = periods_to_output
            .checked_sub(periods_to_output.signum())
            .and_then(|val| val.checked_mul(step_size.abs()))
            .and_then(|inc| start_date.checked_add_nanos(inc))
            .ok_or_else(|| error_large_increment(call_span))?;
    } else if days_to_output != 0 {
        let span = days_to_output_span.unwrap_or(call_span);
        end_date = days_to_output
            .checked_sub(days_to_output.signum())
            .and_then(|days| days.checked_mul(86_400))
            .and_then(|seconds| start_date.checked_add_seconds(seconds))
            .ok_or_else(|| error_large_days(span))?;
    }

    // conceptually counting down with a positive step or counting up with a negative step
    // makes no sense, attempt to do what one means by inverting the signs in those cases.
    if (start_date > end_date) && (step_size > 0) || (start_date < end_date) && step_size < 0 {
        step_size = -step_size;
    }

    let is_out_of_range =
        |next| (step_size > 0 && next > end_date) || (step_size < 0 && next < end_date);

    let mut next = start_date;
    if is_out_of_range(next) {
        return Err(ShellError::Generic(GenericError::new(
            "date is out of range",
            "date is out of range",
            call_span,
        )));
    }

    let mut ret = vec![];
    loop {
        // The date has no offset; UTC stands in for one so `%z` has something to print.
        let formatted = next.format(&out_format).map_err(|e| e.to_string());
        match formatted {
            Ok(date_string) => ret.push(Value::string(date_string, call_span)),
            Err(e) => {
                return Err(ShellError::Generic(GenericError::new(
                    "Invalid output format",
                    e,
                    call_span,
                )));
            }
        }
        if let Some(n) = next.checked_add_nanos(step_size) {
            next = n;
        } else {
            return Err(ShellError::Generic(GenericError::new(
                "date overflow",
                "adding the increment overflowed",
                call_span,
            )));
        }

        if is_out_of_range(next) {
            break;
        }
    }

    Ok(Value::list(ret, call_span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SeqDate)
    }
}
