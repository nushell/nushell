use crate::formats::dedupe_headers;
use nu_engine::command_prelude::*;
use nu_protocol::{Config, shell_error::generic::GenericError};
use std::collections::HashMap;

#[derive(Clone)]
pub struct Headers;

impl Command for Headers {
    fn name(&self) -> &str {
        "headers"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::table(), Type::table())])
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Use the first row of the table as column names."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Sets the column names for a table created by `split column`",
                example: r#""a b c|1 2 3" | split row "|" | split column " " | headers"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "a" => Value::test_string("1"),
                    "b" => Value::test_string("2"),
                    "c" => Value::test_string("3"),
                })])),
            },
            Example {
                description: "Columns which don't have data in their first row are removed",
                example: r#""a b c|1 2 3|1 2 3 4" | split row "|" | split column " " | headers"#,
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" => Value::test_string("1"),
                        "b" => Value::test_string("2"),
                        "c" => Value::test_string("3"),
                    }),
                    Value::test_record(record! {
                        "a" => Value::test_string("1"),
                        "b" => Value::test_string("2"),
                        "c" => Value::test_string("3"),
                    }),
                ])),
            },
            Example {
                description: "Repeated names are renamed with a numeric suffix",
                example: "[[a b c]; [x x x] [1 2 3]] | headers",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "x" => Value::test_int(1),
                    "x_1" => Value::test_int(2),
                    "x_2" => Value::test_int(3),
                })])),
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
        let mut input = input.into_stream_or_original(engine_state);
        let config = &stack.get_config(engine_state);
        let metadata = input.take_metadata();
        let span = input.span().unwrap_or(call.head);
        let value = input.into_value(span)?;
        let Value::List { vals: table, .. } = value else {
            return Err(ShellError::TypeMismatch {
                err_message: "not a table".to_string(),
                span,
            });
        };

        let (old_headers, new_headers) = extract_headers(&table, span, config)?;
        let value = replace_headers(table.into_owned(), span, &old_headers, &new_headers)?;

        Ok(value.into_pipeline_data_with_metadata(metadata))
    }
}

fn extract_headers(
    table: &[Value],
    span: Span,
    config: &Config,
) -> Result<(Vec<String>, Vec<String>), ShellError> {
    let record = table
        .first()
        .ok_or_else(|| {
            ShellError::Generic(GenericError::new(
                "Found empty list",
                "unable to extract headers",
                span,
            ))
        })?
        .as_record()?;

    let new_headers = record
        .values()
        .enumerate()
        .map(|(idx, value)| make_header_string(config, idx, value))
        .collect::<Result<Vec<_>, _>>()?;
    // Repeated names would make a record with duplicate columns, so give them
    // a `_N` suffix. This runs once for the header row, not per row.
    let new_headers = dedupe_headers(new_headers);

    let old_headers = record.columns().cloned().collect();

    Ok((old_headers, new_headers))
}

fn make_header_string(config: &Config, idx: usize, value: &Value) -> Result<String, ShellError> {
    match value {
        Value::Nothing { .. }
        | Value::String { .. }
        | Value::Bool { .. }
        | Value::Float { .. }
        | Value::Int { .. } => {
            let col = value.to_expanded_string("", config);
            Ok(match col.is_empty() {
                true => format!("column{idx}"),
                false => col,
            })
        }
        _ => Err(ShellError::TypeMismatch {
            err_message: "needs compatible type: Null, String, Bool, Float, Int".to_string(),
            span: value.span(),
        }),
    }
}

fn replace_headers(
    rows: Vec<Value>,
    span: Span,
    old_headers: &[String],
    new_headers: &[String],
) -> Result<Value, ShellError> {
    let mut header_map: HashMap<&str, &str> = HashMap::with_capacity(old_headers.len());
    for (old, new) in old_headers.iter().zip(new_headers.iter()) {
        header_map.entry(old.as_str()).or_insert(new.as_str());
    }

    rows.into_iter()
        .skip(1)
        .map(|value| {
            let span = value.span();
            if let Value::Record { val: record, .. } = value {
                Ok(Value::record(
                    record
                        .into_owned()
                        .into_iter()
                        .enumerate()
                        .filter_map(|(idx, (col, val))| {
                            // Rows usually keep the header row's column order,
                            // so try the same position before hashing.
                            let new_col = match (old_headers.get(idx), new_headers.get(idx)) {
                                (Some(old), Some(new)) if *old == col => new.as_str(),
                                _ => header_map.get(col.as_str()).copied()?,
                            };
                            Some((new_col.to_owned(), val))
                        })
                        .collect(),
                    span,
                ))
            } else {
                Err(ShellError::CantConvert {
                    to_type: "record".into(),
                    from_type: value.get_type().to_string(),
                    span,
                    help: None,
                })
            }
        })
        .collect::<Result<_, _>>()
        .map(|rows| Value::list(rows, span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Headers)
    }
}
