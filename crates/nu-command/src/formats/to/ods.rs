use std::{
    borrow::Cow,
    collections::HashSet,
    io::{self, Cursor, Write},
};

use nu_cmd_base::formats::to::delimited::merge_descriptors;
use nu_engine::command_prelude::*;
use nu_protocol::{
    DateTime, Record, engine::named_flags::call_has_flag, shell_error::generic::GenericError,
};
use quick_xml::{
    Writer,
    events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const ODS_MIME_TYPE: &str = "application/vnd.oasis.opendocument.spreadsheet";
const DEFAULT_SHEET_NAME: &str = "Sheet1";

const MANIFEST_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:version="1.2" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/><manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/><manifest:file-entry manifest:full-path="meta.xml" manifest:media-type="text/xml"/></manifest:manifest>"#;

const STYLES_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.2"><office:styles/><office:automatic-styles/><office:master-styles/></office:document-styles>"#;

const META_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" office:version="1.2"><office:meta><meta:generator>Nushell</meta:generator></office:meta></office:document-meta>"#;

#[derive(Clone)]
pub struct ToOds;

impl Command for ToOds {
    fn name(&self) -> &str {
        "to ods"
    }

    fn signature(&self) -> Signature {
        Signature::build("to ods")
            .input_output_types(vec![
                (Type::record(), Type::Binary),
                (Type::table(), Type::Binary),
            ])
            .switch(
                "noheaders",
                "Do not output the column names as the first row.",
                Some('n'),
            )
            .named(
                "columns",
                SyntaxShape::List(SyntaxShape::String.into()),
                "The names (in order) of the columns to use.",
                None,
            )
            .named(
                "sheet",
                SyntaxShape::String,
                "Name of the sheet when converting a table or single record (defaults to 'Sheet1').",
                Some('s'),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert table or record of tables into OpenDocument Spreadsheet (.ods) binary data."
    }

    fn extra_description(&self) -> &str {
        "Accepts either a single table (written as one sheet named 'Sheet1' or `--sheet`), a single \
record of cell values (written as a one-row sheet), or a record mapping sheet names to tables \
(matching `from ods` output).

Using `save file.ods` automatically converts structured data with `to ods`."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert a table to ODS binary data and read it back.",
                example: "[[foo bar]; [1 2]] | to ods | from ods",
                result: Some(Value::test_record(record! {
                    "Sheet1" => Value::test_list(vec![Value::test_record(record! {
                        "foo" => Value::test_float(1.0),
                        "bar" => Value::test_float(2.0),
                    })]),
                })),
            },
            Example {
                description: "Convert a table using a custom sheet name.",
                example: "[[foo bar]; [1 2]] | to ods --sheet Orders | from ods",
                result: Some(Value::test_record(record! {
                    "Orders" => Value::test_list(vec![Value::test_record(record! {
                        "foo" => Value::test_float(1.0),
                        "bar" => Value::test_float(2.0),
                    })]),
                })),
            },
            Example {
                description: "Convert a multi-sheet record of tables to ODS binary data.",
                example: "{Orders: [[item qty]; [Pen 3]], Summary: [[total]; [3]]} | to ods | from ods",
                result: Some(Value::test_record(record! {
                    "Orders" => Value::test_list(vec![Value::test_record(record! {
                        "item" => Value::test_string("Pen"),
                        "qty" => Value::test_float(3.0),
                    })]),
                    "Summary" => Value::test_list(vec![Value::test_record(record! {
                        "total" => Value::test_float(3.0),
                    })]),
                })),
            },
            Example {
                description: "Convert a table without writing column headers.",
                example: "[[foo bar]; [1 2]] | to ods --noheaders | from ods --noheaders",
                result: Some(Value::test_record(record! {
                    "Sheet1" => Value::test_list(vec![Value::test_record(record! {
                        "column0" => Value::test_float(1.0),
                        "column1" => Value::test_float(2.0),
                    })]),
                })),
            },
            Example {
                description: "Save a table directly to an .ods file.",
                example: "[[foo bar]; [1 2]] | save output.ods",
                result: None,
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let metadata = input
            .take_metadata()
            .unwrap_or_default()
            .with_content_type(Some(ODS_MIME_TYPE.into()));

        let noheaders = call_has_flag(call, stack, self, "noheaders")?;
        let columns: Option<Vec<Spanned<String>>> =
            call.get_flag(engine_state, stack, "columns")?;
        if let Some(cols) = &columns {
            let mut seen: HashSet<Cow<'_, str>> = HashSet::with_capacity(cols.len());
            for col in cols {
                let key = if noheaders {
                    Cow::Borrowed(col.item.as_str())
                } else {
                    sanitize_xml_text(&col.item)
                };
                if !seen.insert(key) {
                    return Err(ShellError::IncorrectValue {
                        msg: format!("duplicate column name '{}'", col.item),
                        val_span: col.span,
                        call_span: head,
                    });
                }
            }
        }
        let columns: Option<Vec<String>> =
            columns.map(|cols| cols.into_iter().map(|col| col.item).collect());
        let mut sheet_flag: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "sheet")?;

        if let Some(sheet) = &mut sheet_flag {
            sheet.item = sanitize_xml_text(&sheet.item).into_owned();
            if sheet.item.is_empty() {
                return Err(ShellError::IncorrectValue {
                    msg: "sheet name cannot be empty".to_string(),
                    val_span: sheet.span,
                    call_span: head,
                });
            }
            if let Err(msg) = validate_sheet_name(&sheet.item) {
                return Err(ShellError::IncorrectValue {
                    msg,
                    val_span: sheet.span,
                    call_span: head,
                });
            }
        }

        let sheets = collect_sheets(input, sheet_flag, head)?;
        let bytes = write_ods_archive(&sheets, columns.as_deref(), noheaders, head)?;

        Ok(Value::binary(bytes, head).into_pipeline_data_with_metadata(Some(metadata)))
    }
}

struct SheetData {
    name: String,
    rows: Vec<Value>,
}

fn collect_sheets(
    input: PipelineData,
    sheet_flag: Option<Spanned<String>>,
    head: Span,
) -> Result<Vec<SheetData>, ShellError> {
    let input_span = input.span().unwrap_or(head);

    match input {
        PipelineData::Empty => Err(unsupported_input_error("nothing", head, input_span)),
        PipelineData::ByteStream(..) => {
            Err(unsupported_input_error("byte stream", head, input_span))
        }
        input @ (PipelineData::ListStream(..) | PipelineData::Value(Value::List { .. }, ..)) => {
            let name = sheet_flag.map_or_else(|| DEFAULT_SHEET_NAME.to_string(), |s| s.item);
            let rows = input
                .into_iter()
                .map(ensure_row_record)
                .collect::<Result<_, _>>()?;
            Ok(vec![SheetData { name, rows }])
        }
        PipelineData::Value(Value::Record { val, .. }, ..) => {
            collect_record_sheets(val.into_owned(), sheet_flag, input_span, head)
        }
        PipelineData::Value(Value::Error { error, .. }, ..) => Err(*error),
        PipelineData::Value(other, ..) => Err(unsupported_input_error(
            other.get_type(),
            head,
            other.span(),
        )),
    }
}

fn collect_record_sheets(
    record: Record,
    sheet_flag: Option<Spanned<String>>,
    record_span: Span,
    head: Span,
) -> Result<Vec<SheetData>, ShellError> {
    for (_, value) in &record {
        if let Value::Error { error, .. } = value {
            return Err(*error.clone());
        }
    }

    if record.is_empty() {
        let name = sheet_flag.map_or_else(|| DEFAULT_SHEET_NAME.to_string(), |s| s.item);
        return Ok(vec![SheetData {
            name,
            rows: Vec::new(),
        }]);
    }

    let is_workbook = record.values().all(|v| matches!(v, Value::List { .. }))
        || record.values().any(has_record_element);

    if !is_workbook {
        let name = sheet_flag.map_or_else(|| DEFAULT_SHEET_NAME.to_string(), |s| s.item);
        return Ok(vec![SheetData {
            name,
            rows: vec![Value::record(record, record_span)],
        }]);
    }

    if let Some(sheet) = sheet_flag {
        return Err(ShellError::IncompatibleParametersSingle {
            msg: "--sheet cannot be used when the input record maps sheet names to tables"
                .to_string(),
            span: sheet.span,
        });
    }

    let mut seen_names = HashSet::with_capacity(record.len());
    let mut sheets = Vec::with_capacity(record.len());
    for (raw_name, value) in record {
        let name = sanitize_xml_text(&raw_name).into_owned();
        if name.is_empty() {
            return Err(ShellError::IncorrectValue {
                msg: "sheet name cannot be empty".to_string(),
                val_span: record_span,
                call_span: head,
            });
        }
        if let Err(msg) = validate_sheet_name(&name) {
            return Err(ShellError::IncorrectValue {
                msg,
                val_span: record_span,
                call_span: head,
            });
        }
        if !seen_names.insert(name.clone()) {
            return Err(ShellError::Generic(GenericError::new(
                "Duplicate sheet name in ODS input",
                format!("sheet '{name}' appears more than once"),
                record_span,
            )));
        }

        let rows = match value {
            Value::List { vals, .. } => {
                let mut rows = Vec::with_capacity(vals.len());
                for item in vals {
                    rows.push(ensure_row_record(item)?);
                }
                rows
            }
            Value::Error { error, .. } => return Err(*error),
            other => {
                return Err(ShellError::UnsupportedInput {
                    msg: format!("expected table for sheet '{name}'"),
                    input: format!("input type: {}", other.get_type()),
                    msg_span: head,
                    input_span: other.span(),
                });
            }
        };
        sheets.push(SheetData { name, rows });
    }

    Ok(sheets)
}

fn has_record_element(value: &Value) -> bool {
    matches!(
        value,
        Value::List { vals, .. } if vals.iter().any(|item| matches!(item, Value::Record { .. }))
    )
}

fn ensure_row_record(value: Value) -> Result<Value, ShellError> {
    match value {
        Value::Record { .. } => Ok(value),
        Value::Error { error, .. } => Err(*error),
        other => {
            let span = other.span();
            Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "record".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: span,
                src_span: span,
            })
        }
    }
}

fn unsupported_input_error(
    input_type: impl std::fmt::Display,
    head: Span,
    span: Span,
) -> ShellError {
    ShellError::UnsupportedInput {
        msg: "expected table or record".to_string(),
        input: format!("input type: {input_type}"),
        msg_span: head,
        input_span: span,
    }
}

fn ods_write_error(err: impl std::fmt::Display, head: Span) -> ShellError {
    ShellError::Generic(GenericError::new(
        "Failed to generate ODS data",
        err.to_string(),
        head,
    ))
}

fn write_ods_archive(
    sheets: &[SheetData],
    explicit_columns: Option<&[String]>,
    noheaders: bool,
    head: Span,
) -> Result<Vec<u8>, ShellError> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));

    // ODF 1.2 requires `mimetype` to be the first entry and stored uncompressed.
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("mimetype", stored)
        .map_err(|err| ods_write_error(err, head))?;
    zip.write_all(ODS_MIME_TYPE.as_bytes())
        .map_err(|err| ods_write_error(err, head))?;

    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in [
        ("META-INF/manifest.xml", MANIFEST_XML),
        ("styles.xml", STYLES_XML),
        ("meta.xml", META_XML),
    ] {
        zip.start_file(name, deflated)
            .map_err(|err| ods_write_error(err, head))?;
        zip.write_all(bytes)
            .map_err(|err| ods_write_error(err, head))?;
    }

    zip.start_file("content.xml", deflated)
        .map_err(|err| ods_write_error(err, head))?;
    write_content_xml(&mut zip, sheets, explicit_columns, noheaders, head)?;

    let cursor = zip.finish().map_err(|err| ods_write_error(err, head))?;
    Ok(cursor.into_inner())
}

fn write_content_xml<W: Write>(
    out: &mut W,
    sheets: &[SheetData],
    explicit_columns: Option<&[String]>,
    noheaders: bool,
    head: Span,
) -> Result<(), ShellError> {
    let mut writer = Writer::new(out);
    writer
        .write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))
        .map_err(|err| ods_write_error(err, head))?;

    let mut root = BytesStart::new("office:document-content");
    root.push_attribute((
        "xmlns:office",
        "urn:oasis:names:tc:opendocument:xmlns:office:1.0",
    ));
    root.push_attribute((
        "xmlns:table",
        "urn:oasis:names:tc:opendocument:xmlns:table:1.0",
    ));
    root.push_attribute((
        "xmlns:text",
        "urn:oasis:names:tc:opendocument:xmlns:text:1.0",
    ));
    root.push_attribute(("office:version", "1.2"));

    writer
        .write_event(Event::Start(root))
        .map_err(|err| ods_write_error(err, head))?;
    writer
        .write_event(Event::Start(BytesStart::new("office:body")))
        .map_err(|err| ods_write_error(err, head))?;
    writer
        .write_event(Event::Start(BytesStart::new("office:spreadsheet")))
        .map_err(|err| ods_write_error(err, head))?;

    for sheet in sheets {
        write_sheet(&mut writer, sheet, explicit_columns, noheaders, head)?;
    }

    for tag in [
        "office:spreadsheet",
        "office:body",
        "office:document-content",
    ] {
        writer
            .write_event(Event::End(BytesEnd::new(tag)))
            .map_err(|err| ods_write_error(err, head))?;
    }

    Ok(())
}

fn write_sheet<W: Write>(
    writer: &mut Writer<W>,
    sheet: &SheetData,
    explicit_columns: Option<&[String]>,
    noheaders: bool,
    head: Span,
) -> Result<(), ShellError> {
    let mut table = BytesStart::new("table:table");
    table.push_attribute(("table:name", sheet.name.as_str()));
    writer
        .write_event(Event::Start(table))
        .map_err(|err| ods_write_error(err, head))?;

    let detected_columns;
    let columns: &[String] = match explicit_columns {
        Some(cols) => cols,
        None => {
            detected_columns = merge_descriptors(&sheet.rows);
            &detected_columns
        }
    };

    let mut col_elem = BytesStart::new("table:table-column");
    if columns.len() > 1 {
        let count = columns.len().to_string();
        col_elem.push_attribute(("table:number-columns-repeated", count.as_str()));
    }
    writer
        .write_event(Event::Empty(col_elem))
        .map_err(|err| ods_write_error(err, head))?;

    let mut wrote_any_row = false;

    if !noheaders && !columns.is_empty() {
        writer
            .write_event(Event::Start(BytesStart::new("table:table-row")))
            .map_err(|err| ods_write_error(err, head))?;
        for col in columns {
            write_string_cell(writer, col).map_err(|err| ods_write_error(err, head))?;
        }
        writer
            .write_event(Event::End(BytesEnd::new("table:table-row")))
            .map_err(|err| ods_write_error(err, head))?;
        wrote_any_row = true;
    }

    if !columns.is_empty() {
        for row in &sheet.rows {
            let record = row.as_record()?;

            writer
                .write_event(Event::Start(BytesStart::new("table:table-row")))
                .map_err(|err| ods_write_error(err, head))?;
            for col in columns {
                match record.get(col) {
                    Some(val) => write_cell_value(writer, val, head)?,
                    None => write_empty_cell(writer).map_err(|err| ods_write_error(err, head))?,
                }
            }
            writer
                .write_event(Event::End(BytesEnd::new("table:table-row")))
                .map_err(|err| ods_write_error(err, head))?;
            wrote_any_row = true;
        }
    }

    // ODF 1.2 requires at least one <table:table-row> inside <table:table>.
    if !wrote_any_row {
        writer
            .write_event(Event::Start(BytesStart::new("table:table-row")))
            .map_err(|err| ods_write_error(err, head))?;
        write_empty_cell(writer).map_err(|err| ods_write_error(err, head))?;
        writer
            .write_event(Event::End(BytesEnd::new("table:table-row")))
            .map_err(|err| ods_write_error(err, head))?;
    }

    writer
        .write_event(Event::End(BytesEnd::new("table:table")))
        .map_err(|err| ods_write_error(err, head))?;
    Ok(())
}

fn write_empty_cell<W: Write>(writer: &mut Writer<W>) -> io::Result<()> {
    writer.write_event(Event::Empty(BytesStart::new("table:table-cell")))
}

fn write_cell_value<W: Write>(
    writer: &mut Writer<W>,
    value: &Value,
    head: Span,
) -> Result<(), ShellError> {
    match value {
        Value::Nothing { .. } => write_empty_cell(writer).map_err(|err| ods_write_error(err, head)),
        Value::Error { error, .. } => Err(*error.clone()),
        Value::Bool { val, .. } => {
            let bool_str = if *val { "true" } else { "false" };
            let text_str = if *val { "TRUE" } else { "FALSE" };
            write_typed_cell(
                writer,
                "boolean",
                Some(("office:boolean-value", bool_str)),
                text_str,
            )
            .map_err(|err| ods_write_error(err, head))
        }
        Value::Int { val, .. } => {
            let text = val.to_string();
            write_typed_cell(writer, "float", Some(("office:value", &text)), &text)
                .map_err(|err| ods_write_error(err, head))
        }
        Value::Float { val, .. } => {
            let text = format_ods_float(*val);
            write_typed_cell(writer, "float", Some(("office:value", &text)), &text)
                .map_err(|err| ods_write_error(err, head))
        }
        Value::Filesize { val, .. } => {
            let text = val.get().to_string();
            write_typed_cell(writer, "float", Some(("office:value", &text)), &text)
                .map_err(|err| ods_write_error(err, head))
        }
        Value::Date { val, .. } => {
            let formatted = format_ods_date(*val);
            write_typed_cell(
                writer,
                "date",
                Some(("office:date-value", &formatted)),
                &formatted,
            )
            .map_err(|err| ods_write_error(err, head))
        }
        Value::Duration { val, .. } => {
            let formatted = format_ods_duration(*val);
            write_typed_cell(
                writer,
                "time",
                Some(("office:time-value", &formatted)),
                &formatted,
            )
            .map_err(|err| ods_write_error(err, head))
        }
        Value::String { val, .. } | Value::Glob { val, .. } => {
            write_string_cell(writer, val).map_err(|err| ods_write_error(err, head))
        }
        Value::CellPath { val, .. } => {
            write_string_cell(writer, &val.to_string()).map_err(|err| ods_write_error(err, head))
        }
        Value::Custom { val, .. } => {
            let base = val.to_base_value(value.span())?;
            write_cell_value(writer, &base, head)
        }
        Value::List { .. }
        | Value::Record { .. }
        | Value::Range { .. }
        | Value::Closure { .. }
        | Value::Binary { .. } => Err(ShellError::CantConvert {
            to_type: "ODS".into(),
            from_type: value.get_type().to_string(),
            span: value.span(),
            help: Some("only simple values are supported for ODS output".into()),
        }),
    }
}

fn write_typed_cell<W: Write>(
    writer: &mut Writer<W>,
    value_type: &str,
    value_attr: Option<(&str, &str)>,
    display_text: &str,
) -> io::Result<()> {
    let mut cell = BytesStart::new("table:table-cell");
    cell.push_attribute(("office:value-type", value_type));
    if let Some((attr_name, attr_val)) = value_attr {
        cell.push_attribute((attr_name, attr_val));
    }
    writer.write_event(Event::Start(cell))?;
    writer.write_event(Event::Start(BytesStart::new("text:p")))?;
    if !display_text.is_empty() {
        writer.write_event(Event::Text(BytesText::new(display_text)))?;
    }
    writer.write_event(Event::End(BytesEnd::new("text:p")))?;
    writer.write_event(Event::End(BytesEnd::new("table:table-cell")))
}

fn write_string_cell<W: Write>(writer: &mut Writer<W>, text: &str) -> io::Result<()> {
    let sanitized = sanitize_xml_text(text);
    let mut cell = BytesStart::new("table:table-cell");
    cell.push_attribute(("office:value-type", "string"));
    writer.write_event(Event::Start(cell))?;

    for line in sanitized.split('\n') {
        if line.is_empty() {
            writer.write_event(Event::Empty(BytesStart::new("text:p")))?;
        } else {
            writer.write_event(Event::Start(BytesStart::new("text:p")))?;
            write_ods_line(writer, line)?;
            writer.write_event(Event::End(BytesEnd::new("text:p")))?;
        }
    }

    writer.write_event(Event::End(BytesEnd::new("table:table-cell")))
}

fn is_valid_xml_char(c: char) -> bool {
    !matches!(
        c,
        '\0'..='\x08' | '\x0B' | '\x0C' | '\x0E'..='\x1F' | '\u{FFFE}' | '\u{FFFF}'
    )
}

/// Strips ANSI escape sequences and any remaining characters disallowed in XML 1.0
/// while preserving `\t`, `\n`, and `\r`.
fn sanitize_xml_text(text: &str) -> Cow<'_, str> {
    if text.chars().all(is_valid_xml_char) {
        return Cow::Borrowed(text);
    }

    // Strip ANSI sequences on slices outside tabs and CRs because `strip_ansi_likely`
    // drops `\t` and `\r`.
    let mut sanitized = String::with_capacity(text.len());
    for piece in text.split_inclusive(['\t', '\r']) {
        let (segment, delim) = match piece.chars().next_back() {
            Some(c @ ('\t' | '\r')) => (&piece[..piece.len() - c.len_utf8()], Some(c)),
            _ => (piece, None),
        };
        let stripped = if segment.contains('\x1b') {
            nu_utils::strip_ansi_likely(segment)
        } else {
            Cow::Borrowed(segment)
        };
        sanitized.extend(stripped.chars().filter(|&c| is_valid_xml_char(c)));
        if let Some(d) = delim {
            sanitized.push(d);
        }
    }
    Cow::Owned(sanitized)
}

/// Rejects sheet names spreadsheet applications cannot round-trip: Calc and
/// Excel disallow `: \ / ? * [ ]` anywhere in a sheet name and a leading or
/// trailing `'`. Returns an error message naming the offending name.
fn validate_sheet_name(name: &str) -> Result<(), String> {
    if let Some(c) = name
        .chars()
        .find(|c| matches!(c, ':' | '\\' | '/' | '?' | '*' | '[' | ']'))
    {
        return Err(format!(
            "sheet name '{name}' contains '{c}', which is not allowed in sheet names"
        ));
    }
    if name.starts_with('\'') || name.ends_with('\'') {
        return Err(format!(
            "sheet name '{name}' must not start or end with a single quote"
        ));
    }
    Ok(())
}

/// Writes a single line inside `<text:p>`, preserving tabs and leading, trailing, or repeated
/// spaces with `<text:tab/>` and `<text:s/>` per ODF 1.2 section 6.1.2.
fn write_ods_line<W: Write>(writer: &mut Writer<W>, line: &str) -> io::Result<()> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut text_start = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\t' => {
                if text_start < i {
                    writer.write_event(Event::Text(BytesText::new(&line[text_start..i])))?;
                }
                writer.write_event(Event::Empty(BytesStart::new("text:tab")))?;
                i += 1;
                text_start = i;
            }
            b' ' => {
                let run_start = i;
                while i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }
                let run_len = i - run_start;
                let at_start = run_start == 0;
                let at_end = i == bytes.len();
                if at_start || at_end {
                    if text_start < run_start {
                        writer.write_event(Event::Text(BytesText::new(
                            &line[text_start..run_start],
                        )))?;
                    }
                    write_spaces(writer, run_len)?;
                    text_start = i;
                } else if run_len > 1 {
                    if text_start <= run_start {
                        writer.write_event(Event::Text(BytesText::new(
                            &line[text_start..run_start + 1],
                        )))?;
                    }
                    write_spaces(writer, run_len - 1)?;
                    text_start = i;
                }
            }
            _ => i += 1,
        }
    }

    if text_start < bytes.len() {
        writer.write_event(Event::Text(BytesText::new(&line[text_start..])))?;
    }
    Ok(())
}

fn write_spaces<W: Write>(writer: &mut Writer<W>, count: usize) -> io::Result<()> {
    let mut elem = BytesStart::new("text:s");
    let count_str;
    if count > 1 {
        count_str = count.to_string();
        elem.push_attribute(("text:c", count_str.as_str()));
    }
    writer.write_event(Event::Empty(elem))
}

fn format_ods_float(val: f64) -> String {
    if val.is_nan() {
        "NaN".to_string()
    } else if val == f64::INFINITY {
        "INF".to_string()
    } else if val == f64::NEG_INFINITY {
        "-INF".to_string()
    } else {
        val.to_string()
    }
}

fn format_ods_date(date: DateTime) -> String {
    let civil = date.to_local().to_civil();
    let year = civil.year();
    let month = civil.month();
    let day = civil.day();
    let hour = civil.hour();
    let minute = civil.minute();
    let second = civil.second();
    let subsec = civil.subsec_nanosecond();

    let year_str = if year < 0 {
        format!("-{:04}", year.unsigned_abs())
    } else {
        format!("{year:04}")
    };

    if hour == 0 && minute == 0 && second == 0 && subsec == 0 {
        format!("{year_str}-{month:02}-{day:02}")
    } else if subsec == 0 {
        format!("{year_str}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
    } else {
        let frac = format!("{subsec:09}");
        let frac = frac.trim_end_matches('0');
        format!("{year_str}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{frac}")
    }
}

fn format_ods_duration(nanos: i64) -> String {
    let sign = if nanos < 0 { "-" } else { "" };
    let abs_nanos = nanos.unsigned_abs();
    let total_secs = abs_nanos / 1_000_000_000;
    let subsec = abs_nanos % 1_000_000_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;

    if subsec == 0 {
        format!("{sign}PT{hours:02}H{minutes:02}M{seconds:02}S")
    } else {
        let frac = format!("{subsec:09}");
        let frac = frac.trim_end_matches('0');
        format!("{sign}PT{hours:02}H{minutes:02}M{seconds:02}.{frac}S")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Get, Metadata};
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToOds)
    }

    #[test]
    fn test_validate_sheet_name() {
        for bad in ["a:b", "a\\b", "a/b", "a?b", "a*b", "a[b", "a]b", "'a", "a'"] {
            assert!(
                validate_sheet_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        for good in ["Sheet1", "my sheet", "シート 1", "it's fine"] {
            assert!(
                validate_sheet_name(good).is_ok(),
                "{good:?} should be accepted"
            );
        }
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToOds {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(Get {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{a: 1 b: 2} | to ods | metadata | get content_type | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_string(ODS_MIME_TYPE),
            result.expect("There should be a result")
        );
    }
}
