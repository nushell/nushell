use crate::math::utils::{rounded_float_to_int, run_with_elementwise};
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct MathRound;

impl Command for MathRound {
    fn name(&self) -> &str {
        "math round"
    }

    fn signature(&self) -> Signature {
        Signature::build("math round")
            .input_output_types(vec![
                (Type::Number, Type::Number),
                (Type::Duration, Type::Duration),
                (Type::Filesize, Type::Filesize),
                (
                    Type::List(Box::new(Type::Number)),
                    Type::List(Box::new(Type::Number)),
                ),
                (
                    Type::List(Box::new(Type::Duration)),
                    Type::List(Box::new(Type::Duration)),
                ),
                (
                    Type::List(Box::new(Type::Filesize)),
                    Type::List(Box::new(Type::Filesize)),
                ),
                (Type::Range, Type::List(Box::new(Type::Number))),
                (Type::record(), Type::record()),
            ])
            .rest(
                "columns",
                SyntaxShape::CellPath,
                "The cell-paths/columns to operate on.",
            )
            .allow_variants_without_examples(true)
            .named(
                "precision",
                SyntaxShape::Number,
                "Digits of precision.",
                Some('p'),
            )
            .category(Category::Math)
    }

    fn description(&self) -> &str {
        "Returns the input number rounded to the specified precision."
    }

    fn extra_description(&self) -> &str {
        "Filesize and duration values are stored as integers in base units \
         (bytes and nanoseconds). With no display unit to round against, \
         `math round` is the identity function for those types. `--precision` is not supported \
         for filesize or duration."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["approx", "closest", "nearest"]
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
        let precision_param: Option<i64> = call.get_flag(engine_state, stack, "precision")?;
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 0)?;
        let head = call.head;
        run_with_elementwise(
            input,
            cell_paths,
            head,
            engine_state.signals(),
            true,
            move |value| operate(value, head, precision_param),
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let precision_param: Option<i64> = call.get_flag_const(stack, "precision")?;
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 0)?;
        let head = call.head;
        run_with_elementwise(
            input,
            cell_paths,
            head,
            working_set.permanent().signals(),
            true,
            move |value| operate(value, head, precision_param),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Apply the round function to a list of numbers.",
                example: "[1.5 2.3 -3.1] | math round",
                result: Some(Value::list(
                    vec![Value::test_int(2), Value::test_int(2), Value::test_int(-3)],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Apply the round function with precision specified.",
                example: "[1.555 2.333 -3.111] | math round --precision 2",
                result: Some(Value::list(
                    vec![
                        Value::test_float(1.56),
                        Value::test_float(2.33),
                        Value::test_float(-3.11),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Apply negative precision to a list of numbers.",
                example: "[123, 123.3, -123.4] | math round --precision -1",
                result: Some(Value::list(
                    vec![
                        Value::test_int(120),
                        Value::test_int(120),
                        Value::test_int(-120),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Apply the round function to list-valued columns in a record.",
                example: "{alice: [1.2 2.7 3.5], bob: [4.1 5.9]} | math round",
                result: Some(Value::test_record(record! {
                    "alice" => Value::list(
                        vec![Value::test_int(1), Value::test_int(3), Value::test_int(4)],
                        Span::test_data(),
                    ),
                    "bob" => Value::list(
                        vec![Value::test_int(4), Value::test_int(6)],
                        Span::test_data(),
                    ),
                })),
            },
            Example {
                description: "Apply the round function to a single column using a cell path.",
                example: "{alice: [1.2 2.7 3.5], bob: [4.1 5.9]} | math round alice",
                result: Some(Value::test_record(record! {
                    "alice" => Value::list(
                        vec![Value::test_int(1), Value::test_int(3), Value::test_int(4)],
                        Span::test_data(),
                    ),
                    "bob" => Value::list(
                        vec![Value::test_float(4.1), Value::test_float(5.9)],
                        Span::test_data(),
                    ),
                })),
            },
            Example {
                // Filesize is already whole bytes; rounding cannot use the display unit (KB).
                description: "Filesize values are already whole bytes, so rounding is a no-op.",
                example: "2.1KB | math round",
                result: Some(Value::test_filesize(2100)),
            },
        ]
    }
}

fn operate(value: Value, head: Span, precision: Option<i64>) -> Value {
    let span = value.span();

    // Duration and filesize are already integer units (ns / bytes). Identity is
    // correct without --precision; decimal precision is not meaningful for units.
    if matches!(value, Value::Duration { .. } | Value::Filesize { .. }) {
        if precision.is_some() {
            return Value::error(
                ShellError::UnsupportedInput {
                    msg: "'math round --precision' is not supported for duration or filesize"
                        .into(),
                    input: "value originates from here".into(),
                    msg_span: head,
                    input_span: span,
                },
                span,
            );
        }
        return value;
    }

    // An integer is already rounded. Without a precision it is returned as is: an f64 cannot
    // hold every i64 above 2^53, so the round trip below would change it.
    if let (Value::Int { .. }, None) = (&value, precision) {
        return value;
    }

    // We treat int values as float values to share the rounding path.
    let float_val = match &value {
        Value::Int { val, .. } => *val as f64,
        Value::Float { val, .. } => *val,
        Value::Error { .. } => return value,
        other => {
            return Value::error(
                ShellError::OnlySupportsThisInputType {
                    exp_input_type: crate::math::utils::NUMERIC_INPUT_TYPES.into(),
                    wrong_type: other.get_type().to_string(),
                    dst_span: head,
                    src_span: other.span(),
                },
                head,
            );
        }
    };

    if !float_val.is_finite() {
        return Value::error(
            ShellError::UnsupportedInput {
                msg: "cannot round non-finite number".into(),
                input: "value originates from here".into(),
                msg_span: span,
                input_span: span,
            },
            span,
        );
    }

    match precision {
        Some(precision) => Value::float(round_to_precision(float_val, precision), span),
        None => rounded_float_to_int(float_val.round(), "round", head, span),
    }
}

/// Rounds a finite `val` to `precision` decimal digits, without turning it into `inf` or `NaN`
/// when scaling by the power of ten leaves the range of an `f64`.
fn round_to_precision(val: f64, precision: i64) -> f64 {
    let exponent = precision.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let factor = 10_f64.powi(exponent);
    let rounded = (val * factor).round() / factor;

    if rounded.is_finite() {
        rounded
    } else if factor == 0.0 {
        // The rounding step is larger than any `f64`, so every value is closest to zero.
        0.0
    } else if factor.is_infinite() {
        // `{:.N}` rounds the exact decimal value, and past 1074 digits every f64 prints exactly.
        format!("{val:.0$}", exponent.min(1074) as usize)
            .parse()
            .unwrap_or(val)
    } else {
        // The scaled value overflowed, so the last digit asked for is beyond what `val` can hold.
        val
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(MathRound)
    }
}
