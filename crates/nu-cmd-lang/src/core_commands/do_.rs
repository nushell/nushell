use nu_engine::{ClosureEvalOnce, command_prelude::*};
#[cfg(feature = "os")]
use nu_protocol::process::{ChildPipe, ChildProcess};
use nu_protocol::{
    ByteStream, ByteStreamSource, PipelineExecutionData, Signals,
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

/// A stream that reads like `stream`, for `do --ignore-errors`, but ends where reading it fails
/// instead of failing. `exit` and pending termination signals still come through.
fn ending_at_read_error(stream: ByteStream, signals: Signals) -> ByteStream {
    let (span, type_) = (stream.span(), stream.type_());
    let known_size = stream.known_size();
    let mut reader = stream.reader();

    // Use `Signals::empty()` on the outer stream so `ByteStream`'s own signal checks don't
    // bypass this wrapper before it can catch and reset an ignored interrupt.
    ByteStream::from_fn(span, Signals::empty(), type_, move |buffer| {
        let Some(active_reader) = &mut reader else {
            return Ok(false);
        };
        loop {
            if signals.interrupted() {
                reader = None;
                if nu_protocol::termination_pending() {
                    return Err(ShellError::Interrupted { span });
                }
                signals.reset();
                return Ok(false);
            }
            match active_reader.fill_buf() {
                Ok([]) if signals.interrupted() => continue,
                Ok([]) => {
                    reader = None;
                    return Ok(false);
                }
                Ok(bytes) => {
                    let len = bytes.len();
                    buffer.extend_from_slice(bytes);
                    active_reader.consume(len);
                    return Ok(true);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    reader = None;
                    return match ShellErrorBridge::try_from(err) {
                        Ok(ShellErrorBridge(err)) if escapes_ignore_errors(&err) => Err(err),
                        Ok(ShellErrorBridge(err)) if err.is_interrupt() => {
                            signals.reset();
                            Ok(false)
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
                        child.wait()?;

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
                // ignored regardless of where the stream is consumed. The exit status is only
                // checked once the stream is drained, which may happen downstream
                // (e.g. `do -i { ... } | collect`) or when collected into a value
                // (e.g. `let x = do -i { ... }`). Without this, those cases would still
                // surface the error even though `-i` was given.
                #[cfg(feature = "os")]
                if let ByteStreamSource::Child(child) = stream.source_mut() {
                    child.ignore_stdin_errors();
                    child.ignore_error(true);
                    child.reset_signals_on_interrupt(engine_state.signals().clone());
                }
                if matches!(stream.source(), ByteStreamSource::Read(_)) {
                    stream = ending_at_read_error(stream, engine_state.signals().clone());
                }
                Ok(PipelineData::byte_stream(stream, metadata))
            }
            // `exit` isn't an error, so `--ignore-errors` doesn't apply to it.
            Err(err @ ShellError::Exit { .. }) => Err(err),
            Ok(PipelineData::Value(Value::Error { error, .. }, ..)) if error.is_exit() => {
                Err(*error)
            }
            Err(err) if ignore_all_errors => {
                if escapes_ignore_errors(&err) {
                    return Err(err);
                }
                if err.is_interrupt() {
                    engine_state.signals().reset();
                }
                Ok(PipelineData::empty())
            }
            Ok(PipelineData::Value(Value::Error { error, .. }, ..)) if ignore_all_errors => {
                if escapes_ignore_errors(&error) {
                    return Err(*error);
                }
                if error.is_interrupt() {
                    engine_state.signals().reset();
                }
                Ok(PipelineData::empty())
            }
            Ok(PipelineData::ListStream(stream, metadata)) if ignore_all_errors => {
                let signals = engine_state.signals().clone();
                let stream = stream.modify(move |mut iter| {
                    let mut interrupted = false;
                    std::iter::from_fn(move || {
                        if interrupted {
                            return None;
                        }
                        let Some(value) = iter.next() else {
                            // `InterruptIter` ends the stream with `None` when interrupted without
                            // yielding a `Value::Error`.
                            if signals.interrupted() {
                                interrupted = true;
                                if nu_protocol::termination_pending() {
                                    return Some(Value::error(
                                        ShellError::Interrupted { span: head },
                                        head,
                                    ));
                                }
                                signals.reset();
                            }
                            return None;
                        };
                        match &value {
                            Value::Error { error, .. } if escapes_ignore_errors(error) => {
                                Some(value)
                            }
                            Value::Error { error, .. } if error.is_interrupt() => {
                                interrupted = true;
                                signals.reset();
                                None
                            }
                            Value::Error { .. } => Some(Value::nothing(head)),
                            _ => Some(value),
                        }
                    })
                });
                Ok(PipelineData::list_stream(stream, metadata))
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
