use nu_protocol::{
    DataSource, ESCAPE_FILENAMES_METADATA_KEY, IntoValue, PipelineData, PipelineMetadata, Record,
    ShellError, Span, Value, debugger::Debugger, engine::EngineState,
    shell_error::generic::GenericError,
};
use std::path::PathBuf;

pub fn extend_record_with_metadata(
    mut record: Record,
    metadata: Option<&PipelineMetadata>,
    head: Span,
) -> Record {
    if let Some(PipelineMetadata {
        data_source,
        path_columns,
        content_type,
        custom,
        filenames,
        ..
    }) = metadata
    {
        match data_source {
            DataSource::HtmlThemes => {
                record.push("source", Value::string("into html --list", head))
            }
            DataSource::FilePath(path) => record.push(
                "source",
                Value::string(path.to_string_lossy().to_string(), head),
            ),
            DataSource::None => {}
        }
        if !path_columns.is_empty() {
            let path_columns = path_columns
                .iter()
                .map(|col| Value::string(col, head))
                .collect();
            record.push("path_columns", Value::list(path_columns, head));
        }
        if let Some(content_type) = content_type {
            record.push("content_type", Value::string(content_type, head));
        }
        // Expose the hint only while the live set is available. Neither the
        // names nor a stale flag should travel through serialized metadata.
        if filenames.is_some() {
            record.push(ESCAPE_FILENAMES_METADATA_KEY, Value::bool(true, head));
        }
        for (key, value) in custom {
            record.push(key, value.clone());
        }
    };

    record
}

pub fn parse_metadata_from_record(
    record: &Record,
    original: &PipelineMetadata,
) -> PipelineMetadata {
    let mut metadata = PipelineMetadata::default();
    let mut custom = Record::new();

    for (key, value) in record {
        match key.as_str() {
            "source" => {
                if let Ok(s) = value.as_str() {
                    metadata.data_source = match s {
                        "into html --list" => DataSource::HtmlThemes,
                        _ => DataSource::FilePath(PathBuf::from(s)),
                    };
                }
            }
            "path_columns" => {
                let path_columns: Option<Vec<String>> = value.as_list().ok().and_then(|list| {
                    list.iter()
                        .map(|value| value.as_str().map(String::from).ok())
                        .collect()
                });
                if let Some(path_columns) = path_columns {
                    metadata.path_columns = path_columns;
                }
            }
            "content_type" => {
                if !value.is_nothing()
                    && let Ok(s) = value.as_str()
                {
                    metadata.content_type = Some(s.to_string());
                }
            }
            ESCAPE_FILENAMES_METADATA_KEY if value.is_true() => {
                metadata.filenames = original.filenames.clone();
            }
            "span" => {
                // Skip span field - it's metadata about the value, not pipeline metadata
            }
            _ => {
                // Any other field goes into custom metadata
                custom.push(key.clone(), value.clone());
            }
        }
    }

    metadata.custom = custom;
    metadata
}

pub fn build_metadata_record(pipeline: &PipelineData, head: Span) -> Record {
    let mut record = Record::new();
    if let Some(span) = pipeline.span() {
        record.insert("span", span.into_value(head));
    }
    extend_record_with_metadata(record, pipeline.metadata_ref(), head)
}

/// Run `f` with `debugger`, and return its result and the debugger.
///
/// Debugging also stops if `f` fails. A debugger that was active before goes on afterwards, for
/// example with `debug profile` in `debug trace`.
pub fn run_with_debugger<T>(
    engine_state: &EngineState,
    debugger: Box<dyn Debugger>,
    head: Span,
    f: impl FnOnce() -> Result<T, ShellError>,
) -> Result<(T, Box<dyn Debugger>), ShellError> {
    let lock_err = |_| {
        ShellError::Generic(GenericError::new(
            "Debugger Error",
            "could not lock debugger, poisoned mutex",
            head,
        ))
    };

    let was_debugging = engine_state.is_debugging();
    let ours: *const dyn Debugger = &*debugger;
    let previous = engine_state.activate_debugger(debugger).map_err(lock_err)?;

    let result = f();

    let debugger = engine_state.deactivate_debugger().map_err(lock_err)?;
    // A debugger that runs at the same time, as in `par-each`, can have replaced this one.
    if was_debugging && std::ptr::addr_eq(&*debugger, ours) {
        engine_state.activate_debugger(previous).map_err(lock_err)?;
    }
    Ok((result?, debugger))
}
