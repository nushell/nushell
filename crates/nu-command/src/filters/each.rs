use super::utils::wrap_error_with_input;
use nu_engine::{ClosureEval, ClosureEvalOnce, command_prelude::*};
#[cfg(feature = "os")]
use nu_protocol::process::check_exit_status_future;
use nu_protocol::{PipelineExecutionData, engine::Closure};

#[derive(Clone)]
pub struct Each;

impl Command for Each {
    fn name(&self) -> &str {
        "each"
    }

    fn description(&self) -> &str {
        "Run a closure on each row of the input list, creating a new list with the results."
    }

    fn extra_description(&self) -> &str {
        r#"Since tables are lists of records, passing a table into 'each' will iterate over each 
record, not necessarily each cell within it.

Avoid passing single records to this command. Since a record is a one-row structure, 
'each' will only run once, behaving similar to 'do'. To iterate over a record's values, 
use 'items' or try converting it to a table with 'transpose' first.

By default, for each input there is a single output value. If the closure returns a 
stream rather than value, the stream is collected completely, and the resulting value 
becomes one of the items in `each`'s output.

To receive items from those streams without waiting for the whole stream to be
collected, `each --flatten` can be used. Instead of waiting for the stream to be 
collected before returning the result as a single item, `each --flatten` will return 
each item as soon as they are received.

This "flattens" the output, turning an output that would otherwise be a list of lists 
like `list<list<string>>` into a flat list like `list<string>`.

String or byte streams, empty pipelines, null values, ranges, and some custom values
can also be used as inputs to 'each'. A stream of bytes or strings (usually from 
external commands) will be treated as though it was a list of chunks of the stream, 
where the size of the chunks are determined arbitrarily. Empty pipelines and null 
values are both returned unchanged from 'each' without calling the provided closure. 
Ranges and custom values which can be iterated will be treated as lists of the values 
they represent."#
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["for", "loop", "iterate", "map"]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("each")
            .input_output_types(vec![
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Any)),
                ),
                (Type::table(), Type::List(Box::new(Type::Any))),
                (Type::Any, Type::Any),
            ])
            .required(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "The closure to run.",
            )
            .switch("keep-empty", "Keep empty result cells.", Some('k'))
            .switch(
                "flatten",
                "Combine outputs into a single stream instead of collecting them to separate values.",
                Some('f'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[1 2 3] | each {|e| 2 * $e }",
                description: "Multiplies elements in the list.",
                result: Some(Value::test_list(vec![
                    Value::test_int(2),
                    Value::test_int(4),
                    Value::test_int(6),
                ])),
            },
            Example {
                example: "{major:2, minor:1, patch:4} | values | each {|| into string }",
                description: "Produce a list of values in the record, converted to string.",
                result: Some(Value::test_list(vec![
                    Value::test_string("2"),
                    Value::test_string("1"),
                    Value::test_string("4"),
                ])),
            },
            Example {
                example: r#"[1 2 3 2] | each {|e| if $e == 2 { "two" } }"#,
                description: "'null' items will be dropped from the result list. It has the same effect as 'filter_map' in other languages.",
                result: Some(Value::test_list(vec![
                    Value::test_string("two"),
                    Value::test_string("two"),
                ])),
            },
            Example {
                example: r#"[1 2 3] | enumerate | each {|e| if $e.item == 2 { $"found 2 at ($e.index)!"} }"#,
                description: "Iterate over each element, producing a list showing indexes of any 2s.",
                result: Some(Value::test_list(vec![Value::test_string("found 2 at 1!")])),
            },
            Example {
                example: r#"[1 2 3] | enumerate | each {|{$index, $item}| $"($index): ($item)" }"#,
                description: "Take each row apart with a pattern in the closure's parameter.",
                result: Some(Value::test_list(vec![
                    Value::test_string("0: 1"),
                    Value::test_string("1: 2"),
                    Value::test_string("2: 3"),
                ])),
            },
            Example {
                example: r#"[1 2 3] | each --keep-empty {|e| if $e == 2 { "found 2!"} }"#,
                description: "Iterate over each element, keeping null results.",
                result: Some(Value::test_list(vec![
                    Value::nothing(Span::test_data()),
                    Value::test_string("found 2!"),
                    Value::nothing(Span::test_data()),
                ])),
            },
            Example {
                example: r#"$env.name? | each { $"hello ($in)" } | default "bye""#,
                description: "Return \"hello $name\" for each name in the list of names $env.name, \
                or return \"bye\" if $env.name does not exist.",
                result: None,
            },
            Example {
                description: "Scan through multiple files without pause.",
                example: "\
                    ls *.txt \
                    | each --flatten {|f| open $f.name | lines } \
                    | find -i 'note: ' \
                    | str join \"\\n\"\
                    ",
                result: None,
            },
            Example {
                description: "Print chunks of data from an external command as soon as \
                they become available.",
                example: "\
                ^$nu.current-exe -c 'print hello; sleep 0.5sec; print world' \
                | each { print $in } | ignore\
                ",
                result: None,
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
        self.run_with_exit_status(engine_state, stack, call, input)
            .map(|p| p.body)
    }

    fn run_with_exit_status(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        let head = call.head;
        let closure: Closure = call.req(engine_state, stack, 0)?;
        let keep_empty = call.has_flag(engine_state, stack, "keep-empty")?;
        let flatten = call.has_flag(engine_state, stack, "flatten")?;

        // The closure makes new values, which nobody searched.
        if let Some(metadata) = input.metadata_mut() {
            metadata.clear_search_highlight();
        }

        let mut result = match input {
            PipelineData::Empty | PipelineData::Value(Value::Nothing { .. }, ..) => {
                return Ok(input.into());
            }
            PipelineData::Value(Value::Custom { ref val, .. }, ..)
                if val.type_name() == "matrix" =>
            {
                return Err(ShellError::Generic(
                    nu_protocol::shell_error::generic::GenericError::new(
                        "Unsupported type",
                        "Use `matrix map` for element-wise operations or `matrix reduce` to fold values.",
                        call.head,
                    ),
                ));
            }
            PipelineData::Value(Value::Range { .. }, ..)
            | PipelineData::Value(Value::List { .. }, ..)
            | PipelineData::ListStream(..) => {
                let metadata = input.take_metadata();
                let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;

                let out = if flatten {
                    input
                        .into_iter()
                        .flat_map(move |value| each_flat_map(Ok(value), &mut closure, head))
                        .into_pipeline_data(head, engine_state.signals().clone())
                } else {
                    input
                        .into_iter()
                        .map(move |value| {
                            each_map(value, &mut closure, head)
                                .unwrap_or_else(|error| Value::error(error, head))
                        })
                        .into_pipeline_data(head, engine_state.signals().clone())
                };
                Ok(out.set_metadata(metadata).into())
            }
            // Handle iterable custom values (like SQLiteQueryBuilder)
            PipelineData::Value(Value::Custom { ref val, .. }, ..)
                if val.is_iterable() && val.type_name() != "matrix" =>
            {
                let metadata = input.take_metadata();
                let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;

                let out = if flatten {
                    input
                        .into_iter()
                        .flat_map(move |value| each_flat_map(Ok(value), &mut closure, head))
                        .into_pipeline_data(head, engine_state.signals().clone())
                } else {
                    input
                        .into_iter()
                        .map(move |value| {
                            each_map(value, &mut closure, head)
                                .unwrap_or_else(|error| Value::error(error, head))
                        })
                        .into_pipeline_data(head, engine_state.signals().clone())
                };
                Ok(out.set_metadata(metadata).into())
            }
            PipelineData::ByteStream(stream, metadata) => {
                let Some(chunks) = stream.chunks() else {
                    return Ok(PipelineExecutionData::empty());
                };

                let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;
                let out = if flatten {
                    chunks
                        .flat_map(move |result| each_flat_map(result, &mut closure, head))
                        .into_pipeline_data(head, engine_state.signals().clone())
                } else {
                    chunks
                        .map(move |result| {
                            result
                                .and_then(|value| each_map(value, &mut closure, head))
                                .unwrap_or_else(|error| Value::error(error, head))
                        })
                        .into_pipeline_data(head, engine_state.signals().clone())
                };
                Ok(out.set_metadata(metadata).into())
            }
            PipelineData::Value(Value::Custom { ref val, .. }, ..)
                if val.type_name() == "matrix" =>
            {
                return Err(ShellError::Generic(
                    nu_protocol::shell_error::generic::GenericError::new(
                        "Unsupported type",
                        "Use `matrix map` for element-wise operations.",
                        call.head,
                    ),
                ));
            }
            // This match allows non-iterables to be accepted,
            // which is currently considered undesirable (Nov 2022).
            PipelineData::Value(value, metadata) => {
                ClosureEvalOnce::try_new(engine_state, stack, closure, head)?
                    .run_with_value_with_metadata_and_exit_status(value, metadata)
            }
        }?;

        if !keep_empty {
            result.body = result
                .body
                .filter(|v| !v.is_nothing(), engine_state.signals())?;
        }
        Ok(result)
    }
}

#[inline]
fn each_map(value: Value, closure: &mut ClosureEval, head: Span) -> Result<Value, ShellError> {
    let span = value.span();
    let is_error = value.is_error();
    closure
        .run_with_value(value)
        .and_then(|pipeline_data| pipeline_data.into_value(head))
        .map_err(|error| wrap_error_with_input(error, is_error, span))
}

/// Run the closure and iterate over its output. If an external produces that output and fails, its
/// error is the last item.
fn each_flat_map(
    value: Result<Value, ShellError>,
    closure: &mut ClosureEval,
    head: Span,
) -> impl Iterator<Item = Value> + use<> {
    let output = value
        .and_then(|value| closure.run_with_value(value))
        .unwrap_or_else(|error| Value::error(error, head).into_pipeline_data());

    #[cfg(feature = "os")]
    {
        let PipelineExecutionData { body, exit, .. } = output.into();
        // Read the output before waiting for the exit status. An external that fills a pipe
        // nobody reads never exits.
        let error = std::iter::once_with(|| check_exit_status_future(exit).err()).flatten();
        body.into_iter()
            .chain(error.map(move |error| Value::error(error, head)))
    }
    #[cfg(not(feature = "os"))]
    output.into_iter()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Each)
    }
}
