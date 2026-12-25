use indexmap::IndexMap;
use nu_engine::command_prelude::*;
use std::collections::HashMap;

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

    let has_non_record = values.iter().any(|v| !matches!(v, Value::Record { .. }));

    if has_non_record {
        if !ccw {
            values.reverse();
        }

        let mut old_column_names = Vec::new();
        let mut new_values = Vec::new();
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

        // we use this for building columns names, but for non-records we get an extra row so we remove it
        if old_column_names.is_empty() {
            total_rows -= 1;
        }

        let new_column_names = build_new_column_names(total_rows, col_given_names);
        let record =
            Record::from_raw_cols_vals(new_column_names, new_values, input_span, call.head)?;

        return Ok(
            Value::list(vec![Value::record(record, call.head)], call.head)
                .into_pipeline_data()
                .set_metadata(metadata),
        );
    }

    let records: Vec<Record> = values
        .into_iter()
        .map(Value::into_record)
        .collect::<Result<_, _>>()?;

    let new_column_names = build_new_column_names(total_rows, col_given_names);

    // Rows with the same columns line up by position, so only the first one needs hashing.
    let same_columns = records
        .windows(2)
        .all(|pair| pair[0].columns().eq(pair[1].columns()));

    let first_row_cols = records.first().map_or(0, |r| r.len());
    // Cells grouped by column in first-seen order; the counter disambiguates repeated names in one row.
    let mut columns: IndexMap<(String, usize), Vec<Value>> =
        IndexMap::with_capacity(first_row_cols);
    // Maps each column name to `(last_row, count)` so keys persist across rows without clearing or re-cloning.
    let mut seen: HashMap<String, (usize, usize)> = HashMap::with_capacity(first_row_cols);

    for (row, rec) in records.into_iter().enumerate() {
        engine_state.signals().check(&call.head)?;

        let cell_idx = if ccw { row + 1 } else { total_rows - 1 - row };
        if same_columns && row > 0 {
            for (cells, (_, cell)) in columns.values_mut().zip(rec) {
                cells[cell_idx] = cell;
            }
            continue;
        }
        for (name, cell) in rec {
            let nth = if let Some((seen_row, count)) = seen.get_mut(&name) {
                if *seen_row == row {
                    let current = *count;
                    *count += 1;
                    current
                } else {
                    *seen_row = row;
                    *count = 1;
                    0
                }
            } else {
                seen.insert(name.clone(), (row, 1));
                0
            };
            let cells = columns
                .entry((name, nth))
                .or_insert_with(|| vec![Value::nothing(call.head); total_rows + 1]);
            cells[cell_idx] = cell;
        }
    }

    if ccw {
        columns.reverse();
    }

    let name_idx = if ccw { 0 } else { total_rows };
    let mut final_values = Vec::with_capacity(columns.len());

    for ((name, _), mut cells) in columns {
        engine_state.signals().check(&call.head)?;

        cells[name_idx] = Value::string(name, call.head);

        let record =
            Record::from_raw_cols_vals(new_column_names.clone(), cells, input_span, call.head)?;

        final_values.push(Value::record(record, call.head));
    }

    Ok(Value::list(final_values, call.head)
        .into_pipeline_data()
        .set_metadata(metadata))
}

fn build_new_column_names(total_rows: usize, col_given_names: Vec<String>) -> Vec<String> {
    let mut new_column_names: Vec<String> = (0..(total_rows + 1))
        .map(|idx| format!("column{idx}"))
        .collect();
    for (col, given) in new_column_names.iter_mut().zip(col_given_names) {
        *col = given;
    }
    new_column_names
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::test_table;
    use nu_test_support::TestResultExt;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Rotate)
    }

    #[test]
    fn rotate_heterogeneous_records_does_not_panic() -> nu_test_support::Result {
        nu_test_support::test()
            .run("[{a: 1}, {}] | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [(), 1, "a"],
            ])?;

        nu_test_support::test()
            .run("[{}, {a: 1}] | rotate --ccw")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                ["a", (), 1],
            ])?;

        nu_test_support::test()
            .run("[{a: 1}, {b: 2}] | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [(), 1, "a"],
                [2, (), "b"],
            ])?;

        nu_test_support::test()
            .run("[{a: 1, b: 2}, {b: 3, a: 4}] | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [4, 1, "a"],
                [3, 2, "b"],
            ])?;

        nu_test_support::test()
            .run("[{}, {}] | rotate")
            .expect_value_eq(Value::test_list(vec![]))?;

        // Repeated column names in uniform records keep all rows by positional lookup.
        nu_test_support::test()
            .run("[[a b]; [1 2]] | rotate x x | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [2, 1, "x"],
                ["b", "a", "x"],
            ])?;

        // Repeated column names in heterogeneous rows preserve every value without dropping cells.
        nu_test_support::test()
            .run("[([[a b]; [1 2]] | rotate x x | first), {x: 5, y: 6}] | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [5, 1, "x"],
                [(), "a", "x"],
                [6, (), "y"],
            ])?;

        // Mixed record/non-record lists preserve the pre-existing single-record behavior.
        nu_test_support::test()
            .run("[{}, {a: 1, b: 2}, 3] | rotate")
            .expect_value_eq(test_table![
                ["column0", "column1", "column2"];
                [3, 1, 2],
            ])?;

        Ok(())
    }
}
