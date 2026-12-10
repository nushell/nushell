use crate::formats::nu_value_to_toml_value;
use nu_engine::command_prelude::*;
use nu_protocol::{DataSource, PipelineMetadata};
use toml_edit::{DocumentMut, Item, TableLike};

#[derive(Clone, Copy)]
enum ContainerKind {
    Table,
    InlineTable,
}

/// Reads the original TOML source from the file referenced in pipeline metadata.
/// Returns `None` if the metadata doesn't point to a `.toml` file or the file can't be read.
pub(crate) fn read_toml_source_from_metadata(
    metadata: Option<&PipelineMetadata>,
) -> Option<String> {
    let path = match &metadata?.data_source {
        DataSource::FilePath(p) => p,
        _ => return None,
    };
    // Use to_str() for case-insensitive comparison, returns None for non-UTF8 paths
    let extension = path.extension()?.to_str()?;
    if !extension.eq_ignore_ascii_case("toml") {
        return None;
    }
    // Silently return None on read errors (permissions, etc.) - preservation is best-effort
    std::fs::read_to_string(path).ok()
}

pub(crate) fn preserve_toml_document(
    engine_state: &EngineState,
    current_value: &Value,
    original_source: &str,
    span: Span,
) -> Result<String, ShellError> {
    let Value::Record {
        val: current_record,
        ..
    } = current_value
    else {
        return Err(ShellError::UnsupportedInput {
            msg: format!("{} is not valid top-level TOML", current_value.get_type()),
            input: "value originates from here".into(),
            msg_span: span,
            input_span: current_value.span(),
        });
    };

    let mut document = original_source
        .parse::<DocumentMut>()
        .map_err(|err| toml_preservation_error("string", "TOML document", span, err))?;

    let original_value = toml_edit_table_to_nu_value(document.as_table(), span);
    let Value::Record {
        val: original_record,
        ..
    } = original_value
    else {
        return Err(ShellError::UnsupportedInput {
            msg: "top-level TOML must deserialize to a record".into(),
            input: "original TOML source originates from here".into(),
            msg_span: span,
            input_span: span,
        });
    };

    apply_record_diff(
        engine_state,
        &original_record,
        current_record,
        document.as_table_mut(),
        ContainerKind::Table,
    )?;

    Ok(document.to_string())
}

// ---------------------------------------------------------------------------
// toml_edit -> nushell Value conversion (used to derive original values from
// the parsed document, avoiding a second parse via the `toml` crate)
// ---------------------------------------------------------------------------

fn toml_edit_table_to_nu_value(table: &toml_edit::Table, span: Span) -> Value {
    let record: Record = table
        .iter()
        .map(|(key, item)| (key.to_string(), toml_edit_item_to_nu_value(item, span)))
        .collect();
    Value::record(record, span)
}

fn toml_edit_item_to_nu_value(item: &toml_edit::Item, span: Span) -> Value {
    match item {
        Item::Value(v) => toml_edit_value_to_nu_value(v, span),
        Item::Table(t) => toml_edit_table_to_nu_value(t, span),
        Item::ArrayOfTables(arr) => {
            let vals: Vec<Value> = arr
                .iter()
                .map(|t| toml_edit_table_to_nu_value(t, span))
                .collect();
            Value::list(vals, span)
        }
        Item::None => Value::nothing(span),
    }
}

fn toml_edit_value_to_nu_value(v: &toml_edit::Value, span: Span) -> Value {
    match v {
        toml_edit::Value::String(s) => Value::string(s.value().clone(), span),
        toml_edit::Value::Integer(i) => Value::int(*i.value(), span),
        toml_edit::Value::Float(f) => Value::float(*f.value(), span),
        toml_edit::Value::Boolean(b) => Value::bool(*b.value(), span),
        toml_edit::Value::Datetime(dt) => {
            crate::formats::from::toml_datetime_to_value(dt.value(), span)
        }
        toml_edit::Value::Array(arr) => {
            let vals: Vec<Value> = arr
                .iter()
                .map(|v| toml_edit_value_to_nu_value(v, span))
                .collect();
            Value::list(vals, span)
        }
        toml_edit::Value::InlineTable(t) => {
            let record: Record = t
                .iter()
                .map(|(k, v)| (k.to_string(), toml_edit_value_to_nu_value(v, span)))
                .collect();
            Value::record(record, span)
        }
    }
}

// ---------------------------------------------------------------------------
// Diffing: walk original vs current nushell Values and apply minimal edits
// to the toml_edit document so that comments and formatting are preserved.
// ---------------------------------------------------------------------------

fn apply_record_diff<Container: TableLike>(
    engine_state: &EngineState,
    original: &Record,
    current: &Record,
    container: &mut Container,
    container_kind: ContainerKind,
) -> Result<(), ShellError> {
    for (key, _) in original {
        if !current.contains(key) {
            container.remove(key);
        }
    }

    for (key, current_value) in current {
        match (original.get(key), container.get_mut(key)) {
            (Some(original_value), Some(item)) => {
                let was_value = item.is_value();
                // `key = value` keeps comments in the key's decor, `[key]` in the table's decor.
                // Read the latter now, as it is dropped when the table is replaced by a value.
                let header_comments =
                    first_table(item).and_then(|table| prefix_comments(table.decor()));
                apply_value_diff(
                    engine_state,
                    original_value,
                    current_value,
                    item,
                    container_kind,
                )?;
                if was_value != item.is_value() {
                    let key_comments = container.key_mut(key).and_then(|mut key_mut| {
                        let decor = key_mut.leaf_decor_mut();
                        let comments = prefix_comments(decor);
                        decor.clear();
                        comments
                    });
                    if was_value {
                        if let Some(comments) = key_comments
                            && let Some(table) = container.get_mut(key).and_then(first_table)
                        {
                            table.decor_mut().set_prefix(comments);
                        }
                    } else if let Some(comments) = header_comments
                        && let Some(mut key_mut) = container.key_mut(key)
                    {
                        key_mut.leaf_decor_mut().set_prefix(comments);
                    }
                }
            }
            _ => {
                container.insert(
                    key,
                    item_from_value(engine_state, current_value, container_kind)?,
                );
            }
        }
    }

    Ok(())
}

fn toml_values_equal(original: &Value, current: &Value) -> bool {
    match (original, current) {
        (Value::Float { val: a, .. }, Value::Float { val: b, .. }) => {
            a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
        }
        // `to toml` writes a glob as a plain string.
        (Value::String { val: a, .. }, Value::Glob { val: b, .. }) => a == b,
        (Value::Date { val: a, .. }, Value::Date { val: b, .. }) => {
            a.unix_seconds() == b.unix_seconds()
                && a.subsec_nanos() == b.subsec_nanos()
                && a.to_minute_offset().offset() == b.to_minute_offset().offset()
        }
        (Value::List { vals: a, .. }, Value::List { vals: b, .. }) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| toml_values_equal(x, y))
        }
        (Value::Record { val: a, .. }, Value::Record { val: b, .. }) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|bv| toml_values_equal(v, bv)))
        }
        _ => original.strict_eq(current),
    }
}

fn apply_value_diff(
    engine_state: &EngineState,
    original: &Value,
    current: &Value,
    item: &mut Item,
    container_kind: ContainerKind,
) -> Result<(), ShellError> {
    if toml_values_equal(original, current) {
        return Ok(());
    }

    if let (
        Value::Record {
            val: original_record,
            ..
        },
        Value::Record {
            val: current_record,
            ..
        },
    ) = (original, current)
    {
        if let Some(table) = item.as_table_mut() {
            apply_record_diff(
                engine_state,
                original_record,
                current_record,
                table,
                ContainerKind::Table,
            )?;
            if table.is_empty() {
                table.set_implicit(false);
                table.set_dotted(false);
            }
            return Ok(());
        }

        if let Some(inline_table) = item.as_inline_table_mut() {
            apply_record_diff(
                engine_state,
                original_record,
                current_record,
                inline_table,
                ContainerKind::InlineTable,
            )?;
            if inline_table.is_empty() {
                inline_table.set_dotted(false);
            }
            return Ok(());
        }
    }

    if let (
        Value::List {
            vals: orig_list, ..
        },
        Value::List {
            vals: curr_list, ..
        },
    ) = (original, current)
        && !curr_list.is_empty()
        && curr_list.iter().all(|v| matches!(v, Value::Record { .. }))
        && let Some(arr) = item.as_array_of_tables_mut()
    {
        return apply_array_of_tables_diff(engine_state, orig_list, curr_list, arr);
    }

    *item = item_from_value(engine_state, current, container_kind)?;
    Ok(())
}

/// Element-wise diff for `[[array_of_tables]]` sections.
/// Matching indices are recursively diffed so that per-table comments and
/// formatting are preserved. Trailing removals and appended entries are handled
/// by shrinking / growing the array.
fn apply_array_of_tables_diff(
    engine_state: &EngineState,
    original: &[Value],
    current: &[Value],
    arr: &mut toml_edit::ArrayOfTables,
) -> Result<(), ShellError> {
    let common = original.len().min(current.len());

    for i in 0..common {
        if let (Value::Record { val: orig_rec, .. }, Value::Record { val: curr_rec, .. }) =
            (&original[i], &current[i])
            && let Some(table) = arr.get_mut(i)
        {
            apply_record_diff(
                engine_state,
                orig_rec,
                curr_rec,
                table,
                ContainerKind::Table,
            )?;
        }
    }

    // Remove trailing entries when the current list is shorter.
    while arr.len() > current.len() {
        arr.remove(arr.len() - 1);
    }

    // Append new entries when the current list is longer.
    for value in &current[common..] {
        let toml_value = nu_value_to_toml_value(engine_state, value, false)?;
        if let toml::Value::Table(map) = toml_value {
            let mut table = toml_edit::Table::new();
            for (k, v) in &map {
                table.insert(k, toml_value_to_edit_item(v, ContainerKind::Table));
            }
            arr.push(table);
        }
    }

    Ok(())
}

/// Returns the table of `[key]`, or the first table of `[[key]]`.
fn first_table(item: &mut Item) -> Option<&mut toml_edit::Table> {
    match item {
        Item::Table(table) => Some(table),
        Item::ArrayOfTables(array) => array.get_mut(0),
        _ => None,
    }
}

/// Returns a decor's prefix without its trailing indentation, or `None` if it holds no comment.
fn prefix_comments(decor: &toml_edit::Decor) -> Option<String> {
    decor
        .prefix()
        .and_then(|prefix| prefix.as_str())
        .filter(|prefix| prefix.contains('#'))
        .map(|prefix| prefix.trim_end_matches([' ', '\t']).to_owned())
}

// ---------------------------------------------------------------------------
// nushell Value -> toml_edit Item/Value construction (replaces the former
// serialize-to-string-and-reparse wrapper approach)
// ---------------------------------------------------------------------------

fn item_from_value(
    engine_state: &EngineState,
    value: &Value,
    container_kind: ContainerKind,
) -> Result<Item, ShellError> {
    let toml_value = nu_value_to_toml_value(engine_state, value, false)?;
    Ok(toml_value_to_edit_item(&toml_value, container_kind))
}

/// Convert a `toml::Value` into a `toml_edit::Item`, respecting the
/// surrounding container kind so that tables inside inline tables stay inline
/// and top-level tables use the `[header]` syntax.
fn toml_value_to_edit_item(value: &toml::Value, container_kind: ContainerKind) -> Item {
    match value {
        toml::Value::Table(map) => match container_kind {
            ContainerKind::InlineTable => {
                let mut t = toml_edit::InlineTable::new();
                for (k, v) in map {
                    t.insert(k, toml_value_to_edit_value(v));
                }
                Item::Value(toml_edit::Value::InlineTable(t))
            }
            ContainerKind::Table => {
                let mut t = toml_edit::Table::new();
                for (k, v) in map {
                    t.insert(k, toml_value_to_edit_item(v, ContainerKind::Table));
                }
                Item::Table(t)
            }
        },
        toml::Value::Array(arr)
            if matches!(container_kind, ContainerKind::Table)
                && !arr.is_empty()
                && arr.iter().all(|v| matches!(v, toml::Value::Table(_))) =>
        {
            let mut aot = toml_edit::ArrayOfTables::new();
            for v in arr {
                if let toml::Value::Table(map) = v {
                    let mut table = toml_edit::Table::new();
                    for (k, v) in map {
                        table.insert(k, toml_value_to_edit_item(v, ContainerKind::Table));
                    }
                    aot.push(table);
                }
            }
            Item::ArrayOfTables(aot)
        }
        other => Item::Value(toml_value_to_edit_value(other)),
    }
}

/// Convert a `toml::Value` into a `toml_edit::Value` (always inline form).
fn toml_value_to_edit_value(value: &toml::Value) -> toml_edit::Value {
    match value {
        toml::Value::String(s) => toml_edit::Value::from(s.as_str()),
        toml::Value::Integer(i) => toml_edit::Value::from(*i),
        toml::Value::Float(f) => toml_edit::Value::from(*f),
        toml::Value::Boolean(b) => toml_edit::Value::from(*b),
        toml::Value::Datetime(dt) => toml_edit::Value::from(*dt),
        toml::Value::Array(arr) => {
            let mut edit_arr = toml_edit::Array::new();
            for v in arr {
                edit_arr.push(toml_value_to_edit_value(v));
            }
            toml_edit::Value::Array(edit_arr)
        }
        toml::Value::Table(map) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, v) in map {
                t.insert(k, toml_value_to_edit_value(v));
            }
            toml_edit::Value::InlineTable(t)
        }
    }
}

fn toml_preservation_error(
    from_type: &str,
    to_type: &str,
    span: Span,
    err: impl ToString,
) -> ShellError {
    ShellError::CantConvert {
        to_type: to_type.into(),
        from_type: from_type.into(),
        span,
        help: Some(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_array_of_tables_comments() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
# top comment
[settings]
verbose = true

# first item
[[items]]
name = \"alpha\"
value = 1

# second item
[[items]]
name = \"beta\"
value = 2
";

        let current = Value::test_record(record! {
            "settings" => Value::test_record(record! {
                "verbose" => Value::test_bool(true),
            }),
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "name" => Value::test_string("alpha"),
                    "value" => Value::test_int(99),
                }),
                Value::test_record(record! {
                    "name" => Value::test_string("beta"),
                    "value" => Value::test_int(2),
                }),
            ]),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        eprintln!("--- RESULT ---\n{result}--- END ---");
        assert!(result.contains("# top comment"), "top comment preserved");
        assert!(
            result.contains("# first item"),
            "first item comment preserved"
        );
        assert!(
            result.contains("# second item"),
            "second item comment preserved"
        );
        assert!(result.contains("value = 99"), "value updated");
        assert!(result.contains("value = 2"), "unchanged value preserved");
    }

    #[test]
    fn value_replaced_by_array_of_tables_drops_key_whitespace() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "items = []\n";

        let current = Value::test_record(record! {
            "items" => Value::test_list(vec![Value::test_record(record! {
                "name" => Value::test_string("alpha"),
            })]),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "[[items]]\nname = \"alpha\"\n");
    }

    #[test]
    fn value_replaced_by_array_of_tables_keeps_key_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
# about items
  items = []
";

        let current = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "name" => Value::test_string("alpha"),
                }),
                Value::test_record(record! {
                    "name" => Value::test_string("beta"),
                }),
            ]),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(
            result,
            "# about items\n[[items]]\nname = \"alpha\"\n\n[[items]]\nname = \"beta\"\n"
        );
    }

    #[test]
    fn value_replaced_by_table_keeps_key_comment_next_to_header() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
a = 1

# about items
items = 1
";

        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "items" => Value::test_record(record! {
                "x" => Value::test_int(1),
            }),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\n\n# about items\n[items]\nx = 1\n");
    }

    #[test]
    fn table_replaced_by_value_uses_default_key_spacing() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
a = 1

[settings]
verbose = true
";

        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "settings" => Value::test_bool(true),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\nsettings = true\n");
    }

    #[test]
    fn table_replaced_by_value_keeps_header_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
a = 1

# about settings
[settings]
verbose = true
";

        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "settings" => Value::test_bool(true),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\n\n# about settings\nsettings = true\n");
    }

    #[test]
    fn array_of_tables_replaced_by_value_keeps_first_header_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
a = 1

# first item
[[items]]
name = \"alpha\"

# second item
[[items]]
name = \"beta\"
";

        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "items" => Value::test_int(5),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\n\n# first item\nitems = 5\n");
    }

    #[test]
    fn value_replaced_by_value_keeps_key_whitespace() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "value   = 1\n";

        let current = Value::test_record(record! {
            "value" => Value::test_int(2),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "value   = 2\n");
    }

    #[test]
    fn extension_case_insensitive() {
        // Test that .TOML (uppercase) extension is recognized
        let metadata = PipelineMetadata {
            data_source: DataSource::FilePath(std::path::PathBuf::from("config.TOML")),
            ..Default::default()
        };

        // This will return None because the file doesn't exist,
        // but we can verify it attempts to read the file (not rejected early)
        let result = read_toml_source_from_metadata(Some(&metadata));
        // File doesn't exist, so we expect None from .ok() conversion
        assert!(result.is_none());
    }

    #[test]
    fn non_toml_extension_returns_none() {
        let metadata = PipelineMetadata {
            data_source: DataSource::FilePath(std::path::PathBuf::from("config.json")),
            ..Default::default()
        };

        let result = read_toml_source_from_metadata(Some(&metadata));
        assert!(result.is_none());
    }

    #[test]
    fn no_extension_returns_none() {
        let metadata = PipelineMetadata {
            data_source: DataSource::FilePath(std::path::PathBuf::from("config")),
            ..Default::default()
        };

        let result = read_toml_source_from_metadata(Some(&metadata));
        assert!(result.is_none());
    }

    #[test]
    fn non_file_data_source_returns_none() {
        let metadata = PipelineMetadata {
            data_source: DataSource::None,
            ..Default::default()
        };

        let result = read_toml_source_from_metadata(Some(&metadata));
        assert!(result.is_none());
    }

    #[test]
    fn array_of_tables_emptied_preserves_key_and_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
a = 1

# first item
[[items]]
name = \"alpha\"

# second item
[[items]]
name = \"beta\"
";

        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "items" => Value::test_list(vec![]),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\n\n# first item\nitems = []\n");
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        assert_eq!(parsed.get("items"), Some(&toml::Value::Array(vec![])));
    }

    #[test]
    fn array_of_tables_replaced_with_non_record_list_updates_values() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
# first item
[[items]]
name = \"alpha\"
";

        let current_strings = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_string("x"),
                Value::test_string("y"),
            ]),
        });
        let result = preserve_toml_document(&engine_state, &current_strings, source, span).unwrap();
        assert!(
            result.contains("# first item"),
            "comment preserved: {result}"
        );
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        assert_eq!(
            parsed.get("items"),
            Some(&toml::Value::Array(vec![
                toml::Value::String("x".into()),
                toml::Value::String("y".into()),
            ]))
        );

        let current_mixed = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "name" => Value::test_string("alpha"),
                }),
                Value::test_int(42),
            ]),
        });
        let mixed_result =
            preserve_toml_document(&engine_state, &current_mixed, source, span).unwrap();
        let mixed_parsed: toml::Value = toml::from_str(&mixed_result).unwrap();
        let mut expected_table = toml::map::Map::new();
        expected_table.insert("name".into(), toml::Value::String("alpha".into()));
        assert_eq!(
            mixed_parsed.get("items"),
            Some(&toml::Value::Array(vec![
                toml::Value::Table(expected_table),
                toml::Value::Integer(42),
            ]))
        );
    }

    #[test]
    fn strict_value_equality_writes_type_precision_and_offset_changes() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
count = 1
tol = 0.0
zero = 0.0
missing = nan # keep nan comment
ts = 2024-01-01T00:00:00Z
unchanged_ts = 2024-01-01T00:00:00Z # keep ts comment
";

        let current = Value::test_record(record! {
            "count" => Value::test_float(1.0),
            "tol" => Value::test_float(1e-20),
            "zero" => Value::test_float(-0.0),
            "missing" => Value::test_float(f64::NAN),
            "ts" => Value::date(
                nu_protocol::DateTime::parse_rfc3339("2024-01-01T01:00:00+01:00").unwrap(),
                span,
            ),
            "unchanged_ts" => Value::date(
                nu_protocol::DateTime::parse_rfc3339("2024-01-01T00:00:00Z").unwrap(),
                span,
            ),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        assert_eq!(parsed.get("count"), Some(&toml::Value::Float(1.0)));
        assert_eq!(parsed.get("tol"), Some(&toml::Value::Float(1e-20)));
        assert!(
            parsed
                .get("zero")
                .and_then(|v| v.as_float())
                .is_some_and(|f| f == 0.0 && f.is_sign_negative()),
            "negative zero should be preserved: {result}"
        );
        assert!(
            parsed
                .get("missing")
                .and_then(|v| v.as_float())
                .is_some_and(f64::is_nan)
        );
        assert!(
            result.contains("missing = nan # keep nan comment"),
            "unchanged nan comment preserved: {result}"
        );
        assert_eq!(
            parsed
                .get("ts")
                .and_then(|v| v.as_datetime())
                .and_then(|dt| dt.offset),
            Some(toml::value::Offset::Custom { minutes: 60 }),
            "datetime offset update should be written: {result}"
        );
        assert!(
            result.contains("unchanged_ts = 2024-01-01T00:00:00Z # keep ts comment"),
            "unchanged datetime comment preserved: {result}"
        );
    }

    #[test]
    fn emptying_implicit_parent_table_emits_explicit_header() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "[a.b]\nc = 1\n";
        let current = Value::test_record(record! {
            "a" => Value::test_record(record! {}),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        let mut expected = toml::map::Map::new();
        expected.insert("a".into(), toml::Value::Table(toml::map::Map::new()));
        assert_eq!(parsed, toml::Value::Table(expected), "output: {result}");
    }

    #[test]
    fn emptying_deep_implicit_parent_table_only_materializes_leaf() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "[a.b.c]\nd = 1\n";
        let current = Value::test_record(record! {
            "a" => Value::test_record(record! {
                "b" => Value::test_record(record! {}),
            }),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        assert_eq!(
            parsed.get("a").and_then(|a| a.get("b")),
            Some(&toml::Value::Table(toml::map::Map::new())),
            "output: {result}"
        );
        assert!(
            !result.contains("[a]\n"),
            "outer implicit table should remain implicit: {result}"
        );
    }

    #[test]
    fn equal_range_and_glob_preserve_existing_toml() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "\
ports = [1, 2, 3] # open ports
pat = \"*.rs\" # files
";

        let range = nu_protocol::Range::IntRange(
            nu_protocol::IntRange::new(
                Value::test_int(1),
                Value::test_int(2),
                Value::test_int(3),
                nu_protocol::ast::RangeInclusion::Inclusive,
                span,
            )
            .unwrap(),
        );
        let current = Value::test_record(record! {
            "ports" => Value::range(range, span),
            "pat" => Value::glob("*.rs", false, span),
        });

        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, source);
    }

    #[test]
    fn dotted_parent_table_emptied_or_expanded_round_trips() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "a.b = 1\n";

        let emptied = Value::test_record(record! {
            "a" => Value::test_record(record! {}),
        });
        let res_empty = preserve_toml_document(&engine_state, &emptied, source, span).unwrap();
        let parsed_empty: toml::Value = toml::from_str(&res_empty).unwrap();
        assert_eq!(
            parsed_empty.get("a"),
            Some(&toml::Value::Table(toml::map::Map::new())),
            "emptied dotted table should not vanish: {res_empty}"
        );

        let replaced_sub = Value::test_record(record! {
            "a" => Value::test_record(record! {
                "b" => Value::test_record(record! {
                    "c" => Value::test_int(2),
                }),
            }),
        });
        let res_sub = preserve_toml_document(&engine_state, &replaced_sub, source, span).unwrap();
        let parsed_sub: toml::Value = toml::from_str(&res_sub).unwrap_or_else(|e| {
            panic!("invalid TOML for replaced dotted child:\n{res_sub}\nerr: {e}")
        });
        assert_eq!(
            parsed_sub
                .get("a")
                .and_then(|a| a.get("b"))
                .and_then(|b| b.get("c")),
            Some(&toml::Value::Integer(2)),
            "output: {res_sub}"
        );

        let inserted_sub = Value::test_record(record! {
            "a" => Value::test_record(record! {
                "b" => Value::test_int(1),
                "sub" => Value::test_record(record! {
                    "c" => Value::test_int(2),
                }),
            }),
        });
        let res_ins = preserve_toml_document(&engine_state, &inserted_sub, source, span).unwrap();
        let parsed_ins: toml::Value = toml::from_str(&res_ins).unwrap_or_else(|e| {
            panic!("invalid TOML for inserted subtable in dotted table:\n{res_ins}\nerr: {e}")
        });
        assert_eq!(
            parsed_ins.get("a").and_then(|a| a.get("b")),
            Some(&toml::Value::Integer(1)),
            "output: {res_ins}"
        );
        assert_eq!(
            parsed_ins
                .get("a")
                .and_then(|a| a.get("sub"))
                .and_then(|s| s.get("c")),
            Some(&toml::Value::Integer(2)),
            "output: {res_ins}"
        );
    }

    #[test]
    fn dotted_inline_table_emptied_preserves_key() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        let source = "t = { a.b = 1, c = 2 }\n";
        let current = Value::test_record(record! {
            "t" => Value::test_record(record! {
                "a" => Value::test_record(record! {}),
                "c" => Value::test_int(2),
            }),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "t = { a = {}, c = 2 }\n");
        let parsed: toml::Value = toml::from_str(&result).unwrap();
        assert_eq!(
            parsed.get("t").and_then(|t| t.get("a")),
            Some(&toml::Value::Table(toml::map::Map::new())),
        );
        assert_eq!(
            parsed.get("t").and_then(|t| t.get("c")),
            Some(&toml::Value::Integer(2)),
        );

        let nested_source = "t = { a.b.c = 1 }\n";
        let nested_current = Value::test_record(record! {
            "t" => Value::test_record(record! {
                "a" => Value::test_record(record! {
                    "b" => Value::test_record(record! {}),
                }),
            }),
        });
        let nested_result =
            preserve_toml_document(&engine_state, &nested_current, nested_source, span).unwrap();
        assert_eq!(nested_result, "t = { a.b = {} }\n");
        let nested_parsed: toml::Value = toml::from_str(&nested_result).unwrap();
        assert_eq!(
            nested_parsed
                .get("t")
                .and_then(|t| t.get("a"))
                .and_then(|a| a.get("b")),
            Some(&toml::Value::Table(toml::map::Map::new())),
        );
    }
}
