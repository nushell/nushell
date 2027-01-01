use itertools::Itertools;
use nu_cmd_base::hook::eval_hook;
use nu_engine::{command_prelude::*, env_to_strings, eval_ir_call};
use nu_path::{AbsolutePath, dots::expand_ndots_safe, expand_tilde};
use nu_protocol::{
    ByteStream, DeclId, NuGlob, OutDest, Signals, UseAnsiColoring, did_you_mean, ir,
    process::{ChildProcess, PostWaitCallback},
    shell_error::{
        generic::GenericError,
        io::{ErrorKind, IoError},
    },
};
use nu_system::ForegroundChild;
#[cfg(unix)]
use nu_system::prepare_background_command;
use nu_utils::IgnoreCaseExt;
use pathdiff::diff_paths;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    thread,
};

#[derive(Clone)]
pub struct External;

impl Command for External {
    fn name(&self) -> &str {
        "run-external"
    }

    fn description(&self) -> &str {
        "Runs external command."
    }

    fn extra_description(&self) -> &str {
        "All externals are run with this command, whether you call it directly with `run-external external` or use `external` or `^external`.
If you create a custom command with this name, that will be used instead."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Any, Type::Any)])
            .rest(
                "command",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::Any]),
                "External command to run, with arguments.",
            )
            .category(Category::System)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let rest = call.rest::<Value>(engine_state, stack, 0)?;
        let PreparedCommand {
            mut command,
            executable,
            name,
            cwd,
        } = prepare_external_command(engine_state, stack, call.head, rest)?;

        // Configure stdout and stderr. If both are set to `OutDest::Pipe`,
        // we'll set up a pipe that merges two streams into one.
        //
        // Do **not** force-pipe bare external stdout for interactive `$ans` capture.
        // Replacing `Print`/`Inherit` with a pipe steals the TTY from full-screen /
        // interactive tools (`nvim`, `btm`, etc.): they hang or misbehave because
        // `isatty(stdout)` is false and `store_byte_stream_prefix` blocks reading the
        // pipe. Bare externals keep the terminal; `$ans.last` only receives external
        // bytes when stdout is already redirected into the pipeline (e.g. `^cmd | collect`).
        let stdout = stack.stdout();
        let stderr = stack.stderr();
        let merged_stream = if matches!(stdout, OutDest::Pipe) && matches!(stderr, OutDest::Pipe) {
            let (reader, writer) = {
                // `os_pipe::pipe()` sets `O_CLOEXEC` after `pipe()`; serialize it with macOS
                // spawns so no child forks while the pipe is still inheritable.
                #[cfg(target_os = "macos")]
                let _spawn_guard = nu_system::macos_spawn_lock();
                os_pipe::pipe()
            }
            .map_err(|err| IoError::new(err, call.head, None))?;
            command.stdout(
                writer
                    .try_clone()
                    .map_err(|err| IoError::new(err, call.head, None))?,
            );
            command.stderr(writer);
            Some(reader)
        } else {
            if engine_state.is_background_job()
                && matches!(stdout, OutDest::Inherit | OutDest::Print)
            {
                command.stdout(Stdio::null());
            } else {
                command.stdout(
                    Stdio::try_from(stdout).map_err(|err| IoError::new(err, call.head, None))?,
                );
            }

            if engine_state.is_background_job()
                && matches!(stderr, OutDest::Inherit | OutDest::Print)
            {
                command.stderr(Stdio::null());
            } else {
                command.stderr(
                    Stdio::try_from(stderr).map_err(|err| IoError::new(err, call.head, None))?,
                );
            }

            None
        };

        // Configure stdin. We'll try connecting input to the child process
        // directly. If that's not possible, we'll set up a pipe and spawn a
        // thread to copy data into the child process.
        let data_to_copy_into_stdin = match input {
            PipelineData::ByteStream(stream, metadata) => match stream.into_stdio() {
                Ok(stdin) => {
                    command.stdin(stdin);
                    None
                }
                Err(stream) => {
                    command.stdin(Stdio::piped());
                    Some(PipelineData::byte_stream(stream, metadata))
                }
            },
            PipelineData::Empty => {
                // MCP and background completions must not inherit the live terminal.
                if engine_state.is_mcp || stack.suppress_stdin {
                    command.stdin(Stdio::null());
                } else {
                    command.stdin(Stdio::inherit());
                }
                None
            }
            value => {
                command.stdin(Stdio::piped());
                Some(value)
            }
        };

        // Detach even when stdin is a pipe of candidates (`ls | fzf`). Otherwise
        // the child keeps `/dev/tty` and races reedline from a completion thread.
        #[cfg(unix)]
        if engine_state.is_mcp || stack.suppress_stdin {
            prepare_background_command(&mut command);
        }

        // Log the command we're about to run in case it's useful for debugging purposes.
        log::trace!("run-external spawning: {command:?}");

        // Spawn the child process. On Unix, also put the child process to
        // foreground if we're in an interactive session.
        let spawn = || {
            #[cfg(windows)]
            {
                ForegroundChild::spawn_with_job_control(
                    command,
                    engine_state.is_background_job(),
                    engine_state.is_mcp || stack.suppress_stdin,
                )
            }
            #[cfg(unix)]
            {
                ForegroundChild::spawn(
                    command,
                    // `suppress_stdin` children are already detached; do not also take
                    // the foreground pgrp from the completion thread.
                    engine_state.is_interactive && !stack.suppress_stdin,
                    engine_state.is_background_job(),
                    &engine_state.pipeline_externals_state,
                )
            }
        };
        let child = if let Some(thread_job) = engine_state.current_thread_job() {
            thread_job.try_spawn(spawn)
        } else {
            spawn().map(Some)
        };

        let mut child = child
            .map_err(|err| start_error(err, &name, &executable, &cwd, call.head))?
            .ok_or(ShellError::Interrupted { span: call.head })?;

        // If we need to copy data into the child process, do it now.
        let mut stdin_failure = None;
        if let Some(data) = data_to_copy_into_stdin {
            let mut stdin = child.as_mut().stdin.take().expect("stdin is piped");
            let running = engine_state.routed_running_job();
            let engine_state = engine_state.clone();
            let stack = stack.clone();
            let failure = Arc::new(OnceLock::new());
            stdin_failure = Some(failure.clone());
            thread::Builder::new()
                .name("external stdin worker".into())
                .spawn(move || {
                    let _running = running;
                    // Write through a reference, so that stdin stays open until the failure is set.
                    if let Err(err) = write_pipeline_data(engine_state, stack, data, &mut stdin)
                        && !is_expected_stdin_error(&err)
                    {
                        let _ = failure.set(err);
                    }
                })
                .map_err(|err| {
                    IoError::new_with_additional_context(
                        err,
                        call.head,
                        None,
                        "Could not spawn external stdin worker",
                    )
                })?;
        }

        let child_pid = child.pid();

        // Wrap the output into a `PipelineData::byte_stream`.
        let child = ChildProcess::new(
            child,
            merged_stream,
            matches!(stderr, OutDest::Pipe),
            call.head,
            Some(PostWaitCallback::for_job_control(
                engine_state,
                Some(child_pid),
                executable
                    .as_path()
                    .file_name()
                    .and_then(|it| it.to_str())
                    .map(|it| it.to_string()),
            )),
        )?
        .with_signals(engine_state.signals())
        .with_stdin_failure(stdin_failure);

        Ok(PipelineData::byte_stream(
            ByteStream::child(child, call.head),
            None,
        ))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Run an external command",
                example: r#"run-external "echo" "-n" "hello""#,
                result: None,
            },
            Example {
                description: "Redirect stdout from an external command into the pipeline",
                example: r#"run-external "echo" "-n" "hello" | split chars"#,
                result: None,
            },
            Example {
                description: "Redirect stderr from an external command into the pipeline",
                example: r#"run-external "nu" "-c" "print -e hello" e>| split chars"#,
                result: None,
            },
        ]
    }

    // Like `^cmd`, the external command reads its input as text.
    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeRaw), None)
    }
}

/// An external command that is ready to be spawned, except for its stdio.
pub(crate) struct PreparedCommand {
    pub command: std::process::Command,
    /// The program that is started. For a script on Windows, this can be its interpreter.
    pub executable: PathBuf,
    /// The name of the command as given.
    pub name: String,
    pub cwd: nu_path::AbsolutePathBuf,
}

/// Find the program that the first item in `rest` names, and set up its arguments, directory and
/// environment.
pub(crate) fn prepare_external_command(
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
    rest: Vec<Value>,
) -> Result<PreparedCommand, ShellError> {
    let cwd = engine_state.cwd(Some(stack))?;
    let name_args = rest.split_first().map(|(x, y)| (x, y.to_vec()));

    let Some((name, mut call_args)) = name_args else {
        return Err(ShellError::MissingParameter {
            param_name: "no command given".into(),
            span: head,
        });
    };

    let name_str: Cow<str> = match &name {
        Value::Glob { val, .. } => Cow::Borrowed(val),
        Value::String { val, .. } => Cow::Borrowed(val),
        Value::List { vals, .. } => {
            let Some((first, args)) = vals.split_first() else {
                return Err(ShellError::MissingParameter {
                    param_name: "external command given as list empty".into(),
                    span: head,
                });
            };
            // Prepend elements in command list to the list of arguments except the first
            call_args.splice(..0, args.to_vec());
            first.coerce_str()?
        }
        _ => Cow::Owned(name.clone().coerce_into_string()?),
    };

    let expanded_name = match &name {
        // Expand tilde and ndots on the name if it's a bare string / glob (#13000)
        Value::Glob { no_expand, .. } if !*no_expand => expand_ndots_safe(expand_tilde(&*name_str)),
        _ => Path::new(&*name_str).to_owned(),
    };

    let paths = nu_engine::env::path_str(engine_state, stack, head).unwrap_or_default();

    // Resolve the executable path once and reuse it below. `which` is
    // expensive, especially on Windows where it probes every PATHEXT
    // extension in every PATH directory, so repeating it for each check
    // below tripled that cost per external command.
    let executable_path = which(&expanded_name, &paths, cwd.as_ref());

    // Upper-cased extension of the resolved path, shared by both Windows
    // checks below.
    let ext = executable_path
        .as_ref()
        .and_then(|path| path.extension())
        .map(|ext| ext.to_string_lossy().to_uppercase());

    // On Windows, the user could have run the cmd.exe built-in commands "assoc"
    // and "ftype" to create a file association for an arbitrary file extension.
    // They then could have added that extension to the PATHEXT environment variable.
    // For example, a nushell script with extension ".nu" can be set up with
    // "assoc .nu=nuscript" and "ftype nuscript=C:\path\to\nu.exe '%1' %*",
    // and then by adding ".NU" to PATHEXT. In this case we use the which command,
    // which will find the executable with or without the extension. If "which"
    // returns true, that means that we've found the script and we believe the
    // user wants to use the windows association to run the script. The only
    // easy way to do this is to run cmd.exe with the script as an argument.
    // File extensions of .COM, .EXE, .BAT, and .CMD are ignored because Windows
    // can run those files directly. PS1 files are also ignored and that
    // extension is handled in a separate block below.
    let pathext_script_in_windows = cfg!(windows)
        && executable_path.is_some()
        && ext
            .as_deref()
            .is_none_or(|ext| !matches!(ext, "COM" | "EXE" | "BAT" | "CMD" | "PS1"));

    // let's make sure it's a .ps1 script, but only on Windows
    let potential_powershell_script = cfg!(windows) && ext.as_deref() == Some("PS1");
    let path_to_ps1_executable = if potential_powershell_script {
        executable_path.clone()
    } else {
        None
    };

    // Find the absolute path to the executable. On Windows, set the
    // executable to "cmd.exe" if it's a CMD internal command. If the
    // command is not found, display a helpful error message.
    let executable =
        if cfg!(windows) && (is_cmd_internal_command(&name_str) || pathext_script_in_windows) {
            PathBuf::from("cmd.exe")
        } else if cfg!(windows) && potential_powershell_script && path_to_ps1_executable.is_some() {
            // If we're on Windows and we're trying to run a PowerShell script, we'll use
            // `powershell.exe` to run it. We shouldn't have to check for powershell.exe because
            // it's automatically installed on all modern windows systems.
            PathBuf::from("powershell.exe")
        } else {
            // Use the path resolved above - though this has no effect if it's
            // an absolute path already
            let Some(executable) = executable_path else {
                return Err(command_not_found(
                    &name_str,
                    head,
                    engine_state,
                    stack,
                    &cwd,
                ));
            };
            executable
        };

    // Create the command.
    // On Unix, preserve relative paths with a separator (e.g. `./test.sh`, `sub/test.sh`,
    // `../test.sh`) instead of passing the `cwd`-joined path from `which`. Because
    // `command.current_dir(&cwd)` runs before `exec`, this keeps `$0` / `argv[0]` unexpanded
    // for both binaries and `#!` scripts (#16201). Bare command names still use `executable`
    // so Nushell's `$env.PATH` is always respected.
    #[cfg(unix)]
    let program = unix_command_program(&expanded_name, &executable);
    #[cfg(not(unix))]
    let program = &executable;
    let mut command = std::process::Command::new(program);

    // Configure PWD.
    command.current_dir(&cwd);

    // Configure environment variables.
    let envs = env_to_strings(engine_state, stack)?;
    command.env_clear();
    command.envs(envs);

    // Configure args.
    let args = eval_external_arguments(engine_state, stack, call_args)?;
    #[cfg(windows)]
    if is_cmd_internal_command(&name_str) || pathext_script_in_windows {
        // For a script run through its file association, normalize the name as
        // typed so that `./script.nu` isn't parsed as the command `.` (#19584).
        // Only the typed name is handed to CMD, never the cwd or a PATH dir, so
        // characters such as spaces or `&` in those directories can't reach
        // CMD's parser.
        let cmd_target = if pathext_script_in_windows && !is_cmd_internal_command(&name_str) {
            cmd_script_path(&expanded_name)
        } else {
            expanded_name.clone()
        };
        // The /D flag disables execution of AutoRun commands from registry.
        // The /C flag followed by a command name instructs CMD to execute
        // that command and quit.
        command.args(["/D", "/C", &cmd_target.to_string_lossy()]);
        for arg in &args {
            command.raw_arg(escape_cmd_argument(arg)?);
        }
    } else if potential_powershell_script {
        command.args([
            "-File",
            &path_to_ps1_executable.unwrap_or_default().to_string_lossy(),
        ]);
        command.args(args.into_iter().map(|s| s.item));
    } else {
        command.args(args.into_iter().map(|s| s.item));
    }
    #[cfg(not(windows))]
    command.args(args.into_iter().map(|s| s.item));

    Ok(PreparedCommand {
        command,
        name: name_str.into_owned(),
        executable,
        cwd,
    })
}

/// The error for a program that was found, but that the OS couldn't start.
pub(crate) fn start_error(
    err: std::io::Error,
    name: &str,
    executable: &Path,
    cwd: &AbsolutePath,
    head: Span,
) -> ShellError {
    // `which` found the executable, so "not found" here means that something the OS
    // needs to start it is missing. Only Unix has shebang lines, and if the
    // executable was removed since `which` found it, the path is what is missing.
    if cfg!(unix) && err.kind() == std::io::ErrorKind::NotFound && executable.exists() {
        return ShellError::ExternalCommand {
            label: format!("`{name}` exists but could not be started"),
            help: start_failure_help(executable, cwd, &err),
            span: head,
        };
    }
    IoError::new_with_additional_context(
        err,
        head,
        Some(executable.to_path_buf()),
        "Could not start the external command",
    )
    .into()
}

/// Evaluate all arguments, performing expansions when necessary.
pub fn eval_external_arguments(
    engine_state: &EngineState,
    stack: &mut Stack,
    call_args: Vec<Value>,
) -> Result<Vec<Spanned<OsString>>, ShellError> {
    let cwd = engine_state.cwd(Some(stack))?;
    let mut args: Vec<Spanned<OsString>> = Vec::with_capacity(call_args.len());

    for arg in call_args {
        let span = arg.span();
        match arg {
            // Expand globs passed to run-external
            Value::Glob { val, no_expand, .. } if !no_expand => args.extend(
                expand_glob(
                    &val,
                    cwd.as_std_path(),
                    span,
                    engine_state.signals().clone(),
                )?
                .into_iter()
                .map(|s| s.into_spanned(span)),
            ),
            other => args
                .push(OsString::from(coerce_into_string(engine_state, other)?).into_spanned(span)),
        }
    }
    Ok(args)
}

/// Custom `coerce_into_string()`, including globs, since those are often args to `run-external`
/// as well
fn coerce_into_string(engine_state: &EngineState, val: Value) -> Result<String, ShellError> {
    match val {
        Value::List { .. } => Err(ShellError::CannotPassListToExternal {
            arg: String::from_utf8_lossy(engine_state.get_span_contents(val.span())).into_owned(),
            span: val.span(),
        }),
        Value::Glob { val, .. } => Ok(val),
        // Other shells pass `{}` and `{{.Names}}` on, so it may not be clear that this is code.
        Value::Record { .. } | Value::Closure { .. } => {
            let text = String::from_utf8_lossy(engine_state.get_span_contents(val.span()));
            let quoted = text.starts_with('{') && !text.contains(['\'', '\n']);
            Err(ShellError::CantConvert {
                to_type: "string".into(),
                from_type: val.get_type().to_string(),
                span: val.span(),
                help: quoted
                    .then(|| format!("To pass it to the command as text, quote it: `'{text}'`.")),
            })
        }
        _ => val.coerce_into_string(),
    }
}

/// Performs glob expansion on `arg`. If the expansion found no matches or the pattern
/// is invalid, keep the pattern literal and still expand a leading `~/`.
///
/// Note: This matches the default behavior of Bash, but is known to be
/// error-prone. We might want to change this behavior in the future.
fn expand_glob(
    arg: &str,
    cwd: &Path,
    span: Span,
    signals: Signals,
) -> Result<Vec<OsString>, ShellError> {
    // For an argument that isn't a glob, just do the `expand_tilde`
    // and `expand_ndots` expansion
    if !nu_glob::is_glob_with_backend(arg) {
        let path = expand_ndots_safe(expand_tilde(arg));
        return Ok(vec![path.into()]);
    }

    // An unmatched glob keeps its spelling, but the current user's home
    // should still expand. A pattern such as `~?` is not a username.
    let fallback = || {
        if Path::new(arg).starts_with("~") {
            expand_tilde(arg).into_os_string()
        } else {
            OsString::from(arg)
        }
    };

    // We must use `nu_engine::glob_from` here, in order to ensure we get paths from the correct
    // dir
    let glob = NuGlob::Expand(arg.to_owned()).into_spanned(span);
    // A path given from the root or the home directory stays absolute, like in other shells.
    // A relative one could point somewhere else, for example in a link made by `ln -s`.
    let is_rooted = is_rooted(arg);
    // `glob_from` expands the literal prefix, which loses a leading `./` in the matches. Put it
    // back so `./src/*.rs` reaches the program spelled the way the pattern was written.
    let keep_dot = Path::new(arg).components().next() == Some(Component::CurDir);
    if let Ok((prefix, matches)) = nu_engine::glob_from(&glob, cwd, span, None, signals.clone()) {
        let mut result: Vec<OsString> = vec![];

        for m in matches {
            signals.check(&span)?;
            if let Ok(path) = m {
                let path = if is_rooted {
                    path
                } else {
                    let path = resolve_globbed_path_to_cwd_relative(path, prefix.as_ref(), cwd);
                    if keep_dot && path.is_relative() {
                        Path::new(".").join(path)
                    } else {
                        path
                    }
                };
                result.push(path.into());
            } else {
                result.push(fallback());
            }
        }

        if result.is_empty() {
            result.push(fallback());
        }

        Ok(result)
    } else {
        Ok(vec![fallback()])
    }
}

/// Whether a glob pattern starts at the root or a home directory, `~` or `~user`. In `~*.txt`, the
/// `~` is part of a file name.
fn is_rooted(pattern: &str) -> bool {
    let first = pattern.split(std::path::is_separator).next().unwrap_or("");
    Path::new(pattern).has_root()
        || first.starts_with('~') && !nu_glob::is_glob_component_with_backend(first)
}

fn resolve_globbed_path_to_cwd_relative(
    path: PathBuf,
    prefix: Option<&PathBuf>,
    cwd: &Path,
) -> PathBuf {
    if let Some(prefix) = prefix {
        if let Ok(remainder) = path.strip_prefix(prefix) {
            let new_prefix = if let Some(pfx) = diff_paths(prefix, cwd) {
                pfx
            } else {
                prefix.to_path_buf()
            };
            new_prefix.join(remainder)
        } else {
            path
        }
    } else {
        path
    }
}

/// Write `PipelineData` into `writer`. If `PipelineData` is not binary, it is
/// first rendered using the `table` command.
///
/// Note: Avoid using this function when piping data from an external command to
/// another external command, because it copies data unnecessarily. Instead,
/// extract the pipe from the `PipelineData::byte_stream` of the first command
/// and hand it to the second command directly.
fn write_pipeline_data(
    mut engine_state: EngineState,
    mut stack: Stack,
    data: PipelineData,
    mut writer: impl Write,
) -> Result<(), ShellError> {
    if let PipelineData::ByteStream(stream, ..) = data {
        stream.write_to(writer)?;
    } else if let PipelineData::Value(Value::Binary { val, .. }, ..) = data {
        writer
            .write_all(&val)
            .map_err(|err| IoError::new_internal(err, "Could not write pipeline data"))?;
    } else {
        stack.start_collect_value();

        // Turn off color as we pass data through
        let mut config = engine_state.get_config().as_ref().clone();
        config.use_ansi_coloring = UseAnsiColoring::False;
        engine_state.set_config(config);

        // Invoke the `table` command.
        let output = match engine_state.table_decl_id {
            Some(decl_id) => {
                let call = ir::Call::build(decl_id, Span::unknown());
                eval_ir_call(&engine_state, &mut stack, call, data)?
            }
            None => data,
        };

        // Write the output.
        for value in output {
            // `table` passes a lone value like a number through, and that has no bytes to write.
            // This ends the input, without being a failure.
            let Ok(bytes) = value.unwrap_error()?.coerce_into_binary() else {
                break;
            };
            writer
                .write_all(&bytes)
                .map_err(|err| IoError::new_internal(err, "Could not write pipeline data"))?;
        }
    }
    Ok(())
}

/// Whether `err`, from feeding an external's stdin, is not worth reporting: the external stopped
/// reading, which is up to the external, or an external earlier in the pipeline failed, which only
/// pipefail reports.
fn is_expected_stdin_error(err: &ShellError) -> bool {
    let stopped_reading = matches!(
        err,
        ShellError::Io(IoError {
            kind: ErrorKind::Std(std::io::ErrorKind::BrokenPipe, ..),
            ..
        })
    );
    stopped_reading || err.external_exit_code().is_some()
}

/// Explains why an `executable` that exists could not be started, given the "not found" `err`
/// from spawning it.
///
/// If its first line is a shebang (`#!`) that names an interpreter that doesn't exist, that is
/// the interpreter to blame. Otherwise a file it needs, such as a shared library or its program
/// loader, is missing.
fn start_failure_help(executable: &Path, cwd: &AbsolutePath, err: &std::io::Error) -> String {
    let shebang_interpreter = || {
        let mut first_line = Vec::new();
        BufReader::new(File::open(executable).ok()?.take(256))
            .read_until(b'\n', &mut first_line)
            .ok()?;
        let first_line = String::from_utf8_lossy(&first_line).into_owned();
        let interpreter = first_line.strip_prefix("#!")?.split_whitespace().next()?;
        Some(interpreter.to_owned())
    };

    match shebang_interpreter() {
        Some(interpreter) if !cwd.as_std_path().join(&interpreter).exists() => format!(
            "`{}` starts with `#!{interpreter}`, but `{interpreter}` was not found ({err})",
            executable.display()
        ),
        _ => format!(
            "`{}` exists, but a file it needs to start, such as a shared library or its program loader, was not found ({err})",
            executable.display()
        ),
    }
}

/// Returns a helpful error message given an invalid command name.
pub fn command_not_found(
    name: &str,
    span: Span,
    engine_state: &EngineState,
    stack: &mut Stack,
    cwd: &AbsolutePath,
) -> ShellError {
    // Run the `command_not_found` hook if there is one. The hook defaults to an empty list,
    // which means no hook is configured.
    if let Some(hook) = &stack.get_config(engine_state).hooks.command_not_found
        && !matches!(hook, Value::List { vals, .. } if vals.is_empty())
    {
        // Set a special environment variable to avoid infinite loops when the
        // `command_not_found` hook triggers itself.
        const CANARY: &str = "ENTERED_COMMAND_NOT_FOUND";
        const HOOK_NAME: &str = "command_not_found";

        let mut stack = stack.start_collect_value();
        if stack.has_env_var(engine_state, CANARY) {
            return ShellError::ExternalCommand {
                label: format!("Command {name} not found while running the `{HOOK_NAME}` hook"),
                help: format!(
                    "Make sure the `{HOOK_NAME}` hook itself does not use unknown commands"
                ),
                span,
            };
        }
        stack.add_env_var(CANARY.into(), Value::bool(true, Span::unknown()));

        let mut hook_state = engine_state.clone(); // we only have immutable access to state so we have to clone it
        let output = eval_hook(
            &mut hook_state,
            &mut stack.clone(), // state is also coupled with the stack, cannot let `eval_hook` push stuff onto it
            None,
            &[("cmd_name".into(), Value::string(name, span))],
            hook,
            HOOK_NAME,
        );

        // Remove the special environment variable that we just set.
        stack.remove_env_var(engine_state, CANARY);

        match output {
            Ok(PipelineData::Value(Value::String { val, .. }, ..)) => {
                return ShellError::ExternalCommand {
                    label: format!("Command `{name}` not found"),
                    help: val,
                    span,
                };
            }
            // We generally cannot return err directly, because its span is pointing at the parsed hook source,
            // which in case of a string hook was only parsed into its own cloned engine state.
            // However, exiting error has no span, so it's safe to return directly,
            // and we can tell closure hooks apart by the cloned state not having any extra files.
            Err(err) if err.is_exit() || hook_state.num_files() == engine_state.num_files() => {
                return err;
            }
            Err(err) => {
                // stringly typed hook
                return GenericError::new(
                    err.to_string(),
                    format!("`{HOOK_NAME}` hook was erroneous"),
                    hook.span(),
                )
                .into();
            }
            _ => (), // The hook did not return a string, so ignore it.
        }
    }

    // Making this a closure allows using return inside instead of nesting if-else's
    let help = (|| {
        // Whitespace like a non-breaking space looks like a normal space, but the parser
        // doesn't split on it, so it ends up in the command name. Point it out, since the
        // name in the error otherwise looks the same as what the user meant to type (#19122).
        // Skip it when a file with that exact name exists, so the not-executable hint below
        // still applies to it.
        if !cwd.join(name).is_file()
            && let Some(hint) = unusual_whitespace_hint(name)
        {
            return hint;
        }

        // The command might be from another module. Try to find it.
        // Note that built-in command categories are not modules,
        // hence this won't find `math sqrt` if the user types `sqrt`.
        if let Some(module) = engine_state.which_module_has_decl(name.as_bytes(), &[]) {
            let module = String::from_utf8_lossy(module);

            // Is the command already imported?
            let full_name = format!("{module} {name}");
            if engine_state.find_decl(full_name.as_bytes(), &[]).is_some() {
                return format!("Did you mean `{full_name}`?");
            }

            return format!(
                "A command with that name exists in module `{module}`. Try importing it with `use`"
            );
        }

        let signatures = suggestion_signatures(engine_state, span);

        if let Some((last, others)) = signatures
            .iter()
            .filter(|sig| {
                let name = name.to_folded_case(); // do not allocate new strings in any()
                sig.name
                    .to_folded_case()
                    .split_ascii_whitespace() // basically split into words
                    .contains(name.as_str()) // find this one `math sqrt` from the example above
                    || sig
                        .search_terms
                        .iter()
                        .any(|term| term.to_folded_case() == name)
            })
            .map(|sig| format!("`{}`", sig.name))
            .collect::<Vec<_>>()
            .split_last()
        {
            let commands = if others.is_empty() {
                last
            } else {
                // other or last
                // other, other or last
                &format!("{} or {last}", others.join(", "))
            };

            return format!("Did you mean {commands}?");
        }

        // Try a fuzzy search on the names of all existing commands.
        if let Some(cmd) = did_you_mean(signatures.iter().map(|sig| &sig.name), name) {
            // The user is invoking an external command with the same name as a
            // built-in command. Remind them of this.
            if cmd == name {
                return "There is a built-in command with the same name".to_string();
            }

            return format!("Did you mean `{cmd}`?");
        }

        // If we find a file, it's likely that the user forgot to set permissions
        if cwd.join(name).is_file() {
            return format!(
                "`{name}` refers to a file that is not executable. Did you forget to set execute permissions?"
            );
        }

        // We found nothing useful. Give up and return a generic error message.
        format!("`{name}` is neither a Nushell built-in or a known external command")
    })();

    ShellError::ExternalCommand {
        label: format!("Command `{name}` not found"),
        help,
        span,
    }
}

/// Returns a hint if `name` contains whitespace other than ASCII whitespace, such as a
/// non-breaking space (U+00A0) pasted from a web page.
///
/// The hint names the character and suggests the name with that whitespace replaced by
/// normal spaces, with leading and trailing whitespace removed.
fn unusual_whitespace_hint(name: &str) -> Option<String> {
    let c = name
        .chars()
        .find(|c| c.is_whitespace() && !c.is_ascii_whitespace())?;
    let what = if c == '\u{a0}' {
        "a non-breaking space"
    } else {
        "an unusual space character"
    };
    let fixed = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let fix = if fixed.is_empty() {
        "Remove it".to_string()
    } else {
        format!("Replace it with a normal space: `{fixed}`")
    };
    Some(format!(
        "The command name contains {what} (U+{:04X}). {fix}",
        c as u32
    ))
}

fn suggestion_signatures(engine_state: &EngineState, command_span: Span) -> Vec<Signature> {
    fn suggestion_span(engine_state: &EngineState, decl_id: DeclId) -> Option<Span> {
        let decl = engine_state.get_decl(decl_id);

        decl.decl_span().or_else(|| {
            let block_id = decl.block_id()?;
            engine_state.get_block(block_id).span
        })
    }

    engine_state
        .get_signatures_and_declids(false)
        .into_iter()
        // Avoid suggesting commands declared after this command. When the declaration order
        // can't be determined, keep the suggestion.
        .filter(|(_, decl_id)| {
            suggestion_span(engine_state, *decl_id)
                .is_none_or(|sugg_span| sugg_span.start < command_span.start)
        })
        .map(|(sig, _)| sig)
        .collect()
}

/// Searches for the absolute path of an executable by name. `.bat` and `.cmd`
/// files are recognized as executables on Windows.
///
/// This is a wrapper around `which::which_in()` except that, on Windows, it
/// also searches the current directory before any PATH entries.
///
/// Note: the `which.rs` crate always uses PATHEXT from the environment. As
/// such, changing PATHEXT within Nushell doesn't work without updating the
/// actual environment of the Nushell process.
pub fn which(name: impl AsRef<OsStr>, paths: &str, cwd: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let paths = format!("{};{}", cwd.display(), paths);
    which::which_in(name, Some(paths), cwd).ok()
}

/// Returns the program path to pass to [`std::process::Command::new`] on Unix.
///
/// Relative paths that include a path separator (such as `./test.sh`, `sub/test.sh`, or
/// `../test.sh`) are kept relative instead of using the `cwd`-joined path from [`which`].
/// Because [`std::process::Command::current_dir`] runs before `exec`, keeping the path
/// relative preserves `$0` / `argv[0]` as written for both binaries and shebang scripts
/// (where the kernel forwards `execve`'s pathname as `$0`). Bare command names without a
/// separator continue to use the `executable` resolved from Nushell's `$env.PATH`.
#[cfg(unix)]
pub(super) fn unix_command_program<'a>(expanded_name: &'a Path, executable: &'a Path) -> &'a Path {
    if expanded_name.is_relative() && expanded_name.as_os_str().as_encoded_bytes().contains(&b'/') {
        expanded_name
    } else {
        executable
    }
}

/// Returns true if `name` is a (somewhat useful) CMD internal command. The full
/// list can be found at <https://ss64.com/nt/syntax-internal.html>
fn is_cmd_internal_command(name: &str) -> bool {
    const COMMANDS: &[&str] = &[
        "ASSOC", "CLS", "ECHO", "FTYPE", "MKLINK", "PAUSE", "START", "VER", "VOL",
    ];
    COMMANDS.iter().any(|cmd| cmd.eq_ignore_ascii_case(name))
}

/// Normalize a script name, as typed by the user, before handing it to `cmd.exe /C`.
///
/// CMD treats `/` as a switch character, so a name such as `./sub/script.nu`
/// would be split at the first `/`. Collecting the components rewrites every
/// separator as `\` and drops redundant `.` components, while keeping a leading
/// `.` so the name stays relative: `./sub/./script.nu` becomes `.\sub\script.nu`
/// (#19584).
#[cfg_attr(not(windows), allow(dead_code))]
fn cmd_script_path(script: &Path) -> PathBuf {
    script.components().collect()
}

/// Returns true if a string contains CMD special characters.
fn has_cmd_special_character(s: impl AsRef<[u8]>) -> bool {
    s.as_ref()
        .iter()
        .any(|b| matches!(b, b'<' | b'>' | b'&' | b'|' | b'^'))
}

/// Escape an argument for CMD internal commands. The result can be safely passed to `raw_arg()`.
#[cfg_attr(not(windows), allow(dead_code))]
fn escape_cmd_argument(arg: &Spanned<OsString>) -> Result<Cow<'_, OsStr>, ShellError> {
    let Spanned { item: arg, span } = arg;
    let bytes = arg.as_encoded_bytes();
    if bytes.iter().any(|b| matches!(b, b'\r' | b'\n' | b'%')) {
        // \r and \n truncate the rest of the arguments and % can expand environment variables
        Err(ShellError::ExternalCommand {
            label:
                "Arguments to CMD internal commands cannot contain new lines or percent signs '%'"
                    .into(),
            help: "some characters currently cannot be securely escaped".into(),
            span: *span,
        })
    } else if bytes.contains(&b'"') {
        // If `arg` is already quoted by double quotes, confirm there's no
        // embedded double quotes, then leave it as is.
        if bytes.iter().filter(|b| **b == b'"').count() == 2
            && bytes.starts_with(b"\"")
            && bytes.ends_with(b"\"")
        {
            Ok(Cow::Borrowed(arg))
        } else {
            Err(ShellError::ExternalCommand {
                label: "Arguments to CMD internal commands cannot contain embedded double quotes"
                    .into(),
                help: "this case currently cannot be securely handled".into(),
                span: *span,
            })
        }
    } else if bytes.contains(&b' ') || has_cmd_special_character(bytes) {
        // If `arg` contains space or special characters, quote the entire argument by double quotes.
        let mut new_str = OsString::new();
        new_str.push("\"");
        new_str.push(arg);
        new_str.push("\"");
        Ok(Cow::Owned(new_str))
    } else {
        // FIXME?: what if `arg.is_empty()`?
        Ok(Cow::Borrowed(arg))
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_test_support::{Result, prelude::*};
    use rstest::rstest;

    #[rstest]
    #[case::absolute("/a/*", true)]
    #[case::home("~/*.txt", true)]
    #[case::user_home("~user/*.txt", true)]
    #[case::relative("a/*", false)]
    #[case::dot("./*", false)]
    #[case::tilde_in_name("~*.txt", false)]
    #[case::glob_in_user("~us?r/*.txt", false)]
    #[case::tilde_inside("a/~/*", false)]
    fn rooted_glob_patterns(#[case] pattern: &str, #[case] rooted: bool) {
        assert_eq!(is_rooted(pattern), rooted);
    }

    #[test]
    fn test_expand_glob(playground: Playground) -> Result {
        playground.empty_file("a.txt")?;
        playground.empty_file("b.txt")?;

        let cwd = playground.path();

        let actual = expand_glob("*.txt", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = &["a.txt", "b.txt"];
        assert_eq!(actual, expected);

        let actual = expand_glob("./*.txt", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = if cfg!(windows) {
            &[r".\a.txt", r".\b.txt"]
        } else {
            &["./a.txt", "./b.txt"]
        };
        assert_eq!(actual, expected);

        let actual = expand_glob("'*.txt'", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = &["'*.txt'"];
        assert_eq!(actual, expected);

        let actual = expand_glob(".", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = &["."];
        assert_eq!(actual, expected);

        let actual = expand_glob("./a.txt", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = &["./a.txt"];
        assert_eq!(actual, expected);

        let actual = expand_glob("[*.txt", cwd, Span::test_data(), Signals::empty()).unwrap();
        let expected = &["[*.txt"];
        assert_eq!(actual, expected);

        let actual = expand_glob("~/foo.txt", cwd, Span::test_data(), Signals::empty()).unwrap();
        let home = dirs::home_dir().expect("failed to get home dir");
        let expected: Vec<OsString> = vec![home.join("foo.txt").into()];
        assert_eq!(actual, expected);

        for name in ["[", "nu-test-missing-?.txt"] {
            let pattern = format!("~/{name}");
            let actual = expand_glob(&pattern, cwd, Span::test_data(), Signals::empty()).unwrap();
            assert_eq!(actual, [home.join(name).into_os_string()]);
        }

        // An absolute pattern gives absolute paths, a relative one paths from `cwd`
        let sub = playground.dir("sub")?;
        let pattern = cwd.join("[ab].txt");
        let pattern = pattern.to_string_lossy();
        let actual = expand_glob(&pattern, &sub, Span::test_data(), Signals::empty()).unwrap();
        assert_eq!(actual, [cwd.join("a.txt"), cwd.join("b.txt")]);
        let actual = expand_glob("../[ab].txt", &sub, Span::test_data(), Signals::empty()).unwrap();
        let parent = Path::new("..");
        assert_eq!(actual, [parent.join("a.txt"), parent.join("b.txt")]);

        Ok(())
    }

    #[test]
    fn test_write_pipeline_data() {
        let mut engine_state = EngineState::new();
        let stack = Stack::new();
        let cwd = std::env::current_dir()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap();

        // set the PWD environment variable as it's required now
        engine_state.add_env_var("PWD".into(), Value::string(cwd, Span::test_data()));

        let mut buf = vec![];
        let input = PipelineData::empty();
        write_pipeline_data(engine_state.clone(), stack.clone(), input, &mut buf).unwrap();
        assert_eq!(buf, b"");

        let mut buf = vec![];
        let input = PipelineData::value(Value::string("foo", Span::test_data()), None);
        write_pipeline_data(engine_state.clone(), stack.clone(), input, &mut buf).unwrap();
        assert_eq!(buf, b"foo");

        let mut buf = vec![];
        let input = PipelineData::value(Value::binary(b"foo", Span::test_data()), None);
        write_pipeline_data(engine_state.clone(), stack.clone(), input, &mut buf).unwrap();
        assert_eq!(buf, b"foo");

        let mut buf = vec![];
        let input = PipelineData::byte_stream(
            ByteStream::read(
                b"foo".as_slice(),
                Span::test_data(),
                Signals::empty(),
                ByteStreamType::Unknown,
            ),
            None,
        );
        write_pipeline_data(engine_state.clone(), stack.clone(), input, &mut buf).unwrap();
        assert_eq!(buf, b"foo");
    }

    // Names as typed by the user (#19584): forward slashes become `\`, a
    // leading `.` is kept and inner `.` components are dropped.
    #[cfg(windows)]
    #[rstest::rstest]
    #[case("./hello.nu", r".\hello.nu")]
    #[case("./hello", r".\hello")]
    #[case("sub/hello.nu", r"sub\hello.nu")]
    #[case("./sub/./hello.nu", r".\sub\hello.nu")]
    #[case("../up/hello.nu", r"..\up\hello.nu")]
    #[case(r".\hello.nu", r".\hello.nu")]
    #[case("hello.nu", "hello.nu")]
    fn cmd_script_path_uses_backslashes(#[case] typed: &str, #[case] expected: &str) {
        assert_eq!(cmd_script_path(Path::new(typed)), PathBuf::from(expected));
    }

    #[test]
    fn unusual_whitespace_hint_names_the_character() {
        assert_eq!(
            unusual_whitespace_hint("\u{a0}select").as_deref(),
            Some(
                "The command name contains a non-breaking space (U+00A0). \
                 Replace it with a normal space: `select`"
            )
        );
        assert_eq!(
            unusual_whitespace_hint("git\u{2003}status").as_deref(),
            Some(
                "The command name contains an unusual space character (U+2003). \
                 Replace it with a normal space: `git status`"
            )
        );
        assert_eq!(
            unusual_whitespace_hint("\u{a0}").as_deref(),
            Some("The command name contains a non-breaking space (U+00A0). Remove it")
        );
        assert_eq!(unusual_whitespace_hint("select"), None);
        assert_eq!(unusual_whitespace_hint("my command"), None);
    }

    #[cfg(unix)]
    #[rstest]
    #[case::dot_slash("./test.sh", "/tmp/test.sh", "./test.sh")]
    #[case::double_dot_slash("././test.sh", "/tmp/test.sh", "././test.sh")]
    #[case::subdir("sub/test.sh", "/tmp/sub/test.sh", "sub/test.sh")]
    #[case::parent("../test.sh", "/tmp/test.sh", "../test.sh")]
    #[case::ndots_expanded("../../test.sh", "/tmp/test.sh", "../../test.sh")]
    #[case::nested_dot("sub/./test.sh", "/tmp/sub/test.sh", "sub/./test.sh")]
    #[case::bare_command("echo", "/usr/bin/echo", "/usr/bin/echo")]
    #[case::bare_script_in_path("test.sh", "/tmp/test.sh", "/tmp/test.sh")]
    #[case::absolute("/tmp/test.sh", "/tmp/test.sh", "/tmp/test.sh")]
    #[case::empty("", "/tmp/test.sh", "/tmp/test.sh")]
    #[case::single_dot(".", "/tmp/test.sh", "/tmp/test.sh")]
    #[case::double_dot("..", "/tmp/test.sh", "/tmp/test.sh")]
    fn unix_command_program_preserves_relative_paths(
        #[case] expanded_name: &str,
        #[case] executable: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            unix_command_program(Path::new(expanded_name), Path::new(executable)),
            Path::new(expected)
        );
    }
}

/// `prepare_background_command` must detach from the controlling terminal/console
/// so completer subprocesses cannot rewrite reedline's raw-mode state.
#[cfg(test)]
mod background_isolation_tests {
    use nu_system::prepare_background_command;
    use std::process::{Command, Stdio};

    #[cfg(unix)]
    fn assert_child_has_no_tty(stdin: Stdio) {
        let mut cmd = Command::new("sh");
        // Subshell so a failed redirect does not exit before the `||` branch.
        cmd.args([
            "-c",
            "(exec 3>/dev/tty) 2>/dev/null && echo has_tty || echo no_tty",
        ])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        prepare_background_command(&mut cmd);

        let output = cmd.output().expect("sh should run");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "no_tty",
            "child must not retain a controlling terminal after setsid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn setsid_removes_controlling_terminal() {
        assert_child_has_no_tty(Stdio::null());
    }

    #[cfg(unix)]
    #[test]
    fn setsid_removes_controlling_terminal_with_piped_stdin() {
        assert_child_has_no_tty(Stdio::piped());
    }

    #[cfg(windows)]
    #[test]
    fn create_no_window_has_no_console_window() {
        // prepare_background_command uses CREATE_NO_WINDOW (required for completions).
        //
        // Do **not** probe with `echo.>CON`: opening CON can allocate a console even when
        // the process was started with CREATE_NO_WINDOW, which false-positives on GHA
        // (the old DETACHED_PROCESS-oriented check).
        //
        // GetConsoleWindow() reports whether a console is associated without allocating one.
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "Add-Type -Namespace NuBg -Name Native -MemberDefinition '",
                "[DllImport(\"kernel32.dll\")] public static extern System.IntPtr GetConsoleWindow();",
                "'; ",
                "if ([NuBg.Native]::GetConsoleWindow() -eq [System.IntPtr]::Zero) { ",
                "[Console]::Out.Write('no_console') ",
                "} else { ",
                "[Console]::Out.Write('has_console') ",
                "}",
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        prepare_background_command(&mut cmd);

        let output = cmd.output().expect("powershell should run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let token = stdout
            .split_whitespace()
            .find(|t| *t == "no_console" || *t == "has_console")
            .unwrap_or("");
        assert_eq!(
            token, "no_console",
            "child must have no console window under CREATE_NO_WINDOW; stdout={stdout:?} stderr={stderr}"
        );
    }
}
