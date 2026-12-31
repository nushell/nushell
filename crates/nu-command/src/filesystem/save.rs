use crate::formats::{
    is_dotenv_file, preserve_toml_document, read_toml_source_from_metadata, remove_null_fields,
};
use crate::progress_bar;
use nu_engine::{command_prelude::*, eval_ir_call};
use nu_path::{expand_path_with, is_windows_device_path};
use nu_protocol::{
    ByteStreamSource, DataSource, DeclId, OutDest, PipelineMetadata, Signals,
    byte_stream::copy_with_signals,
    engine::{JobOutput, JobOutputWriter},
    ir,
    process::ChildPipe,
    shell_error::generic::GenericError,
    shell_error::{bridge::ShellErrorBridge, io::IoError},
};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread,
    time::Duration,
};

use nu_utils::time::Instant;

#[derive(Clone)]
pub struct Save;

impl Command for Save {
    fn name(&self) -> &str {
        "save"
    }

    fn description(&self) -> &str {
        "Save a file."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "write",
            "write_file",
            "append",
            "redirection",
            "file",
            "io",
            ">",
            ">>",
        ]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("save")
            .input_output_types(vec![(Type::Any, Type::Nothing)])
            .required("filename", SyntaxShape::Filepath, "The filename to use.")
            .named(
                "stderr",
                SyntaxShape::Filepath,
                "The filename used to save stderr, only works with `-r` flag.",
                Some('e'),
            )
            .switch("raw", "Save file as raw binary.", Some('r'))
            .switch("append", "Append input to the end of the file.", Some('a'))
            .switch(
                "force",
                "Overwrite the destination, creating missing parent directories.",
                Some('f'),
            )
            .switch("progress", "Enable progress bar.", Some('p'))
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let raw = call.has_flag(engine_state, stack, "raw")?;
        let append = call.has_flag(engine_state, stack, "append")?;
        let force = call.has_flag(engine_state, stack, "force")?;
        let progress = call.has_flag(engine_state, stack, "progress")?
            && !engine_state.is_editor_owned_output()
            && !stack.is_stderr_suppressed();

        let span = call.head;
        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();

        let path = call
            .req::<Spanned<PathBuf>>(engine_state, stack, 0)?
            .map(|p| expand_path_with(p, &cwd, true));

        let stderr_path = call
            .get_flag::<Spanned<PathBuf>>(engine_state, stack, "stderr")?
            .map(|arg| arg.map(|p| expand_path_with(p, cwd, true)));

        let suppress_stderr = stack.is_stderr_suppressed();
        let job_output = engine_state
            .routes_output_to_job_output()
            .then(|| Arc::clone(&engine_state.job_output));
        let from_io_error = IoError::factory(span, path.item.as_path());
        let save_byte_stream = |stream, metadata| {
            stream_byte_stream_to_file(
                stream,
                ByteStreamSaveContext {
                    metadata,
                    path: &path,
                    stderr_path: stderr_path.as_ref(),
                    engine_state,
                    suppress_stderr,
                    job_output: job_output.clone(),
                    append,
                    force,
                    span,
                    progress,
                },
            )
        };

        match input {
            PipelineData::ByteStream(stream, metadata) => {
                save_byte_stream(stream, metadata.as_ref())
            }
            PipelineData::ListStream(ls, pipeline_metadata)
                if raw || prepare_path(&path, append, force)?.0.extension().is_none() =>
            {
                check_saving_to_source_file(
                    pipeline_metadata.as_ref(),
                    &path,
                    stderr_path.as_ref(),
                )?;

                // As a byte stream, all of it is read before the source gets emptied.
                if is_other_name_of_source(pipeline_metadata.as_ref(), &path.item) {
                    let lines = ls.into_iter().map(move |val| {
                        let mut line = value_to_bytes(val, span)?;
                        line.push(b'\n');
                        Ok(line)
                    });
                    let signals = engine_state.signals().clone();
                    let stream =
                        ByteStream::from_result_iter(lines, span, signals, ByteStreamType::Unknown);
                    return save_byte_stream(stream, pipeline_metadata.as_ref());
                }

                let (mut file, _) = get_files(
                    engine_state,
                    &path,
                    stderr_path.as_ref(),
                    append,
                    force,
                    true,
                )?;
                for val in ls {
                    file.write_all(&value_to_bytes(val, span)?)
                        .map_err(&from_io_error)?;
                    file.write_all("\n".as_bytes()).map_err(&from_io_error)?;
                }
                file.flush().map_err(&from_io_error)?;

                Ok(PipelineData::empty())
            }
            input => {
                // It's not necessary to check if we are saving to the same file if this is a
                // collected value, and not a stream
                if !matches!(input, PipelineData::Value(..) | PipelineData::Empty) {
                    check_saving_to_source_file(input.metadata_ref(), &path, stderr_path.as_ref())?;
                }

                if let Some(bytes) =
                    preserve_toml_output(engine_state, &input, &path.item, raw, append, span)?
                {
                    let (mut file, _) = get_files(
                        engine_state,
                        &path,
                        stderr_path.as_ref(),
                        append,
                        force,
                        true,
                    )?;

                    file.write_all(&bytes).map_err(&from_io_error)?;
                    file.flush().map_err(&from_io_error)?;

                    return Ok(PipelineData::empty());
                }

                // Try to convert the input pipeline into another type if we know the extension
                let converter = find_converter(engine_state, &input, &path.item, raw);
                let converted = match converter {
                    None => input,
                    Some(decl_id) => {
                        convert_to_extension(engine_state, decl_id, stack, input, span, path.span)?
                    }
                };

                // Save custom value however they implement saving
                if let PipelineData::Value(v @ Value::Custom { .. }, ..) = converted {
                    let val_span = v.span();
                    let val = v.into_custom_value()?;
                    return val
                        .save(path.as_deref(), val_span, span)
                        .map(|()| PipelineData::empty());
                }

                // If convert_to_extension returned a ByteStream (e.g., from `to csv`), stream it directly
                // instead of collecting into memory with into_value()
                if let PipelineData::ByteStream(stream, metadata) = converted {
                    return save_byte_stream(stream, metadata.as_ref());
                }

                let bytes = value_to_bytes(converted.into_value(span)?, span)?;

                // Only open file after successful conversion
                let (mut file, _) = get_files(
                    engine_state,
                    &path,
                    stderr_path.as_ref(),
                    append,
                    force,
                    true,
                )?;

                file.write_all(&bytes).map_err(&from_io_error)?;
                file.flush().map_err(&from_io_error)?;

                Ok(PipelineData::empty())
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Save a string to foo.txt in the current directory.",
                example: "'save me' | save foo.txt",
                result: None,
            },
            Example {
                description: "Append a string to the end of foo.txt.",
                example: "'append me' | save --append foo.txt",
                result: None,
            },
            Example {
                description: "Save a record to foo.json in the current directory.",
                example: "{ a: 1, b: 2 } | save foo.json",
                result: None,
            },
            Example {
                description: "Save a running program's stderr to foo.txt.",
                example: "do -i {} | save foo.txt --stderr foo.txt",
                result: None,
            },
            Example {
                description: "Save a running program's stderr to separate file.",
                example: "do -i {} | save foo.txt --stderr bar.txt",
                result: None,
            },
            Example {
                description: "Show the extensions for which the `save` command will automatically serialize.",
                example: r#"scope commands
    | where name starts-with "to "
    | insert extension { get name | str replace -r "^to " "" | $"*.($in)" }
    | select extension name
    | rename extension command
"#,
                result: None,
            },
        ]
    }

    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeSeparate), Some(OutDest::PipeSeparate))
    }
}

fn saving_to_source_file_error(dest: &Spanned<PathBuf>) -> ShellError {
    ShellError::Generic(
        GenericError::new(
            "pipeline input and output are the same file",
            format!(
                "can't save output to '{}' while it's being read",
                dest.item.display()
            ),
            dest.span,
        )
        .with_help(
            "insert a `collect` command in the pipeline before `save` (see `help collect`).",
        ),
    )
}

/// Whether both paths lead to the same file, for example through a link.
fn is_same_file(left: &Path, right: &Path) -> bool {
    left == right
        || left.is_file()
            && right.is_file()
            && same_file::is_same_file(left, right).unwrap_or(false)
}

/// Whether `dest` is another name for the file that the input comes from.
fn is_other_name_of_source(metadata: Option<&PipelineMetadata>, dest: &Path) -> bool {
    matches!(
        metadata.map(|meta| &meta.data_source),
        Some(DataSource::FilePath(source)) if dest != source && is_same_file(dest, source)
    )
}

fn check_saving_to_source_file(
    metadata: Option<&PipelineMetadata>,
    dest: &Spanned<PathBuf>,
    stderr_dest: Option<&Spanned<PathBuf>>,
) -> Result<(), ShellError> {
    let Some(DataSource::FilePath(source)) = metadata.map(|meta| &meta.data_source) else {
        return Ok(());
    };

    if &dest.item == source {
        return Err(saving_to_source_file_error(dest));
    }

    if let Some(dest) = stderr_dest
        && is_same_file(&dest.item, source)
    {
        return Err(saving_to_source_file_error(dest));
    }

    Ok(())
}

fn preserve_toml_output(
    engine_state: &EngineState,
    input: &PipelineData,
    path: &Path,
    raw: bool,
    append: bool,
    span: Span,
) -> Result<Option<Vec<u8>>, ShellError> {
    if raw
        || append
        || path
            .extension()
            .is_none_or(|extension| extension.to_string_lossy() != "toml")
    {
        return Ok(None);
    }

    let PipelineData::Value(value, metadata) = input else {
        return Ok(None);
    };
    let Some(original_source) = read_toml_source_from_metadata(metadata.as_ref()) else {
        return Ok(None);
    };

    match value {
        Value::Record { .. } => {
            let mut value = value.clone();
            remove_null_fields(&mut value)?;
            preserve_toml_document(engine_state, &value, &original_source, span)
                .map(|document| Some(document.into_bytes()))
        }
        _ => Ok(None),
    }
}

/// Find the `to` command that converts the input for the file: `to {ext}` for its extension,
/// in any case as with `open`, or `to dotenv` for a record saved to a file named like `.env` or
/// `.env.local` whose extension has no `to` command.
fn find_converter(
    engine_state: &EngineState,
    input: &PipelineData,
    path: &Path,
    raw: bool,
) -> Option<DeclId> {
    match (raw, input) {
        (true, _)
        | (_, PipelineData::ByteStream(..))
        | (_, PipelineData::Value(Value::String { .. } | Value::Binary { .. }, ..)) => None,
        _ => {
            let find = |ext: &str| engine_state.find_decl(format!("to {ext}").as_bytes(), &[]);
            let ext = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase());
            // `to file` makes a temporary file, it isn't a format for `.file`.
            ext.filter(|ext| ext != "file")
                .and_then(|ext| find(&ext))
                .or_else(|| {
                    let dotenv = matches!(input, PipelineData::Value(Value::Record { .. }, ..))
                        && path
                            .file_name()
                            .is_some_and(|name| is_dotenv_file(&name.to_string_lossy()));
                    dotenv.then(|| find("dotenv")).flatten()
                })
        }
    }
}

/// Convert given data into content of file of specified extension if
/// corresponding `to` command exists. Otherwise attempt to convert
/// data to bytes as is. `path_span` is the file argument, which an error about the converter
/// points at.
fn convert_to_extension(
    engine_state: &EngineState,
    decl_id: DeclId,
    stack: &mut Stack,
    input: PipelineData,
    span: Span,
    path_span: Span,
) -> Result<PipelineData, ShellError> {
    let decl = engine_state.get_decl(decl_id);
    if let Some(alias) = decl.as_alias() {
        let file = String::from_utf8_lossy(engine_state.get_span_contents(path_span));
        Err(crate::formats::alias_converter_error(
            engine_state,
            alias,
            "save",
            "save file",
            &format!("... | {{}} | save {file}"),
            path_span,
        ))
    } else {
        let call = ir::Call::build(decl_id, span);
        eval_ir_call(engine_state, stack, call, input)
    }
}

/// Actionable error for when `save` receives structured data (a record, table,
/// or other non-string value) but the destination has no matching
/// `to <extension>` serializer, so the value can't be written as-is.
///
/// Filenames are only hints. Mirrors how `to json`/`to toml` report
/// unserializable input: the failure is that `save` doesn't support this input
/// for this file, not a low-level string coercion, so we raise
/// [`ShellError::UnsupportedInput`] pointing at the explicit conversions rather
/// than a bare "can't convert to string".
fn cant_serialize_to_file(from_type: Type, value_span: Span, call_span: Span) -> ShellError {
    ShellError::UnsupportedInput {
        msg: format!(
            "cannot save {from_type} to this file: no `to` converter matches the file's \
             extension. Serialize it first, e.g. `... | to json | save <file>`, or save \
             the rendered table with ansi escape sequences with `... | table | save <file>`"
        ),
        input: "value originates from here".into(),
        msg_span: call_span,
        input_span: value_span,
    }
}

/// Convert [`Value::String`] [`Value::Binary`] or [`Value::List`] into [`Vec`] of bytes
///
/// Propagates [`Value::Error`] and, for structured values that can't be
/// coerced to text, returns an actionable [`cant_serialize_to_file`] error
/// pointing at `span` (the `save` invocation).
fn value_to_bytes(value: Value, span: Span) -> Result<Vec<u8>, ShellError> {
    match value {
        Value::String { val, .. } => Ok(val.into_bytes()),
        Value::Binary { val, .. } => Ok(val.into_owned()),
        Value::List { vals, .. } => {
            let val = vals
                .into_iter()
                .map(|val| {
                    let (ty, val_span) = (val.get_type(), val.span());
                    val.coerce_into_string()
                        .map(|line| line + "\n")
                        .map_err(|_| cant_serialize_to_file(ty, val_span, span))
                })
                .collect::<Result<String, ShellError>>()?;

            Ok(val.into_bytes())
        }
        // Propagate errors by explicitly matching them before the final case.
        Value::Error { error, .. } => Err(*error),
        other => {
            let (ty, val_span) = (other.get_type(), other.span());
            other
                .coerce_into_string()
                .map(String::into_bytes)
                .map_err(|_| cant_serialize_to_file(ty, val_span, span))
        }
    }
}

/// Convert string path to [`Path`] and [`Span`] and check if this path
/// can be used with given flags
fn prepare_path(
    path: &Spanned<PathBuf>,
    append: bool,
    force: bool,
) -> Result<(&Path, Span), ShellError> {
    let span = path.span;
    let path = &path.item;

    if !(force || append) && path.exists() {
        Err(ShellError::Generic(
            GenericError::new(
                "Destination file already exists",
                format!(
                    "Destination file '{}' already exists",
                    path.to_string_lossy()
                ),
                span,
            )
            .with_help("you can use -f, --force to force overwriting the destination"),
        ))
    } else {
        Ok((path, span))
    }
}

fn open_file(
    engine_state: &EngineState,
    path: &Path,
    span: Span,
    append: bool,
    truncate: bool,
) -> Result<File, ShellError> {
    let file: std::io::Result<File> = match (append, path.exists() || is_windows_device_path(path))
    {
        (true, true) => std::fs::OpenOptions::new().append(true).open(path),
        (false, true) if !truncate => std::fs::OpenOptions::new().write(true).open(path),
        _ => {
            // This is a temporary solution until `std::fs::File::create` is fixed on Windows (rust-lang/rust#134893)
            // A TOCTOU problem exists here, which may cause wrong error message to be shown
            #[cfg(target_os = "windows")]
            if path.is_dir() {
                #[allow(
                    deprecated,
                    reason = "we don't get a IsADirectory error, so we need to provide it"
                )]
                Err(std::io::ErrorKind::IsADirectory.into())
            } else {
                std::fs::File::create(path)
            }
            #[cfg(not(target_os = "windows"))]
            std::fs::File::create(path)
        }
    };

    match file {
        Ok(file) => Ok(file),
        Err(err) => {
            // In caase of NotFound, search for the missing parent directory.
            // This also presents a TOCTOU (or TOUTOC, technically?)
            if err.kind() == std::io::ErrorKind::NotFound
                && let Some(missing_component) =
                    path.ancestors().skip(1).filter(|dir| !dir.exists()).last()
            {
                // By looking at the postfix to remove, rather than the prefix
                // to keep, we are able to handle relative paths too.
                let components_to_remove = path
                    .strip_prefix(missing_component)
                    .expect("Stripping ancestor from a path should never fail")
                    .as_os_str()
                    .as_encoded_bytes();

                return Err(ShellError::Io(IoError::new(
                    ErrorKind::DirectoryNotFound,
                    engine_state
                        .span_match_postfix(span, components_to_remove)
                        .map(|(pre, _post)| pre)
                        .unwrap_or(span),
                    PathBuf::from(missing_component),
                )));
            }

            Err(ShellError::Io(IoError::new(err, span, PathBuf::from(path))))
        }
    }
}

/// Get output file and optional stderr file
fn get_files(
    engine_state: &EngineState,
    path: &Spanned<PathBuf>,
    stderr_path: Option<&Spanned<PathBuf>>,
    append: bool,
    force: bool,
    truncate: bool,
) -> Result<(File, Option<File>), ShellError> {
    // First check both paths
    let (path, path_span) = prepare_path(path, append, force)?;
    let stderr_path_and_span = stderr_path
        .as_ref()
        .map(|stderr_path| prepare_path(stderr_path, append, force))
        .transpose()?;

    // Reject the same destination before opening either file, so an existing
    // file is not truncated by open_file before the error is reported.
    if let Some((stderr_path, stderr_path_span)) = &stderr_path_and_span
        && path == *stderr_path
    {
        return Err(ShellError::Generic(
            GenericError::new(
                "input and stderr input to same file",
                "can't save both input and stderr input to the same file",
                *stderr_path_span,
            )
            .with_help("you should use `o+e> file` instead"),
        ));
    }

    // With --force, create missing parent directories for both destinations
    if force {
        let mut destinations = vec![(path, path_span)];
        if let Some((stderr_path, stderr_path_span)) = &stderr_path_and_span {
            destinations.push((stderr_path, *stderr_path_span));
        }
        for (destination, span) in destinations {
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| ShellError::Io(IoError::new(err, span, parent.to_path_buf())))?;
            }
        }
    }

    // Only if both files can be used open and possibly truncate them
    let file = open_file(engine_state, path, path_span, append, truncate)?;

    let stderr_file = stderr_path_and_span
        .map(|(stderr_path, stderr_path_span)| {
            open_file(engine_state, stderr_path, stderr_path_span, append, true)
        })
        .transpose()?;

    Ok((file, stderr_file))
}

fn write_or_consume_stderr(
    stderr: ChildPipe,
    file: Option<File>,
    suppress_stderr: bool,
    job_output: Option<Arc<JobOutput>>,
    span: Span,
    signals: &Signals,
    progress: bool,
) -> Result<(), ShellError> {
    if let Some(file) = file {
        match stderr {
            ChildPipe::Pipe(pipe) => stream_to_file(pipe, None, signals, file, span, progress),
            ChildPipe::Tee(tee) => stream_to_file(tee, None, signals, file, span, progress),
        }?
    } else {
        fn copy_child_pipe(stderr: ChildPipe, dest: &mut impl Write) -> io::Result<u64> {
            match stderr {
                ChildPipe::Pipe(mut pipe) => io::copy(&mut pipe, dest),
                ChildPipe::Tee(mut tee) => io::copy(&mut tee, dest),
            }
        }

        // Preserve existing `save` semantics (`parent_redirection_doesnt_affect_save`):
        // only suppressed stacks (`Stack::suppress_output`, e.g. detached completion/hinter
        // stacks) discard child stderr; all other destinations (including `job spawn`'s
        // `Pipe(OutDest::Null)` return-value drain) write to stderr routed through
        // `JobOutputWriter`.
        if suppress_stderr {
            copy_child_pipe(stderr, &mut io::sink())
        } else {
            let mut writer =
                JobOutputWriter::new(job_output.as_deref(), io::stderr(), |s| s.is_terminal());
            copy_child_pipe(stderr, &mut writer)
        }
        .map_err(|err| ShellErrorBridge::unpack(err, span))?;
    }
    Ok(())
}

struct ByteStreamSaveContext<'a> {
    metadata: Option<&'a PipelineMetadata>,
    path: &'a Spanned<PathBuf>,
    stderr_path: Option<&'a Spanned<PathBuf>>,
    engine_state: &'a EngineState,
    suppress_stderr: bool,
    job_output: Option<Arc<JobOutput>>,
    append: bool,
    force: bool,
    span: Span,
    progress: bool,
}

fn stream_byte_stream_to_file(
    stream: ByteStream,
    context: ByteStreamSaveContext<'_>,
) -> Result<PipelineData, ShellError> {
    let from_io_error = IoError::factory(context.span, context.path.item.as_path());
    let span = context.span;
    let progress = context.progress;

    check_saving_to_source_file(context.metadata, context.path, context.stderr_path)?;

    let is_source = is_other_name_of_source(context.metadata, &context.path.item);
    let (file, stderr_file) = get_files(
        context.engine_state,
        context.path,
        context.stderr_path,
        context.append,
        context.force,
        !is_source,
    )?;

    if is_source {
        let bytes = stream.into_bytes()?;
        // Ctrl-C ends the input early, so the output can be incomplete.
        context.engine_state.signals().check(&span)?;
        // All of the output is there, so the source can be emptied now.
        if !context.append {
            file.set_len(0).map_err(&from_io_error)?;
        }
        let size = Some(bytes.len() as u64);
        // From here on Ctrl-C would only cut the file short.
        let signals = Signals::empty();
        stream_to_file(bytes.as_slice(), size, &signals, file, span, progress)?;
        return Ok(PipelineData::empty());
    }

    let size = stream.known_size();
    let signals = context.engine_state.signals();

    match stream.into_source() {
        ByteStreamSource::Read(read) => {
            // A command's output often comes a little at a time, like a row per chunk from
            // `to csv`, so the file is written on a thread that joins the chunks waiting for it.
            let mut writer = WriterThread::new(file).map_err(&from_io_error)?;
            let saved = stream_to_file(read, size, signals, &mut writer, span, progress);
            let written = writer.finish();
            saved?;
            written.map_err(&from_io_error)?;
        }
        ByteStreamSource::File(source) => {
            stream_to_file(source, size, signals, file, span, progress)?;
        }
        #[cfg(feature = "os")]
        ByteStreamSource::Child(mut child) => {
            let suppress_stderr = context.suppress_stderr;
            let job_output = context.job_output;
            match (child.stdout.take(), child.stderr.take()) {
                (Some(stdout), stderr) => {
                    let handler = stderr
                        .map(|stderr| {
                            let signals = signals.clone();
                            thread::Builder::new()
                                .name("stderr saver".into())
                                .spawn(move || {
                                    write_or_consume_stderr(
                                        stderr,
                                        stderr_file,
                                        suppress_stderr,
                                        job_output,
                                        span,
                                        &signals,
                                        progress,
                                    )
                                })
                        })
                        .transpose()
                        .map_err(&from_io_error)?;

                    let res = match stdout {
                        ChildPipe::Pipe(pipe) => {
                            stream_to_file(pipe, None, signals, file, span, progress)
                        }
                        ChildPipe::Tee(tee) => {
                            stream_to_file(tee, None, signals, file, span, progress)
                        }
                    };
                    if let Some(h) = handler {
                        h.join().map_err(|err| ShellError::ExternalCommand {
                            label: "Fail to receive external commands stderr message".to_string(),
                            help: format!("{err:?}"),
                            span,
                        })??;
                    }
                    res?;
                }
                (None, Some(stderr)) => {
                    write_or_consume_stderr(
                        stderr,
                        stderr_file,
                        suppress_stderr,
                        job_output,
                        span,
                        signals,
                        progress,
                    )?;
                }
                (None, None) => {}
            };

            child.wait()?;
        }
    }

    Ok(PipelineData::empty())
}

/// How many chunks can wait for a [`WriterThread`] before the reading waits for it.
const WAITING_CHUNKS: usize = 256;

/// A file written on a thread of its own. When a write finishes, the thread joins every chunk that
/// is waiting into the next write. A source that makes small chunks faster than they can be
/// written, like `to csv` with a row per chunk, then takes far fewer writes, while a slow source's
/// chunks still reach the file as soon as they're read. A `BufWriter` would hold them back instead
/// (#9377). The source is still read on the calling thread, since reading it can run the closures
/// of the commands before `save`.
struct WriterThread {
    chunks: Option<SyncSender<Vec<u8>>>,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}

impl WriterThread {
    fn new(mut file: File) -> io::Result<Self> {
        let (chunks, waiting) = mpsc::sync_channel::<Vec<u8>>(WAITING_CHUNKS);
        let thread = thread::Builder::new()
            .name("save writer".into())
            .spawn(move || {
                let mut joined = Vec::new();
                while let Ok(chunk) = waiting.recv() {
                    joined.clear();
                    joined.extend_from_slice(&chunk);
                    for chunk in waiting.try_iter() {
                        joined.extend_from_slice(&chunk);
                    }
                    file.write_all(&joined)?;
                }
                file.flush()
            })?;
        Ok(Self {
            chunks: Some(chunks),
            thread: Some(thread),
        })
    }

    /// Waits for every chunk to be written, and returns the error that stopped the writing, if any.
    fn finish(mut self) -> io::Result<()> {
        self.join()
    }

    /// Drops the sender, waits for the thread to write what's waiting, and returns its write
    /// error, or an error if it panicked. Once the thread has been joined, this returns `Ok`.
    fn join(&mut self) -> io::Result<()> {
        // Without a sender, the thread's loop ends once it has written what's waiting.
        self.chunks = None;
        match self.thread.take().map(thread::JoinHandle::join) {
            None | Some(Ok(Ok(()))) => Ok(()),
            Some(Ok(Err(err))) => Err(err),
            Some(Err(_)) => Err(io::Error::other("the thread writing the file panicked")),
        }
    }
}

impl Write for WriterThread {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let sent = match &self.chunks {
            Some(chunks) => chunks.send(buf.to_vec()).is_ok(),
            None => false,
        };
        if sent {
            return Ok(buf.len());
        }
        // The thread only stops taking chunks when a write fails, so give its error.
        self.join()?;
        Err(io::Error::other("the thread writing the file stopped"))
    }

    /// Chunks are written as soon as the thread gets to them, so there's nothing to flush here.
    /// [`finish`](Self::finish) waits for them.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for WriterThread {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

fn stream_to_file(
    source: impl Read,
    known_size: Option<u64>,
    signals: &Signals,
    mut file: impl Write,
    span: Span,
    progress: bool,
) -> Result<(), ShellError> {
    // TODO: maybe we can get a path in here
    let from_io_error = IoError::factory(span, None);

    // https://github.com/nushell/nushell/pull/9377 contains the reason for not using `BufWriter`
    if progress {
        let mut bytes_processed = 0;

        let mut bar = progress_bar::NuProgressBar::new(known_size);

        let mut last_update = Instant::now();

        let mut reader = BufReader::new(source);

        let res = loop {
            if let Err(err) = signals.check(&span) {
                bar.abandoned_msg("# Cancelled #");
                return Err(err);
            }

            match reader.fill_buf() {
                Ok(&[]) => break Ok(()),
                Ok(buf) => {
                    file.write_all(buf).map_err(&from_io_error)?;
                    let len = buf.len();
                    reader.consume(len);
                    bytes_processed += len as u64;
                    if last_update.elapsed() >= Duration::from_millis(75) {
                        bar.update_bar(bytes_processed);
                        last_update = Instant::now();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        };

        // If the process failed, stop the progress bar with an error message.
        if let Err(err) = res {
            let _ = file.flush();
            bar.abandoned_msg("# Error while saving #");
            Err(ShellErrorBridge::unpack(err, span))
        } else {
            file.flush().map_err(&from_io_error)?;
            Ok(())
        }
    } else {
        copy_with_signals(source, file, span, signals)?;
        Ok(())
    }
}
