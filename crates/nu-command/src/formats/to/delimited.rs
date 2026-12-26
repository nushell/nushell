use csv::WriterBuilder;
use nu_cmd_base::formats::to::delimited::merge_descriptors;
use nu_protocol::{
    ByteStream, ByteStreamType, Config, PipelineData, ShellError, Signals, Span, Spanned, Value,
    shell_error::generic::GenericError, shell_error::io::IoError,
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    iter,
    sync::Arc,
};

fn make_csv_error(error: csv::Error, format_name: &str, head: Span) -> ShellError {
    if let csv::ErrorKind::Io(error) = error.kind() {
        IoError::new(error, head, None).into()
    } else {
        ShellError::Generic(GenericError::new(
            format!("Failed to generate {format_name} data"),
            error.to_string(),
            head,
        ))
    }
}

/// The text of one cell. Strings are borrowed, so most cells cost no allocation.
fn to_string_tagged_value<'a>(
    v: &'a Value,
    config: &Config,
    format_name: &'static str,
) -> Result<Cow<'a, str>, ShellError> {
    match &v {
        Value::String { val, .. } => Ok(Cow::Borrowed(val)),
        Value::Bool { .. }
        | Value::Int { .. }
        | Value::Duration { .. }
        | Value::Binary { .. }
        | Value::Custom { .. }
        | Value::Filesize { .. }
        | Value::CellPath { .. }
        | Value::Float { .. }
        | Value::Date { .. } => Ok(Cow::Owned(v.to_expanded_string(", ", config))),
        Value::Nothing { .. } => Ok(Cow::Borrowed("")),
        // Propagate existing errors
        Value::Error { error, .. } => Err(*error.clone()),
        _ => Err(make_cant_convert_error(v, format_name)),
    }
}

fn make_unsupported_input_error(
    r#type: impl std::fmt::Display,
    head: Span,
    span: Span,
) -> ShellError {
    ShellError::UnsupportedInput {
        msg: "expected table or record".to_string(),
        input: format!("input type: {type}"),
        msg_span: head,
        input_span: span,
    }
}

fn make_cant_convert_error(value: &Value, format_name: &'static str) -> ShellError {
    ShellError::CantConvert {
        to_type: "string".into(),
        from_type: value.get_type().to_string(),
        span: value.span(),
        help: Some(format!(
            "only simple values are supported for {format_name} output"
        )),
    }
}

fn make_schema_drift_error(format_name: &str, new_column: &str, head: Span) -> ShellError {
    let command_name = format_name.to_ascii_lowercase();

    ShellError::Generic(
        GenericError::new(
            format!(
                "streamed {command_name} schema changed: new column '{new_column}' appeared after output started"
            ),
            format!(
                "{format_name} output started with a specific set of columns, but a later row contains an unexpected column."
            ),
            head,
        )
        .with_help(format!(
            "use `to {command_name} --columns [...]` or `collect` before `to {command_name}`"
        )),
    )
}

pub struct ToDelimitedDataArgs {
    pub noheaders: bool,
    pub separator: Spanned<char>,
    pub quote: Spanned<char>,
    pub escape: Option<Spanned<char>>,
    pub columns: Option<Vec<String>>,
    pub format_name: &'static str,
    pub input: PipelineData,
    pub head: Span,
    pub content_type: Option<String>,
}

/// Parses a flag's `Value` as a single character, producing an error that names the flag
/// (rather than `Value::as_char`'s hardcoded "separator") when the value isn't one character.
pub(crate) fn parse_single_char_flag(
    value: Value,
    flag_name: &str,
) -> Result<Spanned<char>, ShellError> {
    let span = value.span();
    match value.as_char() {
        Ok(item) => Ok(Spanned { item, span }),
        Err(ShellError::MissingParameter { span, .. }) => Err(ShellError::MissingParameter {
            param_name: format!("single character {flag_name}"),
            span,
        }),
        Err(err) => Err(err),
    }
}

/// Validates that a flag's character is ASCII and converts it to the byte the `csv` crate wants,
/// pointing any error at the flag's own value instead of the command's head.
pub(crate) fn ascii_char_flag(
    value: Spanned<char>,
    flag_name: &str,
    head: Span,
) -> Result<u8, ShellError> {
    if value.item.is_ascii() {
        Ok(value.item as u8)
    } else {
        Err(ShellError::IncorrectValue {
            msg: format!("{flag_name} must be an ASCII character"),
            val_span: value.span,
            call_span: head,
        })
    }
}

/// Doubles every occurrence of the escape byte already present in `field`, so that
/// `WriterBuilder::escape` (which only ever rewrites the quote byte, never a pre-existing
/// escape byte) round-trips through the matching `from`/`ReaderBuilder::escape` reader.
fn escape_delimited_field(field: &str, escape: Option<u8>) -> Cow<'_, str> {
    if let Some(escape) = escape {
        let escape_char = escape as char;
        if field.contains(escape_char) {
            let doubled = format!("{escape_char}{escape_char}");
            return Cow::Owned(field.replace(escape_char, &doubled));
        }
    }
    Cow::Borrowed(field)
}

/// Helper function to extract column names from a Value
fn extract_columns(value: &Value) -> Result<Vec<String>, ShellError> {
    match value {
        Value::Record { val, .. } => Ok(val.columns().cloned().collect()),
        Value::List { vals, .. } => Ok(merge_descriptors(vals)),
        Value::Error { error, .. } => Err(*error.clone()),
        other => Err(make_unsupported_input_error(
            other.get_type(),
            other.span(),
            other.span(),
        )),
    }
}

fn current_stream_columns<'a>(
    explicit_columns: bool,
    columns: &'a [String],
    detected_columns: Option<&'a [String]>,
    format_name: &'static str,
    head: Span,
) -> Result<&'a [String], ShellError> {
    if explicit_columns {
        Ok(columns)
    } else {
        detected_columns.ok_or_else(|| {
            ShellError::Generic(GenericError::new(
                format!("failed to initialize streamed {format_name} columns"),
                "the input stream ended before Nushell could determine its schema".to_string(),
                head,
            ))
        })
    }
}

/// Helper function to write a single row to CSV.
///
/// Every cell is converted before the first one is written, so a cell that can't be converted
/// leaves no partial row behind in the writer's buffer.
fn write_csv_row(
    wtr: &mut csv::Writer<&mut Vec<u8>>,
    record: &nu_protocol::Record,
    columns: &[String],
    config: &Config,
    format_name: &'static str,
    head: Span,
    escape: Option<u8>,
) -> Result<(), ShellError> {
    // Rows that list the table's columns in the same order are read by position. Other rows are
    // searched per column, through a map once they are wide enough for hashing to beat a scan.
    // Both take the last of a repeated key, like `Record::get`.
    let in_order = record.columns().eq(columns);
    let by_name: Option<HashMap<&str, &Value>> = (!in_order && record.len() > 32)
        .then(|| record.iter().map(|(k, v)| (k.as_str(), v)).collect());
    let mut fields = Vec::with_capacity(columns.len());
    for (i, column) in columns.iter().enumerate() {
        let value = match &by_name {
            _ if in_order => record.get_index(i).map(|(_, v)| v),
            Some(map) => map.get(column.as_str()).copied(),
            None => record.get(column),
        };
        fields.push(match value {
            Some(v) => to_string_tagged_value(v, config, format_name)?,
            None => Cow::Borrowed(""),
        });
    }
    for field in &fields {
        wtr.write_field(escape_delimited_field(field, escape).as_bytes())
            .map_err(|err| make_csv_error(err, format_name, head))?;
    }
    wtr.write_record(iter::empty::<String>())
        .map_err(|err| make_csv_error(err, format_name, head))?;
    Ok(())
}

/// Writes a header row, escaping column names the same way data fields are escaped, since a
/// column name can contain the escape character too.
fn write_csv_header(
    wtr: &mut csv::Writer<&mut Vec<u8>>,
    columns: &[String],
    escape: Option<u8>,
    format_name: &'static str,
    head: Span,
) -> Result<(), ShellError> {
    wtr.write_record(
        columns
            .iter()
            .map(|c| escape_delimited_field(c, escape).into_owned()),
    )
    .map_err(|err| make_csv_error(err, format_name, head))
}

pub fn to_delimited_data(
    ToDelimitedDataArgs {
        noheaders,
        separator,
        quote,
        escape,
        columns,
        format_name,
        mut input,
        head,
        content_type,
    }: ToDelimitedDataArgs,
    config: Arc<Config>,
) -> Result<PipelineData, ShellError> {
    let span = input.span().unwrap_or(head);
    let metadata = Some(
        input
            .take_metadata()
            .unwrap_or_default()
            .with_content_type(content_type),
    );

    let separator_span = separator.span;
    let separator = ascii_char_flag(separator, "separator", head)?;
    let quote_span = quote.span;
    let quote = ascii_char_flag(quote, "quote", head)?;
    let escape_span = escape.as_ref().map(|e| e.span);
    let escape = escape
        .map(|e| ascii_char_flag(e, "escape", head))
        .transpose()?;

    if quote == separator {
        return Err(ShellError::IncompatibleParameters {
            left_message: "separator".into(),
            left_span: separator_span,
            right_message: "quote".into(),
            right_span: quote_span,
        });
    }
    if escape == Some(separator)
        && let Some(escape_span) = escape_span
    {
        return Err(ShellError::IncompatibleParameters {
            left_message: "separator".into(),
            left_span: separator_span,
            right_message: "escape".into(),
            right_span: escape_span,
        });
    }

    let mut builder = WriterBuilder::new();
    builder.delimiter(separator).quote(quote);
    if let Some(escape) = escape {
        // The escape character only has an effect once double_quote (the default
        // doubled-quote escaping) is turned off.
        builder.double_quote(false).escape(escape);
    }
    // csv-core already writes `escape, quote` for every quote byte, so an escape byte that is
    // also the quote byte must not be doubled a second time by escape_delimited_field.
    let escape = escape.filter(|&e| e != quote);

    // Check to ensure the input is likely one of our supported types first. We can't check a stream
    // without consuming it though
    match input {
        PipelineData::Value(Value::List { .. } | Value::Record { .. }, _) => (),
        PipelineData::Value(Value::Error { error, .. }, _) => return Err(*error),
        PipelineData::Value(other, _) => {
            return Err(make_unsupported_input_error(other.get_type(), head, span));
        }
        PipelineData::ByteStream(..) => {
            return Err(make_unsupported_input_error("byte stream", head, span));
        }
        PipelineData::ListStream(..) => (),
        PipelineData::Empty => (),
    }

    // When the input is already materialized (Value::List or Value::Record), we can inspect all
    // rows upfront to compute the union of all columns via merge_descriptors. This preserves the
    // existing behavior where heterogeneous tables get all columns filled in.
    if let PipelineData::Value(ref value @ (Value::List { .. } | Value::Record { .. }), _) = input {
        let columns = match columns {
            Some(cols) => cols,
            None => extract_columns(value)?,
        };
        let mut iter = input.into_iter();
        let mut header_written = noheaders; // If noheaders is true, consider it already written
        // A row that fails after other rows of its chunk were written, reported on the next call.
        let mut pending_error = None;

        let stream = ByteStream::from_fn(
            head,
            Signals::empty(),
            ByteStreamType::String,
            move |buffer| {
                if let Some(err) = pending_error.take() {
                    return Err(err);
                }
                let mut wtr = builder.from_writer(buffer);

                // Write header once if not already written
                if !header_written {
                    write_csv_header(&mut wtr, &columns, escape, format_name, head)?;
                    header_written = true;
                }

                // The rows are already in memory, so keep writing until the csv writer's own
                // buffer spills into `buffer`. A chunk per row would cost a write (a syscall in
                // `save`) per row.
                let mut wrote_row = false;
                for row in iter.by_ref() {
                    let written = match row {
                        Value::Error { error, .. } => Err(*error),
                        row => row.into_record().and_then(|record| {
                            write_csv_row(
                                &mut wtr,
                                &record,
                                &columns,
                                &config,
                                format_name,
                                head,
                                escape,
                            )
                        }),
                    };
                    match written {
                        Ok(()) => wrote_row = true,
                        // Hand out the rows before it first, as when each row was its own chunk.
                        Err(err) if wrote_row => {
                            pending_error = Some(err);
                            break;
                        }
                        Err(err) => return Err(err),
                    }
                    if !wtr.get_ref().is_empty() {
                        break;
                    }
                }
                Ok(wrote_row)
            },
        );
        return Ok(PipelineData::byte_stream(stream, metadata));
    }

    // For streaming input (ListStream), we cannot look ahead to compute the column union.
    // Instead, columns are either provided explicitly via --columns or detected from the first
    // row. Subsequent rows with new columns produce a schema drift error.
    let explicit_columns = columns.is_some();
    let columns = columns.unwrap_or_default();

    let mut iter = input.into_iter();
    let mut detected_columns: Option<Vec<String>> = None;
    let mut detected_column_set: Option<HashSet<String>> = None;
    let mut first_row_processed = false;
    let mut header_written = noheaders;

    let stream = ByteStream::from_fn(
        head,
        Signals::empty(),
        ByteStreamType::String,
        move |buffer| {
            let mut wtr = builder.from_writer(buffer);

            if explicit_columns && !header_written {
                write_csv_header(&mut wtr, &columns, escape, format_name, head)?;
                header_written = true;
            }

            if !first_row_processed {
                match iter.next() {
                    Some(row) => {
                        if let Value::Error { error, .. } = &row {
                            return Err(*error.clone());
                        }

                        // Detect columns from first row if not explicitly provided
                        if !explicit_columns && detected_columns.is_none() {
                            let cols = extract_columns(&row)?;
                            if cols.len() > 16 {
                                detected_column_set = Some(cols.iter().cloned().collect());
                            }
                            detected_columns = Some(cols);
                        }

                        let cols = current_stream_columns(
                            explicit_columns,
                            &columns,
                            detected_columns.as_deref(),
                            format_name,
                            head,
                        )?;

                        if !header_written {
                            write_csv_header(&mut wtr, cols, escape, format_name, head)?;
                            header_written = true;
                        }

                        let record = row.into_record()?;
                        write_csv_row(&mut wtr, &record, cols, &config, format_name, head, escape)?;

                        first_row_processed = true;
                        Ok(true)
                    }
                    None => Ok(false),
                }
            } else {
                match iter.next() {
                    Some(row) => {
                        if let Value::Error { error, .. } = &row {
                            return Err(*error.clone());
                        }

                        let cols = current_stream_columns(
                            explicit_columns,
                            &columns,
                            detected_columns.as_deref(),
                            format_name,
                            head,
                        )?;

                        let record = row.into_record()?;

                        // Schema drift detection: error on new columns in streaming mode
                        // without explicit columns. Missing columns are intentionally allowed
                        // and filled with empty strings by write_csv_row, matching the
                        // explicit-columns behavior.
                        if !explicit_columns {
                            let drift_col = match &detected_column_set {
                                Some(set) => {
                                    record.columns().find(|col| !set.contains(col.as_str()))
                                }
                                None => record
                                    .columns()
                                    .find(|col| !cols.iter().any(|c| c.as_str() == *col)),
                            };
                            if let Some(col) = drift_col {
                                return Err(make_schema_drift_error(format_name, col, head));
                            }
                        }

                        write_csv_row(&mut wtr, &record, cols, &config, format_name, head, escape)?;

                        Ok(true)
                    }
                    None => Ok(false),
                }
            }
        },
    );

    Ok(PipelineData::byte_stream(stream, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{Record, shell_error::bridge::ShellErrorBridge};
    use std::io::Read;

    fn to_csv(rows: Vec<Value>) -> nu_protocol::ByteStream {
        let span = Span::test_data();
        let args = ToDelimitedDataArgs {
            noheaders: false,
            separator: Spanned { item: ',', span },
            quote: Spanned { item: '"', span },
            escape: None,
            columns: None,
            format_name: "CSV",
            input: PipelineData::value(Value::test_list(rows), None),
            head: span,
            content_type: None,
        };
        match to_delimited_data(args, Arc::new(Config::default())) {
            Ok(PipelineData::ByteStream(stream, ..)) => stream,
            _ => panic!("to csv makes a byte stream"),
        }
    }

    fn row(i: i64) -> Value {
        let mut record = Record::new();
        record.push("a", Value::test_int(i));
        record.push("b", Value::test_string("some text to fill the chunks"));
        Value::test_record(record)
    }

    #[test]
    fn rows_before_a_bad_row_are_still_written() {
        // Enough rows for several chunks, so the bad row lands in a later one.
        let good: Vec<Value> = (0..2000).map(row).collect();
        let mut bad = Record::new();
        bad.push("a", Value::test_list(vec![Value::test_int(1)]));
        let mut rows = good.clone();
        rows.push(Value::test_record(bad));

        let mut expected = String::new();
        to_csv(good)
            .reader()
            .expect("has a reader")
            .read_to_string(&mut expected)
            .expect("good rows write");

        let mut written = Vec::new();
        let err = to_csv(rows)
            .reader()
            .expect("has a reader")
            .read_to_end(&mut written)
            .expect_err("the bad row fails");
        assert_eq!(String::from_utf8_lossy(&written), expected);
        assert!(matches!(
            ShellErrorBridge::try_from(err),
            Ok(ShellErrorBridge(ShellError::CantConvert { .. }))
        ));
    }

    #[test]
    fn wide_schema_drift_is_detected() {
        let span = Span::test_data();
        let to_csv_stream = |rows: Vec<Value>| {
            let args = ToDelimitedDataArgs {
                noheaders: false,
                separator: Spanned { item: ',', span },
                quote: Spanned { item: '"', span },
                escape: None,
                columns: None,
                format_name: "CSV",
                input: PipelineData::list_stream(
                    nu_protocol::ListStream::new(rows.into_iter(), span, Signals::empty()),
                    None,
                ),
                head: span,
                content_type: None,
            };
            match to_delimited_data(args, Arc::new(Config::default())) {
                Ok(PipelineData::ByteStream(stream, ..)) => stream,
                _ => panic!("streaming to csv makes a byte stream"),
            }
        };
        let make_wide = |extra: Option<&str>| {
            let mut record = Record::new();
            for i in 0..20 {
                record.push(format!("c{i}"), Value::test_int(i));
            }
            if let Some(col) = extra {
                record.push(col, Value::test_int(99));
            }
            Value::test_record(record)
        };

        let mut ok_out = String::new();
        to_csv_stream(vec![make_wide(None), make_wide(None)])
            .reader()
            .expect("has a reader")
            .read_to_string(&mut ok_out)
            .expect("matching wide rows succeed");

        let mut drift_out = Vec::new();
        let err = to_csv_stream(vec![make_wide(None), make_wide(Some("extra"))])
            .reader()
            .expect("has a reader")
            .read_to_end(&mut drift_out)
            .expect_err("schema drift fails on wide table");
        assert!(err.to_string().contains("extra"));
    }
}
