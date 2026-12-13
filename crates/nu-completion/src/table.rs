//! Tables that completion sources answer with (`@source.column`): named columns of words, one
//! row per candidate. A `const` table is one; so is what a provider's pipeline ends in.

use nu_protocol::Value;
use std::{fmt, ops::Index};

/// The most rows a table may hold.
pub const MAX_ROWS: usize = 4096;
/// The most cells a table read from a value may hold: rows of records that each name columns
/// of their own would otherwise fill every row with a cell for every column.
pub const MAX_CELLS: usize = 100_000;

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

/// Named columns of words stored in a flat contiguous cell buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    columns: Box<[String]>,
    cells: Box<[String]>,
    nrows: usize,
}

/// Iterator and indexed view over the contiguous row slices of a [`Table`].
#[derive(Debug, Clone, Copy)]
pub struct Rows<'a> {
    cells: &'a [String],
    ncols: usize,
    nrows: usize,
}

impl<'a> Rows<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.nrows
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nrows == 0
    }
    #[inline]
    pub fn iter(&self) -> Self {
        *self
    }
}

impl<'a> Iterator for Rows<'a> {
    type Item = &'a [String];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.nrows == 0 {
            return None;
        }
        self.nrows -= 1;
        let (head, rest) = self.cells.split_at(self.ncols);
        self.cells = rest;
        Some(head)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.nrows, Some(self.nrows))
    }
}

impl<'a> DoubleEndedIterator for Rows<'a> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.nrows == 0 {
            return None;
        }
        self.nrows -= 1;
        let (rest, tail) = self.cells.split_at(self.cells.len() - self.ncols);
        self.cells = rest;
        Some(tail)
    }
}

impl ExactSizeIterator for Rows<'_> {}

impl<'a> Index<usize> for Rows<'a> {
    type Output = [String];

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        assert!(index < self.nrows, "row index {index} out of bounds");
        &self.cells[index * self.ncols..(index + 1) * self.ncols]
    }
}

/// The rows of an answer written as a completer gives one, `{completions: [...], options: {...}}`.
/// A record whose `completions` describes a value, `{completions: "Shell completions"}`, is one
/// of values.
fn completions_of(value: &Value) -> Option<&Value> {
    match value {
        Value::Record { val, .. } => val
            .get("completions")
            .filter(|rows| matches!(rows, Value::List { .. } | Value::Record { .. })),
        _ => None,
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
    pub fn new(
        columns: Vec<String>,
        rows: impl IntoIterator<Item = Vec<String>>,
    ) -> Result<Self, TableError> {
        if !valid_columns(&columns) {
            return Err(TableError::Columns);
        }
        let (ncols, rows_iter) = (columns.len(), rows.into_iter());
        let mut cells = Vec::with_capacity(rows_iter.size_hint().0.min(MAX_ROWS) * ncols);
        let mut nrows = 0usize;
        for (i, row) in rows_iter.enumerate() {
            if i == MAX_ROWS {
                return Err(TableError::Rows);
            }
            if row.len() != ncols {
                return Err(TableError::Row(i));
            }
            cells.extend(row);
            nrows += 1;
        }
        Ok(Self {
            columns: columns.into_boxed_slice(),
            cells: cells.into_boxed_slice(),
            nrows: if ncols == 0 { 0 } else { nrows },
        })
    }

    #[inline]
    pub fn columns(&self) -> &[String] {
        &self.columns
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.nrows
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nrows == 0
    }
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// Contiguous row slices of this table.
    #[inline]
    pub fn rows(&self) -> Rows<'_> {
        let ncols = self.columns.len();
        Rows {
            cells: &self.cells,
            ncols,
            nrows: if ncols == 0 { 0 } else { self.nrows },
        }
    }

    /// Borrow row `index` as a slice of column cells.
    #[inline]
    pub fn row(&self, index: usize) -> Option<&[String]> {
        let ncols = self.columns.len();
        (index < self.nrows && ncols > 0).then(|| &self.cells[index * ncols..(index + 1) * ncols])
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
        if let Some(completions) = completions_of(value) {
            return Self::from_value(completions);
        }
        let Value::List { vals, .. } = value else {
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
            nrows: vals.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_check_their_shape_and_guard_empty_columns() {
        let cols = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            Table::new(cols(&["a", "a"]), []).unwrap_err(),
            TableError::Columns
        );
        assert_eq!(
            Table::new(cols(&["a", "b"]), [cols(&["1"])]).unwrap_err(),
            TableError::Row(0)
        );
        let empty = Table::new(Vec::new(), [Vec::new(), Vec::new()]).expect("empty columns ok");
        assert!(empty.columns().is_empty() && empty.is_empty() && empty.rows().count() == 0);

        let table = Table::new(
            cols(&["ext", "codec"]),
            [cols(&["webm", "libvpx"]), cols(&["mp4", "h264"])],
        )
        .expect("ok");
        assert_eq!(
            (table.columns(), table.len()),
            (&["ext".to_owned(), "codec".to_owned()][..], 2)
        );
        assert_eq!(table.cell(&table.rows()[0], "codec"), Some("libvpx"));
        assert_eq!(
            table.rows().next_back().and_then(|r| table.cell(r, "ext")),
            Some("mp4")
        );
    }
}
