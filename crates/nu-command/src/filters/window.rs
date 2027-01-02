use super::utils::{list_or_error, regrouped_metadata, take_error};
use nu_engine::command_prelude::*;
use nu_protocol::ListStream;
use std::num::NonZeroUsize;

#[derive(Clone)]
pub struct Window;

impl Command for Window {
    fn name(&self) -> &str {
        "window"
    }

    fn signature(&self) -> Signature {
        Signature::build("window")
            .input_output_types(vec![(
                Type::list(Type::Any),
                Type::list(Type::list(Type::Any)),
            )])
            .required("window_size", SyntaxShape::Int, "The size of each window.")
            .named(
                "stride",
                SyntaxShape::Int,
                "The number of rows to slide over between windows.",
                Some('s'),
            )
            .switch(
                "remainder",
                "Yield last chunks even if they have fewer elements than size.",
                Some('r'),
            )
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Creates a sliding window of `window_size` that slide by n rows/elements across input."
    }

    fn extra_description(&self) -> &str {
        "This command will error if `window_size` or `stride` are negative or zero."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[1 2 3 4] | window 2",
                description: "A sliding window of two elements.",
                result: Some(Value::test_list(vec![
                    Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
                    Value::test_list(vec![Value::test_int(2), Value::test_int(3)]),
                    Value::test_list(vec![Value::test_int(3), Value::test_int(4)]),
                ])),
            },
            Example {
                example: "[1, 2, 3, 4, 5, 6, 7, 8] | window 2 --stride 3",
                description: "A sliding window of two elements, with a stride of 3.",
                result: Some(Value::test_list(vec![
                    Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
                    Value::test_list(vec![Value::test_int(4), Value::test_int(5)]),
                    Value::test_list(vec![Value::test_int(7), Value::test_int(8)]),
                ])),
            },
            Example {
                example: "[1, 2, 3, 4, 5] | window 3 --stride 3 --remainder",
                description: "A sliding window of equal stride that includes remainder. Equivalent to chunking.",
                result: Some(Value::test_list(vec![
                    Value::test_list(vec![
                        Value::test_int(1),
                        Value::test_int(2),
                        Value::test_int(3),
                    ]),
                    Value::test_list(vec![Value::test_int(4), Value::test_int(5)]),
                ])),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let fix_call_span = |err: ShellError| match err {
            ShellError::IncorrectValue { msg, val_span, .. } => ShellError::IncorrectValue {
                msg,
                val_span,
                call_span: call.head,
            },
            _ => err,
        };

        let size: NonZeroUsize = call.req(engine_state, stack, 0).map_err(fix_call_span)?;
        let stride: NonZeroUsize = call
            .get_flag(engine_state, stack, "stride")
            .map_err(fix_call_span)?
            .unwrap_or(NonZeroUsize::MIN);
        let remainder = call.has_flag(engine_state, stack, "remainder")?;

        if remainder && size == stride {
            super::chunks::chunks(engine_state, input, size, head, false)
        } else {
            let collected = matches!(input, PipelineData::Value(..));
            let input = input.into_stream_or_original(engine_state);
            if stride >= size {
                match input {
                    PipelineData::Value(Value::List { vals, .. }, metadata) => {
                        let chunks = WindowGapIter::new(vals, size, stride, remainder, head);
                        let stream = ListStream::new(chunks, head, engine_state.signals().clone());
                        Ok(PipelineData::list_stream(
                            stream,
                            regrouped_metadata(metadata, collected),
                        ))
                    }
                    PipelineData::ListStream(stream, metadata) => {
                        let stream = stream
                            .modify(|iter| WindowGapIter::new(iter, size, stride, remainder, head));
                        Ok(PipelineData::list_stream(
                            stream,
                            regrouped_metadata(metadata, collected),
                        ))
                    }
                    input => Err(input.unsupported_input_error("list", head)),
                }
            } else {
                match input {
                    PipelineData::Value(Value::List { vals, .. }, metadata) => {
                        let chunks = WindowOverlapIter::new(vals, size, stride, remainder, head);
                        let stream = ListStream::new(chunks, head, engine_state.signals().clone());
                        Ok(PipelineData::list_stream(
                            stream,
                            regrouped_metadata(metadata, collected),
                        ))
                    }
                    PipelineData::ListStream(stream, metadata) => {
                        let stream = stream.modify(|iter| {
                            WindowOverlapIter::new(iter, size, stride, remainder, head)
                        });
                        Ok(PipelineData::list_stream(
                            stream,
                            regrouped_metadata(metadata, collected),
                        ))
                    }
                    input => Err(input.unsupported_input_error("list", head)),
                }
            }
        }
    }
}

struct WindowOverlapIter<I: Iterator<Item = Value>> {
    iter: I,
    window: Vec<Value>,
    // The window size lives here and not in `window.capacity()`, because `window` is not
    // allocated up front: the size is user supplied and can be far larger than the input.
    size: usize,
    stride: usize,
    remainder: bool,
    span: Span,
}

impl<I: Iterator<Item = Value>> WindowOverlapIter<I> {
    fn new(
        iter: impl IntoIterator<IntoIter = I>,
        size: NonZeroUsize,
        stride: NonZeroUsize,
        remainder: bool,
        span: Span,
    ) -> Self {
        Self {
            iter: iter.into_iter(),
            // Don't reserve `size`: it comes from the user and can be much larger than the input.
            window: Vec::new(),
            size: size.into(),
            stride: stride.into(),
            remainder,
            span,
        }
    }
}

impl<I: Iterator<Item = Value>> Iterator for WindowOverlapIter<I> {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        let len = if self.window.is_empty() {
            self.size
        } else {
            self.stride
        };

        let kept = self.window.len();
        self.window.extend((&mut self.iter).take(len));

        if self.window.len() == self.size || (self.remainder && !self.window.is_empty()) {
            let mut next = Vec::with_capacity(self.window.len());
            next.extend(self.window.iter().skip(self.stride).cloned());
            let window = std::mem::replace(&mut self.window, next);
            Some(list_or_error(window, self.span))
        } else {
            // Too few items are left for a window, but the new ones have been read, so an error
            // still counts. The items kept from the last window have already been reported.
            let mut new_items = self.window.split_off(kept);
            self.window.clear();
            take_error(&mut new_items)
        }
    }
}

struct WindowGapIter<I: Iterator<Item = Value>> {
    iter: I,
    size: usize,
    skip: usize,
    /// How many items are left to skip before the next window.
    gap: usize,
    remainder: bool,
    span: Span,
}

impl<I: Iterator<Item = Value>> WindowGapIter<I> {
    fn new(
        iter: impl IntoIterator<IntoIter = I>,
        size: NonZeroUsize,
        stride: NonZeroUsize,
        remainder: bool,
        span: Span,
    ) -> Self {
        let size = size.into();
        Self {
            iter: iter.into_iter(),
            size,
            skip: stride.get() - size,
            gap: 0,
            remainder,
            span,
        }
    }
}

impl<I: Iterator<Item = Value>> Iterator for WindowGapIter<I> {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        // An error in the gap comes out on its own, so it doesn't take a place in the next window.
        while self.gap > 0 {
            self.gap -= 1;
            let value = self.iter.next()?;
            if value.is_error() {
                return Some(value);
            }
        }

        // `self.size` is user supplied and can be far larger than the input, so don't reserve it.
        // `Take` passes the size hint of the input through, so `collect` allocates once.
        let mut window: Vec<_> = (&mut self.iter).take(self.size).collect();

        self.gap = self.skip;

        if window.len() == self.size || (self.remainder && !window.is_empty()) {
            Some(list_or_error(window, self.span))
        } else {
            // Too few items are left for a window, but they've been read, so an error still counts.
            take_error(&mut window)
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Window)
    }
}
