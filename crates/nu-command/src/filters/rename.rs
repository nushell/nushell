use indexmap::IndexMap;
use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::engine::Closure;
use std::collections::HashSet;

#[derive(Clone)]
pub struct Rename;

impl Command for Rename {
    fn name(&self) -> &str {
        "rename"
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::Nothing
    }

    fn signature(&self) -> Signature {
        Signature::build("rename")
            .follows(Follows::Rename)
            .input_output_types(vec![
                (Type::record(), Type::record()),
                (Type::table(), Type::table()),
            ])
            .param(
                Flag::new("column")
                    .short('c')
                    .arg(SyntaxShape::record())
                    .desc("Column name to be changed.")
                    .completion(Completion::Builtin(BuiltinCompletion::Column)),
            )
            .switch(
                "optional",
                "With --column, skip missing columns in each record.",
                Some('o'),
            )
            .named(
                "block",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "A closure to apply changes on each column.",
                Some('b'),
            )
            .rest(
                "rest",
                SyntaxShape::String,
                "The new names for the columns.",
            )
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Creates a new table with columns renamed."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        rename(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Rename a column.",
                example: "[[a, b]; [1, 2]] | rename my_column",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "my_column" => Value::test_int(1),
                    "b" =>         Value::test_int(2),
                })])),
            },
            Example {
                description: "Rename many columns.",
                example: "[[a, b, c]; [1, 2, 3]] | rename eggs ham bacon",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "eggs" =>  Value::test_int(1),
                    "ham" =>   Value::test_int(2),
                    "bacon" => Value::test_int(3),
                })])),
            },
            Example {
                description: "Rename a specific column.",
                example: "[[a, b, c]; [1, 2, 3]] | rename --column { a: ham }",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ham" => Value::test_int(1),
                    "b" =>   Value::test_int(2),
                    "c" =>   Value::test_int(3),
                })])),
            },
            Example {
                description: "Rename a column only in rows where it exists.",
                example: "[{a: 1} {a: 2 b: 3}] | rename --column {b: c} --optional",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! { "a" => Value::test_int(1) }),
                    Value::test_record(
                        record! { "a" => Value::test_int(2), "c" => Value::test_int(3) },
                    ),
                ])),
            },
            Example {
                description: "Rename the fields of a record.",
                example: "{a: 1 b: 2} | rename x y",
                result: Some(Value::test_record(record! {
                    "x" => Value::test_int(1),
                    "y" => Value::test_int(2),
                })),
            },
            Example {
                description: "Rename fields based on a given closure.",
                example: "{abc: 1, bbc: 2} | rename --block {str replace --all 'b' 'z'}",
                result: Some(Value::test_record(record! {
                    "azc" => Value::test_int(1),
                    "zzc" => Value::test_int(2),
                })),
            },
        ]
    }
}

fn rename(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    mut input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    let columns: Vec<String> = call.rest(engine_state, stack, 0)?;
    let optional = call.has_flag(engine_state, stack, "optional")?;
    let specified_column: Option<Record> = call.get_flag(engine_state, stack, "column")?;
    // convert from Record to HashMap for easily query.
    let specified_column: Option<IndexMap<String, String>> = match specified_column {
        Some(query) => {
            let mut columns = IndexMap::new();
            for (col, val) in query {
                let val_span = val.span();
                match val {
                    Value::String { val, .. } => {
                        columns.insert(col, val);
                    }
                    _ => {
                        return Err(ShellError::TypeMismatch {
                            err_message: "new column name must be a string".to_owned(),
                            span: val_span,
                        });
                    }
                }
            }
            if columns.is_empty() {
                return Err(ShellError::TypeMismatch {
                    err_message: "The column info cannot be empty".to_owned(),
                    span: call.head,
                });
            }
            Some(columns)
        }
        None => None,
    };
    let closure: Option<Closure> = call.get_flag(engine_state, stack, "block")?;

    let mut closure = closure
        .map(|closure| ClosureEval::try_new(engine_state, stack, closure, call.head))
        .transpose()?;

    // Use the table's zero-based row indices even when all rows share a source span.
    let mut next_row = (!optional
        && specified_column.is_some()
        && closure.is_none()
        && matches!(
            input,
            PipelineData::ListStream(..) | PipelineData::Value(Value::List { .. }, _)
        ))
    .then_some(0usize);

    let metadata = input.take_metadata();
    input
        .map(
            move |item| {
                let row = next_row;
                if let Some(next) = &mut next_row {
                    *next += 1;
                }
                let span = item.span();
                match item {
                    Value::Record { val: record, .. } => {
                        let record = if let Some(closure) = &mut closure {
                            record
                                .into_owned()
                                .into_iter()
                                .map(|(col, val)| {
                                    let col = Value::string(col, span);
                                    let data = closure.run_with_value(col)?;
                                    let col = data.collect_string_strict(span)?.0;
                                    Ok((col, val))
                                })
                                .collect::<Result<Record, _>>()
                        } else {
                            match &specified_column {
                                Some(columns) => {
                                    let missing = if !optional
                                        && record
                                            .columns()
                                            .filter(|col| columns.contains_key(*col))
                                            .count()
                                            < columns.len()
                                    {
                                        columns.keys().find(|col| !record.contains(*col))
                                    } else {
                                        None
                                    };
                                    if let Some(missing) = missing {
                                        Err(ShellError::UnsupportedInput {
                                            msg: format!("cannot rename column '{missing}'"),
                                            input: match row {
                                                Some(row) => {
                                                    format!(
                                                        "row {row} is missing column '{missing}'"
                                                    )
                                                }
                                                None => {
                                                    format!(
                                                        "this record is missing column '{missing}'"
                                                    )
                                                }
                                            },
                                            msg_span: head,
                                            input_span: span,
                                        })
                                    } else {
                                        Ok(record
                                            .into_owned()
                                            .into_iter()
                                            .map(|(col, val)| {
                                                let col = columns.get(&col).cloned().unwrap_or(col);
                                                (col, val)
                                            })
                                            .collect::<Record>())
                                    }
                                }
                                None => Ok(record
                                    .into_owned()
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, (col, val))| {
                                        (columns.get(i).cloned().unwrap_or(col), val)
                                    })
                                    .collect()),
                            }
                        };

                        match record.and_then(|record| {
                            ensure_unique_columns(&record, span)?;
                            Ok(record)
                        }) {
                            Ok(record) => Value::record(record, span),
                            Err(err) => Value::error(err, span),
                        }
                    }
                    // Propagate errors by explicitly matching them before the final case.
                    Value::Error { .. } => item,
                    other => Value::error(
                        ShellError::OnlySupportsThisInputType {
                            exp_input_type: "record".into(),
                            wrong_type: other.get_type().to_string(),
                            dst_span: head,
                            src_span: other.span(),
                        },
                        head,
                    ),
                }
            },
            engine_state.signals(),
        )
        .map(|data| data.set_metadata(metadata))
}

/// Reject a rename whose result would use the same column name twice
fn ensure_unique_columns(record: &Record, span: Span) -> Result<(), ShellError> {
    let mut seen = HashSet::with_capacity(record.len());
    for column in record.columns() {
        if !seen.insert(column) {
            return Err(ShellError::ColumnDefinedTwice {
                col_name: column.clone(),
                second_use: span,
                first_use: span,
                help: None,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_test_support::TestResultExt;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Rename)
    }

    #[test]
    fn test_duplicate_column_name_as_input() -> nu_test_support::Result {
        nu_test_support::test()
            .run("[[a b]; [6 7]] | rename x x")
            .expect_error_code_eq("nu::shell::column_defined_twice")
    }

    #[test]
    fn test_duplicate_column_name_after_eval() -> nu_test_support::Result {
        nu_test_support::test()
            .run("[[a x]; [6 7]] | rename x")
            .expect_error_code_eq("nu::shell::column_defined_twice")
    }
}
