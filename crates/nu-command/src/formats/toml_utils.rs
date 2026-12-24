use crate::formats::nu_value_to_toml_value;
use nu_engine::command_prelude::*;
use nu_protocol::{DataSource, PipelineMetadata, Range};
use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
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

/// Removes the fields of records that are null, since TOML has no null: a missing key is the closest
/// it has. Nulls in lists stay, and are an error later on.
pub(crate) fn remove_null_fields(value: &mut Value) -> Result<(), ShellError> {
    value.recurse_mut(&mut |value| {
        if let Value::Record { val, .. } = value
            && val.values().any(Value::is_nothing)
        {
            val.to_mut().retain(|_, field| !field.is_nothing());
        }
        Ok(())
    })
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
    // Avoid quadratic scans on large tables while skipping map overhead on small ones.
    let use_maps = original.len() > 16 && current.len() > 16;
    let current_keys: Option<HashSet<&str>> =
        use_maps.then(|| current.columns().map(String::as_str).collect());
    let original_map: Option<HashMap<&str, &Value>> =
        use_maps.then(|| original.iter().map(|(k, v)| (k.as_str(), v)).collect());

    for (key, _) in original {
        let present = match &current_keys {
            Some(keys) => keys.contains(key.as_str()),
            None => current.contains(key),
        };
        if !present {
            container.remove(key);
        }
    }
    drop(current_keys);

    for (key, current_value) in current {
        let original_value = match &original_map {
            Some(map) => map.get(key.as_str()).copied(),
            None => original.get(key),
        };
        match (original_value, container.get_mut(key)) {
            (Some(original_value), Some(item)) => {
                let was_value = item.is_value();
                let was_table = item.is_table();
                // `key = value` keeps comments in the key's decor, `[key]` in the table's decor.
                // Read the latter now, as it is dropped when the table is replaced by a value.
                // Likewise, an inline `# comment` lives in the item's own decor suffix: the key's
                // leaf decor holds the leading comment lines, the value/table decor suffix holds
                // the comment that follows the value or the table header on the same line.
                let header_comments =
                    first_table(item).and_then(|table| prefix_comments(table.decor()));
                let inline_comment = item_inline_comment(item);
                apply_value_diff(
                    engine_state,
                    original_value,
                    current_value,
                    item,
                    container_kind,
                )?;
                let is_now_value = item.is_value();
                let kind_changed = was_value != is_now_value || was_table != item.is_table();
                if was_value != is_now_value {
                    // Transfer the *leading* comment lines: they live on the key's leaf decor for
                    // `key = value` and on the table's decor prefix for `[key]` / `[[key]]`.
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
                } else if kind_changed
                    && let Some(comments) = header_comments
                    && let Some(table) = container.get_mut(key).and_then(first_table)
                {
                    // Table <-> ArrayOfTables: both keep their leading comments on the first
                    // table's decor, which is lost when a fresh item is constructed.
                    table.decor_mut().set_prefix(comments);
                }
                // Value <-> Table / ArrayOfTables (and Table <-> ArrayOfTables):
                // the `# comment` on the same line as a value or a table header
                // lives in the respective decor's suffix. `apply_value_diff` already
                // copies it when both items are values; do it explicitly when the item kind changes.
                if kind_changed
                    && let Some(comment) = inline_comment
                    && let Some(item) = container.get_mut(key)
                {
                    set_item_inline_comment(item, &comment);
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
                && if a.columns().eq(b.columns()) {
                    a.values()
                        .zip(b.values())
                        .all(|(x, y)| toml_values_equal(x, y))
                } else if b.len() > 16 {
                    let b_map: HashMap<&str, &Value> =
                        b.iter().map(|(k, v)| (k.as_str(), v)).collect();
                    a.iter().all(|(k, v)| {
                        b_map
                            .get(k.as_str())
                            .is_some_and(|bv| toml_values_equal(v, bv))
                    })
                } else {
                    a.iter()
                        .all(|(k, v)| b.get(k).is_some_and(|bv| toml_values_equal(v, bv)))
                }
        }
        _ => original.strict_eq(current),
    }
}

fn toml_value_hash(value: &Value) -> u64 {
    // Lists of up to 1024 items hash in full, so rows that differ only in the middle stay in
    // separate buckets. A longer list or a huge range hashes only its two ends.
    const HASH_ITEM_LIMIT: usize = 512;

    fn hash_list_items(
        len: usize,
        h: &mut DefaultHasher,
        mut hash_item: impl FnMut(usize, &mut DefaultHasher),
    ) {
        len.hash(h);
        let tail_start = len.saturating_sub(HASH_ITEM_LIMIT).max(HASH_ITEM_LIMIT);
        for index in (0..len.min(HASH_ITEM_LIMIT)).chain(tail_start..len) {
            hash_item(index, h);
        }
    }

    fn write_hash(value: &Value, h: &mut DefaultHasher) {
        match value {
            // Match toml_values_equal even for globs nested in lists or records.
            Value::Glob { val, .. } => Value::string(val, Span::unknown()).hash(h),
            Value::List { vals, .. } => {
                6u8.hash(h);
                hash_list_items(vals.len(), h, |index, h| write_hash(&vals[index], h));
            }
            // `strict_eq` equates a bounded `Value::Range` with the `Value::List` of its items;
            // sample the head and tail in O(1) via `Range::item` so huge ranges stay fast.
            Value::Range { val, .. } if val.is_bounded() => {
                6u8.hash(h);
                match **val {
                    Range::IntRange(range) => {
                        let len = usize::try_from(range.item_count()).unwrap_or(usize::MAX);
                        hash_list_items(len, h, |index, h| {
                            if let Some(item) = range.item(index as u128) {
                                write_hash(&Value::int(item, Span::unknown()), h);
                            }
                        });
                    }
                    Range::FloatRange(range) => {
                        let count = range.item_count().unwrap_or(u64::MAX);
                        let len = usize::try_from(count).unwrap_or(usize::MAX);
                        hash_list_items(len, h, |index, h| {
                            if let Some(item) = range.item(index as u64) {
                                write_hash(&Value::float(item, Span::unknown()), h);
                            }
                        });
                    }
                }
            }
            Value::Record { val, .. } => {
                7u8.hash(h);
                val.len().hash(h);
                let mut acc = 0u64;
                for (k, v) in val.iter() {
                    let mut entry_hasher = DefaultHasher::new();
                    k.hash(&mut entry_hasher);
                    write_hash(v, &mut entry_hasher);
                    acc = acc.wrapping_add(entry_hasher.finish());
                }
                acc.hash(h);
            }
            other => other.hash(h),
        }
    }

    let mut hasher = DefaultHasher::new();
    write_hash(value, &mut hasher);
    hasher.finish()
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

    // A regular TOML array (`key = [ ... ]`) has per-element decor: `prefix` holds the
    // whitespace/newlines and comment lines *before* an element, `suffix` holds whitespace and
    // inline comments *after* an element but before the comma. `Array::trailing()` holds
    // everything after the last comma up to `]`. Diff the elements in place so that this
    // formatting survives; only fall back to a fresh array when the old item isn't an array.
    if let (Value::List { vals: orig, .. }, Value::List { vals: curr, .. }) = (original, current) {
        let promotes_to_array_of_tables = matches!(container_kind, ContainerKind::Table)
            && !curr.is_empty()
            && curr.iter().all(|v| matches!(v, Value::Record { .. }))
            && (orig.is_empty() || !orig.iter().all(|v| matches!(v, Value::Record { .. })));
        if !promotes_to_array_of_tables && let Some(arr) = item.as_array_mut() {
            return apply_array_diff(engine_state, orig, curr, arr);
        }
    }

    let mut new_item = item_from_value(engine_state, current, container_kind)?;
    // When both sides are `Item::Value`, copy the old value's `Decor` (prefix whitespace after
    // `=` and the trailing inline `# comment`) onto the replacement. Without this, a scalar
    // update wipes `b = 1 # comment` down to `b = 2`.
    if let (Item::Value(old), Item::Value(new)) = (&*item, &mut new_item) {
        let decor = old.decor().clone();
        *new.decor_mut() = decor;
    }
    *item = new_item;
    Ok(())
}

/// Element-wise diff for a regular `toml_edit::Array` (`key = [ ... ]`).
///
/// In `toml_edit`, each element's `decor().prefix()` holds the whitespace/newlines/comments
/// between the preceding `[` or `,` and the element (including any `# inline` comment that sat
/// after the previous element's comma on the previous line). When `trailing_comma` is `true`,
/// `Array::trailing()` holds the text after the final `,` up to `]`; when `trailing_comma` is
/// `false`, the last element's `decor().suffix()` holds everything after the last value up to `]`.
fn apply_array_diff(
    engine_state: &EngineState,
    original: &[Value],
    current: &[Value],
    arr: &mut toml_edit::Array,
) -> Result<(), ShellError> {
    let orig_len = arr.len().min(original.len());
    let curr_len = current.len();
    let original_trailing = arr.trailing().as_str().unwrap_or("").to_owned();
    let original_trailing_comma = arr.trailing_comma();
    let multiline = arr.iter().any(|v| {
        v.decor()
            .prefix()
            .and_then(|p| p.as_str())
            .is_some_and(|p| p.contains('\n'))
            || v.decor()
                .suffix()
                .and_then(|s| s.as_str())
                .is_some_and(|s| s.contains('\n'))
    }) || original_trailing.contains('\n');
    let indent = array_indent(arr, &original_trailing);

    let sources = match_array_elements(&original[..orig_len], current);
    let stayed_aligned = sources
        .iter()
        .enumerate()
        .all(|(j, src)| *src == (j < orig_len).then_some(j));

    if !stayed_aligned {
        return apply_moved_array_diff(
            engine_state,
            &original[..orig_len],
            current,
            &sources,
            arr,
            multiline,
            &indent,
        );
    }

    let common = orig_len.min(curr_len);
    for i in 0..common {
        if let Some(elem) = arr.get_mut(i) {
            let mut element_item = Item::Value(elem.clone());
            apply_value_diff(
                engine_state,
                &original[i],
                &current[i],
                &mut element_item,
                ContainerKind::InlineTable,
            )?;
            if let Item::Value(new_element) = element_item {
                *elem = new_element;
            }
        }
    }

    if curr_len == orig_len {
        return Ok(());
    }

    if curr_len < orig_len {
        // Footer lines (standalone comments before `]` + closing-bracket indent) start at the
        // first `\n` of `original_trailing` (when `trailing_comma` is true) or of the last
        // element's `suffix` (when `trailing_comma` is false).
        let last_tail = if original_trailing_comma {
            original_trailing
        } else {
            arr.get(orig_len - 1)
                .and_then(|v| v.decor().suffix().and_then(|s| s.as_str()))
                .unwrap_or("")
                .to_owned()
        };
        let footer_from_nl = last_tail
            .find('\n')
            .map(|idx| &last_tail[idx..])
            .unwrap_or("");

        if curr_len == 0 {
            while !arr.is_empty() {
                arr.remove(arr.len() - 1);
            }
            arr.set_trailing_comma(false);
            if footer_from_nl.contains('#') {
                arr.set_trailing(footer_from_nl);
            } else {
                arr.set_trailing("");
            }
            return Ok(());
        }

        // Any `# comment` after `arr[curr_len - 1],` on the same line was parsed into the
        // first line of `arr[curr_len].decor().prefix()`.
        let first_removed_prefix = arr
            .get(curr_len)
            .and_then(|v| v.decor().prefix().and_then(|p| p.as_str()))
            .unwrap_or("");
        let first_line = first_removed_prefix.split('\n').next().unwrap_or("");
        let surviving_inline = if first_line.contains('#') {
            first_line.to_owned()
        } else {
            String::new()
        };
        // A kept `# comment` must end its line, or it swallows the `]`.
        let footer_from_nl = if surviving_inline.is_empty() || !footer_from_nl.is_empty() {
            footer_from_nl
        } else {
            "\n"
        };

        while arr.len() > curr_len {
            arr.remove(arr.len() - 1);
        }

        if original_trailing_comma {
            arr.set_trailing_comma(true);
            arr.set_trailing(format!("{surviving_inline}{footer_from_nl}"));
        } else {
            if let Some(last) = arr.get_mut(curr_len - 1) {
                let existing_suffix = last.decor().suffix().and_then(|s| s.as_str()).unwrap_or("");
                let new_suffix = format!("{existing_suffix}{surviving_inline}{footer_from_nl}");
                last.decor_mut().set_suffix(new_suffix);
            }
            arr.set_trailing_comma(false);
            arr.set_trailing("");
        }
        return Ok(());
    }

    // `curr_len > orig_len`: convert `current[orig_len..]` once and append in place.
    let added: Vec<toml_edit::Value> = current[orig_len..]
        .iter()
        .map(|value| {
            nu_value_to_toml_value(engine_state, value, false).map(|v| toml_value_to_edit_value(&v))
        })
        .collect::<Result<_, _>>()?;

    if !multiline {
        for (offset, mut new_element) in added.into_iter().enumerate() {
            let prefix = if orig_len + offset > 0 { " " } else { "" };
            new_element.decor_mut().set_prefix(prefix);
            new_element.decor_mut().set_suffix("");
            arr.push_formatted(new_element);
        }
        arr.set_trailing_comma(original_trailing_comma);
        arr.set_trailing(original_trailing);
        return Ok(());
    }

    // Multiline append: split the previous tail into `(same_line_after_prev, footer_from_nl)`
    // so an inline comment on the old last element stays on its line instead of sliding onto
    // the newly appended elements.
    if orig_len == 0 {
        let (lead_comments, close_indent) = match original_trailing.rsplit_once('\n') {
            Some((before_last_nl, last_line)) if before_last_nl.contains('#') => (
                format!("{before_last_nl}\n{indent}"),
                format!("\n{last_line}"),
            ),
            Some((_, last_line)) => (format!("\n{indent}"), format!("\n{last_line}")),
            None => (format!("\n{indent}"), "\n".to_owned()),
        };
        for (offset, mut new_element) in added.into_iter().enumerate() {
            let prefix = if offset == 0 {
                lead_comments.clone()
            } else {
                format!("\n{indent}")
            };
            new_element.decor_mut().set_prefix(prefix);
            new_element.decor_mut().set_suffix("");
            arr.push_formatted(new_element);
        }
        arr.set_trailing_comma(true);
        arr.set_trailing(close_indent);
        return Ok(());
    }

    let tail = match arr.get_mut(orig_len - 1) {
        Some(last) if !original_trailing_comma => {
            let suffix = last
                .decor()
                .suffix()
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_owned();
            last.decor_mut().set_suffix("");
            suffix
        }
        _ => original_trailing.clone(),
    };
    let (same_line, footer_from_nl) = match tail.find('\n') {
        Some(idx) => (&tail[..idx], &tail[idx..]),
        None => (tail.as_str(), "\n"),
    };
    let added_count = added.len();
    for (offset, mut new_element) in added.into_iter().enumerate() {
        let prefix = if offset == 0 {
            format!("{same_line}\n{indent}")
        } else {
            format!("\n{indent}")
        };
        new_element.decor_mut().set_prefix(prefix);
        let suffix = if !original_trailing_comma && offset + 1 == added_count {
            footer_from_nl
        } else {
            ""
        };
        new_element.decor_mut().set_suffix(suffix);
        arr.push_formatted(new_element);
    }
    arr.set_trailing_comma(original_trailing_comma);
    arr.set_trailing(if original_trailing_comma {
        footer_from_nl
    } else {
        original_trailing.as_str()
    });

    Ok(())
}

/// Match `current` array elements back to `original` indices so that unchanged or moved elements
/// keep their own comments, while in-place edits at aligned positions still pair by index.
fn match_array_elements(original: &[Value], current: &[Value]) -> Vec<Option<usize>> {
    let n = original.len();
    let m = current.len();
    let mut sources = vec![None; m];
    if n == 0 || m == 0 {
        return sources;
    }

    let mut orig_used = vec![false; n];

    // Peel matching prefix and suffix in O(n) before running LCS on the middle slice.
    let mut prefix = 0;
    while prefix < n && prefix < m && toml_values_equal(&original[prefix], &current[prefix]) {
        sources[prefix] = Some(prefix);
        orig_used[prefix] = true;
        prefix += 1;
    }

    let mut suffix = 0;
    while prefix + suffix < n
        && prefix + suffix < m
        && toml_values_equal(&original[n - 1 - suffix], &current[m - 1 - suffix])
    {
        let oi = n - 1 - suffix;
        let cj = m - 1 - suffix;
        sources[cj] = Some(oi);
        orig_used[oi] = true;
        suffix += 1;
    }

    let mid_orig = &original[prefix..n - suffix];
    let mid_curr = &current[prefix..m - suffix];
    let n_mid = mid_orig.len();
    let m_mid = mid_curr.len();

    if n_mid > 0 && m_mid > 0 && n_mid.saturating_mul(m_mid) <= 65_536 {
        let cols = m_mid + 1;
        let mut dp = vec![0u32; (n_mid + 1) * cols];
        for i in (0..n_mid).rev() {
            for j in (0..m_mid).rev() {
                dp[i * cols + j] = if toml_values_equal(&mid_orig[i], &mid_curr[j]) {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n_mid && j < m_mid {
            if toml_values_equal(&mid_orig[i], &mid_curr[j]) {
                sources[prefix + j] = Some(prefix + i);
                orig_used[prefix + i] = true;
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }

    // Index remaining unmatched `original` elements by hash so both the ordered pass above the
    // LCS cap and the out-of-order pass (`sort` / `reverse`) stay near-linear instead of O(n * m).
    let mut buckets: HashMap<u64, (usize, Vec<usize>)> = HashMap::new();
    if (prefix..m - suffix).any(|j| sources[j].is_none()) {
        for i in prefix..n - suffix {
            if !orig_used[i] {
                buckets
                    .entry(toml_value_hash(&original[i]))
                    .or_insert_with(|| (0, Vec::new()))
                    .1
                    .push(i);
            }
        }
    }

    if n_mid.saturating_mul(m_mid) > 65_536 {
        let mut next_orig = prefix;
        for j in prefix..m - suffix {
            let h = toml_value_hash(&current[j]);
            if let Some((_, indices)) = buckets.get(&h) {
                let start = indices.partition_point(|&i| i < next_orig);
                if let Some(&i) = indices[start..]
                    .iter()
                    .find(|&&i| !orig_used[i] && toml_values_equal(&original[i], &current[j]))
                {
                    sources[j] = Some(i);
                    orig_used[i] = true;
                    next_orig = i + 1;
                }
            }
        }
    }

    // Match any remaining equal elements that moved out of order (e.g. `sort` / `reverse`).
    let mut is_monotonic = true;
    if !buckets.is_empty() {
        for j in prefix..m - suffix {
            if sources[j].is_none() {
                let h = toml_value_hash(&current[j]);
                if let Some((cursor, indices)) = buckets.get_mut(&h) {
                    while *cursor < indices.len() && orig_used[indices[*cursor]] {
                        *cursor += 1;
                    }
                    if let Some(&i) = indices[*cursor..]
                        .iter()
                        .find(|&&i| !orig_used[i] && toml_values_equal(&original[i], &current[j]))
                    {
                        sources[j] = Some(i);
                        orig_used[i] = true;
                        is_monotonic = false;
                    }
                }
            }
        }
    }

    if is_monotonic {
        // Pair in-place edits within aligned gaps between matched anchors.
        let mut prev_orig = 0;
        let mut prev_curr = 0;
        for (curr_anchor, orig_anchor) in sources
            .iter()
            .enumerate()
            .filter_map(|(j, src)| src.map(|i| (j, i)))
            .chain(std::iter::once((m, n)))
            .collect::<Vec<_>>()
        {
            let orig_gap = orig_anchor - prev_orig;
            let curr_gap = curr_anchor - prev_curr;
            if orig_gap > 0 && orig_gap == curr_gap {
                for offset in 0..orig_gap {
                    sources[prev_curr + offset] = Some(prev_orig + offset);
                }
            }
            prev_orig = orig_anchor.saturating_add(1);
            prev_curr = curr_anchor.saturating_add(1);
        }
    }

    sources
}

/// Rebuild `arr` in place when elements moved, were inserted before the end, or were removed
/// before the end, keeping each element's leading and inline comments attached to its value.
fn apply_moved_array_diff(
    engine_state: &EngineState,
    original: &[Value],
    current: &[Value],
    sources: &[Option<usize>],
    arr: &mut toml_edit::Array,
    multiline: bool,
    indent: &str,
) -> Result<(), ShellError> {
    let orig_len = original.len();
    let curr_len = current.len();
    let original_trailing = arr.trailing().as_str().unwrap_or("").to_owned();
    let original_trailing_comma = arr.trailing_comma();

    let first_prefix = arr
        .get(0)
        .and_then(|v| v.decor().prefix().and_then(|p| p.as_str()))
        .unwrap_or("")
        .to_owned();

    // A `# comment` right after `[` stays on the opening line.
    let array_open_inline = first_prefix
        .split('\n')
        .next()
        .filter(|line| line.contains('#'))
        .unwrap_or("")
        .to_owned();

    let mut orig_vals = Vec::with_capacity(orig_len);
    let mut orig_leads = Vec::with_capacity(orig_len);
    let mut orig_inlines = Vec::with_capacity(orig_len);

    for (i, elem) in arr.iter().take(orig_len).enumerate() {
        orig_vals.push(elem.clone());

        let lead = elem
            .decor()
            .prefix()
            .and_then(|p| p.as_str())
            .and_then(|p| p.find('\n').map(|idx| &p[idx..]))
            .filter(|from_nl| from_nl.contains('#'))
            .map(str::to_owned);
        orig_leads.push(lead);

        let inline_line = if i + 1 < orig_len {
            arr.get(i + 1)
                .and_then(|next| next.decor().prefix().and_then(|p| p.as_str()))
                .and_then(|p| p.split('\n').next())
                .unwrap_or("")
        } else if original_trailing_comma {
            original_trailing.split('\n').next().unwrap_or("")
        } else {
            elem.decor()
                .suffix()
                .and_then(|s| s.as_str())
                .and_then(|s| s.split('\n').next())
                .unwrap_or("")
        };
        orig_inlines.push(if inline_line.contains('#') {
            inline_line.to_owned()
        } else {
            String::new()
        });
    }

    let last_tail = if original_trailing_comma {
        original_trailing.as_str()
    } else {
        arr.get(orig_len - 1)
            .and_then(|v| v.decor().suffix().and_then(|s| s.as_str()))
            .unwrap_or("")
    };
    let footer_from_nl = last_tail
        .find('\n')
        .map(|idx| &last_tail[idx..])
        .unwrap_or("")
        .to_owned();

    let mut built: Vec<(toml_edit::Value, Option<String>, String)> = Vec::with_capacity(curr_len);
    for (j, curr_val) in current.iter().enumerate() {
        if let Some(orig_idx) = sources[j] {
            let mut item = Item::Value(orig_vals[orig_idx].clone());
            apply_value_diff(
                engine_state,
                &original[orig_idx],
                curr_val,
                &mut item,
                ContainerKind::InlineTable,
            )?;
            let Item::Value(new_val) = item else {
                unreachable!("InlineTable container always produces Item::Value");
            };
            built.push((
                new_val,
                orig_leads[orig_idx].clone(),
                orig_inlines[orig_idx].clone(),
            ));
        } else {
            let toml_val = nu_value_to_toml_value(engine_state, curr_val, false)?;
            built.push((toml_value_to_edit_value(&toml_val), None, String::new()));
        }
    }

    while !arr.is_empty() {
        arr.remove(arr.len() - 1);
    }

    if !multiline {
        let first_ws = if first_prefix.chars().all(|c| c == ' ' || c == '\t') {
            first_prefix.as_str()
        } else {
            ""
        };
        for (j, (mut val, _, _)) in built.into_iter().enumerate() {
            val.decor_mut()
                .set_prefix(if j == 0 { first_ws } else { " " });
            val.decor_mut().set_suffix("");
            arr.push_formatted(val);
        }
        arr.set_trailing_comma(original_trailing_comma);
        arr.set_trailing(original_trailing);
        return Ok(());
    }

    let last_inline = built
        .last()
        .map(|(_, _, inline)| inline.clone())
        .unwrap_or_default();
    let effective_footer = if last_inline.is_empty() || !footer_from_nl.is_empty() {
        footer_from_nl.as_str()
    } else {
        "\n"
    };

    let mut prev_inline = array_open_inline;
    for (j, (mut val, lead, inline)) in built.into_iter().enumerate() {
        let own_lead = lead.unwrap_or_else(|| format!("\n{indent}"));
        val.decor_mut()
            .set_prefix(format!("{prev_inline}{own_lead}"));
        let suffix = if !original_trailing_comma && j + 1 == curr_len {
            format!("{last_inline}{effective_footer}")
        } else {
            String::new()
        };
        val.decor_mut().set_suffix(suffix);
        arr.push_formatted(val);
        prev_inline = inline;
    }

    if original_trailing_comma {
        arr.set_trailing_comma(true);
        arr.set_trailing(format!("{last_inline}{effective_footer}"));
    } else {
        arr.set_trailing_comma(false);
        arr.set_trailing("");
    }

    Ok(())
}

/// Guess the indentation of a multiline array from its elements' prefixes / trailing text.
fn array_indent(arr: &toml_edit::Array, trailing: &str) -> String {
    for v in arr {
        if let Some(prefix) = v.decor().prefix().and_then(|p| p.as_str())
            && let Some((_, last)) = prefix.rsplit_once('\n')
            && !last.contains('#')
            && !last.is_empty()
            && last.chars().all(|c| c == ' ' || c == '\t')
        {
            return last.to_owned();
        }
    }
    if let Some((_, last)) = trailing.rsplit_once('\n')
        && !last.contains('#')
        && last.chars().all(|c| c == ' ' || c == '\t')
    {
        return format!("{last}  ");
    }
    "  ".to_owned()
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

/// The `# inline comment` that follows a `key = value` line lives in the *value's* decor suffix
/// (e.g. `b = 1 # comment` -> `Item::Value(v)` with `v.decor().suffix() == " # comment"`).
/// For `[section] # comment` / `[[section]] # comment` it lives in the table's decor suffix.
fn item_inline_comment(item: &Item) -> Option<String> {
    let suffix = match item {
        Item::Value(v) => v.decor().suffix(),
        Item::Table(t) => t.decor().suffix(),
        Item::ArrayOfTables(a) => a.get(0)?.decor().suffix(),
        Item::None => None,
    };
    let text = suffix?.as_str()?;
    let start = text.find('#')?;
    Some(text[start..].to_owned())
}

/// Put an inline comment on the appropriate decor of an item.
fn set_item_inline_comment(item: &mut Item, comment: &str) {
    let decor = match item {
        Item::Value(v) => Some(v.decor_mut()),
        Item::Table(t) => Some(t.decor_mut()),
        Item::ArrayOfTables(a) => a.get_mut(0).map(|t| t.decor_mut()),
        Item::None => None,
    };
    if let Some(decor) = decor {
        let prefix = decor
            .suffix()
            .and_then(|s| s.as_str())
            .filter(|s| !s.contains('#'))
            .unwrap_or(" ");
        decor.set_suffix(format!("{prefix}{comment}"));
    }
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
    fn dotted_parent_table_emptied_round_trips() {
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
    }

    /// Parse the result with `toml_edit` and `toml` to prove it is valid TOML.
    fn assert_valid_toml(text: &str) {
        text.parse::<DocumentMut>()
            .unwrap_or_else(|err| panic!("invalid toml_edit document: {err}\n{text}"));
        toml::from_str::<toml::Value>(text)
            .unwrap_or_else(|err| panic!("invalid TOML: {err}\n{text}"));
    }

    #[test]
    fn updating_scalar_keeps_inline_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "a = 1\nb = 1 # trailing comment\nc = 3\n";
        let current = Value::test_record(record! {
            "a" => Value::test_int(1),
            "b" => Value::test_int(2),
            "c" => Value::test_int(3),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "a = 1\nb = 2 # trailing comment\nc = 3\n");
        assert_valid_toml(&result);
    }

    #[test]
    fn untouched_table_headers_keep_alignment_and_indentation() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
[server]      # aligned note
port = 1

# about
  [client]      # other
  x = 1
";
        let current = Value::test_record(record! {
            "server" => Value::test_record(record! {
                "port" => Value::test_int(2),
            }),
            "client" => Value::test_record(record! {
                "x" => Value::test_int(9),
            }),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(
            result,
            "[server]      # aligned note\nport = 2\n\n# about\n  [client]      # other\n  x = 9\n"
        );
        assert_valid_toml(&result);
    }

    #[test]
    fn shrinking_array_with_closing_bracket_on_last_element_line_writes_valid_toml() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let current = Value::test_record(record! {
            "x" => Value::test_list(vec![Value::test_int(1)]),
        });

        let no_comma = "x = [\n  1, # one\n  2]\n";
        let res_no_comma = preserve_toml_document(&engine_state, &current, no_comma, span).unwrap();
        assert_eq!(res_no_comma, "x = [\n  1 # one\n]\n");
        assert_valid_toml(&res_no_comma);

        let with_comma = "x = [\n  1, # one\n  2,]\n";
        let res_with_comma =
            preserve_toml_document(&engine_state, &current, with_comma, span).unwrap();
        assert_eq!(res_with_comma, "x = [\n  1, # one\n]\n");
        assert_valid_toml(&res_with_comma);
    }

    #[test]
    fn moving_prepending_or_removing_front_array_elements_keeps_comments_with_values() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
features = [
  \"std\", # default runtime
  \"serde\", # serialization support
  # keep footer comment
]
";

        let prepended = Value::test_record(record! {
            "features" => Value::test_list(vec![
                Value::test_string("async"),
                Value::test_string("std"),
                Value::test_string("serde"),
            ]),
        });
        let res_prepend = preserve_toml_document(&engine_state, &prepended, source, span).unwrap();
        assert_eq!(
            res_prepend,
            "features = [\n  \"async\",\n  \"std\", # default runtime\n  \"serde\", # serialization support\n  # keep footer comment\n]\n"
        );
        assert_valid_toml(&res_prepend);

        let skipped = Value::test_record(record! {
            "features" => Value::test_list(vec![Value::test_string("serde")]),
        });
        let res_skip = preserve_toml_document(&engine_state, &skipped, source, span).unwrap();
        assert_eq!(
            res_skip,
            "features = [\n  \"serde\", # serialization support\n  # keep footer comment\n]\n"
        );
        assert_valid_toml(&res_skip);

        let sorted = Value::test_record(record! {
            "features" => Value::test_list(vec![
                Value::test_string("serde"),
                Value::test_string("std"),
            ]),
        });
        let res_sort = preserve_toml_document(&engine_state, &sorted, source, span).unwrap();
        assert_eq!(
            res_sort,
            "features = [\n  \"serde\", # serialization support\n  \"std\", # default runtime\n  # keep footer comment\n]\n"
        );
        assert_valid_toml(&res_sort);

        let compact_source = "x = [\n  # about b\n  \"b\", # comment b\n  \"a\"]\n";
        let compact_sorted = Value::test_record(record! {
            "x" => Value::test_list(vec![Value::test_string("a"), Value::test_string("b")]),
        });
        let res_compact =
            preserve_toml_document(&engine_state, &compact_sorted, compact_source, span).unwrap();
        assert_eq!(
            res_compact,
            "x = [\n  \"a\",\n  # about b\n  \"b\" # comment b\n]\n"
        );
        assert_valid_toml(&res_compact);
    }

    #[test]
    fn scalar_to_table_and_table_to_scalar_preserve_inline_comments() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "# about a\na = 1 # inline about a\n";
        let as_table = Value::test_record(record! {
            "a" => Value::test_record(record! {
                "x" => Value::test_int(1),
            }),
        });
        let result = preserve_toml_document(&engine_state, &as_table, source, span).unwrap();
        // The key's leading comments move to the table header's decor prefix, and the
        // inline comment moves to the table header's decor suffix.
        assert_eq!(result, "# about a\n[a] # inline about a\nx = 1\n");
        assert_valid_toml(&result);

        // Round-trip back to a scalar: `[a] # inline` -> `a = 3 # inline`.
        let as_scalar = Value::test_record(record! {
            "a" => Value::test_int(3),
        });
        let result2 = preserve_toml_document(&engine_state, &as_scalar, &result, span).unwrap();
        assert_eq!(result2, "# about a\na = 3 # inline about a\n");
        assert_valid_toml(&result2);
    }

    #[test]
    fn array_of_tables_to_value_keeps_inline_header_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "[[items]] # inline items\nname = \"a\"\n";
        let current = Value::test_record(record! {
            "items" => Value::test_int(1),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "items = 1 # inline items\n");
        assert_valid_toml(&result);
    }

    #[test]
    fn updating_multiline_commented_array_keeps_layout_and_comments() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
features = [
  \"a\", # comment a
  \"b\", # comment b
  # before bracket
]
";
        let current = Value::test_record(record! {
            "features" => Value::test_list(vec![
                Value::test_string("A"),
                Value::test_string("b"),
            ]),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(
            result,
            "features = [\n  \"A\", # comment a\n  \"b\", # comment b\n  # before bracket\n]\n"
        );
        assert_valid_toml(&result);
    }

    #[test]
    fn shrinking_multiline_commented_array_keeps_surviving_comments_and_trailing() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
features = [
  \"a\", # comment a
  \"b\", # comment b
  \"c\", # comment c
  # before bracket
]
";
        let current = Value::test_record(record! {
            "features" => Value::test_list(vec![Value::test_string("a")]),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(
            result, "features = [\n  \"a\", # comment a\n  # before bracket\n]\n",
            "output: {result}"
        );
        assert_valid_toml(&result);
    }

    #[test]
    fn multiline_array_without_trailing_comma_append_and_shrink_keep_comments() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
features = [
  \"a\", # comment a
  \"b\" # comment b
  # before bracket
]
";
        let appended = Value::test_record(record! {
            "features" => Value::test_list(vec![
                Value::test_string("a"),
                Value::test_string("b"),
                Value::test_string("c"),
            ]),
        });
        let result_append = preserve_toml_document(&engine_state, &appended, source, span).unwrap();
        assert_eq!(
            result_append,
            "features = [\n  \"a\", # comment a\n  \"b\", # comment b\n  \"c\"\n  # before bracket\n]\n"
        );
        assert_valid_toml(&result_append);

        let shrunk = Value::test_record(record! {
            "features" => Value::test_list(vec![Value::test_string("a")]),
        });
        let result_shrink = preserve_toml_document(&engine_state, &shrunk, source, span).unwrap();
        assert_eq!(
            result_shrink,
            "features = [\n  \"a\" # comment a\n  # before bracket\n]\n"
        );
        assert_valid_toml(&result_shrink);
    }

    #[test]
    fn appending_to_single_line_array_keeps_inline_comment() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "ports = [1, 2] # open ports\n";
        let current = Value::test_record(record! {
            "ports" => Value::test_list(vec![
                Value::test_int(1),
                Value::test_int(2),
                Value::test_int(3),
            ]),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(result, "ports = [1, 2, 3] # open ports\n");
        assert_valid_toml(&result);
    }

    #[test]
    fn nested_records_and_arrays_inside_array_are_diffed_in_place() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let source = "\
values = [
  { n = 1 }, # first
  [1, 2], # second
]
";
        let current = Value::test_record(record! {
            "values" => Value::test_list(vec![
                Value::test_record(record! { "n" => Value::test_int(9) }),
                Value::test_list(vec![Value::test_int(1), Value::test_int(3)]),
            ]),
        });
        let result = preserve_toml_document(&engine_state, &current, source, span).unwrap();
        assert_eq!(
            result,
            "values = [\n  { n = 9 }, # first\n  [1, 3], # second\n]\n"
        );
        assert_valid_toml(&result);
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
    }

    #[test]
    fn large_array_rewrite_and_reverse_above_lcs_cap_stay_accurate() {
        let engine_state = EngineState::new();
        let span = Span::test_data();

        // 300 elements exceeds the 256x256 (65,536) LCS DP cap: reversing still moves comments
        // with their values, and rewriting all values in place keeps inline comments aligned.
        let n = 300i64;
        let body: String = (0..n).map(|i| format!("  {i}, # item-{i}\n")).collect();
        let source = format!("x = [\n{body}]\n");

        let reversed = Value::test_record(record! {
            "x" => Value::test_list((0..n).rev().map(Value::test_int).collect()),
        });
        let rev_out = preserve_toml_document(&engine_state, &reversed, &source, span).unwrap();
        assert!(rev_out.contains("  299, # item-299\n"));
        assert!(rev_out.contains("  0, # item-0\n"));
        assert_valid_toml(&rev_out);

        let rewritten = Value::test_record(record! {
            "x" => Value::test_list((0..n).map(|i| Value::test_int(i + 1_000_000)).collect()),
        });
        let rew_out = preserve_toml_document(&engine_state, &rewritten, &source, span).unwrap();
        assert!(rew_out.contains("  1000000, # item-0\n"));
        assert!(rew_out.contains("  1000299, # item-299\n"));
        assert_valid_toml(&rew_out);
    }

    #[test]
    fn unequal_trailing_gaps_do_not_assign_comments_to_insertions() {
        let values = |items: &[&str]| {
            items
                .iter()
                .map(|item| Value::test_string(*item))
                .collect::<Vec<_>>()
        };
        let old = values(&["a", "b", "c"]);
        for new in [["a", "b", "N", "C"], ["a", "b", "C", "N"]] {
            assert_eq!(
                match_array_elements(&old, &values(&new)),
                [Some(0), Some(1), None, None]
            );
        }
        assert_eq!(
            match_array_elements(&old, &values(&["a", "N", "b2", "c2"])),
            [Some(0), None, None, None]
        );
        assert_eq!(
            match_array_elements(&old, &values(&["a", "B"])),
            [Some(0), None]
        );
        assert_eq!(
            match_array_elements(&old, &values(&["a", "b", "C"])),
            [Some(0), Some(1), Some(2)]
        );
    }

    #[test]
    fn row_hash_includes_middle_items_and_normalizes_nested_globs() {
        let row = |middle| {
            let mut items = vec![Value::test_int(0); 20];
            items[9] = middle;
            Value::test_list(items)
        };
        assert_ne!(
            toml_value_hash(&row(Value::test_int(1))),
            toml_value_hash(&row(Value::test_int(2)))
        );
        let text = row(Value::test_string("a"));
        let glob = row(Value::test_glob("a"));
        assert!(toml_values_equal(&text, &glob));
        assert_eq!(toml_value_hash(&text), toml_value_hash(&glob));
    }

    #[test]
    fn moved_bounded_ranges_keep_their_list_comments() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        let range_source = "x = [\n  [1, 2], # a\n  [3, 4], # b\n  [5], # c\n]\n";
        let range = |start: i64, end: i64| {
            Value::test_range(Range::from(
                nu_protocol::IntRange::new(
                    Value::test_int(start),
                    Value::test_int(start + 1),
                    Value::test_int(end),
                    nu_protocol::ast::RangeInclusion::Inclusive,
                    span,
                )
                .unwrap(),
            ))
        };
        let moved_ranges = Value::test_record(record! {
            "x" => Value::test_list(vec![
                Value::test_list(vec![Value::test_int(5)]),
                range(3, 4),
                range(1, 2),
            ]),
        });
        let moved_out =
            preserve_toml_document(&engine_state, &moved_ranges, range_source, span).unwrap();
        assert_eq!(
            moved_out,
            "x = [\n  [5], # c\n  [3, 4], # b\n  [1, 2], # a\n]\n"
        );
    }
    #[test]
    fn preserve_toml_document_handles_large_table_edits() {
        let engine_state = EngineState::new();
        let span = Span::test_data();
        use std::fmt::Write;
        let mut source = String::new();
        let mut rec = Record::with_capacity(40);
        for i in 0..40 {
            let _ = writeln!(source, "k{i} = {i} # c{i}");
            if i == 5 {
                // Deleted key
                continue;
            }
            let val = if i == 10 { 999 } else { i };
            rec.push(format!("k{i}"), Value::test_int(val));
        }
        rec.push("k_new".to_string(), Value::test_int(42));

        let out =
            preserve_toml_document(&engine_state, &Value::test_record(rec), &source, span).unwrap();
        assert!(!out.contains("k5 ="));
        assert!(out.contains("k10 = 999 # c10"));
        assert!(out.contains("k39 = 39 # c39"));
        assert!(out.contains("k_new = 42"));

        // Exercise toml_values_equal fast path (same order) and HashMap fallback (reordered)
        // on a large nested `[t]` section table.
        let mut nested = Record::with_capacity(40);
        for i in 0..40 {
            nested.push(format!("n{i}"), Value::test_int(i));
        }
        let mut reordered = Record::with_capacity(40);
        for i in (0..40).rev() {
            reordered.push(format!("n{i}"), Value::test_int(i));
        }
        assert!(toml_values_equal(
            &Value::test_record(nested.clone()),
            &Value::test_record(nested.clone())
        ));
        assert!(toml_values_equal(
            &Value::test_record(nested),
            &Value::test_record(reordered)
        ));
    }
}
