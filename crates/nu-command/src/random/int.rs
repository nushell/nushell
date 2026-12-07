use nu_engine::command_prelude::*;
use nu_protocol::Range;
use rand::random_range;
use std::ops::Bound;

#[derive(Clone)]
pub struct RandomInt;

impl Command for RandomInt {
    fn name(&self) -> &str {
        "random int"
    }

    fn signature(&self) -> Signature {
        Signature::build("random int")
            .input_output_types(vec![(Type::Nothing, Type::Int)])
            .allow_variants_without_examples(true)
            .optional(
                "range",
                SyntaxShape::Range,
                "Range of potential values, inclusive of both start and end values.",
            )
            .category(Category::Random)
    }

    fn description(&self) -> &str {
        "Generate a random integer [min..max]."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["generate", "natural", "number"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        integer(engine_state, stack, call)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Generate a non-negative random integer.",
                example: "random int",
                result: None,
            },
            Example {
                description: "Generate a random integer between 0 (inclusive) and 500 (inclusive).",
                example: "random int ..500",
                result: None,
            },
            Example {
                description: "Generate a random integer greater than or equal to 100000.",
                example: "random int 100000..",
                result: None,
            },
            Example {
                description: "Generate a random integer between -10 (inclusive) and 10 (inclusive).",
                example: "random int (-10)..10",
                result: None,
            },
            Example {
                description: "Generate a random even integer between 0 and 10, one of the numbers `0..2..10` counts through.",
                example: "random int 0..2..10",
                result: None,
            },
        ]
    }
}

fn integer(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    let range: Option<Spanned<Range>> = call.opt(engine_state, stack, 0)?;

    match range {
        Some(range) => {
            let range_span = range.span;
            range.item.check_countable(range_span)?;
            match range.item {
                Range::IntRange(range) => {
                    let invalid_range = || ShellError::InvalidRange {
                        left_flank: range.start().to_string(),
                        right_flank: match range.end() {
                            Bound::Included(end) => end.to_string(),
                            Bound::Excluded(end) => format!("<{end}"),
                            Bound::Unbounded => "".into(),
                        },
                        span: range_span,
                    };

                    // The result is one of the numbers iterating the range gives, each as likely
                    // as the others: `0..2..10` picks an even number.
                    let count = range.item_count();
                    if count == 0 {
                        return Err(super::empty_range_error(range_span));
                    }
                    let value = range
                        .item(random_range(0..count))
                        .ok_or_else(invalid_range)?;

                    Ok(PipelineData::value(Value::int(value, span), None))
                }
                Range::FloatRange(_) => Err(ShellError::UnsupportedInput {
                    msg: "float range".into(),
                    input: "value originates from here".into(),
                    msg_span: call.head,
                    input_span: range.span,
                }),
            }
        }
        None => Ok(PipelineData::value(
            Value::int(random_range(0..=i64::MAX), span),
            None,
        )),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(RandomInt)
    }
}
