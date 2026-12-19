use nu_engine::{command_prelude::*, get_columns};

#[derive(Clone)]
pub struct Rotate;

impl Command for Rotate {
    fn name(&self) -> &str {
        "rotate"
    }

    fn signature(&self) -> Signature {
        Signature::build("rotate")
            .input_output_types(vec![
                (Type::record(), Type::table()),
                (Type::table(), Type::table()),
                (Type::list(Type::Any), Type::table()),
                (Type::String, Type::table()),
            ])
            .switch("ccw", "Rotate counter clockwise.", None)
            .rest(
                "rest",
                SyntaxShape::String,
                "The names to give columns once rotated.",
            )
            .category(Category::Filters)
            .allow_variants_without_examples(true)
    }

    fn description(&self) -> &str {
        "Rotates a table or record clockwise (default) or counter-clockwise (use --ccw flag)."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Rotate a record clockwise, producing a table (like `transpose` but with column order reversed)",
                example: "{a:1, b:2} | rotate",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_int(1),
                        "column1" => Value::test_string("a"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_int(2),
                        "column1" => Value::test_string("b"),
                    }),
                ])),
            },
            Example {
                description: "Rotate 2x3 table clockwise",
                example: "[[a b]; [1 2] [3 4] [5 6]] | rotate",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_int(5),
                        "column1" => Value::test_int(3),
                        "column2" => Value::test_int(1),
                        "column3" => Value::test_string("a"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_int(6),
                        "column1" => Value::test_int(4),
                        "column2" => Value::test_int(2),
                        "column3" => Value::test_string("b"),
                    }),
                ])),
            },
            Example {
                description: "Rotate table clockwise and change columns names",
                example: "[[a b]; [1 2]] | rotate col_a col_b",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "col_a" => Value::test_int(1),
                        "col_b" => Value::test_string("a"),
                    }),
                    Value::test_record(record! {
                        "col_a" => Value::test_int(2),
                        "col_b" => Value::test_string("b"),
                    }),
                ])),
            },
            Example {
                description: "Rotate table counter clockwise",
                example: "[[a b]; [1 2]] | rotate --ccw",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("b"),
                        "column1" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_int(1),
                    }),
                ])),
            },
            Example {
                description: "Rotate table counter-clockwise",
                example: "[[a b]; [1 2] [3 4] [5 6]] | rotate --ccw",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("b"),
                        "column1" => Value::test_int(2),
                        "column2" => Value::test_int(4),
                        "column3" => Value::test_int(6),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_int(1),
                        "column2" => Value::test_int(3),
                        "column3" => Value::test_int(5),
                    }),
                ])),
            },
            Example {
                description: "Rotate table counter-clockwise and change columns names",
                example: "[[a b]; [1 2]] | rotate --ccw col_a col_b",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "col_a" => Value::test_string("b"),
                        "col_b" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "col_a" => Value::test_string("a"),
                        "col_b" => Value::test_int(1),
                    }),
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
        rotate(engine_state, stack, call, input)
    }
}

pub fn rotate(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    mut input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let metadata = input.take_metadata();
    let col_given_names: Vec<String> = call.rest(engine_state, stack, 0)?;
    let input_span = input.span().unwrap_or(call.head);
    let mut values = input.into_iter().collect_values()?;
    let mut total_rows = values.len();
    let ccw: bool = call.has_flag(engine_state, stack, "ccw")?;

    if values.is_empty() {
        return Err(ShellError::UnsupportedInput {
            msg: "list input is empty".to_string(),
            input: "value originates from here".into(),
            msg_span: call.head,
            input_span,
        });
    }

    // Collect merged column names in original row order before reversing for clockwise rotation.
    let mut old_column_names = get_columns(&values);

    let has_non_record = values.iter().any(|v| !matches!(v, Value::Record { .. }));

    if !ccw {
        values.reverse();
    }

    let mut records = Vec::new();
    let mut new_values = Vec::new();
    if has_non_record {
        for val in values {
            let span = val.span();
            match val {
                Value::Record { val: record, .. } => {
                    old_column_names = record.columns().cloned().collect();
                    new_values.extend(record.into_owned().into_iter().map(|(_, v)| v));
                }
                Value::List { vals, .. } => {
                    new_values.extend(vals);
                }
                Value::String { val, .. } => {
                    new_values.push(Value::string(val, span));
                }
                x => {
                    new_values.push(x);
                }
            }
        }
    } else {
        records.reserve(values.len());
        for val in values {
            if let Value::Record { val: record, .. } = val {
                records.push(record.into_owned());
            }
        }
    }

    // Rows with the same columns line up by position, preserving repeated column names and O(1) cell lookup.
    let same_columns = !has_non_record
        && records
            .windows(2)
            .all(|pair| pair[0].columns().eq(pair[1].columns()));
    if same_columns && let Some(first) = records.first() {
        old_column_names = first.columns().cloned().collect();
    }

    let total_columns = old_column_names.len();

    // we use this for building columns names, but for non-records we get an extra row so we remove it
    if total_columns == 0 {
        total_rows -= 1;
    }

    // holder for the new column names, particularly if none are provided by the user we create names as column0, column1, etc.
    let mut new_column_names = {
        let mut res = vec![];
        for idx in 0..(total_rows + 1) {
            res.push(format!("column{idx}"));
        }
        res
    };

    // we got new names for columns from the input, so we need to swap those we already made
    if !col_given_names.is_empty() {
        for (idx, val) in col_given_names.into_iter().enumerate() {
            if idx > new_column_names.len() - 1 {
                break;
            }
            new_column_names[idx] = val;
        }
    }

    if has_non_record {
        let record =
            Record::from_raw_cols_vals(new_column_names, new_values, input_span, call.head)?;

        return Ok(
            Value::list(vec![Value::record(record, call.head)], call.head)
                .into_pipeline_data()
                .set_metadata(metadata),
        );
    }

    // holder for the new records
    let mut final_values = vec![];

    // the number of initial columns will be our number of rows, so we iterate through that to get the new number of rows that we need to make
    // for counter clockwise, we're iterating from right to left and have a pair of (index, column name)
    let columns_iter: Vec<(usize, &String)> = if ccw {
        old_column_names.iter().enumerate().rev().collect()
    } else {
        // as we're rotating clockwise, we're iterating from left to right and have a pair of (index, column name)
        old_column_names.iter().enumerate().collect()
    };

    for (idx, col_name) in columns_iter {
        // when rotating counter clockwise, the old column names become the first column's values
        let mut res = Vec::with_capacity(records.len() + 1);
        if ccw {
            res.push(Value::string(col_name, call.head));
        }

        for rec in &records {
            let cell = if same_columns {
                rec.get_index(idx).map(|(_, val)| val)
            } else {
                rec.get(col_name)
            };
            res.push(cell.cloned().unwrap_or_else(|| Value::nothing(call.head)));
        }

        // when rotating clockwise, the old column names become the last column's values
        if !ccw {
            res.push(Value::string(col_name, call.head));
        }

        let record =
            Record::from_raw_cols_vals(new_column_names.clone(), res, input_span, call.head)?;

        final_values.push(Value::record(record, call.head))
    }

    Ok(Value::list(final_values, call.head)
        .into_pipeline_data()
        .set_metadata(metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_test_support::TestResultExt;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Rotate)
    }

    #[test]
    fn rotate_heterogeneous_records_does_not_panic() -> nu_test_support::Result {
        nu_test_support::test()
            .run("[{a: 1}, {}] | rotate")
            .expect_value_eq(Value::test_list(vec![Value::test_record(record! {
                "column0" => Value::test_nothing(),
                "column1" => Value::test_int(1),
                "column2" => Value::test_string("a"),
            })]))?;

        nu_test_support::test()
            .run("[{}, {a: 1}] | rotate --ccw")
            .expect_value_eq(Value::test_list(vec![Value::test_record(record! {
                "column0" => Value::test_string("a"),
                "column1" => Value::test_nothing(),
                "column2" => Value::test_int(1),
            })]))?;

        nu_test_support::test()
            .run("[{a: 1}, {b: 2}] | rotate")
            .expect_value_eq(Value::test_list(vec![
                Value::test_record(record! {
                    "column0" => Value::test_nothing(),
                    "column1" => Value::test_int(1),
                    "column2" => Value::test_string("a"),
                }),
                Value::test_record(record! {
                    "column0" => Value::test_int(2),
                    "column1" => Value::test_nothing(),
                    "column2" => Value::test_string("b"),
                }),
            ]))?;

        nu_test_support::test()
            .run("[{a: 1, b: 2}, {b: 3, a: 4}] | rotate")
            .expect_value_eq(Value::test_list(vec![
                Value::test_record(record! {
                    "column0" => Value::test_int(4),
                    "column1" => Value::test_int(1),
                    "column2" => Value::test_string("a"),
                }),
                Value::test_record(record! {
                    "column0" => Value::test_int(3),
                    "column1" => Value::test_int(2),
                    "column2" => Value::test_string("b"),
                }),
            ]))?;

        nu_test_support::test()
            .run("[{}, {}] | rotate")
            .expect_value_eq(Value::test_list(vec![]))?;

        // Repeated column names in uniform records keep all rows by positional lookup.
        nu_test_support::test()
            .run("[[a b]; [1 2]] | rotate x x | rotate")
            .expect_value_eq(Value::test_list(vec![
                Value::test_record(record! {
                    "column0" => Value::test_int(2),
                    "column1" => Value::test_int(1),
                    "column2" => Value::test_string("x"),
                }),
                Value::test_record(record! {
                    "column0" => Value::test_string("b"),
                    "column1" => Value::test_string("a"),
                    "column2" => Value::test_string("x"),
                }),
            ]))?;

        // Mixed record/non-record lists preserve the pre-existing single-record behavior.
        nu_test_support::test()
            .run("[{}, {a: 1, b: 2}, 3] | rotate")
            .expect_value_eq(Value::test_list(vec![Value::test_record(record! {
                "column0" => Value::test_int(3),
                "column1" => Value::test_int(1),
                "column2" => Value::test_int(2),
            })]))?;

        nu_test_support::test()
            .run("[{a: 1, b: 2}, {}, 3] | rotate --ccw")
            .expect_value_eq(Value::test_list(vec![Value::test_record(record! {
                "column0" => Value::test_int(1),
                "column1" => Value::test_int(2),
                "column2" => Value::test_int(3),
            })]))?;

        Ok(())
    }
}
