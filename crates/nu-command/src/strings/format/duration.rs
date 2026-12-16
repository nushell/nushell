use jiff::SignedDuration;
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{FromValue, shell_error::generic::GenericError};

pub const SUPPORTED_UNITS: &[&str] = &[
    "ns", "us", "µs", "ms", "sec", "min", "hr", "day", "wk", "month", "yr", "dec",
];

struct Arguments {
    iso8601: bool,
    format_value: Spanned<String>,
    float_precision: usize,
    cell_paths: Option<Vec<CellPath>>,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct FormatDuration;

impl Command for FormatDuration {
    fn name(&self) -> &str {
        "format duration"
    }

    fn signature(&self) -> Signature {
        Signature::build("format duration")
            .input_output_types(vec![
                (Type::Duration, Type::String),
                (
                    Type::List(Box::new(Type::Duration)),
                    Type::List(Box::new(Type::String)),
                ),
                (Type::table(), Type::table()),
            ])
            .allow_variants_without_examples(true)
            .param(Parameter::Optional(
                PositionalArg::new("format value", SyntaxShape::String)
                    .desc("The unit in which to display the duration.")
                    .completion(Completion::new_list(SUPPORTED_UNITS)),
            ))
            .switch(
                "iso8601",
                "Format duration as an ISO 8601 duration string.",
                None,
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, format duration at the given cell paths.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Outputs duration with a specified unit of time."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["convert", "display", "pattern", "human readable"]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let iso8601 = call.has_flag(engine_state, stack, "iso8601")?;
        let format_value = call
            .positional_nth(stack, 0)
            .filter(|v| !v.is_nothing())
            .cloned();
        let rest = call.rest_iter_flattened(stack, 1)?;
        let float_precision = stack
            .get_config(engine_state)
            .float_precision
            .clamp(0, i64::from(u16::MAX)) as usize;
        let arg = make_arguments(iso8601, call.head, format_value, rest, float_precision)?;
        operate(
            format_value_impl,
            arg,
            input,
            call.head,
            engine_state.signals(),
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let iso8601 = call.has_flag_const(working_set, stack, "iso8601")?;
        let format_value = call
            .positional_nth(stack, 0)
            .filter(|v| !v.is_nothing())
            .cloned();
        let rest = call.rest_iter_flattened(stack, 1)?;
        let float_precision = working_set
            .permanent()
            .get_config()
            .float_precision
            .clamp(0, i64::from(u16::MAX)) as usize;
        let arg = make_arguments(iso8601, call.head, format_value, rest, float_precision)?;
        operate(
            format_value_impl,
            arg,
            input,
            call.head,
            working_set.permanent().signals(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert µs duration to the requested second duration as a string.",
                example: "1000000µs | format duration sec",
                result: Some(Value::test_string("1 sec")),
            },
            Example {
                description: "Convert durations to µs duration as strings.",
                example: "[1sec 2sec] | format duration µs",
                result: Some(Value::test_list(vec![
                    Value::test_string("1000000 µs"),
                    Value::test_string("2000000 µs"),
                ])),
            },
            Example {
                description: "Convert duration to µs as a string if unit asked for was us.",
                example: "1sec | format duration us",
                result: Some(Value::test_string("1000000 µs")),
            },
            Example {
                description: "Format a duration as an ISO 8601 duration string.",
                example: "1hr + 59sec | format duration --iso8601",
                result: Some(Value::test_string("PT1H59S")),
            },
            Example {
                description: "Format durations in a list as ISO 8601 duration strings.",
                example: "[0sec 1min] | format duration --iso8601",
                result: Some(Value::test_list(vec![
                    Value::test_string("PT0S"),
                    Value::test_string("PT1M"),
                ])),
            },
        ]
    }
}

/// Shared argument validation for `run` and `run_const`.
fn make_arguments(
    iso8601: bool,
    head: Span,
    format_value: Option<Value>,
    rest: Vec<Value>,
    float_precision: usize,
) -> Result<Arguments, ShellError> {
    if iso8601 {
        if let Some(first) = format_value.as_ref().or_else(|| rest.first()) {
            // A positional would bind to the optional unit slot, which cannot hold a cell
            // path like `a.b`. Point the user at the `update` pattern for table columns.
            let column = format_value
                .iter()
                .chain(rest.iter())
                .find_map(|value| match value {
                    Value::String { val, .. } if is_suggested_column_path(val) => {
                        Some(val.as_str())
                    }
                    _ => None,
                })
                .unwrap_or("elapsed");
            return Err(iso8601_positional_error(first.span(), column));
        }
        return Ok(Arguments {
            iso8601,
            format_value: Spanned {
                item: String::new(),
                span: Span::unknown(),
            },
            float_precision,
            cell_paths: None,
        });
    }

    let Some(format_value) = format_value else {
        return Err(ShellError::MissingParameter {
            param_name: "format value".into(),
            span: head,
        });
    };
    let format_value_span = format_value.span();
    let format_value = Spanned {
        item: format_value.coerce_into_string()?.to_ascii_lowercase(),
        span: format_value_span,
    };
    let cell_paths: Vec<CellPath> = rest
        .into_iter()
        .map(CellPath::from_value)
        .collect::<Result<_, _>>()?;
    Ok(Arguments {
        iso8601,
        format_value,
        float_precision,
        cell_paths: (!cell_paths.is_empty()).then_some(cell_paths),
    })
}

fn is_suggested_column_path(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    !val.is_empty()
        && !SUPPORTED_UNITS.contains(&lower.as_str())
        && lower != "μs"
        && val
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn iso8601_positional_error(span: Span, column: &str) -> ShellError {
    ShellError::Generic(
        GenericError::new(
            "Incompatible parameters",
            "cannot pass positional arguments with `--iso8601`",
            span,
        )
        .with_help(format!(
            "For tables, use `update {column} {{ format duration --iso8601 }}`"
        )),
    )
}

fn format_value_impl(val: &Value, arg: &Arguments, span: Span) -> Value {
    let inner_span = val.span();
    match val {
        Value::Duration { val: inner, .. } => {
            if arg.iso8601 {
                return Value::string(SignedDuration::from_nanos(*inner).to_string(), inner_span);
            }
            let duration = *inner;
            let float_precision = arg.float_precision;
            match convert_inner_to_unit(duration, &arg.format_value.item, arg.format_value.span) {
                Ok(d) => {
                    let unit = if &arg.format_value.item == "us" {
                        "µs"
                    } else {
                        &arg.format_value.item
                    };
                    if d.fract() == 0.0 {
                        Value::string(format!("{d} {unit}"), inner_span)
                    } else {
                        Value::string(format!("{d:.float_precision$} {unit}"), inner_span)
                    }
                }
                Err(e) => Value::error(e, inner_span),
            }
        }
        Value::Error { .. } => val.clone(),
        _ => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "filesize".into(),
                wrong_type: val.get_type().to_string(),
                dst_span: span,
                src_span: val.span(),
            },
            span,
        ),
    }
}

fn convert_inner_to_unit(val: i64, to_unit: &str, span: Span) -> Result<f64, ShellError> {
    match to_unit {
        "ns" => Ok(val as f64),
        "us" => Ok(val as f64 / 1000.0),
        "µs" => Ok(val as f64 / 1000.0), // Micro sign
        "μs" => Ok(val as f64 / 1000.0), // Greek small letter
        "ms" => Ok(val as f64 / 1000.0 / 1000.0),
        "sec" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0),
        "min" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0),
        "hr" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0),
        "day" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0 / 24.0),
        "wk" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0 / 24.0 / 7.0),
        "month" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0 / 24.0 / 30.0),
        "yr" => Ok(val as f64 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0 / 24.0 / 365.0),
        "dec" => Ok(val as f64 / 10.0 / 1000.0 / 1000.0 / 1000.0 / 60.0 / 60.0 / 24.0 / 365.0),

        _ => Err(ShellError::InvalidUnit {
            span,
            supported_units: SUPPORTED_UNITS.join(", "),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FormatDuration)
    }
}
