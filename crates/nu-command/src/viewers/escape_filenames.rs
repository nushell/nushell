use nu_protocol::{Config, FilenameSet, PipelineData, Record, Value};
use nu_table::common::{expanded_with_filenames, filename_label};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

/// A reset hook bypasses table. Format each item as the raw printer would,
/// keeping stream errors, binary output and explicit raw printing intact.
pub fn escape_filenames_for_display(input: PipelineData, config: &Arc<Config>) -> PipelineData {
    // Like `table`, respect a content type on scalar text. Lists and records
    // can still contain original filenames regardless of their content type.
    let scalar_text = matches!(input, PipelineData::Value(Value::String { .. }, _));
    let Some(names) = input
        .metadata_ref()
        .filter(|m| !scalar_text || m.content_type.is_none())
        .and_then(|m| m.filenames.clone())
    else {
        return input;
    };
    let config = Arc::clone(config);
    let render = move |value: &mut Value| {
        // Let the raw printer expand ordinary listings one item at a time.
        if !names.is_empty()
            && matches!(
                value,
                Value::Record { .. } | Value::List { .. } | Value::String { .. }
            )
        {
            *value = Value::string(
                expanded_with_filenames(value, "\n", &config, &names),
                value.span(),
            );
        }
    };
    match input {
        PipelineData::Value(mut value, meta) => {
            if let Value::List { vals, .. } = &mut value {
                vals.to_mut().iter_mut().for_each(render);
            } else {
                render(&mut value);
            }
            PipelineData::Value(value, meta)
        }
        PipelineData::ListStream(stream, meta) => PipelineData::ListStream(
            stream.map(move |mut item| {
                render(&mut item);
                item
            }),
            meta,
        ),
        other => other,
    }
}

/// A projection or group can move names into any column or nested container.
/// Return the original string for path decoration before highlighting the label.
pub(super) fn escape_filename(value: &mut Value, names: &FilenameSet) -> Option<String> {
    // `recurse_mut` would also rewrite captures of closures that a color rule can call.
    match value {
        Value::String { val, .. } => {
            if let Cow::Owned(label) = filename_label(val, names) {
                return Some(std::mem::replace(val, label));
            }
        }
        Value::Record { val, .. } => {
            for (_, value) in val.to_mut() {
                escape_filename(value, names);
            }
        }
        Value::List { vals, .. } => {
            for value in vals.to_mut() {
                escape_filename(value, names);
            }
        }
        _ => {}
    }
    None
}

/// Keep each changed path available to the renderer under its raw column name.
pub(super) fn escape_record_filenames(
    record: &mut Record,
    names: &FilenameSet,
) -> BTreeMap<String, String> {
    let mut originals = BTreeMap::new();
    for (column, value) in record.iter_mut() {
        if let Some(raw) = escape_filename(value, names) {
            originals.insert(column.clone(), raw);
        }
    }
    originals
}
