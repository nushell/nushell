use nu_engine::{ClosureEvalOnce, command_prelude::*};
#[cfg(feature = "os")]
use nu_protocol::process::{ChildPipe, ChildProcess};
use nu_protocol::{
    ByteStream, ByteStreamSource, OutDest, PipelineExecutionData,
    engine::Closure,
    shell_error::{bridge::ShellErrorBridge, io::IoError},
};

use std::{
    io::{BufRead, Cursor, Read},
    thread,
};

/// Whether `err` must pass through `do --ignore-errors` untouched.
///
/// `exit` isn't an error, and a pending termination signal (such as SIGTERM or SIGHUP with a
/// waiting `finally` block) ends the script like `exit`.
fn escapes_ignore_errors(err: &ShellError) -> bool {
    err.is_exit() || (err.is_interrupt() && nu_protocol::termination_pending())
}

/// Whether `dest` hands output on to another command in the pipeline.
fn is_piped_dest(dest: Option<&OutDest>) -> bool {
    matches!(
        dest,
        Some(OutDest::Pipe | OutDest::PipeRaw | OutDest::PipeSeparate)
    )
}

/// Swallow `err` for `do --ignore-errors`, resetting the interrupt signal when ignoring Ctrl-C,
/// unless `err` must escape (`exit` or a pending termination signal).
fn ignore_error(err: ShellError, engine_state: &EngineState) -> Result<PipelineData, ShellError> {
    if escapes_ignore_errors(&err) {
        return Err(err);
    }
    if err.is_interrupt() {
        engine_state.signals().reset();
    }
    Ok(PipelineData::empty())
}

/// Drain a non-piped stream inside `do --ignore-errors` (like `try`'s `DrainIfEnd`), catching
/// any error or Ctrl-C and resetting the interrupt signal.
///
/// When `reset_if_interrupted` is set (for `ListStream`, `ByteStreamSource::Read`, and
/// `ByteStreamSource::File`), also handle an interrupt flag left set after the stream ended
/// cleanly (e.g. `InterruptIter`, `Chunks`/`Lines`, or `ByteStream::drain` on a file returning
/// `Ok` without yielding an error). Child streams skip that check so signals are only reset when
/// the child itself or its stdin feed was actually interrupted.
fn drain_ignored_stream(
    data: PipelineData,
    engine_state: &EngineState,
    caller_stack: &mut Stack,
    head: Span,
    reset_if_interrupted: bool,
) -> Result<PipelineData, ShellError> {
    let external =
        matches!(&data, PipelineData::ByteStream(stream, _) if stream.source().is_external());
    let result = match data.drain_to_out_dests(engine_state, caller_stack) {
        Ok(_) if reset_if_interrupted && engine_state.signals().interrupted() => {
            ignore_error(ShellError::Interrupted { span: head }, engine_state)
        }
        Err(err) => ignore_error(err, engine_state),
        drained => drained,
    };
    if external && result.is_ok() {
        caller_stack.set_last_exit_code(0, head);
    }
    result
}

/// A stream that reads like `stream`, for `do --ignore-errors`, but ends where reading it fails
/// instead of failing. `exit`, Ctrl-C, and pending termination signals still come through so
/// downstream pipeline commands stop on Ctrl-C (matching `try`).
fn ending_at_read_error(stream: ByteStream) -> ByteStream {
    let (span, signals, type_) = (stream.span(), stream.signals().clone(), stream.type_());
    let known_size = stream.known_size();
    let mut reader = stream.reader();

    ByteStream::from_fn(span, signals, type_, move |buffer| {
        let Some(active_reader) = &mut reader else {
            return Ok(false);
        };
        loop {
            match active_reader.fill_buf() {
                Ok(bytes) => {
                    let len = bytes.len();
                    buffer.extend_from_slice(bytes);
                    active_reader.consume(len);
                    if len == 0 {
                        reader = None;
                    }
                    return Ok(len > 0);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    reader = None;
                    return match ShellErrorBridge::try_from(err) {
                        Ok(ShellErrorBridge(err))
                            if escapes_ignore_errors(&err) || err.is_ctrl_c() =>
                        {
                            Err(err)
                        }
                        _ => Ok(false),
                    };
                }
            }
        }
    })
    .with_known_size(known_size)
}

#[derive(Clone)]
pub struct Do;

impl Command for Do {
    fn name(&self) -> &str {
        "do"
    }

    fn description(&self) -> &str {
        "Run a closure, providing it with the pipeline input."
    }

    fn signature(&self) -> Signature {
        Signature::build("do")
            .required("closure", SyntaxShape::Closure(None), "The closure to run.")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .switch(
                "ignore-errors",
                "Ignore errors as the closure runs.",
                Some('i'),
            )
            .switch(
                "capture-errors",
                "Catch errors as the closure runs, and return them.",
                Some('c'),
            )
            .switch(
                "env",
                "Keep the environment defined inside the command.",
                None,
            )
            .rest(
                "rest",
                SyntaxShape::Any,
                "The parameter(s) for the closure.",
            )
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        caller_stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine_state, caller_stack, call, input)
            .map(|p| p.body)
    }

    fn run_with_exit_status(
        &self,
        engine_state: &EngineState,
        caller_stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        let head = call.head;
        let closure: Closure = call.req(engine_state, caller_stack, 0)?;
        let rest: Vec<Value> = call.rest(engine_state, caller_stack, 1)?;
        let ignore_all_errors = call.has_flag(engine_state, caller_stack, "ignore-errors")?;

        let capture_errors = call.has_flag(engine_state, caller_stack, "capture-errors")?;
        let has_env = call.has_flag(engine_state, caller_stack, "env")?;

        let result = if has_env {
            ClosureEvalOnce::try_new_env_preserve_out_dest(
                engine_state,
                caller_stack,
                closure,
                head,
            )?
        } else {
            ClosureEvalOnce::try_new_preserve_out_dest(engine_state, caller_stack, closure, head)?
        }
        .add_args(rest)?
        .run_with_input_and_exit_status(input);

        // Keep the exit statuses of the closure's last pipeline, so that `pipefail` also sees a
        // failed external before its last command.
        #[cfg(feature = "os")]
        let mut exit = Vec::new();
        let result = result.map(|data| {
            #[cfg(feature = "os")]
            {
                exit = data.exit;
            }
            data.body
        });

        // Hand the stream on when piped to another command, when printing at the end of a REPL
        // line/script (`OutDest::Print`, preserving `display_output` and `$ans`), or when
        // capturing both streams (`OutDest::Value` on stderr, e.g. `Stack::capture_all()`).
        let is_piped = is_piped_dest(caller_stack.pipe_stdout())
            || is_piped_dest(caller_stack.pipe_stderr())
            || matches!(caller_stack.pipe_stdout(), Some(OutDest::Print))
            || matches!(caller_stack.pipe_stderr(), Some(OutDest::Value));

        let output = match result {
            Ok(PipelineData::ByteStream(stream, metadata)) if capture_errors => {
                let span = stream.span();
                #[cfg(not(feature = "os"))]
                return Err(ShellError::DisabledOsSupport {
                    msg: "Cannot create a thread to receive stdout message.".to_string(),
                    span,
                });

                #[cfg(feature = "os")]
                match stream.into_child() {
                    Ok(mut child) => {
                        // Use a thread to receive stdout message.
                        // Or we may get a deadlock if child process sends out too much bytes to stderr.
                        //
                        // For example: in normal linux system, stderr pipe's limit is 65535 bytes.
                        // if child process sends out 65536 bytes, the process will be hanged because no consumer
                        // consumes the first 65535 bytes
                        // So we need a thread to receive stdout message, then the current thread can continue to consume
                        // stderr messages.
                        let stdout_handler = child
                            .stdout
                            .take()
                            .map(|mut stdout| {
                                thread::Builder::new()
                                    .name("stdout consumer".to_string())
                                    .spawn(move || {
                                        let mut buf = Vec::new();
                                        stdout.read_to_end(&mut buf).map_err(|err| {
                                            match ShellErrorBridge::try_from(err) {
                                                Ok(ShellErrorBridge(err)) => err,
                                                Err(err) => IoError::new_internal(
                                                    err,
                                                    "Could not read stdout to end",
                                                )
                                                .into(),
                                            }
                                        })?;
                                        Ok::<_, ShellError>(buf)
                                    })
                                    .map_err(|err| IoError::new(err, head, None))
                            })
                            .transpose()?;

                        // Intercept stderr so we can return it in the error if the exit code is non-zero.
                        // The threading issues mentioned above dictate why we also need to intercept stdout.
                        let stderr_msg = match child.stderr.take() {
                            None => String::new(),
                            Some(mut stderr) => {
                                let mut buf = String::new();
                                stderr
                                    .read_to_string(&mut buf)
                                    .map_err(|err| ShellErrorBridge::unpack(err, span))?;
                                buf
                            }
                        };

                        let stdout = if let Some(handle) = stdout_handler {
                            match handle.join() {
                                Err(err) => {
                                    return Err(ShellError::ExternalCommand {
                                        label: "Fail to receive external commands stdout message"
                                            .to_string(),
                                        help: format!("{err:?}"),
                                        span,
                                    });
                                }
                                Ok(res) => Some(res?),
                            }
                        } else {
                            None
                        };

                        child.ignore_error(false);
                        if let Err(err) = child.wait() {
                            // With `e>|`, `ChildProcess::new` swaps the pipes, so `stdout` holds the stderr.
                            let stderr_msg = match stdout {
                                Some(stdout)
                                    if stderr_msg.is_empty()
                                        && matches!(
                                            caller_stack.pipe_stderr(),
                                            Some(OutDest::Pipe)
                                        )
                                        && !is_piped_dest(caller_stack.pipe_stdout()) =>
                                {
                                    String::from_utf8_lossy(&stdout).into_owned()
                                }
                                _ => stderr_msg,
                            };
                            // Return the intercepted stderr with the failure instead of dropping it.
                            return Err(match err {
                                ShellError::NonZeroExitCode {
                                    exit_code, span, ..
                                } if !stderr_msg.is_empty() => ShellError::NonZeroExitCode {
                                    exit_code,
                                    span,
                                    help: Some(stderr_msg),
                                },
                                err => err,
                            });
                        }

                        let mut child = ChildProcess::from_raw(None, None, None, span);
                        if let Some(stdout) = stdout {
                            child.stdout = Some(ChildPipe::Tee(Box::new(Cursor::new(stdout))));
                        }
                        if !stderr_msg.is_empty() {
                            child.stderr = Some(ChildPipe::Tee(Box::new(Cursor::new(stderr_msg))));
                        }
                        Ok(PipelineData::byte_stream(
                            ByteStream::child(child, span),
                            metadata,
                        ))
                    }
                    Err(stream) => Ok(PipelineData::byte_stream(stream, metadata)),
                }
            }
            Ok(PipelineData::ByteStream(mut stream, metadata)) if ignore_all_errors => {
                // Mark the child so that a non-zero exit code, or termination by a signal
                // (e.g. SIGINT from Ctrl-C or SIGTERM; core dumps are still reported), is
                // ignored regardless of where the stream is consumed. Only reset the engine's
                // interrupt signal when `do -i` drains the stream itself; if a downstream command
                // reads it, Ctrl-C must still stop that command and the script (matching `try`).
                let is_non_child = matches!(
                    stream.source(),
                    ByteStreamSource::Read(_) | ByteStreamSource::File(_)
                );
                #[cfg(feature = "os")]
                if let ByteStreamSource::Child(child) = stream.source_mut() {
                    child.ignore_stdin_errors();
                    child.ignore_error(true);
                    if !is_piped {
                        child.reset_signals_on_interrupt(engine_state.signals().clone());
                    }
                }
                if matches!(stream.source(), ByteStreamSource::Read(_)) {
                    stream = ending_at_read_error(stream);
                }
                let data = PipelineData::byte_stream(stream, metadata);
                if is_piped {
                    Ok(data)
                } else {
                    drain_ignored_stream(data, engine_state, caller_stack, head, is_non_child)
                }
            }
            // `exit` isn't an error, so `--ignore-errors` doesn't apply to it.
            Err(err @ ShellError::Exit { .. }) => Err(err),
            Ok(PipelineData::Value(Value::Error { error, .. }, ..)) if error.is_exit() => {
                Err(*error)
            }
            Err(err) if ignore_all_errors => ignore_error(err, engine_state),
            Ok(PipelineData::Value(Value::Error { error, .. }, ..)) if ignore_all_errors => {
                ignore_error(*error, engine_state)
            }
            Ok(PipelineData::ListStream(stream, metadata)) if ignore_all_errors => {
                // Keep `exit`, pending termination signals, and Ctrl-C intact; map other per-item
                // errors (including externals killed by e.g. SIGKILL/SIGSEGV) to `nothing`.
                let stream = stream.map(move |value| match &value {
                    Value::Error { error, .. }
                        if escapes_ignore_errors(error) || error.is_ctrl_c() =>
                    {
                        value
                    }
                    Value::Error { .. } => Value::nothing(head),
                    _ => value,
                });
                let data = PipelineData::list_stream(stream, metadata);
                if is_piped {
                    Ok(data)
                } else {
                    drain_ignored_stream(data, engine_state, caller_stack, head, true)
                }
            }
            r => r,
        }?;

        let mut output = PipelineExecutionData::from(output);
        #[cfg(feature = "os")]
        if !ignore_all_errors {
            output.exit = exit;
        }
        Ok(output)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Run the closure.",
                example: "do { echo hello }",
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Run a stored first-class closure.",
                example: r#"let text = "I am enclosed"; let hello = {|| echo $text}; do $hello"#,
                result: Some(Value::test_string("I am enclosed")),
            },
            Example {
                description: "Run the closure and ignore both shell and external program errors.",
                example: "do --ignore-errors { thisisnotarealcommand }",
                result: None,
            },
            Example {
                description: "Abort the pipeline if a program returns a non-zero exit code.",
                example: "do --capture-errors { nu --commands 'exit 1' } | myscarycommand",
                result: None,
            },
            Example {
                description: "Run the closure with a positional, type-checked parameter.",
                example: "do {|x:int| 100 + $x } 77",
                result: Some(Value::test_int(177)),
            },
            Example {
                description: "Run the closure with pipeline input.",
                example: "77 | do { 100 + $in }",
                result: Some(Value::test_int(177)),
            },
            Example {
                description: "Run the closure with a default parameter value.",
                example: "77 | do {|x=100| $x + $in }",
                result: Some(Value::test_int(177)),
            },
            Example {
                description: "Run the closure with two positional parameters.",
                example: "do {|x,y| $x + $y } 77 100",
                result: Some(Value::test_int(177)),
            },
            Example {
                description: "Run the closure and keep changes to the environment.",
                example: "do --env { $env.foo = 'bar' }; $env.foo",
                result: Some(Value::test_string("bar")),
            },
        ]
    }
}

mod test {
    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::Do;
        nu_test_support::test().examples(Do)
    }
}
