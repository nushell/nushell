// todo: (refactoring) limit get_config() usage to 1 call
//        overall reduce the redundant calls to StyleComputer etc.
//        the goal is to configure it once...

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, VecDeque},
    fmt::Write as _,
    io::Read,
    ops::Range,
    path::Path,
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use super::{SearchHighlighter, escape_filename, escape_record_filenames};
use devicons::icon_for_file;
use lscolors::{Indicator, LsColors, Style};
use nu_color_config::lookup_ansi_color_style;
use nu_utils::time::Instant;

use super::paged_stream::PagedStream;

use nu_color_config::{StyleComputer, TextStyle, color_from_hex};
use nu_engine::{command_prelude::*, env_to_string, eval_ir_call};
use nu_path::form::Absolute;
use nu_pretty_hex::{HexConfig, HexStyles};
use nu_protocol::{
    ByteStream, Config, DataSource, ListStream, PackedPathMeta, PathFileType, PathMetadataCache,
    PipelineMetadata, Signals, TABLE_WIDTH_PRIORITY_COLUMNS_METADATA_KEY, TableMode, ValueIterator,
    ir,
    shell_error::{bridge::ShellErrorBridge, io::IoError},
};
use nu_table::{
    CollapsedTable, ExpandedTable, JustTable, NuTable, StringResult, TableOpts, TableOutput,
    common::configure_table,
};
use nu_utils::{SharedCow, get_ls_colors_cached, terminal_size};

type ShellResult<T> = Result<T, ShellError>;
type NuPathBuf = nu_path::PathBuf<Absolute>;
type NuPath = nu_path::Path<Absolute>;

const DEFAULT_TABLE_WIDTH: usize = 80;

#[derive(Clone)]
pub struct Table;

//NOTE: this is not a real implementation :D. It's just a simple one to test with until we port the real one.
impl Command for Table {
    fn name(&self) -> &str {
        "table"
    }

    fn description(&self) -> &str {
        "Render the table."
    }

    fn extra_description(&self) -> &str {
        "If the table contains a column called 'index', this column is used as the table index instead of the usual continuous index."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["display", "render"]
    }

    fn signature(&self) -> Signature {
        Signature::build("table")
            .input_output_types(vec![(Type::Any, Type::Any)])
            // TODO: make this more precise: what turns into string and what into raw stream
            .param(
                Flag::new("theme")
                    .short('t')
                    .arg(SyntaxShape::String)
                    .desc("Set a table mode/theme.")
                    .completion(Completion::new_list(TableMode::NAMES)),
            )
            .named(
                "index",
                SyntaxShape::Any,
                "Enable (true) or disable (false) the #/index column or set the starting index.",
                Some('i'),
            )
            .named(
                "width",
                SyntaxShape::Int,
                "Number of terminal columns wide (not output columns).",
                Some('w'),
            )
            .switch(
                "no-headers",
                "Hide column headers, including repeated footers. With --theme markdown, the output is no longer a Markdown table.",
                None,
            )
            .switch(
                "expand",
                "Expand the table structure in a light mode.",
                Some('e'),
            )
            .named(
                "expand-deep",
                SyntaxShape::Int,
                "An expand limit of recursion which will take place, must be used with --expand.",
                Some('d'),
            )
            .switch("flatten", "Flatten simple arrays.", None)
            .named(
                "flatten-separator",
                SyntaxShape::String,
                "Sets a separator when 'flatten' is used.",
                None,
            )
            .switch(
                "collapse",
                "Expand the table structure in collapse mode.",
                Some('c'),
            )
            .named(
                "abbreviated",
                SyntaxShape::Int,
                "Show this many rows from each end of the table, preserving their original indices.",
                Some('a'),
            )
            .switch("list", "List available table modes/themes.", Some('l'))
            .switch("icons", "Add icons to file paths in tables.", Some('o'),
            )
            .category(Category::Viewers)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> ShellResult<PipelineData> {
        let list_themes: bool = call.has_flag(engine_state, stack, "list")?;
        // if list argument is present we just need to return a list of supported table themes
        if list_themes {
            let val = Value::list(supported_table_modes(), Span::test_data());
            return Ok(val.into_pipeline_data());
        }

        let input = CmdInput::parse(engine_state, stack, call, input)?;

        // reset vt processing, aka ansi because ill behaved externals can break it
        #[cfg(windows)]
        {
            let _ = nu_utils::enable_vt_processing();
        }

        handle_table_command(input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List the files in current directory, with indexes starting from 1",
                example: "ls | table --index 1",
                result: None,
            },
            Example {
                description: "Render data in table view",
                example: "[[a b]; [1 2] [3 4]] | table",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" =>  Value::test_int(1),
                        "b" =>  Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "a" =>  Value::test_int(3),
                        "b" =>  Value::test_int(4),
                    }),
                ])),
            },
            Example {
                description: "Render data in table view (expanded)",
                example: "[[a b]; [1 2] [3 [4 4]]] | table --expand",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" =>  Value::test_int(1),
                        "b" =>  Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "a" =>  Value::test_int(3),
                        "b" =>  Value::test_list(vec![
                            Value::test_int(4),
                            Value::test_int(4),
                        ])
                    }),
                ])),
            },
            Example {
                description: "Render data in table view (collapsed)",
                example: "[[a b]; [1 2] [3 [4 4]]] | table --collapse",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" =>  Value::test_int(1),
                        "b" =>  Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "a" =>  Value::test_int(3),
                        "b" =>  Value::test_list(vec![
                            Value::test_int(4),
                            Value::test_int(4),
                        ])
                    }),
                ])),
            },
            Example {
                description: "Change the table theme to the specified theme for a single run",
                example: "[[a b]; [1 2] [3 [4 4]]] | table --theme basic",
                result: None,
            },
            Example {
                description: "Force showing of the #/index column for a single run",
                example: "[[a b]; [1 2] [3 [4 4]]] | table -i true",
                result: None,
            },
            Example {
                description: "Set the starting number of the #/index column to 100 for a single run",
                example: "[[a b]; [1 2] [3 [4 4]]] | table -i 100",
                result: None,
            },
            Example {
                description: "Force hiding of the #/index column for a single run",
                example: "[[a b]; [1 2] [3 [4 4]]] | table -i false",
                result: None,
            },
            Example {
                description: "Show the first and last two rows with their original indices",
                example: "10..21 | table --abbreviated 2",
                result: None,
            },
            Example {
                description: "Render a table without column headers",
                example: "[[a b]; [1 2] [3 4]] | table --no-headers",
                result: None,
            },
        ]
    }
}

pub(crate) fn render_value_as_plain_table_text(
    engine_state: &EngineState,
    stack: &mut Stack,
    value: Value,
    span: Span,
) -> ShellResult<String> {
    let output = match engine_state.table_decl_id {
        Some(decl_id) => {
            let call = ir::Call::build(decl_id, span);
            eval_ir_call(engine_state, stack, call, value.into_pipeline_data())?.into_value(span)?
        }
        None => value,
    };
    let config = stack.get_config(engine_state);

    let text = match output {
        Value::String { val, .. } => val,
        other => other.to_expanded_string("", &config),
    };

    Ok(nu_utils::strip_ansi_string_likely(text))
}

#[derive(Debug, Clone)]
struct TableConfig {
    view: TableView,
    width: usize,
    theme: TableMode,
    abbreviation: Option<usize>,
    index: Option<usize>,
    index_explicit: bool,
    no_headers: bool,
    use_ansi_coloring: bool,
    icons: bool,
    width_priority_columns: Vec<String>,
}

#[derive(Debug, Clone)]
enum TableView {
    General,
    Collapsed,
    Expanded {
        limit: Option<usize>,
        flatten: bool,
        flatten_separator: Option<String>,
    },
}

struct CLIArgs {
    width: Option<i64>,
    abbreviation: Option<usize>,
    theme: TableMode,
    expand: bool,
    expand_limit: Option<usize>,
    expand_flatten: bool,
    expand_flatten_separator: Option<String>,
    collapse: bool,
    index: Option<usize>,
    index_explicit: bool,
    no_headers: bool,
    use_ansi_coloring: bool,
    icons: bool,
}

fn parse_table_config(
    call: &Call,
    state: &EngineState,
    stack: &mut Stack,
) -> ShellResult<TableConfig> {
    let args @ CLIArgs {
        abbreviation,
        theme,
        index,
        index_explicit,
        no_headers,
        use_ansi_coloring,
        icons,
        ..
    } = get_cli_args(call, state, stack)?;

    let table_view = get_table_view(&args);
    let term_width = get_table_width(args.width);

    let cfg = TableConfig {
        view: table_view,
        width: term_width,
        theme,
        abbreviation,
        index,
        index_explicit,
        no_headers,
        use_ansi_coloring,
        icons,
        width_priority_columns: vec![],
    };

    Ok(cfg)
}

fn get_table_view(args: &CLIArgs) -> TableView {
    match (args.expand, args.collapse) {
        (false, false) => TableView::General,
        (_, true) => TableView::Collapsed,
        (true, _) => TableView::Expanded {
            limit: args.expand_limit,
            flatten: args.expand_flatten,
            flatten_separator: args.expand_flatten_separator.clone(),
        },
    }
}

fn get_cli_args(call: &Call, state: &EngineState, stack: &mut Stack) -> ShellResult<CLIArgs> {
    let width: Option<i64> = call.get_flag(state, stack, "width")?;
    let expand: bool = call.has_flag(state, stack, "expand")?;
    let expand_limit: Option<usize> = call.get_flag(state, stack, "expand-deep")?;
    let expand_flatten: bool = call.has_flag(state, stack, "flatten")?;
    let expand_flatten_separator: Option<String> =
        call.get_flag(state, stack, "flatten-separator")?;
    let collapse: bool = call.has_flag(state, stack, "collapse")?;
    let no_headers = call.has_flag(state, stack, "no-headers")?;
    let abbreviation: Option<usize> = call
        .get_flag(state, stack, "abbreviated")?
        .or_else(|| stack.get_config(state).table.abbreviated_row_count);
    let theme =
        get_theme_flag(call, state, stack)?.unwrap_or_else(|| stack.get_config(state).table.mode);
    let index = get_index_flag(call, state, stack)?;
    let icons = call.has_flag(state, stack, "icons")?;
    let index_explicit = call
        .get_flag::<Value>(state, stack, "index")?
        .is_some_and(|v| !matches!(v, Value::Nothing { .. }));

    let use_ansi_coloring = stack.get_config(state).use_ansi_coloring.get(state);

    Ok(CLIArgs {
        theme,
        abbreviation,
        collapse,
        expand,
        expand_limit,
        expand_flatten,
        expand_flatten_separator,
        width,
        index,
        index_explicit,
        no_headers,
        use_ansi_coloring,
        icons,
    })
}

fn get_index_flag(
    call: &Call,
    state: &EngineState,
    stack: &mut Stack,
) -> ShellResult<Option<usize>> {
    let index: Option<Value> = call.get_flag(state, stack, "index")?;
    let value = match index {
        Some(value) => value,
        None => return Ok(Some(0)),
    };
    let span = value.span();

    match value {
        Value::Bool { val, .. } => {
            if val {
                Ok(Some(0))
            } else {
                Ok(None)
            }
        }
        Value::Int { val, .. } => {
            if val < 0 {
                Err(ShellError::UnsupportedInput {
                    msg: String::from("got a negative integer"),
                    input: val.to_string(),
                    msg_span: call.span(),
                    input_span: span,
                })
            } else {
                Ok(Some(val as usize))
            }
        }
        Value::Nothing { .. } => Ok(Some(0)),
        _ => Err(ShellError::CantConvert {
            to_type: String::from("index"),
            from_type: String::new(),
            span: call.span(),
            help: Some(String::from("supported values: [bool, int, nothing]")),
        }),
    }
}

fn get_theme_flag(
    call: &Call,
    state: &EngineState,
    stack: &mut Stack,
) -> ShellResult<Option<TableMode>> {
    call.get_flag(state, stack, "theme")?
        .map(|theme: String| {
            TableMode::from_str(&theme).map_err(|err| ShellError::CantConvert {
                to_type: String::from("theme"),
                from_type: String::from("string"),
                span: call.span(),
                help: Some(format!("{err}, but found '{theme}'.")),
            })
        })
        .transpose()
}

struct CmdInput<'a> {
    engine_state: &'a EngineState,
    stack: &'a mut Stack,
    call: &'a Call,
    data: PipelineData,
    cfg: TableConfig,
    cwd: Option<NuPathBuf>,
}

impl<'a> CmdInput<'a> {
    fn parse(
        engine_state: &'a EngineState,
        stack: &'a mut Stack,
        call: &'a Call,
        data: PipelineData,
    ) -> ShellResult<Self> {
        let cfg = parse_table_config(call, engine_state, stack)?;
        let cwd = get_cwd(engine_state, stack)?;

        Ok(Self {
            engine_state,
            stack,
            call,
            data,
            cfg,
            cwd,
        })
    }

    fn get_config(&self) -> std::sync::Arc<Config> {
        self.stack.get_config(self.engine_state)
    }

    fn search_highlighter(&self, metadata: Option<&PipelineMetadata>) -> Option<SearchHighlighter> {
        if !self.cfg.use_ansi_coloring {
            return None;
        }
        SearchHighlighter::new(metadata, self.engine_state, self.stack, self.call.head)
    }
}

fn handle_table_command(mut input: CmdInput<'_>) -> ShellResult<PipelineData> {
    // An alias can call table as an intermediate step on the same stack.
    // Only count a renderer from the default display hook itself.
    let files = input.engine_state.get_file_contents();
    let index = files.partition_point(|file| file.covered_span.end <= input.call.head.start);
    input.stack.table_called = files.get(index).is_some_and(|file| {
        file.covered_span.contains_span(input.call.head)
            && file.content.as_ref() == nu_protocol::Hooks::DEFAULT_DISPLAY_OUTPUT.as_bytes()
    });
    let span = input.data.span().unwrap_or(input.call.head);
    match input.data {
        // Binary streams should behave as if they really are `binary` data, and printed as hex
        PipelineData::ByteStream(stream, _) if stream.type_() == ByteStreamType::Binary => {
            let hex_styles = get_hex_styles(input.engine_state, input.stack);
            Ok(PipelineData::byte_stream(
                pretty_hex_stream(
                    stream,
                    input.cfg.use_ansi_coloring,
                    hex_styles,
                    input.call.head,
                ),
                None,
            ))
        }
        PipelineData::ByteStream(..) => Ok(input.data),
        PipelineData::Value(Value::Binary { val, .. }, ..) => {
            let signals = input.engine_state.signals().clone();
            let stream = ByteStream::read_binary(val, input.call.head, signals);
            let hex_styles = get_hex_styles(input.engine_state, input.stack);
            Ok(PipelineData::byte_stream(
                pretty_hex_stream(
                    stream,
                    input.cfg.use_ansi_coloring,
                    hex_styles,
                    input.call.head,
                ),
                None,
            ))
        }
        // None of these two receive a StyleComputer because handle_row_stream() can produce it by itself using engine_state and stack.
        PipelineData::Value(Value::List { vals, .. }, metadata) => {
            let signals = input.engine_state.signals().clone();
            let stream = ListStream::new(vals.into_iter(), span, signals);
            input.data = PipelineData::empty();

            handle_row_stream(input, stream, metadata, false)
        }
        PipelineData::ListStream(stream, metadata) => {
            input.data = PipelineData::empty();
            // Without threads, a page waits for its next row.
            handle_row_stream(input, stream, metadata, cfg!(not(target_family = "wasm")))
        }
        PipelineData::Value(Value::Record { val, .. }, metadata) => {
            input.data = PipelineData::empty();
            handle_record(input, val.into_owned(), metadata)
        }
        PipelineData::Value(Value::Error { error, .. }, ..) => {
            // Propagate this error outward, so that it goes to stderr
            // instead of stdout.
            Err(*error)
        }
        PipelineData::Value(Value::Custom { val, .. }, metadata) => {
            // Always collapse a top-level custom so primitive customs (semver,
            // etc.) print as scalars, matching filesize/duration. Structured
            // customs become native records/lists. Cell coloring for customs
            // inside lists/tables is handled in build_table_batch.
            let base_pipeline = val
                .to_base_value(span)?
                .into_pipeline_data_with_metadata(metadata);
            Table.run(input.engine_state, input.stack, input.call, base_pipeline)
        }
        PipelineData::Value(Value::Range { val, .. }, metadata) => {
            let signals = input.engine_state.signals().clone();
            let stream =
                ListStream::new(val.into_range_iter(span, Signals::empty()), span, signals);
            input.data = PipelineData::empty();
            handle_row_stream(input, stream, metadata, false)
        }
        // Text with a content type is the output of a command like `to json`, not a search result.
        PipelineData::Value(mut value @ Value::String { .. }, metadata)
            if metadata.as_ref().is_some_and(|m| m.content_type.is_none()) =>
        {
            input.data = PipelineData::empty();
            if let Some(source) = metadata
                .as_ref()
                .and_then(PipelineMetadata::filename_source)
            {
                escape_filename(&mut value, source, true);
            }
            let Some(highlighter) = input.search_highlighter(metadata.as_ref()) else {
                return Ok(PipelineData::value(value, metadata));
            };
            highlighter.highlight(&mut value);
            Ok(value.into_pipeline_data())
        }
        x => Ok(x),
    }
}

fn pretty_hex_stream(
    stream: ByteStream,
    use_ansi_coloring: bool,
    hex_styles: HexStyles,
    span: Span,
) -> ByteStream {
    let mut cfg = HexConfig {
        // We are going to render the title manually first
        title: true,
        // If building on 32-bit, the stream size might be bigger than a usize
        length: stream.known_size().and_then(|sz| sz.try_into().ok()),
        styles: hex_styles,
        ..HexConfig::default()
    };

    // This won't really work for us
    debug_assert!(cfg.width > 0, "the default hex config width was zero");

    let mut read_buf = Vec::with_capacity(cfg.width);

    let mut reader = if let Some(reader) = stream.reader() {
        reader
    } else {
        // No stream to read from
        return ByteStream::read_string("".into(), span, Signals::empty());
    };

    ByteStream::from_fn(
        span,
        Signals::empty(),
        ByteStreamType::String,
        move |buffer| {
            // Turn the buffer into a String we can write to
            let mut write_buf = std::mem::take(buffer);
            write_buf.clear();
            // SAFETY: we just truncated it empty
            let mut write_buf = unsafe { String::from_utf8_unchecked(write_buf) };

            // Write the title at the beginning
            if cfg.title {
                nu_pretty_hex::write_title(&mut write_buf, cfg, use_ansi_coloring)
                    .expect("format error");
                cfg.title = false;

                // Put the write_buf back into buffer
                *buffer = write_buf.into_bytes();

                Ok(true)
            } else {
                // Read up to `cfg.width` bytes
                read_buf.clear();
                (&mut reader)
                    .take(cfg.width as u64)
                    .read_to_end(&mut read_buf)
                    .map_err(|err| match ShellErrorBridge::try_from(err) {
                        Ok(ShellErrorBridge(err)) => err,
                        Err(err) => IoError::new(err, span, None).into(),
                    })?;

                if !read_buf.is_empty() {
                    nu_pretty_hex::hex_write(
                        &mut write_buf,
                        &read_buf,
                        cfg,
                        Some(use_ansi_coloring),
                    )
                    .expect("format error");
                    write_buf.push('\n');

                    // Advance the address offset for next time
                    cfg.address_offset += read_buf.len();

                    // Put the write_buf back into buffer
                    *buffer = write_buf.into_bytes();

                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        },
    )
}

fn handle_record(
    mut input: CmdInput,
    mut record: Record,
    metadata: Option<PipelineMetadata>,
) -> ShellResult<PipelineData> {
    let span = input.data.span().unwrap_or(input.call.head);

    if record.is_empty() {
        let value = create_empty_placeholder(
            "record",
            input.cfg.width,
            input.engine_state,
            input.stack,
            input.cfg.use_ansi_coloring,
        );
        let value = Value::string(value, span);
        return Ok(value.into_pipeline_data());
    };

    if let Some(limit) = input.cfg.abbreviation {
        record = make_record_abbreviation(record, limit, span);
    }

    input.cfg.width_priority_columns = get_width_priority_columns(metadata.as_ref());

    let originals = metadata
        .as_ref()
        .and_then(PipelineMetadata::filename_source)
        .map(|source| escape_record_filenames(&mut record, source))
        .unwrap_or_default();
    if let Some(highlighter) = input.search_highlighter(metadata.as_ref()) {
        highlighter.highlight_record(&mut record);
    }

    let config = input.get_config();

    if let Some(PipelineMetadata {
        path_columns,
        path_metadata_cache,
        ..
    }) = metadata
        && let Some(mut renderer) = PathColumnRenderer::new(
            path_columns,
            path_metadata_cache,
            &config,
            input.engine_state,
            input.stack,
            input.cwd.clone(),
            input.cfg.use_ansi_coloring,
            input.cfg.icons,
        )?
    {
        renderer.render_record(&mut record, &originals);
    }
    let opts = create_table_opts(
        input.engine_state,
        input.stack,
        &config,
        &input.cfg,
        span,
        0,
    );
    let result = build_table_kv(record, input.cfg.view.clone(), opts, span)?;

    let result = match result {
        Some(output) => maybe_strip_color(output, input.cfg.use_ansi_coloring),
        None => report_unsuccessful_output(input.engine_state.signals(), input.cfg.width),
    };

    let val = Value::string(result, span);
    let data = val.into_pipeline_data();

    Ok(data)
}

fn make_record_abbreviation(mut record: Record, limit: usize, span: Span) -> Record {
    if record.len() <= limit * 2 + 1 {
        return record;
    }

    // TODO: see if the following table builders would be happy with a simple iterator
    let prev_len = record.len();
    let mut record_iter = record.into_iter();
    record = Record::with_capacity(limit * 2 + 1);
    record.extend(record_iter.by_ref().take(limit));
    record.push(String::from("..."), Value::string("...", span));
    record.extend(record_iter.skip(prev_len - 2 * limit));
    record
}

fn report_unsuccessful_output(signals: &Signals, term_width: usize) -> String {
    if signals.interrupted() {
        "".into()
    } else {
        // assume this failed because the table was too wide
        // TODO: more robust error classification
        format!("Couldn't fit table into {term_width} columns!")
    }
}

fn build_table_kv(
    record: Record,
    table_view: TableView,
    opts: TableOpts<'_>,
    span: Span,
) -> StringResult {
    match table_view {
        TableView::General => JustTable::kv_table(record, opts),
        TableView::Expanded {
            limit,
            flatten,
            flatten_separator,
        } => {
            let sep = flatten_separator.unwrap_or_else(|| String::from(' '));
            ExpandedTable::new(limit, flatten, sep).build_map(&record, opts)
        }
        TableView::Collapsed => {
            let value = Value::record(record, span);
            CollapsedTable::build(value, opts)
        }
    }
}

fn build_table_batch(
    mut vals: Vec<Value>,
    view: TableView,
    opts: TableOpts<'_>,
    span: Span,
) -> StringResult {
    // Expand structured custom values (records/lists) so they render as native
    // table rows/columns. Leave primitive custom values as Custom so type-specific
    // color_config keys (e.g. "semver") still apply via style_primitive.
    for val in &mut vals {
        let val_span = val.span();

        if let Value::Custom { val: custom, .. } = val {
            match custom.to_base_value(val_span) {
                Ok(base @ (Value::Record { .. } | Value::List { .. })) => *val = base,
                Ok(_) => {}
                Err(err) => *val = Value::error(err, val_span),
            }
        }
    }

    match view {
        TableView::General => JustTable::table(vals, opts),
        TableView::Expanded {
            limit,
            flatten,
            flatten_separator,
        } => {
            let sep = flatten_separator.unwrap_or_else(|| String::from(' '));
            ExpandedTable::new(limit, flatten, sep).build_list(&vals, opts)
        }
        TableView::Collapsed => {
            let value = Value::list(vals, span);
            CollapsedTable::build(value, opts)
        }
    }
}

/// `may_block` says whether getting the next row can take long, as in a stream of an external.
fn handle_row_stream(
    mut input: CmdInput<'_>,
    stream: ListStream,
    metadata: Option<PipelineMetadata>,
    may_block: bool,
) -> ShellResult<PipelineData> {
    input.cfg.width_priority_columns = get_width_priority_columns(metadata.as_ref());

    let cfg = input.get_config();

    let mut highlighter = input.search_highlighter(metadata.as_ref());

    let stream = if let Some(metadata) = metadata {
        let filename_source = metadata.filename_source();
        let stream = if let PipelineMetadata {
            data_source: DataSource::HtmlThemes,
            ..
        } = &metadata
        {
            // HTML theme colors are applied after search highlighting.
            let highlighter = highlighter.take();
            stream.map(move |mut value| {
                if let Some(highlighter) = &highlighter {
                    highlighter.highlight(&mut value);
                }
                if let Value::Record { val: record, .. } = &mut value {
                    for (rec_col, rec_val) in record.to_mut().iter_mut() {
                        // Every column in the HTML theme table except 'name' is colored
                        if rec_col == "name" {
                            continue;
                        }
                        // Simple routine to grab the hex code, convert to a style,
                        // then place it in a new Value::String.

                        let span = rec_val.span();
                        if let Value::String { val, .. } = rec_val {
                            let s = match color_from_hex(val) {
                                Ok(c) => match c {
                                    // .normal() just sets the text foreground color.
                                    Some(c) => c.normal(),
                                    None => nu_ansi_term::Style::default(),
                                },
                                Err(_) => nu_ansi_term::Style::default(),
                            };
                            *rec_val = Value::string(
                                // Apply the style (ANSI codes) to the string
                                s.paint(&*val).to_string(),
                                span,
                            );
                        }
                    }
                }
                value
            })
        } else {
            stream
        };

        let PipelineMetadata {
            path_columns,
            path_metadata_cache,
            ..
        } = metadata;

        let mut renderer = PathColumnRenderer::new(
            path_columns,
            path_metadata_cache,
            &cfg,
            input.engine_state,
            input.stack,
            input.cwd.clone(),
            input.cfg.use_ansi_coloring,
            input.cfg.icons,
        )?;
        if filename_source.is_some() || highlighter.is_some() || renderer.is_some() {
            stream.map(move |mut value| {
                let mut originals = BTreeMap::new();
                if let Some(source) = filename_source {
                    if let Value::Record { val, .. } = &mut value {
                        originals = escape_record_filenames(val.to_mut(), source);
                    } else {
                        escape_filename(&mut value, source, true);
                    }
                }
                if let Some(highlighter) = &highlighter {
                    highlighter.highlight(&mut value);
                }
                if let Some(renderer) = &mut renderer
                    && let Value::Record { val: record, .. } = &mut value
                {
                    renderer.render_record_cow(record, &originals);
                }
                value
            })
        } else {
            stream
        }
    } else {
        stream
    };

    let stream = stream.into_inner();
    // With an abbreviation, nothing is shown before the stream ends.
    let stream = if may_block && input.cfg.abbreviation.is_none() {
        let stream =
            PagedStream::spawn(stream).map_err(|err| IoError::new(err, input.call.head, None))?;
        RowSource::Paged(stream)
    } else {
        RowSource::Direct(stream)
    };

    let paginator = PagingTableCreator::new(
        input.call.head,
        stream,
        // These are passed in as a way to have PagingTable create StyleComputers
        // for the values it outputs. Because engine_state is passed in, config doesn't need to.
        input.engine_state.clone(),
        input.stack.clone(),
        input.cfg,
        cfg,
    );
    let stream = ByteStream::from_result_iter(
        paginator,
        input.call.head,
        Signals::empty(),
        ByteStreamType::String,
    );
    Ok(PipelineData::byte_stream(stream, None))
}

struct PagingTableCreator {
    head: Span,
    stream: RowSource,
    engine_state: EngineState,
    stack: Stack,
    elements_displayed: usize,
    reached_end: bool,
    /// The error that ended the stream, reported after the rows before it
    error: Option<ShellError>,
    table_config: TableConfig,
    row_offset: usize,
    config: std::sync::Arc<Config>,
}

impl PagingTableCreator {
    fn new(
        head: Span,
        stream: RowSource,
        engine_state: EngineState,
        stack: Stack,
        table_config: TableConfig,
        config: std::sync::Arc<Config>,
    ) -> Self {
        PagingTableCreator {
            head,
            stream,
            engine_state,
            stack,
            config,
            table_config,
            elements_displayed: 0,
            reached_end: false,
            error: None,
            row_offset: 0,
        }
    }

    fn build_table(
        &self,
        batch: Vec<Value>,
        omitted_rows: Option<Range<usize>>,
    ) -> ShellResult<Option<String>> {
        if batch.is_empty() {
            return Ok(None);
        }

        let mut opts = self.create_table_opts();
        opts.omitted_rows = omitted_rows;
        build_table_batch(batch, self.table_config.view.clone(), opts, self.head)
    }

    fn create_table_opts(&self) -> TableOpts<'_> {
        create_table_opts(
            &self.engine_state,
            &self.stack,
            &self.config,
            &self.table_config,
            self.head,
            self.row_offset,
        )
    }
}

impl Iterator for PagingTableCreator {
    type Item = ShellResult<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.error.take() {
            return Some(Err(error));
        }

        if self.reached_end && self.elements_displayed > 0 {
            return None;
        }

        let signals = self.engine_state.signals();
        let (mut batch, omitted_rows, end) =
            match (&mut self.stream, self.table_config.abbreviation) {
                (RowSource::Direct(stream), Some(abbr)) => {
                    stream_collect_abbreviated(stream, abbr, signals, self.head)
                }
                (stream, _) => {
                    // Pull from stream until time runs out or we have enough items
                    let (batch, end) = stream.collect_page(
                        self.config.table.stream_page_size.get() as usize,
                        self.config.table.batch_duration,
                        signals,
                        self.head,
                    );
                    (batch, None, end)
                }
            };

        let batch_size = batch.len();

        // Count how much elements were displayed and if end of stream was reached
        self.elements_displayed += batch_size;
        self.reached_end = self.reached_end || end;

        if let Some(Value::Error { error, .. }) = batch.pop_if(|value| value.is_error()) {
            self.reached_end = true;
            if batch.is_empty() {
                return Some(Err(*error));
            }
            self.error = Some(*error);
        }

        if batch.is_empty() {
            // If this iterator has not displayed a single entry and reached its end, display
            // "empty list", or the error if Ctrl+C ended the stream
            return if self.elements_displayed == 0 && self.reached_end {
                // Increase elements_displayed by one so on next iteration next branch of this
                // if else triggers and terminates stream
                self.elements_displayed = 1;
                // An interrupted stream may end without an error, but it isn't an empty list.
                if signals.interrupted() {
                    return Some(Err(ShellError::Interrupted { span: self.head }));
                }
                let result = create_empty_placeholder(
                    "list",
                    self.table_config.width,
                    &self.engine_state,
                    &self.stack,
                    self.table_config.use_ansi_coloring,
                );
                let mut bytes = result.into_bytes();
                // Add extra newline if show_empty is enabled
                if !bytes.is_empty() {
                    bytes.push(b'\n');
                }
                Some(Ok(bytes))
            } else {
                None
            };
        }

        let table = self.build_table(batch, omitted_rows);

        self.row_offset += batch_size;

        convert_table_to_output(
            table,
            self.engine_state.signals(),
            self.table_config.width,
            self.table_config.use_ansi_coloring,
        )
    }
}

/// Where [`PagingTableCreator`] gets its rows from
enum RowSource {
    Direct(ValueIterator),
    Paged(PagedStream),
}

impl RowSource {
    fn collect_page(
        &mut self,
        size: usize,
        batch_duration: Duration,
        signals: &Signals,
        span: Span,
    ) -> (Vec<Value>, bool) {
        match self {
            Self::Direct(stream) => stream_collect(stream, size, batch_duration, signals),
            Self::Paged(stream) => stream.next_page(size, batch_duration, signals, span),
        }
    }
}

fn stream_collect(
    stream: impl Iterator<Item = Value>,
    size: usize,
    batch_duration: Duration,
    signals: &Signals,
) -> (Vec<Value>, bool) {
    let start_time = Instant::now();
    let mut end = true;

    let mut batch = Vec::with_capacity(size);
    for (i, item) in stream.enumerate() {
        // Getting more items could run more of a closure that has failed.
        let is_error = item.is_error();
        batch.push(item);
        if is_error {
            break;
        }

        // We buffer until `$env.config.table.batch_duration`, then we send out what we have so far
        if (Instant::now() - start_time) >= batch_duration {
            end = false;
            break;
        }

        // Or until we reached `$env.config.table.stream_page_size`.
        if i + 1 == size {
            end = false;
            break;
        }

        if signals.interrupted() {
            break;
        }
    }

    (batch, end)
}

fn stream_collect_abbreviated(
    stream: impl Iterator<Item = Value>,
    size: usize,
    signals: &Signals,
    span: Span,
) -> (Vec<Value>, Option<Range<usize>>, bool) {
    let mut end = true;
    let mut read = 0;
    // `size` is user supplied (`--abbreviated`) and can be far larger than the input, so size the
    // buffers from what the iterator says it has. They only ever hold rows that are actually read.
    // `head` ends up with `size` rows, the `...` row and the tail, so reserve that final length.
    let hint = stream.size_hint().0;
    let mut head = Vec::with_capacity(hint.min(size.saturating_mul(2).saturating_add(1)));
    // Keep one extra row when an ellipsis would take just as much space.
    let tail_limit = size.saturating_add(1);
    let mut tail = VecDeque::with_capacity(hint.saturating_sub(size).min(tail_limit));

    if size == 0 {
        return (vec![], None, false);
    }

    let mut error = None;
    for item in stream {
        if item.is_error() {
            error = Some(item);
            break;
        }
        read += 1;

        if read <= size {
            head.push(item);
        } else if tail.len() < tail_limit {
            tail.push_back(item);
        } else {
            let _ = tail.pop_front();
            tail.push_back(item);
        }

        if signals.interrupted() {
            end = false;
            break;
        }
    }

    if read > head.len() + tail.len() {
        tail.pop_front();
    }

    let omitted = head.len()..read - tail.len();
    let omitted_rows = if omitted.is_empty() {
        None
    } else {
        head.push(get_abbreviated_dummy(&head, &tail, span));
        Some(omitted)
    };
    head.extend(tail);
    head.extend(error);

    (head, omitted_rows, end)
}

fn get_abbreviated_dummy(head: &[Value], tail: &VecDeque<Value>, span: Span) -> Value {
    let dummy = || Value::string(String::from("..."), span);
    let is_record_list = is_record_list(head.iter()) && is_record_list(tail.iter());

    if is_record_list {
        // in case it's a record list we set a default text to each column instead of a single value.
        Value::record(
            head[0]
                .as_record()
                .expect("ok")
                .columns()
                .map(|key| (key.clone(), dummy()))
                .collect(),
            span,
        )
    } else {
        dummy()
    }
}

fn is_record_list<'a>(mut batch: impl ExactSizeIterator<Item = &'a Value>) -> bool {
    batch.len() > 0 && batch.all(|value| matches!(value, Value::Record { .. }))
}

/// Fallback style applied when `lscolors` returns `None`, so tabled does not
/// recolor unstyled paths with `color_config.string`.
///
/// To verify:
///   `$env.LS_COLORS = 'fi=0'`
///   `$env.config.color_config.string = 'red'`
/// A regular file without an extension must keep `'default'` color rather than `'red'`.
const DEFAULT_PATH_ANSI_STYLE: nu_ansi_term::Style = nu_ansi_term::Style {
    foreground: Some(nu_ansi_term::Color::Default),
    background: Some(nu_ansi_term::Color::Default),
    is_bold: false,
    is_dimmed: false,
    is_italic: false,
    is_underline: false,
    is_blink: false,
    is_reverse: false,
    is_hidden: false,
    is_strikethrough: false,
    prefix_with_reset: false,
};

/// Hoists per-`table` state for rendering path columns (`LS_COLORS`, optional
/// `PathMetadataCache`, icon style cache, and clickable OSC 8 URL formatter)
/// so rows avoid redundant env lookups, syscalls, and allocations.
struct PathColumnRenderer {
    path_columns: Vec<String>,
    path_metadata_cache: PathMetadataCache,
    use_cache: bool,
    cwd: Option<NuPathBuf>,
    icons: bool,
    /// `None` in the lightweight icons-only path (`!use_ansi_coloring && icons`).
    ansi: Option<AnsiPathState>,
    icon_dir_buf: String,
}

struct AnsiPathState {
    ls_colors: Arc<LsColors>,
    needs_orphan_check: bool,
    #[cfg(unix)]
    has_setuid: bool,
    #[cfg(unix)]
    has_setgid: bool,
    #[cfg(unix)]
    has_executable: bool,
    #[cfg(unix)]
    has_multiple_hard_links: bool,
    #[cfg(unix)]
    has_sticky_and_other_writable: bool,
    #[cfg(unix)]
    has_other_writable: bool,
    #[cfg(unix)]
    has_sticky: bool,
    icon_style_cache: HashMap<&'static str, nu_ansi_term::Style>,
    clickable_links: clickable_links::ClickableLinkFormatter,
}

impl AnsiPathState {
    /// Mirrors `lscolors` 0.21.0 `indicator_for` / `style_for` precedence using
    /// metadata cached by `ls`, avoiding a second `symlink_metadata` syscall.
    fn style_from_cached(
        &self,
        stripped_path: &str,
        packed: PackedPathMeta,
        fullpath_for_symlink: Option<&Path>,
    ) -> Option<&Style> {
        let indicator = match packed.file_type {
            PathFileType::File => {
                #[cfg(unix)]
                {
                    if self.has_setuid && (packed.mode & 0o4000 != 0) {
                        Indicator::Setuid
                    } else if self.has_setgid && (packed.mode & 0o2000 != 0) {
                        Indicator::Setgid
                    } else if self.has_executable && (packed.mode & 0o0111 != 0) {
                        Indicator::ExecutableFile
                    } else if self.has_multiple_hard_links && packed.has_multiple_links {
                        Indicator::MultipleHardLinks
                    } else {
                        Indicator::RegularFile
                    }
                }
                #[cfg(not(unix))]
                {
                    Indicator::RegularFile
                }
            }
            PathFileType::Dir => {
                #[cfg(unix)]
                {
                    if self.has_sticky_and_other_writable && (packed.mode & 0o1002 == 0o1002) {
                        Indicator::StickyAndOtherWritable
                    } else if self.has_other_writable && (packed.mode & 0o0002 != 0) {
                        Indicator::OtherWritable
                    } else if self.has_sticky && (packed.mode & 0o1000 != 0) {
                        Indicator::Sticky
                    } else {
                        Indicator::Directory
                    }
                }
                #[cfg(not(unix))]
                {
                    Indicator::Directory
                }
            }
            PathFileType::Symlink => {
                if self.needs_orphan_check && fullpath_for_symlink.is_some_and(|p| !p.exists()) {
                    Indicator::OrphanedSymbolicLink
                } else {
                    Indicator::SymbolicLink
                }
            }
            PathFileType::Fifo => Indicator::FIFO,
            PathFileType::Socket => Indicator::Socket,
            PathFileType::BlockDevice => Indicator::BlockDevice,
            PathFileType::CharDevice => Indicator::CharacterDevice,
            PathFileType::Other => Indicator::MissingFile,
        };

        if indicator == Indicator::RegularFile {
            let file_name = Path::new(stripped_path)
                .components()
                .next_back()
                .and_then(|c| c.as_os_str().to_str())
                .unwrap_or(stripped_path);
            if let Some(style) = self.ls_colors.style_for_str(file_name) {
                return Some(style);
            }
        }

        self.ls_colors.style_for_indicator(indicator)
    }
}

#[cfg(any(
    unix,
    windows,
    target_os = "redox",
    target_os = "wasi",
    target_os = "hermit"
))]
mod clickable_links {
    use std::borrow::Cow;
    use std::path::{Path, PathBuf};

    use nu_protocol::Config;
    use url::Url;

    use super::{NuPath, join_with_cwd};
    use crate::viewers::escape_filename_control_chars;

    /// Formats `file://` URLs for OSC 8 clickable links with a 0-alloc fast path for
    /// plain filenames under a clean `cwd` and a 1-entry parent-directory URL cache.
    pub(super) struct ClickableLinkFormatter {
        enabled: bool,
        cwd_is_clean: bool,
        cwd_url: Option<String>,
        last_parent: Option<PathBuf>,
        last_parent_url: String,
    }

    impl ClickableLinkFormatter {
        pub(super) fn new(config: &Config, cwd: Option<&NuPath>) -> Self {
            // Clickable links don't work in remote SSH sessions.
            let in_ssh_session = std::env::var_os("SSH_CLIENT").is_some();
            let enabled =
                config.ls.clickable_links && config.shell_integration.osc8 && !in_ssh_session;
            Self::with_enabled(enabled, cwd)
        }

        fn with_enabled(enabled: bool, cwd: Option<&NuPath>) -> Self {
            let cwd_is_clean = cwd.is_some_and(|c| path_is_clean(c.as_std_path()));
            let cwd_url = if enabled && cwd_is_clean {
                cwd.and_then(|c| {
                    Url::from_directory_path(c.as_std_path())
                        .ok()
                        .map(String::from)
                })
            } else {
                None
            };
            Self {
                enabled,
                cwd_is_clean,
                cwd_url,
                last_parent: None,
                last_parent_url: String::new(),
            }
        }

        pub(super) fn is_enabled(&self) -> bool {
            self.enabled
        }

        pub(super) fn estimated_url_len(&self, stripped_path: &str) -> usize {
            self.cwd_url.as_ref().map_or(64, String::len) + stripped_path.len()
        }

        pub(super) fn write_url(
            &mut self,
            out: &mut String,
            stripped_path: &str,
            cwd: Option<&NuPath>,
        ) {
            // 0-alloc bare-`ls` fast path: single-component RFC 3986 unreserved ASCII filename
            // directly inside a clean `cwd`.
            if let Some(cwd_url) = &self.cwd_url
                && is_unreserved_filename(stripped_path)
            {
                out.push_str(cwd_url);
                out.push_str(stripped_path);
                return;
            }

            let full_path =
                resolve_absolute_path_for_url(Path::new(stripped_path), cwd, self.cwd_is_clean);

            if let Some(parent) = full_path.parent()
                && let Some(file_name) = full_path.file_name().and_then(|n| n.to_str())
                && is_unreserved_filename(file_name)
            {
                if self.last_parent.as_deref() == Some(parent) {
                    out.push_str(&self.last_parent_url);
                    out.push_str(file_name);
                    return;
                }
                // Only update the cache on `Ok` so un-convertible paths (e.g. Windows
                // device paths `\\.\...`) never poison a valid cached parent.
                if let Ok(parent_url) = Url::from_directory_path(parent) {
                    self.last_parent = Some(parent.to_path_buf());
                    self.last_parent_url = String::from(parent_url);
                    out.push_str(&self.last_parent_url);
                    out.push_str(file_name);
                    return;
                }
            }

            match Url::from_file_path(&*full_path) {
                Ok(url) => out.push_str(url.as_str()),
                Err(()) => {
                    out.push_str(&escape_filename_control_chars(&full_path.to_string_lossy()))
                }
            }
        }
    }

    /// Returns `true` if `path` contains no `.` (`CurDir`) or `..` (`ParentDir`) components,
    /// making lexical URL prefixing safe without canonicalization.
    fn path_is_clean(path: &Path) -> bool {
        !path.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    }

    /// Returns `true` only for non-empty single-component filenames made solely of RFC 3986
    /// unreserved ASCII bytes (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`), excluding `.`, `..`,
    /// and on Windows trailing-dot names stripped by `GetFullPathNameW`.
    ///
    /// When this returns `true`, the filename can be appended directly to a directory `file://`
    /// URL without percent-encoding or calling `std::path::absolute`.
    fn is_unreserved_filename(s: &str) -> bool {
        if s.is_empty() || s == "." || s == ".." {
            return false;
        }
        // On Windows, `std::path::absolute` (`GetFullPathNameW`) strips trailing dots from
        // non-verbatim paths, so fall back to `std::path::absolute` for trailing-dot names.
        #[cfg(windows)]
        if s.ends_with('.') {
            return false;
        }
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    }

    /// Resolves `stripped` to an absolute path for `file://` URL formatting, using zero-syscall
    /// fast paths for clean absolute paths and normal relative paths under a clean `cwd` before
    /// falling back to `std::path::absolute`.
    fn resolve_absolute_path_for_url<'a>(
        stripped: &'a Path,
        cwd: Option<&NuPath>,
        cwd_is_clean: bool,
    ) -> Cow<'a, Path> {
        #[cfg(windows)]
        let has_win_trailing_dot_or_space = stripped
            .as_os_str()
            .as_encoded_bytes()
            .last()
            .is_some_and(|&b| b == b'.' || b == b' ');
        #[cfg(not(windows))]
        let has_win_trailing_dot_or_space = false;

        if !has_win_trailing_dot_or_space && stripped.is_absolute() && path_is_clean(stripped) {
            return Cow::Borrowed(stripped);
        }

        if !has_win_trailing_dot_or_space
            && cwd_is_clean
            && !stripped.as_os_str().is_empty()
            && let Some(cwd) = cwd
            && stripped
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Cow::Owned(cwd.as_std_path().join(stripped));
        }

        let joined = join_with_cwd(stripped, cwd);
        match std::path::absolute(&*joined) {
            Ok(abs) => Cow::Owned(abs),
            Err(_) => joined,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::NuPathBuf;
        use super::*;

        fn expected_url_for(stripped: &str, cwd: Option<&NuPath>) -> String {
            let joined = join_with_cwd(Path::new(stripped), cwd);
            let abs = std::path::absolute(&*joined).unwrap_or_else(|_| joined.into_owned());
            match Url::from_file_path(&abs) {
                Ok(url) => url.to_string(),
                Err(()) => abs.display().to_string(),
            }
        }

        #[test]
        fn clickable_link_url_matches_url_from_file_path_byte_for_byte() {
            #[cfg(windows)]
            let cwd_str = r"C:\Users\test\work dir";
            #[cfg(not(windows))]
            let cwd_str = "/tmp/test/work dir";

            let cwd = NuPathBuf::try_from(cwd_str).unwrap();
            let mut formatter = ClickableLinkFormatter::with_enabled(true, Some(&cwd));

            let common_cases = [
                "plain.txt",
                "README-1_2.~md",
                "file with spaces.txt",
                "100%#query?name.txt",
                "日本語_café.rs",
                "subdir/child.rs",
                "subdir/child2.rs",
                ".",
                "..",
                "../sibling.txt",
                "...",
                "a/./b/../c.txt",
            ];

            for case in common_cases {
                let mut actual = String::new();
                formatter.write_url(&mut actual, case, Some(&cwd));
                assert_eq!(
                    actual,
                    expected_url_for(case, Some(&cwd)),
                    "URL mismatch for {case:?}"
                );
            }

            #[cfg(not(windows))]
            {
                for case in ["/", "/etc/hosts", "/etc/passwd", "/tmp/a b/c%d#e?f"] {
                    let mut actual = String::new();
                    formatter.write_url(&mut actual, case, Some(&cwd));
                    assert_eq!(
                        actual,
                        expected_url_for(case, Some(&cwd)),
                        "Unix URL mismatch for {case:?}"
                    );
                }
            }

            #[cfg(windows)]
            {
                // Verify Windows root, root-relative, drive-relative, and device path non-poisoning.
                assert_eq!(
                    &*join_with_cwd(Path::new("C:"), Some(&cwd)),
                    Path::new(r"C:\Users\test\work dir")
                );
                assert_eq!(
                    &*join_with_cwd(Path::new("c:sub\\file.txt"), Some(&cwd)),
                    Path::new(r"C:\Users\test\work dir\sub\file.txt")
                );
                assert_eq!(
                    &*join_with_cwd(Path::new(r"\Windows\System32"), Some(&cwd)),
                    Path::new(r"C:\Windows\System32")
                );
                assert_eq!(
                    &*join_with_cwd(Path::new("D:other.txt"), Some(&cwd)),
                    Path::new("D:other.txt")
                );

                // Populate parent cache with a valid directory first.
                let mut before_device = String::new();
                formatter.write_url(
                    &mut before_device,
                    r"C:\Windows\System32\cmd.exe",
                    Some(&cwd),
                );
                assert_eq!(
                    before_device,
                    expected_url_for(r"C:\Windows\System32\cmd.exe", Some(&cwd))
                );
                let cached_parent_before = formatter.last_parent.clone();
                let cached_url_before = formatter.last_parent_url.clone();
                assert!(cached_parent_before.is_some());

                // Windows device path (`\\.\...`) cannot be converted to a `file://` URL and
                // must NOT poison the existing cached parent entry.
                let mut device_out = String::new();
                formatter.write_url(&mut device_out, r"\\.\NUL", Some(&cwd));
                assert_eq!(device_out, r"\\.\NUL");
                assert_eq!(formatter.last_parent, cached_parent_before);
                assert_eq!(formatter.last_parent_url, cached_url_before);

                for case in [
                    r"C:\",
                    r"C:\Windows\System32\notepad.exe",
                    r"\Windows\System32\cmd.exe",
                    "C:",
                    "C:sub\\nested.rs",
                    "c:plain.txt",
                    "trailing ",
                    r"sub\trailing ",
                    "trailing.",
                ] {
                    let mut actual = String::new();
                    formatter.write_url(&mut actual, case, Some(&cwd));
                    assert_eq!(
                        actual,
                        expected_url_for(case, Some(&cwd)),
                        "Windows URL mismatch for {case:?}"
                    );
                }
            }
        }
    }
}

#[cfg(not(any(
    unix,
    windows,
    target_os = "redox",
    target_os = "wasi",
    target_os = "hermit"
)))]
mod clickable_links {
    use super::NuPath;
    use nu_protocol::Config;

    /// No-op clickable link formatter for targets where `url::Url::from_file_path` is unavailable.
    pub(super) struct ClickableLinkFormatter;

    impl ClickableLinkFormatter {
        pub(super) fn new(_config: &Config, _cwd: Option<&NuPath>) -> Self {
            Self
        }

        pub(super) const fn is_enabled(&self) -> bool {
            false
        }

        pub(super) fn estimated_url_len(&self, _stripped_path: &str) -> usize {
            0
        }

        pub(super) fn write_url(
            &mut self,
            _out: &mut String,
            _stripped_path: &str,
            _cwd: Option<&NuPath>,
        ) {
        }
    }
}

impl PathColumnRenderer {
    #[allow(clippy::too_many_arguments)]
    fn new(
        mut path_columns: Vec<String>,
        path_metadata_cache: PathMetadataCache,
        config: &Config,
        engine_state: &EngineState,
        stack: &mut Stack,
        cwd: Option<NuPathBuf>,
        use_ansi_coloring: bool,
        icons: bool,
    ) -> ShellResult<Option<Self>> {
        if path_columns.is_empty() || !config.ls.use_ls_colors || (!use_ansi_coloring && !icons) {
            return Ok(None);
        }

        // Remove duplicates
        path_columns.sort_unstable();
        path_columns.dedup();

        let use_cache = path_columns.len() == 1
            && path_columns[0] == "name"
            && path_metadata_cache
                .cwd()
                .is_some_and(|ls_cwd| cwd.as_deref().is_some_and(|c| c.as_std_path() == ls_cwd));

        let ansi = if use_ansi_coloring {
            let ls_colors_env_str = match stack.get_env_var(engine_state, "LS_COLORS") {
                Some(v) => Some(env_to_string("LS_COLORS", v, engine_state, stack)?),
                None => None,
            };
            let ls_colors = get_ls_colors_cached(ls_colors_env_str.as_deref());
            let needs_orphan_check =
                ls_colors.has_explicit_style_for(Indicator::OrphanedSymbolicLink);
            #[cfg(unix)]
            let (
                has_setuid,
                has_setgid,
                has_executable,
                has_multiple_hard_links,
                has_sticky_and_other_writable,
                has_other_writable,
                has_sticky,
            ) = (
                ls_colors.has_explicit_style_for(Indicator::Setuid),
                ls_colors.has_explicit_style_for(Indicator::Setgid),
                ls_colors.has_explicit_style_for(Indicator::ExecutableFile),
                ls_colors.has_explicit_style_for(Indicator::MultipleHardLinks),
                ls_colors.has_explicit_style_for(Indicator::StickyAndOtherWritable),
                ls_colors.has_explicit_style_for(Indicator::OtherWritable),
                ls_colors.has_explicit_style_for(Indicator::Sticky),
            );
            let clickable_links =
                clickable_links::ClickableLinkFormatter::new(config, cwd.as_deref());

            Some(AnsiPathState {
                ls_colors,
                needs_orphan_check,
                #[cfg(unix)]
                has_setuid,
                #[cfg(unix)]
                has_setgid,
                #[cfg(unix)]
                has_executable,
                #[cfg(unix)]
                has_multiple_hard_links,
                #[cfg(unix)]
                has_sticky_and_other_writable,
                #[cfg(unix)]
                has_other_writable,
                #[cfg(unix)]
                has_sticky,
                icon_style_cache: HashMap::new(),
                clickable_links,
            })
        } else {
            None
        };

        Ok(Some(Self {
            path_columns,
            path_metadata_cache,
            use_cache,
            cwd,
            icons,
            ansi,
            icon_dir_buf: String::new(),
        }))
    }

    /// Renders path columns inside a `SharedCow<Record>`, checking that at least one
    /// target column holds a `Value::String` before calling `to_mut()`.
    fn render_record_cow(
        &mut self,
        record: &mut SharedCow<Record>,
        originals: &BTreeMap<String, String>,
    ) {
        let has_string_col = self
            .path_columns
            .iter()
            .any(|column| matches!(record.get(column), Some(Value::String { .. })));
        if has_string_col {
            self.render_record(record.to_mut(), originals);
        }
    }

    fn render_record(&mut self, record: &mut Record, originals: &BTreeMap<String, String>) {
        for i in 0..self.path_columns.len() {
            let column = &self.path_columns[i];
            let rendered = match record.get(column) {
                Some(path_val @ Value::String { val, .. }) => {
                    let span = path_val.span();
                    let raw = originals.get(column).map(String::as_str);
                    let type_col = if self.use_cache {
                        record.get("type")
                    } else {
                        None
                    };
                    Some(Value::string(self.render_path(val, raw, type_col), span))
                }
                _ => None,
            };
            if let Some(new_val) = rendered
                && let Some(slot) = record.get_mut(&self.path_columns[i])
            {
                *slot = new_val;
            }
        }
    }

    fn lookup_cached(
        &self,
        stripped_path: &str,
        type_col: Option<&Value>,
    ) -> Option<PackedPathMeta> {
        if !self.use_cache || stripped_path.contains('\u{FFFD}') {
            return None;
        }

        let packed = self.path_metadata_cache.get(stripped_path)?;
        if self.path_metadata_cache.check_type_column() {
            let type_ok = match type_col {
                None => true,
                Some(Value::String { val, .. }) => {
                    packed.expected_type_str() == Some(nu_utils::strip_ansi_unlikely(val).as_ref())
                }
                Some(_) => false,
            };
            if !type_ok {
                return None;
            }
        }

        Some(packed)
    }

    fn render_path(
        &mut self,
        path: &str,
        raw_name: Option<&str>,
        type_col: Option<&Value>,
    ) -> String {
        let stripped_path = raw_name
            .map(Cow::Borrowed)
            .unwrap_or_else(|| nu_utils::strip_ansi_unlikely(path));
        let cached = self.lookup_cached(stripped_path.as_ref(), type_col);
        // Short-name listings of other directories keep the full entry paths in the
        // cache so styling, icons, and clickable links use the real entries.
        let cached_fullpath = self
            .path_metadata_cache
            .get_full_path(stripped_path.as_ref());
        // `Some(None)` means the display name came from several directories, so
        // neither its cached path nor a `cwd` lookalike identifies the row.
        let is_ambiguous = matches!(cached_fullpath, Some(None));
        let cached_fullpath = cached_fullpath.flatten();

        let Self {
            cwd,
            icons,
            ansi,
            icon_dir_buf,
            ..
        } = self;

        let Some(ansi) = ansi.as_mut() else {
            // Lightweight icons-only path (`!use_ansi_coloring && icons`): skip `LS_COLORS`,
            // `symlink_metadata`, icon color parsing, and OSC 8 completely.
            let is_known_dir = cached.is_some_and(|p| p.file_type == PathFileType::Dir);
            let file_icon = icon_for_entry(
                icon_dir_buf,
                stripped_path.as_ref(),
                None,
                cwd.as_deref(),
                is_known_dir,
            );
            let mut out = String::with_capacity(file_icon.icon.len_utf8() + 2 + path.len());
            out.push(file_icon.icon);
            out.push_str("  ");
            out.push_str(path);
            return out;
        };

        let mut resolved_fullpath: Option<Cow<'_, Path>> = None;
        let (ansi_style, has_metadata, is_known_dir) = if let Some(packed) = cached {
            if let Some(full_path) = cached_fullpath.as_deref() {
                resolved_fullpath = Some(Cow::Owned(full_path.as_path().to_path_buf()));
            } else if packed.file_type == PathFileType::Symlink && ansi.needs_orphan_check {
                resolved_fullpath = Some(join_with_cwd(
                    Path::new(stripped_path.as_ref()),
                    cwd.as_deref(),
                ));
            }
            let style = ansi.style_from_cached(
                stripped_path.as_ref(),
                packed,
                resolved_fullpath.as_deref(),
            );
            let ansi_style = style
                .map(Style::to_nu_ansi_term_style)
                .unwrap_or(DEFAULT_PATH_ANSI_STYLE);
            (ansi_style, true, packed.file_type == PathFileType::Dir)
        } else {
            let fullpath = join_with_cwd(Path::new(stripped_path.as_ref()), cwd.as_deref());
            let metadata = if is_ambiguous {
                None
            } else {
                std::fs::symlink_metadata(&*fullpath).ok()
            };
            let has_metadata = metadata.is_some();
            let is_known_dir = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
            let style_path: &Path = if metadata
                .as_ref()
                .is_some_and(|m| m.file_type().is_symlink())
            {
                &fullpath
            } else {
                Path::new(stripped_path.as_ref())
            };
            let style = ansi
                .ls_colors
                .style_for_path_with_metadata(style_path, metadata.as_ref());
            let ansi_style = style
                .map(Style::to_nu_ansi_term_style)
                .unwrap_or(DEFAULT_PATH_ANSI_STYLE);
            resolved_fullpath = Some(fullpath);
            (ansi_style, has_metadata, is_known_dir)
        };

        let show_clickable_links = has_metadata && ansi.clickable_links.is_enabled();

        let mut capacity = path.len() + 24;
        if *icons {
            capacity += 32;
        }
        if show_clickable_links {
            capacity += 16
                + ansi
                    .clickable_links
                    .estimated_url_len(stripped_path.as_ref());
        }

        let mut out = String::with_capacity(capacity);

        if *icons {
            let file_icon = icon_for_entry(
                icon_dir_buf,
                stripped_path.as_ref(),
                resolved_fullpath.as_deref(),
                cwd.as_deref(),
                is_known_dir,
            );
            let icon_style = *ansi
                .icon_style_cache
                .entry(file_icon.color)
                .or_insert_with(|| lookup_ansi_color_style(file_icon.color));
            let _ = write!(
                out,
                "{}{}{}  ",
                icon_style.prefix(),
                file_icon.icon,
                icon_style.suffix()
            );
        }

        let _ = write!(out, "{}", ansi_style.prefix());

        // URI format based on https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda
        if show_clickable_links {
            out.push_str("\x1b]8;;");
            if let Some(full_path) = cached_fullpath.as_deref() {
                let full_path = full_path.to_string_lossy();
                ansi.clickable_links
                    .write_url(&mut out, full_path.as_ref(), None);
            } else {
                ansi.clickable_links
                    .write_url(&mut out, stripped_path.as_ref(), cwd.as_deref());
            }
            out.push_str("\x1b\\");
            out.push_str(path);
            out.push_str("\x1b]8;;\x1b\\");
        } else {
            out.push_str(path);
        }

        let _ = write!(out, "{}", ansi_style.suffix());
        out
    }
}

/// Resolves the devicon for a path entry, using a trailing `'/'` short-circuit for
/// known directories (0 syscalls) and joining with `cwd` otherwise.
fn icon_for_entry(
    icon_dir_buf: &mut String,
    stripped_path: &str,
    fullpath: Option<&Path>,
    cwd: Option<&NuPath>,
    is_known_dir: bool,
) -> devicons::FileIcon {
    if is_known_dir {
        if stripped_path.ends_with('/') {
            icon_for_file(stripped_path, &None)
        } else {
            // Trailing `'/'` lets `devicons` short-circuit `is_dir()` (0 syscalls)
            // while preserving exact dir name matching (e.g. `.git`) via `Path::file_name()`.
            icon_dir_buf.clear();
            icon_dir_buf.push_str(stripped_path);
            icon_dir_buf.push('/');
            icon_for_file(icon_dir_buf.as_str(), &None)
        }
    } else if let Some(fullpath) = fullpath {
        icon_for_file(fullpath, &None)
    } else {
        let joined = join_with_cwd(Path::new(stripped_path), cwd);
        icon_for_file(&*joined, &None)
    }
}

/// Resolves `stripped` against Nushell's `cwd` without expanding n-dots (`...`),
/// handling Windows drive-relative (`C:`, `C:foo`) and root-relative (`\foo`) paths.
fn join_with_cwd<'a>(stripped: &'a Path, cwd: Option<&NuPath>) -> Cow<'a, Path> {
    if stripped.is_absolute() {
        return Cow::Borrowed(stripped);
    }

    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = stripped.components();
        match components.next() {
            Some(Component::Prefix(prefix)) if !stripped.has_root() => {
                if let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind()
                    && let Some(cwd) = cwd
                {
                    let cwd_std = cwd.as_std_path();
                    if let Some(Component::Prefix(cwd_prefix)) = cwd_std.components().next()
                        && let Prefix::Disk(cwd_letter) | Prefix::VerbatimDisk(cwd_letter) =
                            cwd_prefix.kind()
                        && letter.eq_ignore_ascii_case(&cwd_letter)
                    {
                        let mut joined = cwd_std.to_path_buf();
                        for comp in components {
                            joined.push(comp.as_os_str());
                        }
                        return Cow::Owned(joined);
                    }
                }
                return Cow::Borrowed(stripped);
            }
            Some(Component::RootDir) => {
                if let Some(cwd) = cwd
                    && let Some(Component::Prefix(cwd_prefix)) =
                        cwd.as_std_path().components().next()
                {
                    let mut joined = std::path::PathBuf::from(cwd_prefix.as_os_str());
                    joined.push(stripped);
                    return Cow::Owned(joined);
                }
                return Cow::Borrowed(stripped);
            }
            _ => {}
        }
    }

    match cwd {
        Some(cwd) => Cow::Owned(cwd.as_std_path().join(stripped)),
        None => Cow::Borrowed(stripped),
    }
}

fn maybe_strip_color(output: String, use_ansi_coloring: bool) -> String {
    // only use `use_ansi_coloring` here, it already includes `std::io::stdout().is_terminal()`
    // when set to "auto"
    if !use_ansi_coloring {
        // Draw the table without ansi colors
        nu_utils::strip_ansi_string_likely(output)
    } else {
        // Draw the table with ansi colors
        output
    }
}

fn create_empty_placeholder(
    value_type_name: &str,
    termwidth: usize,
    engine_state: &EngineState,
    stack: &Stack,
    use_ansi_coloring: bool,
) -> String {
    let config = stack.get_config(engine_state);
    if !config.table.show_empty {
        return String::new();
    }

    let cell = format!("empty {value_type_name}");
    let mut table = NuTable::new(1, 1);
    table.insert((0, 0), cell.clone());
    table.set_data_style(TextStyle::default().dimmed());
    let mut out = TableOutput::from_table(table, false, false);

    let style_computer = &StyleComputer::from_config(engine_state, stack);
    configure_table(&mut out, &config, style_computer, TableMode::default());

    if !use_ansi_coloring {
        out.table.clear_all_colors();
    }

    // a terminal too narrow for the bordered placeholder still gets the bare text
    out.table.draw(termwidth).unwrap_or(cell)
}

fn convert_table_to_output(
    table: ShellResult<Option<String>>,
    signals: &Signals,
    term_width: usize,
    use_ansi_coloring: bool,
) -> Option<ShellResult<Vec<u8>>> {
    match table {
        Ok(Some(table)) => {
            let table = maybe_strip_color(table, use_ansi_coloring);

            let mut bytes = table.into_bytes();
            bytes.push(b'\n'); // nu-table tables don't come with a newline on the end

            Some(Ok(bytes))
        }
        Ok(None) => {
            let msg = if signals.interrupted() {
                String::from("")
            } else {
                // assume this failed because the table was too wide
                // TODO: more robust error classification
                format!("Couldn't fit table into {term_width} columns!")
            };

            Some(Ok(msg.into_bytes()))
        }
        Err(err) => Some(Err(err)),
    }
}

fn supported_table_modes() -> Vec<Value> {
    TableMode::NAMES
        .iter()
        .copied()
        .map(Value::test_string)
        .collect()
}

fn create_table_opts<'a>(
    engine_state: &'a EngineState,
    stack: &'a Stack,
    cfg: &'a Config,
    table_cfg: &'a TableConfig,
    span: Span,
    offset: usize,
) -> TableOpts<'a> {
    let comp = StyleComputer::from_config(engine_state, stack);
    let signals = engine_state.signals();
    let offset = table_cfg.index.unwrap_or(0) + offset;
    let index = table_cfg.index.is_none();
    let width = table_cfg.width;
    let theme = table_cfg.theme;

    let mut opts = TableOpts::new(
        cfg,
        comp,
        signals,
        span,
        width,
        theme,
        offset,
        index,
        table_cfg.index_explicit,
        table_cfg.width_priority_columns.clone(),
    );
    opts.header_remove = table_cfg.no_headers;
    opts
}

/// Extracts table width-priority column names from pipeline metadata.
///
/// Invalid, empty, or duplicated entries are ignored.
fn get_width_priority_columns(metadata: Option<&PipelineMetadata>) -> Vec<String> {
    let mut width_priority_columns = Vec::new();

    let Some(metadata) = metadata else {
        return width_priority_columns;
    };

    let Some(value) = metadata
        .custom
        .get(TABLE_WIDTH_PRIORITY_COLUMNS_METADATA_KEY)
    else {
        return width_priority_columns;
    };

    let Ok(values) = value.as_list() else {
        return width_priority_columns;
    };

    for value in values {
        if let Ok(column_name) = value.as_str()
            && !column_name.is_empty()
            && !width_priority_columns
                .iter()
                .any(|column| column == column_name)
        {
            width_priority_columns.push(column_name.to_string());
        }
    }

    width_priority_columns
}

fn get_cwd(engine_state: &EngineState, stack: &mut Stack) -> ShellResult<Option<NuPathBuf>> {
    #[cfg(feature = "os")]
    let cwd = engine_state.cwd(Some(stack)).map(Some)?;

    #[cfg(not(feature = "os"))]
    let cwd = None;

    Ok(cwd)
}

fn get_table_width(width_param: Option<i64>) -> usize {
    if let Some(col) = width_param {
        col as usize
    } else if let Ok((w, _h)) = terminal_size() {
        w as usize
    } else {
        DEFAULT_TABLE_WIDTH
    }
}

fn get_hex_styles(engine_state: &EngineState, stack: &mut Stack) -> HexStyles {
    let comp = StyleComputer::from_config(engine_state, stack);
    let null = Value::nothing(Span::unknown());
    HexStyles {
        null_char: comp.compute("binary_null_char", &null),
        printable: comp.compute("binary_printable", &null),
        whitespace: comp.compute("binary_whitespace", &null),
        ascii_other: comp.compute("binary_ascii_other", &null),
        non_ascii: comp.compute("binary_non_ascii", &null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_with_cwd_preserves_ndots_literally() {
        #[cfg(windows)]
        let cwd_str = r"C:\Users\test\work";
        #[cfg(not(windows))]
        let cwd_str = "/tmp/test/work";

        let cwd = NuPathBuf::try_from(cwd_str).unwrap();
        let joined = join_with_cwd(Path::new("..."), Some(&cwd));
        assert_eq!(&*joined, cwd.as_std_path().join("..."));
    }

    #[test]
    fn lookup_cached_validates_type_column_and_rejects_mismatches() {
        let dir_meta = PackedPathMeta {
            file_type: PathFileType::Dir,
            mode: 0o040755,
            has_multiple_links: false,
        };
        let file_meta = PackedPathMeta {
            file_type: PathFileType::File,
            mode: 0o100644,
            has_multiple_links: false,
        };
        let other_meta = PackedPathMeta {
            file_type: PathFileType::Other,
            mode: 0,
            has_multiple_links: false,
        };

        let cache = PathMetadataCache::new(std::path::PathBuf::from("/tmp/work"), true, true);
        cache.insert("subdir", dir_meta, Path::new("subdir"));
        cache.insert("code.rs", file_meta, Path::new("code.rs"));
        cache.insert("mystery", other_meta, Path::new("mystery"));
        cache.insert(r"hooks\u{1b}E", file_meta, Path::new("hooks"));
        cache.insert("bad\u{FFFD}name", file_meta, Path::new("bad"));

        let renderer = PathColumnRenderer {
            path_columns: vec!["name".to_string()],
            path_metadata_cache: cache,
            use_cache: true,
            cwd: None,
            icons: false,
            ansi: None,
            icon_dir_buf: String::new(),
        };

        // Matching string type hits cache.
        assert_eq!(
            renderer.lookup_cached("subdir", Some(&Value::test_string("dir"))),
            Some(dir_meta)
        );
        // ANSI-highlighted matching type (`ls | find dir | table`) still hits cache.
        assert_eq!(
            renderer.lookup_cached("subdir", Some(&Value::test_string("\x1b[31mdir\x1b[0m"))),
            Some(dir_meta)
        );
        // Missing type column (`ls | select name | table`) still hits cache.
        assert_eq!(renderer.lookup_cached("subdir", None), Some(dir_meta));

        // Mismatched string type (`type: "file"` on cached `Dir`) returns None -> disk fallback.
        assert_eq!(
            renderer.lookup_cached("subdir", Some(&Value::test_string("file"))),
            None
        );
        // Non-string type (`upsert type 123`) returns None -> disk fallback.
        assert_eq!(
            renderer.lookup_cached("subdir", Some(&Value::test_int(123))),
            None
        );
        // `PathFileType::Other` has no expected type string -> returns None -> disk fallback.
        assert_eq!(
            renderer.lookup_cached("mystery", Some(&Value::test_string("unknown"))),
            None
        );
        // Cache keys are raw names, so this is a literal backslash, not a display escape.
        assert_eq!(
            renderer.lookup_cached(r"hooks\u{1b}E", Some(&Value::test_string("file"))),
            Some(file_meta)
        );
        // Lossy UTF-8 names are still bypassed.
        assert_eq!(
            renderer.lookup_cached("bad\u{FFFD}name", Some(&Value::test_string("file"))),
            None
        );

        // `ls -m` (`check_type_column == false`) accepts MIME types without rejecting cache hit.
        let mime_cache = PathMetadataCache::new(std::path::PathBuf::from("/tmp/work"), false, true);
        mime_cache.insert("code.rs", file_meta, Path::new("code.rs"));
        let mime_renderer = PathColumnRenderer {
            path_columns: vec!["name".to_string()],
            path_metadata_cache: mime_cache,
            use_cache: true,
            cwd: None,
            icons: false,
            ansi: None,
            icon_dir_buf: String::new(),
        };
        assert_eq!(
            mime_renderer.lookup_cached("code.rs", Some(&Value::test_string("text/x-rust"))),
            Some(file_meta)
        );

        // Disabled cache always returns None.
        let disabled_renderer = PathColumnRenderer {
            use_cache: false,
            ..mime_renderer
        };
        assert_eq!(
            disabled_renderer.lookup_cached("code.rs", Some(&Value::test_string("file"))),
            None
        );
    }

    #[test]
    fn path_column_renderer_disables_cache_on_cwd_mismatch() {
        #[cfg(windows)]
        let (dir_a, dir_b) = (
            NuPathBuf::try_from(r"C:\tmp\dir_a").unwrap(),
            NuPathBuf::try_from(r"C:\tmp\dir_b").unwrap(),
        );
        #[cfg(not(windows))]
        let (dir_a, dir_b) = (
            NuPathBuf::try_from("/tmp/dir_a").unwrap(),
            NuPathBuf::try_from("/tmp/dir_b").unwrap(),
        );

        let dir_meta = PackedPathMeta {
            file_type: PathFileType::Dir,
            mode: 0o040755,
            has_multiple_links: false,
        };
        let cache = PathMetadataCache::new(dir_a.as_std_path().to_path_buf(), true, true);
        cache.insert("item.rs", dir_meta, Path::new("item.rs"));

        let engine_state = EngineState::new();
        let mut stack = Stack::new();
        let config = Config::default();

        let matching = PathColumnRenderer::new(
            vec!["name".into()],
            cache.clone(),
            &config,
            &engine_state,
            &mut stack,
            Some(dir_a),
            true,
            false,
        )
        .unwrap()
        .expect("matching cwd should build renderer");
        assert!(matching.use_cache);
        assert_eq!(matching.lookup_cached("item.rs", None), Some(dir_meta));

        let mismatched = PathColumnRenderer::new(
            vec!["name".into()],
            cache.clone(),
            &config,
            &engine_state,
            &mut stack,
            Some(dir_b),
            true,
            false,
        )
        .unwrap()
        .expect("mismatched cwd should build renderer");
        assert!(!mismatched.use_cache);
        assert_eq!(mismatched.lookup_cached("item.rs", None), None);

        let no_cwd = PathColumnRenderer::new(
            vec!["name".into()],
            cache,
            &config,
            &engine_state,
            &mut stack,
            None,
            true,
            false,
        )
        .unwrap()
        .expect("missing cwd should build renderer");
        assert!(!no_cwd.use_cache);
        assert_eq!(no_cwd.lookup_cached("item.rs", None), None);
    }
}
