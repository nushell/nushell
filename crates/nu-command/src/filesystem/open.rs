use nu_engine::{command_prelude::*, eval_ir_call};
use nu_path::is_windows_device_path;
use nu_protocol::{
    DataSource, NuGlob, PipelineMetadata, Reader, ir,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

#[cfg(feature = "sqlite")]
use crate::database::SQLiteDatabase;
use crate::formats::is_dotenv_file;

use super::follow::FollowReader;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[derive(Clone)]
pub struct Open;

impl Command for Open {
    fn name(&self) -> &str {
        "open"
    }

    fn description(&self) -> &str {
        "Load a file into a cell, converting to table if possible (avoid by appending '--raw')."
    }

    fn extra_description(&self) -> &str {
        "Define a top-level command like `from filename nix.conf` to match an exact file name, including case, before checking extensions. When SQLite support is enabled, `open` recognizes SQLite databases before checking any converter. A `from xyz` command handles files with the extension `.xyz`. Files named like `.env`, `.env.local` or `prod.env` are parsed with `from dotenv` when they hold text."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "load",
            "read",
            "load_file",
            "read_file",
            "cat",
            "tail",
            "get-content",
        ]
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::ReportedFiles
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("open")
            .input_output_types(vec![
                (Type::Nothing, Type::Any),
                (Type::String, Type::Any),
                // FIXME Type::Any input added to disable pipeline input type checking, as run-time checks can raise undesirable type errors
                // which aren't caught by the parser. see https://github.com/nushell/nushell/pull/14922 for more details
                (Type::Any, Type::Any),
            ])
            .param(
                PositionalArg::new(
                    "files",
                    SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                )
                .desc("The file(s) to open.")
                .completion(Completion::path(PathArg::Existing))
                .rest(),
            )
            .switch("raw", "Open file as raw binary.", Some('r'))
            .switch(
                "follow",
                "Keep waiting for new data at the end of the file, like `tail -F`. Implies `--raw`.",
                Some('f'),
            )
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let follow = call.has_flag(engine_state, stack, "follow")?;
        let raw = follow || call.has_flag(engine_state, stack, "raw")?;
        let call_span = call.head;
        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let mut paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;

        if paths.is_empty() && !call.has_positional_args(stack, 0) {
            // try to use path from pipeline input if there were no positional or spread args
            let (filename, span) = match input {
                PipelineData::Value(val, ..) => {
                    let span = val.span();
                    (val.coerce_into_string()?, span)
                }
                _ => {
                    return Err(ShellError::MissingParameter {
                        param_name: "needs filename".to_string(),
                        span: call.head,
                    });
                }
            };

            paths.push(Spanned {
                item: NuGlob::Expand(filename),
                span,
            });
        }

        let mut output = vec![];

        for path in paths {
            super::util::record_pattern_read(engine_state, &cwd, path.item.as_ref());

            let arg_span = path.span;
            // let path_no_whitespace = &path.item.trim_end_matches(|x| matches!(x, '\x09'..='\x0d'));

            let raw_path = path.item.to_string();
            let matches: Box<dyn Iterator<Item = Result<PathBuf, ShellError>> + Send> =
                if is_windows_device_or_pipe_path(Path::new(&raw_path)) {
                    Box::new(std::iter::once(Ok(PathBuf::from(&raw_path))))
                } else {
                    nu_engine::glob_from(
                        &path,
                        &cwd,
                        call_span,
                        None,
                        engine_state.signals().clone(),
                    )
                    .map_err(|err| match err {
                        ShellError::Io(mut err) => {
                            err.kind = err.kind.not_found_as(NotFound::File);
                            err.span = arg_span;
                            err.into()
                        }
                        _ => err,
                    })?
                    .1
                };
            let mut found = false;
            for path in matches {
                let path = path?;
                found = true;
                let path = Path::new(&path);
                engine_state.record_file_read(path);

                if permission_denied(path) {
                    let err = IoError::new(
                        shell_error::io::ErrorKind::from_std(std::io::ErrorKind::PermissionDenied),
                        arg_span,
                        PathBuf::from(path),
                    );

                    #[cfg(unix)]
                    let err = {
                        let mut err = err;
                        err.additional_context = Some(
                            match path.metadata() {
                                Ok(md) => format!(
                                    "The permissions of {:o} does not allow access for this user",
                                    md.permissions().mode() & 0o0777
                                ),
                                Err(e) => e.to_string(),
                            }
                            .into(),
                        );
                        err
                    };

                    return Err(err.into());
                } else {
                    if !is_windows_device_or_pipe_path(path) && path.is_dir() {
                        // At least under windows this check ensures that we don't get a
                        // permission denied error on directories
                        return Err(ShellError::Io(IoError::new(
                            #[allow(
                                deprecated,
                                reason = "we don't have a IsADirectory variant here, so we provide one"
                            )]
                            shell_error::io::ErrorKind::from_std(std::io::ErrorKind::IsADirectory),
                            arg_span,
                            PathBuf::from(path),
                        )));
                    }

                    let file = std::fs::File::open(path)
                        .map_err(|err| IoError::new(err, arg_span, PathBuf::from(path)))?;

                    if follow {
                        if !output.is_empty() {
                            return Err(ShellError::Generic(GenericError::new(
                                "Can only follow one file",
                                "more than one file",
                                arg_span,
                            )));
                        }
                        output.push(follow_file(file, cwd.join(path), call_span, engine_state)?);
                        continue;
                    }

                    #[cfg(feature = "sqlite")]
                    if !raw
                        && let Some(db) = SQLiteDatabase::try_from_file(
                            &file,
                            path,
                            arg_span,
                            engine_state.signals().clone(),
                        )?
                    {
                        return Ok(db.into_value(call.head).into_pipeline_data());
                    }

                    // No content_type by default - Is added later if no converter is found
                    let metadata = Some(PipelineMetadata {
                        data_source: DataSource::FilePath(path.to_path_buf()),
                        ..Default::default()
                    });
                    let stream = ByteStream::file(file, call_span, engine_state.signals().clone());

                    let exts_opt: Option<Vec<String>> = if raw {
                        None
                    } else {
                        let filename = path.file_name().unwrap_or(std::ffi::OsStr::new(path));
                        let path_str = filename.to_string_lossy().to_lowercase();
                        let mut exts = extract_extensions(path_str.as_str());
                        // Reserve `from filename ...` for exact names, even if a compound
                        // extension happens to start with "filename ".
                        exts.retain(|ext| !ext.starts_with("filename "));
                        if let Some(name) = filename.to_str() {
                            exts.insert(0, format!("filename {name}"));
                        }
                        // `.env` has no extension, and `.env.local`'s doesn't name a format.
                        if is_dotenv_file(&path_str) {
                            exts.push("dotenv".into());
                        }
                        Some(exts)
                    };

                    let mut converter = exts_opt.and_then(|exts| {
                        exts.iter().find_map(|ext| {
                            engine_state
                                .find_decl(format!("from {ext}").as_bytes(), &[])
                                .map(|id| (id, ext.to_string()))
                        })
                    });

                    // `from dotenv` is picked by the file's name alone, so a file named like
                    // `.env.gpg` that isn't text opens as raw data.
                    // Read the open file, since a pipe can't be read a second time.
                    let stream = if converter.as_ref().is_some_and(|(_, ext)| ext == "dotenv") {
                        match String::from_utf8(stream.into_bytes()?) {
                            Ok(text) => Value::string(text, call_span)
                                .into_pipeline_data_with_metadata(metadata),
                            Err(err) => {
                                converter = None;
                                let stream = ByteStream::read(
                                    Cursor::new(err.into_bytes()),
                                    call_span,
                                    engine_state.signals().clone(),
                                    ByteStreamType::Unknown,
                                );
                                PipelineData::byte_stream(stream, metadata)
                            }
                        }
                    } else {
                        PipelineData::byte_stream(stream, metadata)
                    };

                    match converter {
                        Some((converter_id, ext)) => {
                            // `open` runs the `from <ext>` converter by looking it up by name,
                            // but an alias can't be run on its own. Rather than failing with an
                            // internal error, point the user at a custom command, which `open`
                            // can run (#18725).
                            if let Some(alias) = engine_state.get_decl(converter_id).as_alias() {
                                let file = String::from_utf8_lossy(
                                    engine_state.get_span_contents(arg_span),
                                );
                                return Err(crate::formats::alias_converter_error(
                                    engine_state,
                                    alias,
                                    "open",
                                    "open file",
                                    &format!("open --raw {file} | {{}}"),
                                    arg_span,
                                ));
                            }

                            let open_call = ir::Call::build(converter_id, call_span);
                            let command_output =
                                eval_ir_call(engine_state, stack, open_call, stream);
                            output.push(command_output.map_err(|inner| {
                                ShellError::Generic(
                                    GenericError::new(
                                        format!("Error while parsing as {ext}"),
                                        format!(
                                            "Could not parse '{}' with `from {}`",
                                            path.display(),
                                            ext
                                        ),
                                        arg_span,
                                    )
                                    .with_help(format!(
                                        "Check out `help from {}` or `help from` for more options or open raw data with `open --raw '{}'`",
                                        ext,
                                        path.display()
                                    ))
                                    .with_inner([inner]),
                                )
                            })?);
                        }
                        None => {
                            // If no converter was found, add content-type metadata
                            let content_type = path
                                .extension()
                                .map(|ext| ext.to_string_lossy().to_string())
                                .and_then(|ref s| detect_content_type(s));

                            let stream_with_content_type =
                                stream.set_metadata(Some(PipelineMetadata {
                                    data_source: DataSource::FilePath(path.to_path_buf()),
                                    content_type,
                                    ..Default::default()
                                }));
                            output.push(stream_with_content_type);
                        }
                    }
                }
            }

            // Without a pattern, a missing file is an error above already.
            if !found {
                let err = IoError::new(
                    shell_error::io::ErrorKind::FileNotFound,
                    arg_span,
                    nu_path::expand_path_with(raw_path, &cwd, path.item.is_expand()),
                );
                return Err(err.into());
            }
        }

        if output.is_empty() {
            Ok(PipelineData::empty())
        } else if output.len() == 1 {
            Ok(output.remove(0))
        } else if output
            .iter()
            .all(|pipeline| matches!(pipeline, PipelineData::ByteStream(..)))
        {
            // Chain the files into one byte stream like `cat`, as flattening a byte stream
            // would split it into read-buffer chunks (#10027).
            let mut types = output.iter().filter_map(|pipeline| match pipeline {
                PipelineData::ByteStream(stream, ..) => Some(stream.type_()),
                _ => None,
            });
            let first = types.next().unwrap_or_default();
            let type_ = if types.all(|type_| type_ == first) {
                first
            } else {
                ByteStreamType::Unknown
            };
            let streams = output
                .into_iter()
                .filter_map(|pipeline| match pipeline {
                    PipelineData::ByteStream(stream, ..) => Some(stream),
                    _ => None,
                })
                .collect();
            Ok(PipelineData::byte_stream(
                ByteStream::read(
                    ChainedReaders::new(streams),
                    call_span,
                    engine_state.signals().clone(),
                    type_,
                ),
                None,
            ))
        } else {
            Ok(output
                .into_iter()
                .flatten()
                .into_pipeline_data(call_span, engine_state.signals().clone()))
        }
    }

    fn examples(&self) -> Vec<nu_protocol::Example<'_>> {
        vec![
            Example {
                description: "Open a file, with structure (based on file extension or SQLite database header).",
                example: "open myfile.json",
                result: None,
            },
            Example {
                description: "Parse a file by its full name, without affecting other files with the same extension.",
                example: r#"def "from filename app.conf" [] { from toml }; open app.conf"#,
                result: None,
            },
            Example {
                description: "Open a file, as raw bytes.",
                example: "open myfile.json --raw",
                result: None,
            },
            Example {
                description: "Open several files as one byte stream, like `cat`.",
                example: "open --raw first.txt second.txt",
                result: None,
            },
            Example {
                description: "Watch a log file for errors.",
                example: "open --follow app.log | lines | where $it has error",
                result: None,
            },
            Example {
                description: "Open a file, using the input to get filename.",
                example: "'myfile.txt' | open",
                result: None,
            },
            Example {
                description: "Open a file, and decode it by the specified encoding.",
                example: "open myfile.txt --raw | decode utf-8",
                result: None,
            },
            Example {
                description: "Create a custom `from` parser to open newline-delimited JSON files with `open`.",
                example: r#"def "from ndjson" [] { from json -o }; open myfile.ndjson"#,
                result: None,
            },
            Example {
                description: "Show the extensions for which the `open` command will automatically parse.",
                example: r#"scope commands
    | where name starts-with "from "
    | where name not-starts-with "from filename "
    | insert extension { get name | str replace -r "^from " "" | $"*.($in)" }
    | select extension name
    | rename extension command
"#,
                result: None,
            },
        ]
    }
}

/// Stream a file and then what is added to it. Pipes and devices already wait for new data, and
/// they can't be read twice, so they are streamed as usual.
fn follow_file(
    file: std::fs::File,
    path: PathBuf,
    span: Span,
    engine_state: &EngineState,
) -> Result<PipelineData, ShellError> {
    let signals = engine_state.signals().clone();
    let io_error = |err| IoError::new(err, span, path.clone());
    let metadata = PipelineMetadata {
        data_source: DataSource::FilePath(path.clone()),
        ..Default::default()
    };
    let stream = if file.metadata().map_err(io_error)?.is_file() {
        let reader =
            FollowReader::new(file, path.clone(), signals.clone(), span).map_err(io_error)?;
        ByteStream::read(reader, span, signals, ByteStreamType::Unknown)
    } else {
        ByteStream::file(file, span, signals)
    };
    Ok(PipelineData::byte_stream(stream, metadata))
}

/// Reads several byte streams one after another, like nested [`Read::chain`] calls but without
/// nesting. Each stream's reader (and its buffer) is created only when the stream before it ends.
struct ChainedReaders {
    streams: std::vec::IntoIter<ByteStream>,
    current: Option<Reader>,
}

impl ChainedReaders {
    fn new(streams: Vec<ByteStream>) -> Self {
        Self {
            streams: streams.into_iter(),
            current: None,
        }
    }
}

impl Read for ChainedReaders {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(reader) = &mut self.current {
                let read = reader.read(buf)?;
                if read > 0 || buf.is_empty() {
                    return Ok(read);
                }
            }
            match self.streams.next() {
                Some(stream) => self.current = stream.reader(),
                None => {
                    self.current = None;
                    return Ok(0);
                }
            }
        }
    }
}

/// Returns `true` when `path` targets a Windows device path or the Windows named-pipe
/// namespace (`\\.\pipe\...`, `\\?\pipe\...`, `\\server\pipe\...`, or
/// `\\?\UNC\server\pipe\...`).
fn is_windows_device_or_pipe_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    is_windows_device_path(path)
        || matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(
                    prefix.kind(),
                    Prefix::DeviceNS(ns)
                        | Prefix::Verbatim(ns)
                        | Prefix::UNC(_, ns)
                        | Prefix::VerbatimUNC(_, ns)
                        if ns.eq_ignore_ascii_case("pipe")
                )
        )
}

fn permission_denied(dir: impl AsRef<Path>) -> bool {
    match dir.as_ref().read_dir() {
        Err(e) => matches!(e.kind(), std::io::ErrorKind::PermissionDenied),
        Ok(_) => false,
    }
}

fn extract_extensions(filename: &str) -> Vec<String> {
    let parts: Vec<&str> = filename.split('.').collect();
    let mut extensions: Vec<String> = Vec::new();
    let mut current_extension = String::new();

    for part in parts.iter().rev() {
        if current_extension.is_empty() {
            current_extension.push_str(part);
        } else {
            current_extension = format!("{part}.{current_extension}");
        }
        extensions.push(current_extension.clone());
    }

    extensions.pop();
    extensions.reverse();

    extensions
}

fn detect_content_type(extension: &str) -> Option<String> {
    // This will allow the overriding of metadata to be consistent with
    // the content type
    let extension = extension.to_ascii_lowercase();
    match extension.as_str() {
        // Per RFC-9512, application/yaml should be used
        "yaml" | "yml" => Some("application/yaml".to_string()),
        "nu" => Some("application/x-nuscript".to_string()),
        "json" | "jsonl" | "ndjson" => Some("application/json".to_string()),
        "nuon" => Some("application/x-nuon".to_string()),
        _ => mime_guess::from_ext(&extension)
            .first()
            .map(|mime| mime.to_string()),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_content_type_with_uppercase_extension() {
        assert_eq!(detect_content_type("YML"), Some("application/yaml".into()));
        assert_eq!(
            detect_content_type("NU"),
            Some("application/x-nuscript".into())
        );
        assert_eq!(detect_content_type("CSV"), Some("text/csv".into()));
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_pipe_path_recognition() {
        use super::is_windows_device_or_pipe_path;
        use std::path::Path;

        for pipe_path in [
            r"\\.\pipe\foo",
            r"\\.\PIPE\foo",
            r"\\?\pipe\foo",
            r"\\localhost\pipe\foo",
            r"\\?\UNC\server\PIPE\foo",
            "//./pipe/foo",
            "//localhost/pipe/foo",
        ] {
            assert!(
                is_windows_device_or_pipe_path(Path::new(pipe_path)),
                "expected {pipe_path} to be recognized as a Windows named pipe"
            );
        }

        for non_pipe_path in [
            r"\\?\C:\pipe\foo",
            r"\\server\share\pipe\foo",
            r"C:\pipe\foo",
        ] {
            assert!(
                !is_windows_device_or_pipe_path(Path::new(non_pipe_path)),
                "expected {non_pipe_path} not to be recognized as a Windows named pipe"
            );
        }
    }
}
