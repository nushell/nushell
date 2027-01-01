mod griddle;
mod paged_stream;
mod search_highlight;
mod table;

pub use griddle::Griddle;
pub(crate) use search_highlight::SearchHighlighter;
pub use table::Table;
pub(crate) use table::render_value_as_plain_table_text;

use nu_protocol::{
    Record, Span, Value,
    ast::{CellPath, PathMember},
    casing::Casing,
};
use nu_utils::IgnoreCaseExt;
use std::{borrow::Cow, collections::BTreeMap};

/// Indexing preserves the listing or a projected filename. Respect the lookup's
/// casing so an unrelated `NAME` column doesn't inherit the hint for `name`.
pub(crate) fn is_filename_path(path: &CellPath) -> bool {
    path.members.iter().all(|member| match member {
        PathMember::Int { .. } => true,
        PathMember::String { val, casing, .. } => match casing {
            Casing::Sensitive => val == "name",
            Casing::Insensitive => val.eq_ignore_case("name"),
        },
    })
}

/// Visit containers regardless of their span. A command like `group-by` creates
/// new lists around the original rows. For renamed or wrapped cells the listing
/// span still identifies unchanged strings, even beside a new `name` column.
fn escape_filename(value: &mut Value, source: Span, is_name: bool) -> Option<String> {
    let from_listing = value.span() == source;
    match value {
        Value::String { val, .. } if is_name || from_listing => {
            if let Cow::Owned(label) = escape_filename_control_chars(val) {
                return Some(std::mem::replace(val, label));
            }
        }
        Value::Record { val, .. } => {
            escape_record_filenames(val.to_mut(), source);
        }
        Value::List { vals, .. } => {
            // Unkeyed strings are projected names, also when nested.
            // `get name | group-by` gives the items the span of `group-by`.
            for value in vals.to_mut() {
                escape_filename(value, source, true);
            }
        }
        _ => {}
    }
    None
}

/// Retain the original path for each changed label, before search highlighting
/// and path decoration. Ordinary rows need no extra string allocations.
fn escape_record_filenames(record: &mut Record, source: Span) -> BTreeMap<String, String> {
    let mut originals = BTreeMap::new();
    // `group-by name` also turns filenames into keys. Escape backslashes in
    // those headings too so a literal escape cannot create duplicate keys.
    let escape_keys = record.columns().any(|key| key.contains(char::is_control));
    for index in 0..record.len() {
        let Some((column, value)) = record.get_index_mut(index) else {
            break;
        };
        if escape_keys {
            *column = column.replace('\\', "\\\\");
            if let Cow::Owned(label) = escape_filename_control_chars(column) {
                *column = label;
            }
        }
        if let Some(raw) = escape_filename(value, source, column == "name") {
            originals.insert(column.clone(), raw);
        }
    }
    originals
}

/// Escape control characters in filenames so they are displayed visibly
/// rather than being interpreted by the terminal.
///
/// Returns `Cow::Borrowed` when no control characters are present so callers can
/// avoid allocating a copy of the filename.
fn escape_filename_control_chars(name: &str) -> Cow<'_, str> {
    if !name.chars().any(|c| c.is_control()) {
        return Cow::Borrowed(name);
    }

    let mut buf = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() {
            buf.extend(c.escape_unicode());
        } else {
            buf.push(c);
        }
    }
    Cow::Owned(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_filename_control_chars_renders_control_chars_visibly() {
        // Normal filenames pass through unchanged (zero-copy borrow)
        assert!(matches!(
            escape_filename_control_chars("hello.txt"),
            Cow::Borrowed("hello.txt")
        ));
        // ESC (0x1b) is escaped to its unicode representation
        assert_eq!(escape_filename_control_chars("hooks\x1bE"), "hooks\\u{1b}E");
        // NUL byte
        assert_eq!(
            escape_filename_control_chars("file\x00name"),
            "file\\u{0}name"
        );
        // Multiple control characters
        assert_eq!(
            escape_filename_control_chars("\x01a\x02b"),
            "\\u{1}a\\u{2}b"
        );
    }
}
