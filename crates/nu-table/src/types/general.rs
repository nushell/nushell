use std::collections::HashMap;

use nu_color_config::TextStyle;
use nu_engine::column::get_columns;
use nu_protocol::{Record, ShellError, Value};

use crate::{
    NuRecordsValue, NuTable, StringResult, TableOpts, TableOutput, TableResult, clean_charset,
    colorize_space,
    common::{
        INDEX_COLUMN_NAME, NuText, check_value, configure_table, error_sign, get_header_style,
        get_index_style, get_value_style, nu_value_to_string_colored,
    },
    types::{get_table_row_index, has_index, resolve_priority_columns},
};

pub struct JustTable;

impl JustTable {
    pub fn table(input: Vec<Value>, opts: TableOpts<'_>) -> StringResult {
        list_table(input, opts)
    }

    pub fn kv_table(record: Record, opts: TableOpts<'_>) -> StringResult {
        kv_table(record, opts)
    }
}

fn list_table(input: Vec<Value>, opts: TableOpts<'_>) -> Result<Option<String>, ShellError> {
    let output = create_table(input, &opts)?;
    let mut out = match output {
        Some(out) => out,
        None => return Ok(None),
    };

    // TODO: It would be WAY more effitient to do right away instead of second pass over the data.
    colorize_space(out.table.get_records_mut(), &opts.style_computer);

    configure_table(&mut out, opts.config, &opts.style_computer, opts.mode);
    let table = out.table.draw(opts.width);

    Ok(table)
}

fn get_key_style(topts: &TableOpts<'_>) -> TextStyle {
    get_header_style(&topts.style_computer).alignment(nu_color_config::Alignment::Left)
}

fn kv_table(record: Record, opts: TableOpts<'_>) -> StringResult {
    let mut table = NuTable::new(record.len(), 2);
    table.set_index_style(get_key_style(&opts));
    table.set_indent(opts.config.table.padding);

    for (i, (key, value)) in record.into_iter().enumerate() {
        opts.signals.check(&opts.span)?;

        let value = nu_value_to_string_colored(&value, opts.config, &opts.style_computer);

        table.insert((i, 0), key);
        table.insert((i, 1), value);
    }

    let mut out = TableOutput::from_table(table, false, true);
    configure_table(&mut out, opts.config, &opts.style_computer, opts.mode);
    let table = out.table.draw(opts.width);

    Ok(table)
}

fn create_table(input: Vec<Value>, opts: &TableOpts<'_>) -> TableResult {
    if input.is_empty() {
        return Ok(None);
    }

    let headers = get_columns(&input);
    let with_index = has_index(opts, &headers);
    let with_header = !headers.is_empty();

    let table = match (with_header, with_index) {
        (true, true) => create_table_with_header_and_index(input, headers, opts)?,
        (true, false) => create_table_with_header(input, headers, opts)?,
        (false, true) => create_table_with_no_header_and_index(input, opts)?,
        (false, false) => create_table_with_no_header(input, opts)?,
    };

    let table = table.map(|table| {
        TableOutput::from_table(table, with_header && !opts.header_remove, with_index)
    });

    Ok(table)
}

fn create_table_with_header(
    input: Vec<Value>,
    headers: Vec<String>,
    opts: &TableOpts<'_>,
) -> Result<Option<NuTable>, ShellError> {
    let first_row = usize::from(!opts.header_remove);
    let count_rows = input.len() + first_row;
    let count_columns = headers.len();
    let mut table = NuTable::new(count_rows, count_columns);
    table.set_header_style(get_header_style(&opts.style_computer));
    table.set_index_style(get_index_style(&opts.style_computer));
    table.set_indent(opts.config.table.padding);
    let priority_columns = resolve_priority_columns(&headers, &opts.width_priority_columns, false);
    table.set_width_priority_columns(&priority_columns);

    for (row, item) in input.into_iter().enumerate() {
        opts.signals.check(&opts.span)?;
        check_value(&item)?;

        insert_row_cells(
            &mut table,
            &item,
            row + first_row,
            0,
            headers.iter().map(String::as_str),
            opts,
        );
    }

    if !opts.header_remove {
        let headers = collect_headers(headers, false);
        table.set_row(0, headers);
    }

    Ok(Some(table))
}

fn create_table_with_header_and_index(
    input: Vec<Value>,
    headers: Vec<String>,
    opts: &TableOpts<'_>,
) -> Result<Option<NuTable>, ShellError> {
    let priority_columns = resolve_priority_columns(&headers, &opts.width_priority_columns, true);
    let head = collect_headers(headers, true);

    let first_row = usize::from(!opts.header_remove);
    let count_rows = input.len() + first_row;
    let count_columns = head.len();

    let mut table = NuTable::new(count_rows, count_columns);
    table.set_header_style(get_header_style(&opts.style_computer));
    table.set_index_style(get_index_style(&opts.style_computer));
    table.set_indent(opts.config.table.padding);
    table.set_width_priority_columns(&priority_columns);

    if !opts.header_remove {
        table.set_row(0, head.clone());
    }

    for (row, item) in input.into_iter().enumerate() {
        opts.signals.check(&opts.span)?;
        check_value(&item)?;

        let text = get_table_row_index(&item, row, opts);
        table.insert((row + first_row, 0), text);

        insert_row_cells(
            &mut table,
            &item,
            row + first_row,
            1,
            head.iter().skip(1).map(AsRef::as_ref),
            opts,
        );
    }

    Ok(Some(table))
}

fn create_table_with_no_header(
    input: Vec<Value>,
    opts: &TableOpts<'_>,
) -> Result<Option<NuTable>, ShellError> {
    let mut table = NuTable::new(input.len(), 1);
    table.set_index_style(get_index_style(&opts.style_computer));
    table.set_indent(opts.config.table.padding);

    for (row, item) in input.into_iter().enumerate() {
        opts.signals.check(&opts.span)?;
        check_value(&item)?;

        let (text, style) = get_string_value(&item, opts);

        table.insert((row, 0), text);
        table.insert_style((row, 0), style);
    }

    Ok(Some(table))
}

fn create_table_with_no_header_and_index(
    input: Vec<Value>,
    opts: &TableOpts<'_>,
) -> Result<Option<NuTable>, ShellError> {
    let mut table = NuTable::new(input.len(), 1 + 1);
    table.set_index_style(get_index_style(&opts.style_computer));
    table.set_indent(opts.config.table.padding);

    for (row, item) in input.into_iter().enumerate() {
        opts.signals.check(&opts.span)?;
        check_value(&item)?;

        let index = get_table_row_index(&item, row, opts);
        let (value, style) = get_string_value(&item, opts);

        table.insert((row, 0), index);
        table.insert((row, 1), value);
        table.insert_style((row, 1), style);
    }

    Ok(Some(table))
}

const HASH_THRESHOLD: usize = 32;

fn insert_row_cells<'a>(
    table: &mut NuTable,
    item: &Value,
    row_idx: usize,
    col_offset: usize,
    headers: impl Iterator<Item = &'a str> + Clone,
    opts: &TableOpts<'_>,
) {
    match item {
        Value::Record { val, .. } => {
            if val.columns().map(String::as_str).eq(headers.clone()) {
                for (col, (_, value)) in val.iter().enumerate() {
                    insert_cell(
                        table,
                        row_idx,
                        col + col_offset,
                        get_string_value(value, opts),
                    );
                }
            } else if val.len() > HASH_THRESHOLD {
                // Overwrite earlier entries so repeated keys keep their last value,
                // matching `Record::get`.
                let by_name: HashMap<&str, &Value> =
                    val.iter().map(|(k, v)| (k.as_str(), v)).collect();
                for (col, header) in headers.enumerate() {
                    let cell = get_opt_string_value(by_name.get(header).copied(), opts);
                    insert_cell(table, row_idx, col + col_offset, cell);
                }
            } else {
                for (col, header) in headers.enumerate() {
                    let cell = get_opt_string_value(val.get(header), opts);
                    insert_cell(table, row_idx, col + col_offset, cell);
                }
            }
        }
        value => {
            let (text, style) = get_string_value(value, opts);
            for (col, _) in headers.enumerate() {
                insert_cell(table, row_idx, col + col_offset, (text.clone(), style));
            }
        }
    }
}

fn get_opt_string_value(value: Option<&Value>, opts: &TableOpts<'_>) -> NuText {
    match value {
        Some(value) => get_string_value(value, opts),
        None => error_sign(
            opts.config.table.missing_value_symbol.clone(),
            &opts.style_computer,
        ),
    }
}

fn insert_cell(table: &mut NuTable, row: usize, col: usize, (text, style): NuText) {
    let pos = (row, col);
    table.insert(pos, text);
    table.insert_style(pos, style);
}

fn get_string_value(item: &Value, opts: &TableOpts) -> NuText {
    let (mut text, style) = get_value_style(item, opts.config, &opts.style_computer);

    let is_string = matches!(item, Value::String { .. });
    if is_string {
        text = clean_charset(&text);
    }

    (text, style)
}

fn collect_headers(headers: Vec<String>, index: bool) -> Vec<NuRecordsValue> {
    // The header with the INDEX is removed from the table headers since
    // it is added to the natural table index
    let length = if index {
        headers.len() + 1
    } else {
        headers.len()
    };

    let mut v = Vec::with_capacity(length);

    if index {
        v.insert(0, NuRecordsValue::new("#".into()));
    }

    for text in headers {
        // Only filter out the INDEX column when we're adding our own index column
        if index && text == INDEX_COLUMN_NAME {
            continue;
        }

        v.push(NuRecordsValue::new(text));
    }

    v
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use nu_color_config::StyleComputer;
    use nu_protocol::engine::{EngineState, Stack};
    use nu_protocol::{Config, Record, Signals, Span, TableIndexMode, TableMode, Value};

    use super::*;

    fn test_opts<'a>(
        engine_state: &'a EngineState,
        stack: &'a Stack,
        config: &'a Config,
        signals: &'a Signals,
        width: usize,
    ) -> TableOpts<'a> {
        let style_computer = StyleComputer::new(engine_state, stack, HashMap::new());
        TableOpts::new(
            config,
            style_computer,
            signals,
            Span::test_data(),
            width,
            TableMode::Basic,
            0,
            false,
            false,
            vec![],
        )
    }

    #[test]
    fn wide_reordered_row_keeps_last_duplicate_key_and_missing_cells() {
        let engine_state = EngineState::new();
        let stack = Stack::new();
        let mut config = Config::default();
        config.table.index_mode = TableIndexMode::Never;
        config.table.missing_value_symbol = "MISSING".into();
        let signals = Signals::empty();
        let opts = test_opts(&engine_state, &stack, &config, &signals, 1000);

        let cols: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
        let mut first = Record::new();
        for (i, c) in cols.iter().enumerate() {
            first.push(c.clone(), Value::test_int(i as i64));
        }

        // Reversed order, missing `c0`, and repeated `c1` whose last value should win.
        let mut second = Record::new();
        second.push("c1", Value::test_int(100));
        for c in cols.iter().skip(2).rev() {
            second.push(c.clone(), Value::test_int(7));
        }
        second.push("c1", Value::test_int(999));

        let mut table = create_table(
            vec![Value::test_record(first), Value::test_record(second)],
            &opts,
        )
        .unwrap()
        .unwrap()
        .table;

        let records = table.get_records_mut();
        // Row 0 is header, row 2 is `second`.
        assert_eq!(records[2][0].as_ref(), "MISSING");
        assert_eq!(records[2][1].as_ref(), "999");
        assert_eq!(records[2][2].as_ref(), "7");
        assert_eq!(records[2][39].as_ref(), "7");
    }
}
