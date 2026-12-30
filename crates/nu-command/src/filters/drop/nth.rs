use nu_engine::command_prelude::*;
use nu_protocol::{IntRange, PipelineIterator, Range, SliceWindow};

#[derive(Clone)]
pub struct DropNth;

impl Command for DropNth {
    fn name(&self) -> &str {
        "drop nth"
    }

    fn signature(&self) -> Signature {
        Signature::build("drop nth")
            .follows(Follows::Input)
            .input_output_types(vec![
                (Type::Range, Type::list(Type::Number)),
                (Type::list(Type::Any), Type::list(Type::Any)),
            ])
            .allow_variants_without_examples(true)
            // Typed, so a range with a negative start like `-2..` is an argument and not a flag.
            .rest(
                "rest",
                SyntaxShape::OneOf(vec![SyntaxShape::Int, SyntaxShape::Range]),
                "The row numbers or ranges to drop.",
            )
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Drop the selected rows."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["delete", "remove", "index"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[sam,sarah,2,3,4,5] | drop nth 0 1 2",
                description: "Drop the first, second, and third row",
                result: Some(Value::list(
                    vec![Value::test_int(3), Value::test_int(4), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 0 1 2",
                description: "Drop the first, second, and third row",
                result: Some(Value::list(
                    vec![Value::test_int(3), Value::test_int(4), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 0 2 4",
                description: "Drop rows 0 2 4",
                result: Some(Value::list(
                    vec![Value::test_int(1), Value::test_int(3), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 2 0 4",
                description: "Drop rows 2 0 4",
                result: Some(Value::list(
                    vec![Value::test_int(1), Value::test_int(3), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Drop range rows from second to fourth",
                example: "[first second third fourth fifth] | drop nth (1..3)",
                result: Some(Value::list(
                    vec![Value::test_string("first"), Value::test_string("fifth")],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 1..",
                description: "Drop all rows except first row",
                result: Some(Value::list(vec![Value::test_int(0)], Span::test_data())),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 3..",
                description: "Drop rows 3,4,5",
                result: Some(Value::list(
                    vec![Value::test_int(0), Value::test_int(1), Value::test_int(2)],
                    Span::test_data(),
                )),
            },
            Example {
                example: "[0,1,2,3,4,5] | drop nth 1..-2",
                description: "Drop every row but the first and the last. A negative end counts back from the end, as in `slice`.",
                result: Some(Value::list(
                    vec![Value::test_int(0), Value::test_int(5)],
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
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let args: Vec<Value> = call.rest(engine_state, stack, 0)?;
        if args.is_empty() {
            return Ok(input);
        }
        let metadata = input.take_metadata();

        let (rows, ranges, cutoff) = get_rows_to_drop(&args, head)?;

        // A negative end counts back from the end of the input, as it does in `slice`, so it
        // takes the input's length. Without one, a range selects the same rows from any input.
        let (input, len) = if ranges.iter().any(IntRange::is_relative) {
            let rows: Vec<Value> = input.into_iter().collect();
            let len = rows.len();
            (
                rows.into_pipeline_data(head, engine_state.signals().clone()),
                len,
            )
        } else {
            (input, usize::MAX)
        };
        let windows = ranges.iter().map(|range| range.slice_window(len)).collect();

        let input = if let Some(cutoff) = cutoff {
            input
                .into_iter()
                .take(cutoff)
                .into_pipeline_data(head, engine_state.signals().clone())
        } else {
            input
        };

        Ok(DropNthIterator {
            input: input.into_iter(),
            rows,
            windows,
            current: 0,
        }
        .into_pipeline_data_with_metadata(head, engine_state.signals().clone(), metadata))
    }
}

/// The rows to drop: the listed ones, sorted, the ranges that select more, as `slice` reads a
/// range, and a cutoff: a range like `3..` drops every row from 3 on, so the input can stop there.
type RowsToDrop = (Vec<usize>, Vec<IntRange>, Option<usize>);

fn get_rows_to_drop(args: &[Value], head: Span) -> Result<RowsToDrop, ShellError> {
    let mut rows = Vec::new();
    let mut ranges = Vec::new();
    let mut cutoff: Option<usize> = None;

    for value in args {
        if let Ok(i) = value.as_int() {
            if i < 0 {
                return Err(ShellError::UnsupportedInput {
                    msg: "drop nth accepts only positive ints".into(),
                    input: "value originates from here".into(),
                    msg_span: head,
                    input_span: value.span(),
                });
            }
            rows.push(i as usize);
        } else if let Ok(range) = value.as_range() {
            match range {
                Range::IntRange(range) => {
                    if range.is_unbounded() && range.step() == 1 && !range.is_relative() {
                        let start = range.start() as usize;
                        cutoff = Some(cutoff.map_or(start, |cutoff| cutoff.min(start)));
                    } else {
                        // A row goes when a slice with the range would take it, so `0..2..6`
                        // drops rows 0, 2, 4 and 6, and `1..-2` all but the first and last.
                        ranges.push(range);
                    }
                }
                Range::FloatRange(_) => {
                    return Err(ShellError::UnsupportedInput {
                        msg: "float range not supported".into(),
                        input: "value originates from here".into(),
                        msg_span: head,
                        input_span: value.span(),
                    });
                }
            }
        } else {
            return Err(ShellError::TypeMismatch {
                err_message: "Expected int or range".into(),
                span: value.span(),
            });
        }
    }

    rows.sort_unstable();
    rows.dedup();

    Ok((rows, ranges, cutoff))
}

struct DropNthIterator {
    input: PipelineIterator,
    rows: Vec<usize>,
    windows: Vec<SliceWindow>,
    current: usize,
}

impl Iterator for DropNthIterator {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let value = self.input.next()?;
            let index = self.current;
            self.current += 1;
            let dropped = self.rows.binary_search(&index).is_ok()
                || self.windows.iter().any(|window| window.contains(index));
            // A dropped row that holds an error is kept, so that the error isn't lost.
            if !dropped || value.is_error() {
                return Some(value);
            }
        }
    }
}

#[cfg(test)]
mod test {
    use nu_test_support::prelude::*;

    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DropNth)
    }

    #[test]
    fn drop_nth_without_args_preserves_metadata() -> nu_test_support::Result {
        nu_test_support::test()
            .run("[[a b]; [1 2]] | metadata set --content-type 'text/csv' | drop nth | metadata | get content_type")
            .expect_value_eq("text/csv")
    }
}
