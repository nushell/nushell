//! Tables that completion sources answer with (`@source.column`): named columns of words, one
//! row per candidate. A `const` table is one; so is what a provider's pipeline ends in.

use nu_protocol::{Record, Value};
use std::{collections::HashMap, slice::ChunksExact};

/// The most rows a table may hold.
pub const MAX_ROWS: usize = 4096;
/// The most cells a table read from a value may hold: rows of records that each name columns
/// of their own would otherwise fill every row with a cell for every column.
pub const MAX_CELLS: usize = 100_000;

/// Named columns of words stored in a flat contiguous cell buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    columns: Box<[String]>,
    cells: Box<[String]>,
}

/// What an answer offers: the `completions` of one written as a completer gives it, or all of it.
pub fn offered(answer: &Value) -> &Value {
    match answer {
        Value::Record { val, .. } => completions_of(val).unwrap_or(answer),
        _ => answer,
    }
}

/// The `completions` of an answer written as a completer gives it, `{completions: [...],
/// options: {...}}`. A record whose `completions` describes a value, `{completions: "Shell
/// completions"}`, has none: it is one of values.
pub fn completions_of(answer: &Record) -> Option<&Value> {
    (answer.get("completions"))
        .filter(|rows| matches!(rows, Value::List { .. } | Value::Record { .. }))
}

/// What a completer's answer says of one of its `options`, as `{completions: [...], options:
/// {sort: false}}` says of `sort` that its rows are in order.
pub fn said_of(option: &str, answer: &Value) -> Option<bool> {
    let options = answer.as_record().ok()?.get("options")?;
    options.as_record().ok()?.get(option)?.as_bool().ok()
}

/// Whether an answer says its values are matched without regard to case, as a completer says
/// with `options: {case_sensitive: false}`: `--strict` takes `info` for `INFO` then too.
pub fn folds_case(answer: &Value) -> bool {
    said_of("case_sensitive", answer) == Some(false)
}

impl Table {
    #[inline]
    pub fn columns(&self) -> &[String] {
        &self.columns
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.rows().len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// The rows, each a slice of one cell per column.
    #[inline]
    pub fn rows(&self) -> ChunksExact<'_, String> {
        self.cells.chunks_exact(self.columns.len().max(1))
    }

    /// The cell of `row` in column `name`.
    pub fn cell<'t>(&'t self, row: &'t [String], name: &str) -> Option<&'t str> {
        row.get(self.column(name)?).map(String::as_str)
    }

    /// Resolve explicit `.column`, sole 1-column table column, slot `key`, or `"value"`.
    pub(crate) fn resolve_column<'a>(
        &'a self,
        explicit: Option<&'a str>,
        key: Option<&'a str>,
    ) -> Option<&'a str> {
        let col = match explicit {
            Some(c) => Some(c),
            None if self.columns.len() == 1 => self.columns.first().map(String::as_str),
            None => key.filter(|c| self.column(c).is_some()).or(Some("value")),
        };
        col.filter(|c| self.column(c).is_some())
    }

    /// Build a table from a Nushell `Value::List` of records or scalar values: one column for
    /// each name a record gives, in the order they are first given, and `value` for the rest.
    /// A table of more than [`MAX_ROWS`] rows, or more than [`MAX_CELLS`] cells once each row
    /// has one for every column, is none, and is given up as soon as it is seen to be.
    pub fn from_value(value: &Value) -> Option<Self> {
        let Value::List { vals, .. } = offered(value) else {
            return None;
        };
        if vals.len() > MAX_ROWS {
            return None;
        }
        let names = vals.iter().flat_map(|val| {
            let (record, scalar) = match val {
                Value::Record { val, .. } => (Some(val.columns().map(String::as_str)), None),
                _ => (None, Some("value")),
            };
            record.into_iter().flatten().chain(scalar)
        });
        let mut columns: HashMap<&str, usize> = HashMap::new();
        for name in names {
            if !columns.contains_key(name) {
                if name.is_empty() || vals.len() * (columns.len() + 1) > MAX_CELLS {
                    return None;
                }
                columns.insert(name, columns.len());
            }
        }
        let width = columns.len();
        let mut cells = vec![String::new(); vals.len() * width];
        let put = |row: &mut [String], name: &str, cell: &Value| {
            if let (Some(&at), Ok(text)) = (columns.get(name), cell.coerce_str()) {
                row[at] = text.into_owned();
            }
        };
        for (row, val) in cells.chunks_exact_mut(width.max(1)).zip(vals) {
            match val {
                Value::Record { val, .. } => val.iter().for_each(|(col, cell)| put(row, col, cell)),
                other => put(row, "value", other),
            }
        }
        let mut names = vec![String::new(); width];
        for (name, at) in columns {
            names[at] = name.to_owned();
        }
        Some(Self {
            columns: names.into_boxed_slice(),
            cells: cells.into_boxed_slice(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::Span;

    fn row(cells: &[(&str, &str)]) -> Value {
        let record: Record = (cells.iter())
            .map(|(column, cell)| ((*column).into(), Value::test_string(*cell)))
            .collect();
        Value::test_record(record)
    }

    /// Records and bare values make one table, whose rows all have a cell for every column; what
    /// can't be one (a column with no name, too many rows) is no table.
    #[test]
    fn a_list_is_read_as_a_table_of_every_column_it_names() {
        let table = |rows: Vec<Value>| Table::from_value(&Value::test_list(rows));
        let read = table(vec![
            row(&[("ext", "webm"), ("codec", "libvpx")]),
            Value::test_string("plain"),
            row(&[("ext", "mp4")]),
        ])
        .expect("a table");
        let rows: Vec<Vec<&str>> = (read.rows())
            .map(|row| row.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(read.columns(), ["ext", "codec", "value"]);
        assert_eq!(
            rows,
            [["webm", "libvpx", ""], ["", "", "plain"], ["mp4", "", ""]]
        );
        assert_eq!(
            read.rows().next().and_then(|row| read.cell(row, "codec")),
            Some("libvpx")
        );

        let empty = table(vec![Value::record(Record::new(), Span::test_data())]).expect("no cells");
        assert_eq!(
            (empty.len(), empty.is_empty(), empty.rows().count()),
            (0, true, 0)
        );
        assert_eq!(table(vec![row(&[("", "x")])]), None);
        assert_eq!(table(vec![Value::test_int(1); MAX_ROWS + 1]), None);
    }

    /// Records that each name columns of their own make a table of more cells than are kept as
    /// soon as they name enough, however many more they name: a column more is a cell more in
    /// every row.
    #[test]
    fn a_table_of_too_many_cells_is_none_as_soon_as_it_is() {
        let names = |row: usize, count: usize| -> Value {
            let cells = (0..count).map(|col| (format!("{row}.{col}"), Value::test_int(0)));
            Value::test_record(cells.collect())
        };
        let rows = |count| (0..MAX_ROWS).map(|row| names(row, count)).collect();
        // A hundred thousand columns, which a pass over those before for each would take long.
        assert_eq!(Table::from_value(&Value::test_list(rows(25))), None);
        let fits = Table::from_value(&Value::test_list(vec![names(0, MAX_CELLS)]));
        assert_eq!(fits.map(|table| table.columns().len()), Some(MAX_CELLS));
    }
}
