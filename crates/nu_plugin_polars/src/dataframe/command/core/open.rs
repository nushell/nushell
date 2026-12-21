use crate::{
    EngineWrapper, PolarsPlugin,
    command::core::resource::Resource,
    dataframe::values::NuSchema,
    values::{CustomValueSupport, NuDataFrame, NuLazyFrame, PolarsFileType, PolarsPluginType},
};
use log::debug;
use nu_utils::perf;
use nu_utils::time::Instant;

use nu_plugin::{EvaluatedCall, PluginCommand};
use nu_protocol::{
    Category, DataSource, Example, LabeledError, PipelineData, PipelineMetadata, ShellError,
    Signature, Span, Spanned, SyntaxShape, Type, Value,
    shell_error::{self, generic::GenericError, io::IoError},
};

use std::{fs::File, io::BufReader, num::NonZeroUsize, path::PathBuf, sync::Arc};

use polars::{
    lazy::frame::LazyJsonLineReader,
    prelude::{
        CsvEncoding, Expr, IpcReader, JsonFormat, JsonReader, LazyCsvReader, LazyFileListReader,
        LazyFrame, ParquetReader, PlSmallStr, ScanArgsParquet, SerReader, UnifiedScanArgs,
    },
};

use polars_io::{HiveOptions, avro::AvroReader, csv::read::CsvReadOptions, ipc::IpcScanOptions};

const DEFAULT_INFER_SCHEMA: usize = 100;

#[derive(Clone)]
pub struct OpenDataFrame;

impl PluginCommand for OpenDataFrame {
    type Plugin = PolarsPlugin;

    fn name(&self) -> &str {
        "polars open"
    }

    fn description(&self) -> &str {
        "Opens CSV, JSON, NDJSON/JSON lines, arrow, avro, or parquet file to create dataframe. A lazy dataframe will be created by default, if supported."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .required(
                "file",
                SyntaxShape::String,
                "File path or cloud url to load values from.",
            )
            .switch("eager", "Open dataframe as an eager dataframe.", None)
            .named(
                "type",
                SyntaxShape::String,
                "File type: csv, tsv, json, parquet, arrow, avro. If omitted, derive from file extension.",
                Some('t'),
            )
            .named(
                "delimiter",
                SyntaxShape::String,
                "File delimiter character. CSV file.",
                Some('d'),
            )
            .switch(
                "no-header",
                "Indicates if file doesn't have header. CSV file.",
                None,
            )
            .named(
                "infer-schema",
                SyntaxShape::Number,
                "Number of rows to infer the schema of the file. CSV file.",
                None,
            )
            .named(
                "skip-rows",
                SyntaxShape::Number,
                "Number of rows to skip from file. CSV file.",
                None,
            )
            .named(
                "columns",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Columns to select from CSV, Parquet, or Arrow files.",
                None,
            )
            .named(
                "schema",
                SyntaxShape::Any,
                r#"Polars Schema in format [{name: str}]. CSV, JSON, and JSONL files."#,
                Some('s')
            )
            .switch(
                "hive-enabled",
                "Enable hive support. Parquet and Arrow files.",
                None,
            )
            .named(
                "hive-start-idx",
                SyntaxShape::Number,
                "Start index of hive partitioning. Parquet and Arrow files.",
                None,
            )
            .named(
                "hive-schema",
                SyntaxShape::Any,
                r#"Hive schema in format [{name: str}]. Parquet and Arrow files."#,
                None,
            )
            .switch(
                "hive-try-parse-dates",
                "Try to parse dates in hive partitioning. Parquet and Arrow files.",
                None,
            )
            .switch("truncate-ragged-lines", "Truncate lines that are longer than the schema. CSV file.", None)
            .input_output_types(vec![
                (
                    Type::Any,
                    PolarsPluginType::NuDataFrame.into(),
                ),
                (
                    Type::Any,
                    PolarsPluginType::NuLazyFrame.into(),
                ),
            ])
            .category(Category::Custom("dataframe".into()))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Takes a file name and creates a dataframe",
            example: "polars open test.csv",
            result: None,
        }]
    }

    fn run(
        &self,
        plugin: &Self::Plugin,
        engine: &nu_plugin::EngineInterface,
        call: &nu_plugin::EvaluatedCall,
        _input: PipelineData,
    ) -> Result<PipelineData, LabeledError> {
        command(plugin, engine, call).map_err(|e| e.into())
    }
}

fn command(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
) -> Result<PipelineData, ShellError> {
    let spanned_file: Spanned<String> = call.req(0)?;
    debug!("file: {}", spanned_file.item);

    let resource = Resource::new(plugin, engine, &spanned_file)?;
    let type_option: Option<(String, Span)> = call
        .get_flag("type")?
        .map(|t: Spanned<String>| (t.item, t.span))
        .or_else(|| {
            resource
                .path
                .extension()
                .map(|e| (e.to_string(), resource.span))
        });
    debug!("resource: {resource:?}");

    let is_eager = call.has_flag("eager")?;

    if is_eager && resource.cloud_options.is_some() {
        let error = match call.get_flag_span("eager") {
            Some(span) => GenericError::new("Cloud URLs are not supported with --eager", "", span),
            None => GenericError::new_internal("Cloud URLs are not supported with --eager", ""),
        }
        .with_help("Remove flag");
        return Err(ShellError::Generic(error));
    }

    let hive_options = build_hive_options(plugin, call)?;

    let uri = spanned_file.item.clone();
    let data_source = DataSource::FilePath(uri.into());

    let metadata = PipelineMetadata::default().with_data_source(data_source);

    match type_option {
        Some((ext, blamed)) => match PolarsFileType::from(ext.as_str()) {
            file_type @ (PolarsFileType::Csv | PolarsFileType::Tsv) => {
                from_csv(plugin, engine, call, file_type, resource, is_eager)
            }
            PolarsFileType::Parquet => {
                from_parquet(plugin, engine, call, resource, is_eager, hive_options)
            }
            PolarsFileType::Arrow => {
                from_arrow(plugin, engine, call, resource, is_eager, hive_options)
            }
            PolarsFileType::Json => from_json(plugin, engine, call, resource, is_eager),
            PolarsFileType::NdJson => from_ndjson(plugin, engine, call, resource, is_eager),
            PolarsFileType::Avro => from_avro(plugin, engine, call, resource, is_eager),
            _ => Err(PolarsFileType::build_unsupported_error(
                &ext,
                &[
                    PolarsFileType::Csv,
                    PolarsFileType::Tsv,
                    PolarsFileType::Parquet,
                    PolarsFileType::Arrow,
                    PolarsFileType::NdJson,
                    PolarsFileType::Avro,
                ],
                blamed,
            )),
        },
        None => Err(ShellError::Io(IoError::new_with_additional_context(
            shell_error::io::ErrorKind::from_std(std::io::ErrorKind::Other),
            spanned_file.span,
            PathBuf::from(spanned_file.item),
            "File without extension",
        ))),
    }
    .map(|value| PipelineData::value(value, Some(metadata)))
}

fn from_parquet(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    resource: Resource,
    is_eager: bool,
    hive_options: HiveOptions,
) -> Result<Value, ShellError> {
    if !is_eager {
        let columns: Option<Vec<String>> = call.get_flag("columns")?;
        let args = ScanArgsParquet {
            cloud_options: resource.cloud_options,
            hive_options,
            ..Default::default()
        };
        let lazy = LazyFrame::scan_parquet(resource.path, args).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Parquet reader error",
                format!("{e:?}"),
                call.head,
            ))
        })?;
        let df: NuLazyFrame = select_columns(lazy, columns).into();

        df.cache_and_to_value(plugin, engine, call.head)
    } else {
        let columns: Option<Vec<String>> = call.get_flag("columns")?;
        let file_span = resource.span;
        let path: PathBuf = resource.as_path_buf();
        let r = File::open(&path).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Error opening file",
                e.to_string(),
                file_span,
            ))
        })?;
        let reader = ParquetReader::new(r);

        let reader = match columns {
            None => reader,
            Some(columns) => reader.with_columns(Some(columns)),
        };

        let df: NuDataFrame = reader
            .finish()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "Parquet reader error",
                    format!("{e:?}"),
                    call.head,
                ))
            })?
            .into();

        df.cache_and_to_value(plugin, engine, call.head)
    }
}

fn from_avro(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    resource: Resource,
    _is_eager: bool, // ignore, lazy frames are not currently supported
) -> Result<Value, ShellError> {
    if resource.cloud_options.is_some() {
        return Err(cloud_not_supported(PolarsFileType::Avro, resource.span));
    }

    let columns: Option<Vec<String>> = call.get_flag("columns")?;
    let file_span = resource.span;
    let path: PathBuf = resource.as_path_buf();
    let r = File::open(&path).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error opening file",
            e.to_string(),
            file_span,
        ))
    })?;
    let reader = AvroReader::new(r);

    let reader = match columns {
        None => reader,
        Some(columns) => reader.with_columns(Some(columns)),
    };

    let df: NuDataFrame = reader
        .finish()
        .map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Avro reader error",
                format!("{e:?}"),
                call.head,
            ))
        })?
        .into();

    df.cache_and_to_value(plugin, engine, call.head)
}

fn from_arrow(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    resource: Resource,
    is_eager: bool,
    hive_options: HiveOptions,
) -> Result<Value, ShellError> {
    let columns: Option<Vec<String>> = call.get_flag("columns")?;
    if !is_eager {
        let args = UnifiedScanArgs {
            cache: true,
            rechunk: false,
            row_index: None,
            cloud_options: resource.cloud_options,
            include_file_paths: None,
            hive_options,
            ..Default::default()
        };

        let lazy =
            LazyFrame::scan_ipc(resource.path, IpcScanOptions::default(), args).map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "IPC reader error",
                    format!("{e:?}"),
                    call.head,
                ))
            })?;
        let df: NuLazyFrame = select_columns(lazy, columns).into();

        df.cache_and_to_value(plugin, engine, call.head)
    } else {
        let file_span = resource.span;
        let path: PathBuf = resource.as_path_buf();
        let r = File::open(&path).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Error opening file",
                e.to_string(),
                file_span,
            ))
        })?;
        let reader = IpcReader::new(r);

        let reader = match columns {
            None => reader,
            Some(columns) => reader.with_columns(Some(columns)),
        };

        let df: NuDataFrame = reader
            .finish()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "IPC reader error",
                    format!("{e:?}"),
                    call.head,
                ))
            })?
            .into();

        df.cache_and_to_value(plugin, engine, call.head)
    }
}

fn from_json(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    resource: Resource,
    _is_eager: bool, // ignore = lazy frames not currently supported
) -> Result<Value, ShellError> {
    let file_span = resource.span;
    if resource.cloud_options.is_some() {
        return Err(cloud_not_supported(PolarsFileType::Json, file_span));
    }
    let path: PathBuf = resource.as_path_buf();
    let file = File::open(&path).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error opening file",
            e.to_string(),
            file_span,
        ))
    })?;
    let maybe_schema = call
        .get_flag("schema")?
        .map(|schema| NuSchema::try_from_value(plugin, &schema))
        .transpose()?;

    let buf_reader = BufReader::new(file);
    let reader = JsonReader::new(buf_reader);

    let reader = match maybe_schema {
        Some(schema) => reader.with_schema(schema.into()),
        None => reader,
    };

    let df: NuDataFrame = reader
        .finish()
        .map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Json reader error",
                format!("{e:?}"),
                call.head,
            ))
        })?
        .into();

    df.cache_and_to_value(plugin, engine, call.head)
}

fn from_ndjson(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    resource: Resource,
    is_eager: bool,
) -> Result<Value, ShellError> {
    let infer_schema: NonZeroUsize = call
        .get_flag("infer-schema")?
        .and_then(NonZeroUsize::new)
        .unwrap_or(
            NonZeroUsize::new(DEFAULT_INFER_SCHEMA)
                .expect("The default infer-schema should be non zero"),
        );
    let maybe_schema = get_schema(plugin, call)?;
    if !is_eager {
        let start_time = Instant::now();

        let df = LazyJsonLineReader::new(resource.path)
            .with_infer_schema_length(Some(infer_schema))
            .with_schema(maybe_schema.map(|s| s.into()))
            .with_cloud_options(resource.cloud_options.clone())
            .finish()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    format!("NDJSON reader error: {e}"),
                    "",
                    call.head,
                ))
            })?;

        perf!("Lazy NDJSON dataframe open", start_time, engine.use_color());

        let df = NuLazyFrame::new(false, df);
        df.cache_and_to_value(plugin, engine, call.head)
    } else {
        let file_span = resource.span;
        let path: PathBuf = resource.as_path_buf();
        let file = File::open(&path).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Error opening file",
                e.to_string(),
                file_span,
            ))
        })?;
        let buf_reader = BufReader::new(file);
        let reader = JsonReader::new(buf_reader)
            .with_json_format(JsonFormat::JsonLines)
            .infer_schema_len(Some(infer_schema));

        let reader = match maybe_schema {
            Some(schema) => reader.with_schema(schema.into()),
            None => reader,
        };

        let start_time = Instant::now();

        let df: NuDataFrame = reader
            .finish()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "Json lines reader error",
                    format!("{e:?}"),
                    call.head,
                ))
            })?
            .into();

        perf!(
            "Eager NDJSON dataframe open",
            start_time,
            engine.use_color()
        );

        df.cache_and_to_value(plugin, engine, call.head)
    }
}

/// Resolve a CSV delimiter into a single byte, falling back to `default`
/// when the flag is absent. Rejects empty and non-single-byte delimiters instead of
/// silently truncating to the first character.
pub(crate) fn delimiter_byte(
    delimiter: Option<Spanned<String>>,
    default: u8,
) -> Result<u8, ShellError> {
    match delimiter {
        Some(d) => match d.item.as_bytes() {
            [byte] => Ok(*byte),
            _ => Err(ShellError::Generic(GenericError::new(
                "Incorrect delimiter",
                "Delimiter has to be one ASCII character",
                d.span,
            ))),
        },
        None => Ok(default),
    }
}

fn from_csv(
    plugin: &PolarsPlugin,
    engine: &nu_plugin::EngineInterface,
    call: &nu_plugin::EvaluatedCall,
    file_type: PolarsFileType,
    resource: Resource,
    is_eager: bool,
) -> Result<Value, ShellError> {
    let delimiter: Option<Spanned<String>> = call.get_flag("delimiter")?;
    let default_separator = if matches!(file_type, PolarsFileType::Tsv) {
        b'\t'
    } else {
        b','
    };
    let separator = delimiter_byte(delimiter, default_separator)?;
    let no_header: bool = call.has_flag("no-header")?;
    let infer_schema: usize = call
        .get_flag("infer-schema")?
        .unwrap_or(DEFAULT_INFER_SCHEMA);
    let skip_rows: Option<usize> = call.get_flag("skip-rows")?;
    let columns: Option<Vec<String>> = call.get_flag("columns")?;
    let maybe_schema = get_schema(plugin, call)?;
    let truncate_ragged_lines: bool = call.has_flag("truncate-ragged-lines")?;

    if !is_eager {
        let csv_reader = LazyCsvReader::new(resource.path)
            .with_cloud_options(resource.cloud_options)
            .with_separator(separator)
            .with_has_header(!no_header)
            .with_infer_schema_length(Some(infer_schema))
            .with_schema(maybe_schema.map(Into::into))
            .with_truncate_ragged_lines(truncate_ragged_lines);

        let csv_reader = match skip_rows {
            None => csv_reader,
            Some(r) => csv_reader.with_skip_rows(r),
        };

        let start_time = Instant::now();
        let lazy = csv_reader.finish().map_err(|e| {
            ShellError::Generic(GenericError::new(
                "CSV reader error",
                format!("{e:?}"),
                call.head,
            ))
        })?;
        let df: NuLazyFrame = select_columns(lazy, columns).into();

        perf!("Lazy CSV dataframe open", start_time, engine.use_color());

        df.cache_and_to_value(plugin, engine, call.head)
    } else {
        let file_span = resource.span;
        let start_time = Instant::now();
        let df = CsvReadOptions::default()
            .with_has_header(!no_header)
            .with_infer_schema_length(Some(infer_schema))
            .with_skip_rows(skip_rows.unwrap_or_default())
            .with_schema(maybe_schema.map(|s| s.into()))
            .with_columns(
                columns
                    .map(|v| v.iter().map(PlSmallStr::from).collect::<Vec<PlSmallStr>>())
                    .map(|v| Arc::from(v.into_boxed_slice())),
            )
            .map_parse_options(|options| {
                options
                    .with_separator(separator)
                    .with_encoding(CsvEncoding::LossyUtf8)
                    .with_truncate_ragged_lines(truncate_ragged_lines)
            })
            .try_into_reader_with_file_path(Some(resource.as_path_buf()))
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "Error creating CSV reader",
                    e.to_string(),
                    file_span,
                ))
            })?
            .finish()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "CSV reader error",
                    format!("{e:?}"),
                    call.head,
                ))
            })?;

        perf!("Eager CSV dataframe open", start_time, engine.use_color());

        let df = NuDataFrame::new(false, df);
        df.cache_and_to_value(plugin, engine, call.head)
    }
}

fn cloud_not_supported(file_type: PolarsFileType, span: Span) -> ShellError {
    ShellError::Generic(GenericError::new(
        format!(
            "Cloud operations not supported for file type {}",
            file_type.to_str()
        ),
        "",
        span,
    ))
}

fn build_hive_options(
    plugin: &PolarsPlugin,
    call: &EvaluatedCall,
) -> Result<HiveOptions, ShellError> {
    let enabled: Option<bool> = call.get_flag("hive-enabled")?;
    let hive_start_idx: Option<usize> = call.get_flag("hive-start-idx")?;
    let schema: Option<NuSchema> = call
        .get_flag::<Value>("hive-schema")?
        .map(|schema| NuSchema::try_from_value(plugin, &schema))
        .transpose()?;
    let try_parse_dates: bool = call.has_flag("hive-try-parse-dates")?;

    Ok(HiveOptions {
        enabled,
        hive_start_idx: hive_start_idx.unwrap_or(0),
        schema: schema.map(|s| s.into()),
        try_parse_dates,
    })
}

/// Apply the `--columns` projection to a lazy scan so that only the requested
/// columns are returned in the specified order.
fn select_columns(lazy: LazyFrame, columns: Option<Vec<String>>) -> LazyFrame {
    match columns {
        // `Expr::Column` names the column literally; `col()` would interpret
        // `^...$` as a regex and `*` as a wildcard selector.
        Some(columns) => lazy.select(
            columns
                .into_iter()
                .map(|name| Expr::Column(PlSmallStr::from(name)))
                .collect::<Vec<_>>(),
        ),
        None => lazy,
    }
}

fn get_schema(plugin: &PolarsPlugin, call: &EvaluatedCall) -> Result<Option<NuSchema>, ShellError> {
    let schema: Option<NuSchema> = call
        .get_flag("schema")?
        .map(|schema| NuSchema::try_from_value(plugin, &schema))
        .transpose()?;
    Ok(schema)
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use nu_plugin_test_support::PluginTest;
    use nu_protocol::{Span, Value};
    use tempfile::TempDir;

    use crate::{PolarsPlugin, command::core::save::test::tmp_dir_sandbox};

    fn plugin_test(dir: &TempDir) -> Result<PluginTest, Box<dyn std::error::Error>> {
        let mut plugin_test = PluginTest::new("polars", PolarsPlugin::new_test_mode()?.into())?;
        plugin_test.engine_state_mut().add_env_var(
            "PWD".to_string(),
            Value::string(dir.path().to_string_lossy().into_owned(), Span::test_data()),
        );
        Ok(plugin_test)
    }

    fn columns_after_open(
        plugin_test: &mut PluginTest,
        file: &Path,
        columns: &str,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let cmd = format!(
            "polars open '{}' --columns {} | polars collect | polars columns",
            file.display(),
            columns
        );
        Ok(plugin_test.eval(&cmd)?.into_value(Span::test_data())?)
    }

    #[test]
    fn test_open_csv_columns_lazy_literal_names() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("data.csv");
        std::fs::write(&file, "a,^a$\n1,2\n3,4\n")?;

        let mut test = plugin_test(&dir)?;
        // A column named `^a$` must be selected literally, not as a regex.
        assert_eq!(
            columns_after_open(&mut test, &file, "['^a$']")?,
            Value::list(vec![Value::test_string("^a$")], Span::test_data())
        );
        // Reordered names keep the order supplied by the caller.
        let reordered = columns_after_open(&mut test, &file, "[^a$ a]")?;
        assert_eq!(
            reordered,
            Value::list(
                vec![Value::test_string("^a$"), Value::test_string("a")],
                Span::test_data()
            )
        );
        Ok(())
    }

    #[test]
    fn test_open_csv_columns_lazy_empty_list() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("data.csv");
        std::fs::write(&file, "a,b\n1,2\n3,4\n")?;

        let mut test = plugin_test(&dir)?;
        assert_eq!(
            columns_after_open(&mut test, &file, "[]")?,
            Value::list(vec![], Span::test_data())
        );
        Ok(())
    }

    #[test]
    fn test_open_parquet_and_arrow_columns_lazy() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut test = plugin_test(&dir)?;
        for ext in ["parquet", "arrow"] {
            let file = dir.path().join(format!("data.{ext}"));
            test.eval(&format!(
                "[[a b c]; [1 2 3]] | polars into-df | polars save '{}'",
                file.display()
            ))?;
            assert_eq!(
                columns_after_open(&mut test, &file, "[c a]")?,
                Value::list(
                    vec![Value::test_string("c"), Value::test_string("a")],
                    Span::test_data()
                ),
                "{ext}"
            );
        }
        Ok(())
    }

    #[test]
    fn csv_and_tsv_separators_invalid() -> Result<(), Box<dyn std::error::Error>> {
        let (dir, mut plugin) = tmp_dir_sandbox()?;
        std::fs::write(dir.path().join("in.csv"), "a;b\n1;2\n")?;

        for mode in ["--eager", ""] {
            for delimiter in ["ab", "", "é"] {
                let result = plugin.eval(&format!(
                    "polars open in.csv {mode} --delimiter '{delimiter}'"
                ));
                assert!(
                    result.is_err_and(|e| format!("{e:?}").contains("Incorrect delimiter")),
                    "expected rejection of {delimiter:?} with {mode}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn csv_and_tsv_separators_columns() -> Result<(), Box<dyn std::error::Error>> {
        let (dir, mut plugin) = tmp_dir_sandbox()?;
        std::fs::write(dir.path().join("in.csv"), "a;b\n1;2\n")?;
        std::fs::write(dir.path().join("in.tsv"), "a\tb\n1\t2\n")?;
        for mode in ["--eager", ""] {
            for args in ["in.csv --delimiter ';'", "in.tsv"] {
                let names = plugin
                    .eval(&format!("polars open {args} {mode} | polars columns"))?
                    .into_value(Span::test_data())?;
                assert_eq!(
                    names.as_list()?,
                    &[Value::test_string("a"), Value::test_string("b")]
                );
            }
        }
        Ok(())
    }
}
