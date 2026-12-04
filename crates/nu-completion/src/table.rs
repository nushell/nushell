//! Tables that completion sources answer with (`@source.column`): named columns of words, one
//! row per candidate. A `const` table is one; so is what a provider's pipeline ends in.

use nu_protocol::Value;
use std::fmt;

/// The most rows a table may hold.
pub const MAX_ROWS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    /// Column names must be distinct and not empty.
    Columns,
    /// More than [`MAX_ROWS`] rows.
    Rows,
    /// This row has a different number of cells than there are columns.
    Row(usize),
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Columns => f.write_str("table columns must be distinct, non-empty names"),
            Self::Rows => write!(f, "table exceeds {MAX_ROWS} rows"),
            Self::Row(r) => write!(f, "row {r} does not have one cell per column"),
        }
    }
}

impl std::error::Error for TableError {}

/// Named columns of words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(
        columns: Vec<String>,
        rows: impl IntoIterator<Item = Vec<String>>,
    ) -> Result<Self, TableError> {
        let distinct =
            (columns.iter().enumerate()).all(|(i, c)| !c.is_empty() && !columns[..i].contains(c));
        if !distinct {
            return Err(TableError::Columns);
        }
        let mut out = Vec::new();
        for (i, row) in rows.into_iter().enumerate() {
            if i == MAX_ROWS {
                return Err(TableError::Rows);
            }
            if row.len() != columns.len() {
                return Err(TableError::Row(i));
            }
            out.push(row);
        }
        Ok(Self { columns, rows: out })
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The position of column `name`.
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    pub fn rows(&self) -> &[Vec<String>] {
        &self.rows
    }

    /// The cell of `row` in column `name`.
    pub fn cell<'t>(&'t self, row: &'t [String], name: &str) -> Option<&'t str> {
        row.get(self.column(name)?).map(String::as_str)
    }

    /// Resolve which column to read: an explicit `.column`, the sole column of a 1-column table,
    /// the slot's own `key` if present, or `"value"`.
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
    ///
    /// Records contribute their columns in order; non-record values contribute a `value` column.
    /// Returns `None` if `value` is not a list or exceeds [`MAX_ROWS`].
    pub fn from_value(value: &Value) -> Option<Self> {
        let Value::List { vals, .. } = value else {
            return None;
        };
        let mut columns: Vec<String> = Vec::new();
        for val in vals {
            match val {
                Value::Record { val, .. } => {
                    for column in val.columns() {
                        if !columns.contains(column) {
                            columns.push(column.clone());
                        }
                    }
                }
                _ if !columns.iter().any(|c| c == "value") => columns.push("value".into()),
                _ => {}
            }
        }
        let cell = |val: Option<&Value>| {
            val.and_then(|v| v.coerce_str().ok())
                .map(|s| s.into_owned())
                .unwrap_or_default()
        };
        let rows: Vec<Vec<String>> = vals
            .iter()
            .map(|val| match val {
                Value::Record { val, .. } => columns.iter().map(|c| cell(val.get(c))).collect(),
                other => (columns.iter())
                    .map(|c| match c.as_str() {
                        "value" => cell(Some(other)),
                        _ => String::new(),
                    })
                    .collect(),
            })
            .collect();
        Self::new(columns, rows).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_check_their_shape() {
        let cols = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            Table::new(cols(&["a", "a"]), []).unwrap_err(),
            TableError::Columns
        );
        assert_eq!(
            Table::new(cols(&["a", "b"]), [cols(&["1"])]).unwrap_err(),
            TableError::Row(0)
        );
        let table = Table::new(cols(&["ext", "codec"]), [cols(&["webm", "libvpx"])]).expect("ok");
        assert_eq!(table.cell(&table.rows()[0], "codec"), Some("libvpx"));
    }
}
