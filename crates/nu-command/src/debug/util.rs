use nu_engine::CallExt;
use nu_parser::pickle;
use nu_path::expand_path_with;
use nu_protocol::{
    DataSource, IntoValue, PipelineData, PipelineMetadata, Record, ShellError, Span, Spanned,
    Value,
    engine::{Call, EngineState, Stack},
    shell_error::{
        generic::GenericError,
        io::{IoError, IoErrorExt, NotFound},
    },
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
        for (key, value) in custom {
            record.push(key, value.clone());
        }
    };

    record
}

pub fn parse_metadata_from_record(record: &Record) -> PipelineMetadata {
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

/// Read the pickle named by the command's first argument, relative to the current directory.
pub fn read_pickle(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<(PathBuf, Vec<u8>), ShellError> {
    let pickle: Spanned<String> = call.req(engine_state, stack, 0)?;
    let cwd = engine_state.cwd(Some(stack))?;
    let path = expand_path_with(&pickle.item, &cwd, true);
    let contents = std::fs::read(&path)
        .map_err(|err| IoError::new(err.not_found_as(NotFound::File), pickle.span, path.clone()))?;
    if !pickle::is_pickle(&contents) {
        return Err(ShellError::Generic(
            GenericError::new(
                "Not a pickle",
                "this file wasn't made by `pickle`",
                pickle.span,
            )
            .with_help("make one with `pickle script.nu`"),
        ));
    }
    Ok((path, contents))
}
