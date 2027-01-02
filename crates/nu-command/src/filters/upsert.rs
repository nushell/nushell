use std::borrow::Cow;

use nu_engine::{ClosureEval, ClosureEvalOnce, command_prelude::*};
use nu_protocol::{CellPathMutation, InsertPosition, ast::PathMember};

use super::utils::parse_column_position;

#[derive(Clone)]
pub struct Upsert;

impl Command for Upsert {
    fn name(&self) -> &str {
        "upsert"
    }

    fn signature(&self) -> Signature {
        Signature::build("upsert")
            .input_output_types(vec![
                (Type::record(), Type::record()),
                (Type::table(), Type::table()),
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Any)),
                ),
            ])
            .required(
                "field",
                SyntaxShape::CellPath,
                "The name of the column to update or insert.",
            )
            .required(
                "replacement value",
                SyntaxShape::Any,
                "The new value to give the cell(s), or a closure to create the value.",
            )
            .switch(
                "first",
                "Insert or move the column as the first column.",
                None,
            )
            .named(
                "before",
                SyntaxShape::String,
                "Insert or move the column before the specified column.",
                None,
            )
            .named(
                "after",
                SyntaxShape::String,
                "Insert or move the column after the specified column.",
                None,
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Update an existing column to have a new value, or insert a new column."
    }

    fn extra_description(&self) -> &str {
        "When updating or inserting a column, the closure will be run for each row, and the current row will be passed as the first argument. \
Referencing `$in` inside the closure will provide the value at the column for the current row or null if the column does not exist.

When updating a specific index, the closure will instead be run once. The first argument to the closure and the `$in` value will both be the current value at the index. \
If the command is inserting at the end of a list or table, then both of these values will be null.

Use `--first`, `--before`, or `--after` (mutually exclusive) to position the column; if the column already exists, it is moved to that position."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["add"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        upsert(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Update a record's value.",
                example: "{'name': 'nu', 'stars': 5} | upsert name 'Nushell'",
                result: Some(Value::test_record(record! {
                    "name" => Value::test_string("Nushell"),
                    "stars" => Value::test_int(5),
                })),
            },
            Example {
                description: "Insert a new entry into a record.",
                example: "{'name': 'nu', 'stars': 5} | upsert language 'Rust'",
                result: Some(Value::test_record(record! {
                    "name" =>     Value::test_string("nu"),
                    "stars" =>    Value::test_int(5),
                    "language" => Value::test_string("Rust"),
                })),
            },
            Example {
                description: "Insert a new entry at the beginning of a record.",
                example: "{'name': 'nu', 'stars': 5} | upsert id 1 --first",
                result: Some(Value::test_record(record! {
                    "id" => Value::test_int(1),
                    "name" => Value::test_string("nu"),
                    "stars" => Value::test_int(5),
                })),
            },
            Example {
                description: "Update and move an existing column before another column.",
                example: "[[name, stars]; ['nu', 5]] | upsert stars 10 --before name",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "stars" => Value::test_int(10),
                    "name" => Value::test_string("nu"),
                })])),
            },
            Example {
                description: "Insert a new column after an existing column.",
                example: "[[name, stars]; ['nu', 5]] | upsert lang 'Rust' --after name",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("nu"),
                    "lang" => Value::test_string("Rust"),
                    "stars" => Value::test_int(5),
                })])),
            },
            Example {
                description: "Update each row of a table.",
                example: "[[name lang]; [Nushell ''] [Reedline '']] | upsert lang 'Rust'",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "name" => Value::test_string("Nushell"),
                        "lang" => Value::test_string("Rust"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("Reedline"),
                        "lang" => Value::test_string("Rust"),
                    }),
                ])),
            },
            Example {
                description: "Insert a new column with values computed based off the other columns.",
                example: "[[foo]; [7] [8] [9]] | upsert bar {|row| $row.foo * 2 }",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "foo" => Value::test_int(7),
                        "bar" => Value::test_int(14),
                    }),
                    Value::test_record(record! {
                        "foo" => Value::test_int(8),
                        "bar" => Value::test_int(16),
                    }),
                    Value::test_record(record! {
                        "foo" => Value::test_int(9),
                        "bar" => Value::test_int(18),
                    }),
                ])),
            },
            Example {
                description: "Update null values in a column to a default value.",
                example: "[[foo]; [2] [null] [4]] | upsert foo { default 0 }",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "foo" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "foo" => Value::test_int(0),
                    }),
                    Value::test_record(record! {
                        "foo" => Value::test_int(4),
                    }),
                ])),
            },
            Example {
                description: "Upsert into a list, updating an existing value at an index.",
                example: "[1 2 3] | upsert 0 2",
                result: Some(Value::test_list(vec![
                    Value::test_int(2),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
            Example {
                description: "Upsert into a list, inserting a new value at the end.",
                example: "[1 2 3] | upsert 3 4",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                    Value::test_int(4),
                ])),
            },
            Example {
                description: "Upsert into a nested path, creating new values as needed.",
                example: "[{} {a: [{}]}] | upsert a.0.b \"value\"",
                result: Some(Value::test_list(vec![
                    Value::test_record(record!(
                        "a" => Value::test_record(record!(
                            "b" => Value::test_string("value"),
                        )),
                    )),
                    Value::test_record(record!(
                        "a" => Value::test_list(vec![Value::test_record(record!(
                        ))]),
                    )),
                ])),
            },
        ]
    }
}

fn upsert_recursive(
    engine_state: &EngineState,
    stack: &mut Stack,
    head_span: Span,
    replacement: Value,
    input: PipelineData,
    cell_paths: &[PathMember],
    action: CellPathMutation,
) -> Result<PipelineData, ShellError> {
    match input {
        PipelineData::Value(mut value, metadata) => {
            if let Value::Closure { val, .. } = replacement {
                upsert_single_value_by_closure(
                    &mut value,
                    ClosureEvalOnce::try_new(engine_state, stack, *val, head_span)?,
                    head_span,
                    cell_paths,
                    false,
                    &action,
                )?;
            } else {
                value.mutate_data_at_cell_path(cell_paths, replacement, &action)?;
            }
            Ok(value.into_pipeline_data_with_metadata(metadata))
        }
        PipelineData::ListStream(stream, metadata) => {
            if let Some((
                &PathMember::Int {
                    val,
                    span: path_span,
                    ..
                },
                path,
            )) = cell_paths.split_first()
            {
                if path.is_empty() && action.position().is_some() {
                    return Err(InsertPosition::reject_list_index(path_span));
                }

                let mut stream = stream.into_iter();
                let mut pre_elems = vec![];

                for idx in 0..val {
                    if let Some(v) = stream.next() {
                        pre_elems.push(v);
                    } else {
                        return Err(ShellError::InsertAfterNextFreeIndex {
                            available_idx: idx,
                            span: path_span,
                        });
                    }
                }

                let value = if path.is_empty() {
                    // Replacing an item that holds an error would lose the error.
                    let value = stream
                        .next()
                        .unwrap_or(Value::nothing(head_span))
                        .unwrap_error()?;
                    if let Value::Closure { val, .. } = replacement {
                        ClosureEvalOnce::try_new(engine_state, stack, *val, head_span)?
                            .run_with_value(value)?
                            .into_value(head_span)?
                    } else {
                        replacement
                    }
                } else {
                    // The loop above took `val` items, so a stream that ends here ends at the
                    // next free index: start a new container there, as lists of values do.
                    let mut value = stream.next().unwrap_or_else(|| match path.first() {
                        Some(PathMember::String { .. }) => Value::record(Record::new(), head_span),
                        _ => Value::list(vec![], head_span),
                    });
                    if let Value::Closure { val, .. } = replacement {
                        upsert_single_value_by_closure(
                            &mut value,
                            ClosureEvalOnce::try_new(engine_state, stack, *val, head_span)?,
                            head_span,
                            path,
                            true,
                            &action,
                        )?;
                    } else {
                        value.mutate_data_at_cell_path(path, replacement, &action)?;
                    }
                    value
                };

                pre_elems.push(value);

                Ok(pre_elems
                    .into_iter()
                    .chain(stream)
                    .into_pipeline_data_with_metadata(
                        head_span,
                        engine_state.signals().clone(),
                        metadata,
                    ))
            } else if let Some(new_cell_paths) = Value::try_put_int_path_member_on_top(cell_paths) {
                upsert_recursive(
                    engine_state,
                    stack,
                    head_span,
                    replacement,
                    PipelineData::ListStream(stream, metadata),
                    &new_cell_paths,
                    action,
                )
            } else if let Value::Closure { val, .. } = replacement {
                let mut closure = ClosureEval::try_new(engine_state, stack, *val, head_span)?;
                let cell_paths = cell_paths.to_vec();
                let stream = stream.map(move |mut value| {
                    let err = upsert_value_by_closure(
                        &mut value,
                        &mut closure,
                        head_span,
                        &cell_paths,
                        &action,
                    );

                    if let Err(e) = err {
                        Value::error(e, head_span)
                    } else {
                        value
                    }
                });

                Ok(PipelineData::list_stream(stream, metadata))
            } else {
                let cell_paths = cell_paths.to_vec();
                let stream = stream.map(move |mut value| {
                    if let Err(e) =
                        value.mutate_data_at_cell_path(&cell_paths, replacement.clone(), &action)
                    {
                        Value::error(e, head_span)
                    } else {
                        value
                    }
                });

                Ok(PipelineData::list_stream(stream, metadata))
            }
        }
        PipelineData::Empty => Err(ShellError::IncompatiblePathAccess {
            type_name: "empty pipeline".to_string(),
            span: head_span,
        }),
        PipelineData::ByteStream(stream, ..) => Err(ShellError::IncompatiblePathAccess {
            type_name: stream.type_().describe().into(),
            span: head_span,
        }),
    }
}

fn upsert(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    mut input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    let cell_path: CellPath = call.req(engine_state, stack, 0)?;
    let replacement: Value = call.req(engine_state, stack, 1)?;
    let position = parse_column_position(engine_state, stack, call)?;
    let action = CellPathMutation::Upsert { position };

    // Change one item of a list where it is instead of going through all of them. The stream below
    // adds new items and reports the error for an item that holds one.
    if let PipelineData::Value(Value::List { vals, .. }, ..) = &mut input
        && let Some((
            &PathMember::Int {
                val: index,
                span: path_span,
                ..
            },
            path,
        )) = cell_path.members.split_first()
        && vals.get(index).is_some_and(|item| !item.is_error())
    {
        if path.is_empty() && action.position().is_some() {
            return Err(InsertPosition::reject_list_index(path_span));
        }
        let item = &mut vals.to_mut()[index];
        if let Value::Closure { val, .. } = replacement {
            let closure = ClosureEvalOnce::try_new(engine_state, stack, *val, head)?;
            upsert_single_value_by_closure(item, closure, head, path, true, &action)?;
        } else {
            item.mutate_data_at_cell_path(path, replacement, &action)?;
        }
        return Ok(input);
    }

    let input = input.into_stream_or_original(engine_state);

    upsert_recursive(
        engine_state,
        stack,
        head,
        replacement,
        input,
        &cell_path.members,
        action,
    )
}

fn upsert_value_by_closure(
    value: &mut Value,
    closure: &mut ClosureEval,
    span: Span,
    cell_path: &[PathMember],
    action: &CellPathMutation,
) -> Result<(), ShellError> {
    let value_at_path = value.follow_cell_path(cell_path);

    let input = value_at_path
        .map(Cow::into_owned)
        .map(IntoPipelineData::into_pipeline_data)
        .unwrap_or(PipelineData::empty());

    let new_value = closure
        .add_arg(value.clone())?
        .run_with_input(input)?
        .into_value(span)?;

    value.mutate_data_at_cell_path(cell_path, new_value, action)
}

fn upsert_single_value_by_closure(
    value: &mut Value,
    closure: ClosureEvalOnce,
    span: Span,
    cell_path: &[PathMember],
    cell_value_as_arg: bool,
    action: &CellPathMutation,
) -> Result<(), ShellError> {
    let value_at_path = value.follow_cell_path(cell_path);

    // FIXME: this leads to inconsistent behaviors between
    // `{a: b} | upsert a {|x| print $x}` and
    // `[{a: b}] | upsert 0.a {|x| print $x}`
    let arg = if cell_value_as_arg {
        value_at_path
            .as_deref()
            .cloned()
            .unwrap_or(Value::nothing(span))
    } else {
        value.clone()
    };

    let input = value_at_path
        .map(Cow::into_owned)
        .map(IntoPipelineData::into_pipeline_data)
        .unwrap_or(PipelineData::empty());

    let new_value = closure
        .add_arg(arg)?
        .run_with_input(input)?
        .into_value(span)?;

    value.mutate_data_at_cell_path(cell_path, new_value, action)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Upsert)
    }
}
