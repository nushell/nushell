use nu_engine::command_prelude::*;
use nu_protocol::{ListStream, shell_error::generic::GenericError};

#[derive(Clone)]
pub struct Seq;

impl Command for Seq {
    fn name(&self) -> &str {
        "seq"
    }

    fn signature(&self) -> Signature {
        Signature::build("seq")
            .input_output_types(vec![(Type::Nothing, Type::List(Box::new(Type::Number)))])
            .rest("rest", SyntaxShape::Number, "Sequence values.")
            .category(Category::Generators)
    }

    fn description(&self) -> &str {
        "Output sequences of numbers."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        seq(engine_state, stack, call)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "sequence 1 to 10",
                example: "seq 1 10",
                result: Some(Value::list(
                    vec![
                        Value::test_int(1),
                        Value::test_int(2),
                        Value::test_int(3),
                        Value::test_int(4),
                        Value::test_int(5),
                        Value::test_int(6),
                        Value::test_int(7),
                        Value::test_int(8),
                        Value::test_int(9),
                        Value::test_int(10),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "sequence 1.0 to 2.0 by 0.1s",
                example: "seq 1.0 0.1 2.0",
                result: Some(Value::list(
                    vec![
                        Value::test_float(1.0000),
                        Value::test_float(1.1000),
                        Value::test_float(1.2000),
                        Value::test_float(1.3000),
                        Value::test_float(1.4000),
                        Value::test_float(1.5000),
                        Value::test_float(1.6000),
                        Value::test_float(1.7000),
                        Value::test_float(1.8000),
                        Value::test_float(1.9000),
                        Value::test_float(2.0000),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "sequence 1 to 5, then convert to a string with a pipe separator",
                example: "seq 1 5 | str join '|'",
                result: None,
            },
        ]
    }
}

fn seq(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    let rest_nums: Vec<Spanned<f64>> = call.rest(engine_state, stack, 0)?;

    // note that the check for int or float has to occur here. prior, the check would occur after
    // everything had been generated; this does not work well with ListStreams.
    // As such, the simple test is to check if this errors out: that means there is a float in the
    // input, which necessarily means that parts of the output will be floats.
    let rest_ints: Option<Vec<i64>> = call.rest(engine_state, stack, 0).ok();

    if rest_nums.is_empty() {
        return Err(ShellError::Generic(GenericError::new(
            "seq requires some parameters",
            "needs parameter",
            call.head,
        )));
    }

    // Throw an error if an invalid range has been given
    for (i, num) in rest_nums.iter().enumerate() {
        // NaN values are not allowed at all.
        if num.item.is_nan() {
            return Err(ShellError::IncorrectValue {
                msg: "NaN values are not allowed".into(),
                val_span: num.span,
                call_span: span,
            });
        }

        // A zero increment never terminates (`seq 5 0 5` would emit `5` forever) or
        // silently produces nothing, so reject it up front like GNU `seq` does.
        // The increment is the middle argument; with fewer than three arguments it
        // defaults to 1 and cannot be zero.
        if i == 1 && rest_nums.len() >= 3 && num.item == 0.0 {
            return Err(ShellError::IncorrectValue {
                msg: "increment cannot be 0".into(),
                val_span: num.span,
                call_span: span,
            });
        }

        // The first and the increment values cannot be infinite
        if (i == 0 || i != rest_nums.len().saturating_sub(1)) && num.item.is_infinite() {
            return Err(ShellError::IncorrectValue {
                msg: "First and increment cannot be infinite".into(),
                val_span: num.span,
                call_span: span,
            });
        }
    }

    // Ints stay ints all the way: a float can't hold every int above 2^53.
    let stream = if let Some(ints) = rest_ints {
        let (first, step, last) = first_step_last(&ints, 1);
        ListStream::new(
            IntSeq {
                count: Some(first),
                step,
                last,
                span,
            },
            span,
            engine_state.signals().clone(),
        )
    } else {
        let rest_nums: Vec<f64> = rest_nums.iter().map(|n| n.item).collect();
        let (first, step, last) = first_step_last(&rest_nums, 1.0);
        ListStream::new(
            FloatSeq {
                first,
                step,
                last,
                index: 0,
                span,
            },
            span,
            engine_state.signals().clone(),
        )
    };

    Ok(stream.into())
}

/// Reads `NUMBER` (both first and last), `FIRST LAST` or `FIRST STEP LAST` from `nums`, which must not be empty.
fn first_step_last<T: Copy>(nums: &[T], default_step: T) -> (T, T, T) {
    let step = if nums.len() > 2 {
        nums[1]
    } else {
        default_step
    };
    (nums[0], step, nums[nums.len() - 1])
}

struct FloatSeq {
    first: f64,
    step: f64,
    last: f64,
    index: isize,
    span: Span,
}

impl FloatSeq {
    /// How far past the end, in steps, a value still counts as the end itself.
    const MAX_DRIFT: f64 = 1e-10;
}

impl Iterator for FloatSeq {
    type Item = Value;
    fn next(&mut self) -> Option<Value> {
        let count = self.first + self.index as f64 * self.step;
        // Accuracy guaranteed as far as possible; each time, the value is re-evaluated from the
        // base arguments

        // How many steps the value lies past the end, whichever way the sequence counts
        let steps_past_end = (count - self.last) / self.step;

        // Stop iteration if the return value would be non-finite
        if !count.is_finite() || steps_past_end > Self::MAX_DRIFT {
            return None;
        }
        self.index += 1;

        // Rounding can carry the last value just past the end: 3 * 0.1 is 0.30000000000000004
        let count = if steps_past_end > 0.0 {
            self.last
        } else {
            count
        };
        Some(Value::float(count, self.span))
    }
}

struct IntSeq {
    count: Option<i64>,
    step: i64,
    last: i64,
    span: Span,
}

impl Iterator for IntSeq {
    type Item = Value;
    fn next(&mut self) -> Option<Value> {
        let count = self.count?;
        if (count > self.last && self.step >= 0) || (count < self.last && self.step <= 0) {
            self.count = None;
            return None;
        }
        // None on overflow: emit this value, then end (avoids panic/wrap).
        self.count = count.checked_add(self.step);
        Some(Value::int(count, self.span))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Seq)
    }
}
