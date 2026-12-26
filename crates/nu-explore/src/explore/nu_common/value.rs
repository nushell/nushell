use super::NuSpan;
use anyhow::Result;
use nu_engine::get_columns;
use nu_protocol::{ByteStream, ListStream, PipelineData, PipelineMetadata, Record, Value, record};
use std::collections::HashMap;

pub fn collect_pipeline(input: PipelineData) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
    match input {
        PipelineData::Empty => Ok((vec![], vec![])),
        PipelineData::Value(value, ..) => collect_input(value),
        PipelineData::ListStream(stream, ..) => Ok(collect_list_stream(stream)),
        PipelineData::ByteStream(stream, metadata) => Ok(collect_byte_stream(stream, metadata)),
    }
}

fn collect_list_stream(stream: ListStream) -> (Vec<String>, Vec<Vec<Value>>) {
    let mut records = vec![];
    for item in stream {
        records.push(item);
    }

    let mut cols = get_columns(&records);
    let data = convert_records_to_dataset(&cols, records);

    // trying to deal with 'non-standard input'
    if cols.is_empty() && !data.is_empty() {
        let min_column_length = data.iter().map(|row| row.len()).min().unwrap_or(0);
        if min_column_length > 0 {
            cols = (0..min_column_length).map(|i| i.to_string()).collect();
        }
    }

    (cols, data)
}

fn collect_byte_stream(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
) -> (Vec<String>, Vec<Vec<Value>>) {
    let span = stream.span();

    let mut columns = vec![];
    let mut data = vec![];

    match stream.into_child() {
        Ok(child) => match child.wait_with_output() {
            Ok(output) => {
                let exit_code = output.exit_status.code();
                if let Some(stdout) = output.stdout {
                    columns.push(String::from("stdout"));
                    data.push(string_or_binary(stdout, span));
                }
                if let Some(stderr) = output.stderr {
                    columns.push(String::from("stderr"));
                    data.push(string_or_binary(stderr, span));
                }
                columns.push(String::from("exit_code"));
                data.push(Value::int(exit_code.into(), span));
            }
            Err(err) => {
                columns.push("".into());
                data.push(Value::error(err, span));
            }
        },
        Err(stream) => {
            let value = stream
                .into_value()
                .unwrap_or_else(|err| Value::error(err, span));

            columns.push("".into());
            data.push(value);
        }
    }

    if metadata.is_some() {
        let val = Value::record(record! { "data_source" => Value::string("ls", span) }, span);
        columns.push(String::from("metadata"));
        data.push(val);
    }
    (columns, vec![data])
}

fn string_or_binary(bytes: Vec<u8>, span: NuSpan) -> Value {
    match String::from_utf8(bytes) {
        Ok(str) => Value::string(str, span),
        Err(err) => Value::binary(err.into_bytes(), span),
    }
}

/// Turn a custom value into its base value, so callers can tell a record from a table.
pub fn base_value(value: Value) -> Result<Value> {
    let span = value.span();
    match value {
        Value::Custom { val, .. } => Ok(val.to_base_value(span)?),
        value => Ok(value),
    }
}

/// Like [`base_value`], for a value in a pipeline. Streams are left as they are.
pub fn base_pipeline(input: PipelineData) -> Result<PipelineData> {
    match input {
        PipelineData::Value(value, metadata) => {
            Ok(PipelineData::value(base_value(value)?, metadata))
        }
        input => Ok(input),
    }
}

/// Try to build column names and a table grid.
pub fn collect_input(value: Value) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
    let span = value.span();
    match value {
        Value::Record { val: record, .. } => {
            let (key, val): (_, Vec<Value>) = record.into_owned().into_iter().unzip();

            Ok((
                key,
                match val.is_empty() {
                    true => vec![],
                    false => vec![val],
                },
            ))
        }
        Value::List { vals, .. } => {
            let mut columns = get_columns(&vals);
            let data = convert_records_to_dataset(&columns, vals.into_owned());

            if columns.is_empty() && !data.is_empty() {
                columns = vec![String::from("")];
            }

            Ok((columns, data))
        }
        Value::String { val, .. } => {
            let lines = val
                .lines()
                .map(|line| Value::string(line, span))
                .map(|val| vec![val])
                .collect();

            Ok((vec![String::from("")], lines))
        }
        Value::Nothing { .. } => Ok((vec![], vec![])),
        Value::Custom { val, .. } => {
            let materialized = val.to_base_value(span)?;
            collect_input(materialized)
        }
        value => Ok((vec![String::from("")], vec![vec![value]])),
    }
}

fn convert_records_to_dataset(cols: &[String], records: Vec<Value>) -> Vec<Vec<Value>> {
    if !cols.is_empty() {
        create_table_for_record(cols, &records)
    } else if cols.is_empty() && records.is_empty() {
        vec![]
    } else if cols.len() == records.len() {
        vec![records]
    } else {
        // I am not sure whether it's good to return records as its length LIKELY
        // will not match columns, which makes no sense......
        //
        // BUT...
        // we can represent it as a list; which we do

        records.into_iter().map(|record| vec![record]).collect()
    }
}

fn create_table_for_record(headers: &[String], items: &[Value]) -> Vec<Vec<Value>> {
    let mut data = vec![Vec::new(); items.len()];

    for (i, item) in items.iter().enumerate() {
        let row = record_create_row(headers, item);
        data[i] = row;
    }

    data
}

/// Out-of-order records wider than this use a `HashMap`; narrower ones use `Record::get`.
const HASH_THRESHOLD: usize = 32;

/// Looks up each of `headers` in `record`: by position when the record's columns are
/// exactly `headers`, otherwise by name. A repeated key gives its last value, like `Record::get`.
pub fn record_cells<'a>(
    headers: &'a [String],
    record: &'a Record,
) -> impl Iterator<Item = Option<&'a Value>> + 'a {
    let in_order = record.columns().eq(headers);
    let by_name: Option<HashMap<&str, &Value>> = (!in_order && record.len() > HASH_THRESHOLD)
        .then(|| record.iter().map(|(k, v)| (k.as_str(), v)).collect());
    headers
        .iter()
        .enumerate()
        .map(move |(i, col)| match &by_name {
            _ if in_order => record.get_index(i).map(|(_, v)| v),
            Some(map) => map.get(col.as_str()).copied(),
            None => record.get(col),
        })
}

/// Converts one record row to values aligned with deduplicated table `headers`.
fn record_create_row(headers: &[String], item: &Value) -> Vec<Value> {
    // `get_columns` returns no headers if any row isn't a record.
    let Value::Record { val, .. } = item else {
        return vec![Value::default(); headers.len()];
    };

    record_cells(headers, val)
        .map(|cell| cell.cloned().unwrap_or_else(unknown_error_value))
        .collect()
}

pub fn create_map(value: &Value) -> Option<HashMap<String, Value>> {
    Some(
        value
            .as_record()
            .ok()?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

fn unknown_error_value() -> Value {
    Value::string(String::from("❎"), NuSpan::unknown())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_cells_wide_reordered_keeps_last_duplicate_key_and_missing_cells() {
        let headers: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
        let mut rec = Record::with_capacity(41);
        rec.push("c1", Value::test_int(100));
        for (i, c) in headers.iter().enumerate().skip(2).rev() {
            rec.push(c.clone(), Value::test_int(i as i64 * 10));
        }
        rec.push("c1", Value::test_int(999));

        let cells: Vec<Option<&Value>> = record_cells(&headers, &rec).collect();
        assert_eq!(cells[0], None);
        assert_eq!(cells[1], Some(&Value::test_int(999)));
        assert_eq!(cells[2], Some(&Value::test_int(20)));
        assert_eq!(cells[39], Some(&Value::test_int(390)));
    }
}
