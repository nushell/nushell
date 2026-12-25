//! Tables that completion sources answer with (`@source.column`): named columns of words, one
//! row per candidate. A `const` table is one; so is what a provider's pipeline ends in.

use nu_protocol::Value;
use std::slice::ChunksExact;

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

/// What an answer offers: the `completions` of one written as a completer gives it,
/// `{completions: [...], options: {...}}`, or all of it. A record whose `completions` describes a
/// value, `{completions: "Shell completions"}`, is one of values.
pub fn offered(answer: &Value) -> &Value {
    match answer {
        Value::Record { val, .. } => val
            .get("completions")
            .filter(|rows| matches!(rows, Value::List { .. } | Value::Record { .. }))
            .unwrap_or(answer),
        _ => answer,
    }
}

/// Whether an answer says its values are matched without regard to case, as a completer says
/// with `options: {case_sensitive: false}`: `--strict` takes `info` for `INFO` then too.
pub fn folds_case(value: &Value) -> bool {
    let Value::Record { val, .. } = value else {
        return false;
    };
    matches!(
        val.get("options"),
        Some(Value::Record { val: options, .. })
            if matches!(options.get("case_sensitive"), Some(Value::Bool { val: false, .. }))
    )
}

fn valid_columns(columns: &[String]) -> bool {
    columns
        .iter()
        .enumerate()
        .all(|(i, c)| !c.is_empty() && !columns[..i].contains(c))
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

    /// Build a table from a Nushell `Value::List` of records or scalar values.
    pub fn from_value(value: &Value) -> Option<Self> {
        let Value::List { vals, .. } = offered(value) else {
            return None;
        };
        if vals.len() > MAX_ROWS {
            return None;
        }
        let mut columns: Vec<String> = Vec::new();
        for val in vals {
            match val {
                Value::Record { val, .. } => {
                    for col in val.columns() {
                        if !columns.contains(col) {
                            columns.push(col.clone());
                        }
                    }
                }
                _ if !columns.iter().any(|c| c == "value") => columns.push("value".into()),
                _ => {}
            }
        }
        if !valid_columns(&columns) {
            return None;
        }
        if columns.is_empty() {
            return Some(Self::default());
        }
        if vals.len().saturating_mul(columns.len()) > MAX_CELLS {
            return None;
        }
        let cell = |v: Option<&Value>| {
            v.and_then(|x| x.coerce_str().ok())
                .map(|s| s.into_owned())
                .unwrap_or_default()
        };
        let mut cells = Vec::with_capacity(vals.len() * columns.len());
        for val in vals {
            for c in &columns {
                cells.push(match val {
                    Value::Record { val, .. } => cell(val.get(c)),
                    other if c == "value" => cell(Some(other)),
                    _ => String::new(),
                });
            }
        }
        Some(Self {
            columns: columns.into_boxed_slice(),
            cells: cells.into_boxed_slice(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{Record, Span};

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
}
