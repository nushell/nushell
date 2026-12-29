use nu_engine::{command_prelude::*, get_eval_block_with_early_return};
#[cfg(feature = "os")]
use nu_protocol::process::{ChildPipe, check_exit_status_future};
#[cfg(test)]
use nu_protocol::shell_error;
use nu_protocol::{
    ByteStream, ByteStreamSource, OutDest, PipelineMetadata, Signals,
    byte_stream::copy_with_signals,
    engine::{Closure, RunningJob},
    shell_error::{bridge::ShellErrorBridge, io::IoError},
};
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, SyncSender, TrySendError},
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone)]
pub struct Tee;

impl Command for Tee {
    fn name(&self) -> &str {
        "tee"
    }

    fn description(&self) -> &str {
        "Copy a stream to another command in parallel."
    }

    fn extra_description(&self) -> &str {
        "This is useful for doing something else with a stream while still continuing to
use it in your pipeline."
    }

    fn signature(&self) -> Signature {
        Signature::build("tee")
            .input_output_type(Type::Any, Type::Any)
            .switch(
                "stderr",
                "For external commands: copy the standard error stream instead.",
                Some('e'),
            )
            .required(
                "closure",
                SyntaxShape::Closure(None),
                "The other command to send the stream to.",
            )
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "http get http://example.org/ | tee { save example.html }",
                description: "Save a webpage to a file while also printing it.",
                result: None,
            },
            Example {
                example: "nu -c 'print -e error; print ok' | tee --stderr { save error.log } | complete",
                description: "Save error messages from an external command to a file without redirecting them.",
                result: None,
            },
            Example {
                example: "1..100 | tee { each { print } } | math sum | wrap sum",
                description: "Print numbers and their sum.",
                result: None,
            },
            Example {
                example: "100 | tee { 1..$in | print } | $in * 5",
                description: "Do something with a value while also passing it through.",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let from_io_error = IoError::factory(head, None);
        let use_stderr = call.has_flag(engine_state, stack, "stderr")?;

        let closure: Spanned<Closure> = call.req(engine_state, stack, 0)?;
        let closure_span = call.head;
        let closure = closure.item;

        // Propagate an upstream error value directly rather than passing it to the closure
        // or reporting `--stderr` misuse.
        if let PipelineData::Value(Value::Error { error, .. }, _) = input {
            return Err(*error);
        }

        let mut eval_block = {
            let closure_engine_state = engine_state.clone();
            let block = closure_engine_state
                .get_closure_block(&closure, closure_span)?
                .clone();
            let mut closure_stack = stack
                .captures_to_stack_preserve_out_dest(closure.captures)
                .reset_pipes();
            let eval_block_with_early_return = get_eval_block_with_early_return(engine_state);

            move |input| {
                let output = eval_block_with_early_return(
                    &closure_engine_state,
                    &mut closure_stack,
                    &block,
                    input,
                )?;
                // Make sure to drain any iterator produced to avoid unexpected behavior. Do so
                // before waiting for the exit statuses, because an external that fills a pipe
                // nobody reads never exits.
                output.body.drain()?;
                #[cfg(feature = "os")]
                if nu_experimental::PIPE_FAIL.get() {
                    check_exit_status_future(output.exit)?;
                }
                Ok(())
            }
        };

        // Convert values that can be represented as streams into streams so they can be
        // processed in parallel without buffering the entire stream in memory.
        let span = input.span().unwrap_or(head);
        let input = input.into_stream_or_original(engine_state);

        if use_stderr && !matches!(input, PipelineData::ByteStream(..)) {
            return stderr_misuse(span, head);
        }

        match input {
            PipelineData::ByteStream(stream, metadata) => {
                let type_ = stream.type_();

                let info = StreamInfo {
                    span,
                    signals: engine_state.signals().clone(),
                    type_,
                    metadata: metadata.clone(),
                };

                match stream.into_source() {
                    ByteStreamSource::Read(read) => {
                        if use_stderr {
                            return stderr_misuse(span, head);
                        }

                        let running = engine_state.routed_running_job();
                        let tee_thread = spawn_tee(info, running, eval_block)?;
                        let tee = IoTee::new(read, tee_thread);

                        Ok(PipelineData::byte_stream(
                            ByteStream::read(tee, span, engine_state.signals().clone(), type_),
                            metadata,
                        ))
                    }
                    ByteStreamSource::File(file) => {
                        if use_stderr {
                            return stderr_misuse(span, head);
                        }

                        let running = engine_state.routed_running_job();
                        let tee_thread = spawn_tee(info, running, eval_block)?;
                        let tee = IoTee::new(file, tee_thread);

                        Ok(PipelineData::byte_stream(
                            ByteStream::read(tee, span, engine_state.signals().clone(), type_),
                            metadata,
                        ))
                    }
                    #[cfg(feature = "os")]
                    ByteStreamSource::Child(mut child) => {
                        let stderr_thread = if use_stderr {
                            let stderr_thread = if let Some(stderr) = child.stderr.take() {
                                let running = engine_state.routed_running_job();
                                let tee_thread = spawn_tee(info.clone(), running, eval_block)?;
                                let tee = IoTee::new(stderr, tee_thread);
                                match stack.stderr() {
                                    OutDest::Pipe
                                    | OutDest::PipeRaw
                                    | OutDest::PipeSeparate
                                    | OutDest::Value => {
                                        child.stderr = Some(ChildPipe::Tee(Box::new(tee)));
                                        Ok(None)
                                    }
                                    OutDest::Null => {
                                        copy_on_thread(tee, io::sink(), &info).map(Some)
                                    }
                                    OutDest::Print | OutDest::Inherit => {
                                        copy_on_thread(tee, io::stderr(), &info).map(Some)
                                    }
                                    OutDest::File(file) => {
                                        copy_on_thread(tee, file.clone(), &info).map(Some)
                                    }
                                }?
                            } else {
                                None
                            };

                            if let Some(stdout) = child.stdout.take() {
                                match stack.stdout() {
                                    OutDest::Pipe
                                    | OutDest::PipeRaw
                                    | OutDest::PipeSeparate
                                    | OutDest::Value => {
                                        child.stdout = Some(stdout);
                                        Ok(())
                                    }
                                    OutDest::Null => copy_pipe(stdout, io::sink(), &info),
                                    OutDest::Print | OutDest::Inherit => {
                                        copy_pipe(stdout, io::stdout(), &info)
                                    }
                                    OutDest::File(file) => copy_pipe(stdout, file.as_ref(), &info),
                                }?;
                            }

                            stderr_thread
                        } else {
                            let stderr_thread = if let Some(stderr) = child.stderr.take() {
                                let info = info.clone();
                                match stack.stderr() {
                                    OutDest::Pipe
                                    | OutDest::PipeRaw
                                    | OutDest::PipeSeparate
                                    | OutDest::Value => {
                                        child.stderr = Some(stderr);
                                        Ok(None)
                                    }
                                    OutDest::Null => {
                                        copy_pipe_on_thread(stderr, io::sink(), &info).map(Some)
                                    }
                                    OutDest::Print | OutDest::Inherit => {
                                        copy_pipe_on_thread(stderr, io::stderr(), &info).map(Some)
                                    }
                                    OutDest::File(file) => {
                                        copy_pipe_on_thread(stderr, file.clone(), &info).map(Some)
                                    }
                                }?
                            } else {
                                None
                            };

                            if let Some(stdout) = child.stdout.take() {
                                let running = engine_state.routed_running_job();
                                let tee_thread = spawn_tee(info.clone(), running, eval_block)?;
                                let tee = IoTee::new(stdout, tee_thread);
                                match stack.stdout() {
                                    OutDest::Pipe
                                    | OutDest::PipeRaw
                                    | OutDest::PipeSeparate
                                    | OutDest::Value => {
                                        child.stdout = Some(ChildPipe::Tee(Box::new(tee)));
                                        Ok(())
                                    }
                                    OutDest::Null => copy(tee, io::sink(), &info),
                                    OutDest::Print | OutDest::Inherit => {
                                        copy(tee, io::stdout(), &info)
                                    }
                                    OutDest::File(file) => copy(tee, file.as_ref(), &info),
                                }?;
                            }

                            stderr_thread
                        };

                        if child.stdout.is_some() || child.stderr.is_some() {
                            Ok(PipelineData::byte_stream(
                                ByteStream::child(*child, span),
                                metadata,
                            ))
                        } else {
                            if let Some(thread) = stderr_thread {
                                thread.join().unwrap_or_else(|_| Err(panic_error()))?;
                            }
                            child.wait()?;
                            Ok(PipelineData::empty())
                        }
                    }
                }
            }
            PipelineData::ListStream(stream, metadata) => {
                let signals = engine_state.signals().clone();
                let tee_signals = signals.clone();
                let running = engine_state.routed_running_job();
                let metadata_clone = metadata.clone();

                Ok(tee(stream.into_iter(), tee_signals, running, move |rx| {
                    let input = rx.into_pipeline_data_with_metadata(span, signals, metadata_clone);
                    eval_block(input)
                })
                .map_err(&from_io_error)?
                .map(move |result| result.unwrap_or_else(|err| Value::error(err, closure_span)))
                .into_pipeline_data_with_metadata(
                    span,
                    engine_state.signals().clone(),
                    metadata,
                ))
            }
            PipelineData::Empty => {
                eval_block(PipelineData::empty())?;
                Ok(PipelineData::empty())
            }
            PipelineData::Value(value, metadata) => {
                // Evaluate synchronously for a single non-streamable value so the closure
                // finishes before the pipeline continues (avoiding background output races
                // and ensuring closure errors and pipefail propagate).
                eval_block(PipelineData::value(value.clone(), metadata.clone()))?;
                Ok(PipelineData::value(value, metadata))
            }
        }
    }

    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeSeparate), Some(OutDest::PipeSeparate))
    }
}

fn panic_error() -> ShellError {
    ShellError::NushellFailed {
        msg: "A panic occurred on a thread spawned by `tee`".into(),
    }
}

/// Bounded channel capacity for [`TeeIterator`] and [`IoTee`].
///
/// Bounding the channel applies backpressure so an infinite or much faster
/// upstream stream cannot grow memory without limit (for instance while
/// [`TeeIterator::drop`] drains items before the tee closure exits, or when
/// a byte-stream tee closure consumes chunks slower than downstream).
const TEE_CHANNEL_CAPACITY: usize = 1024;

/// Sends `value` on a bounded channel while remaining responsive to interrupt signals.
///
/// Returns `true` if the value was sent, or `false` if the receiver disconnected
/// or `signals` was interrupted before space became available.
fn send_with_signals<T>(tx: &SyncSender<T>, mut value: T, signals: &Signals) -> bool {
    const INITIAL_BACKOFF: Duration = Duration::from_micros(100);
    const MAX_BACKOFF: Duration = Duration::from_millis(10);

    let mut backoff = INITIAL_BACKOFF;
    let mut yielded = false;

    loop {
        if signals.interrupted() {
            return false;
        }
        match tx.try_send(value) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(v)) => {
                value = v;
                if !yielded {
                    yielded = true;
                    thread::yield_now();
                } else {
                    thread::sleep(backoff);
                    backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
                }
            }
        }
    }
}

/// Copies the iterator to a channel on another thread. If an error is produced on that thread,
/// it is embedded in the resulting iterator as an `Err` as soon as possible. When the iterator
/// finishes, it waits for the other thread to finish, also handling any error produced at that
/// point.
fn tee<T, I: Iterator<Item = T>>(
    input: I,
    signals: Signals,
    running: Option<RunningJob>,
    with_cloned_stream: impl FnOnce(mpsc::Receiver<T>) -> Result<(), ShellError> + Send + 'static,
) -> Result<TeeIterator<I>, std::io::Error>
where
    T: Clone + Send + 'static,
{
    // For sending the values to the other thread
    let (tx, rx) = mpsc::sync_channel(TEE_CHANNEL_CAPACITY);

    Ok(TeeIterator {
        thread: Some(thread::Builder::new().name("tee".into()).spawn(move || {
            let _running = running;
            with_cloned_stream(rx)
        })?),
        iter: input.into_iter(),
        tx: Some(tx),
        signals,
    })
}

struct TeeIterator<I: Iterator> {
    thread: Option<JoinHandle<Result<(), ShellError>>>,
    iter: I,
    tx: Option<SyncSender<I::Item>>,
    signals: Signals,
}

impl<I> Iterator for TeeIterator<I>
where
    I: Iterator,
    I::Item: Clone,
{
    type Item = Result<I::Item, ShellError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(thread) = self.thread.take() {
            if thread.is_finished() {
                self.tx = None;
                if let Err(err) = thread.join().unwrap_or_else(|_| Err(panic_error())) {
                    // Embed the error early
                    return Some(Err(err));
                }
            } else {
                self.thread = Some(thread);
            }
        }

        // Get a value from the iterator
        if let Some(value) = self.iter.next() {
            // Send a copy; if the channel is closed or interrupted, stop sending further values.
            if let Some(tx) = &self.tx
                && !send_with_signals(tx, value.clone(), &self.signals)
            {
                self.tx = None;
            }
            Some(Ok(value))
        } else {
            // Close the channel so the stream ends for the other thread
            drop(self.tx.take());
            // Wait for the other thread, and embed any error produced
            self.thread.take().and_then(|t| {
                t.join()
                    .unwrap_or_else(|_| Err(panic_error()))
                    .err()
                    .map(Err)
            })
        }
    }
}

impl<I: Iterator> Drop for TeeIterator<I> {
    fn drop(&mut self) {
        // In case the iterator is dropped without consuming all the input,
        // and the channel is still alive, force-consume the remaining input
        // so the tee closure does not see truncated data.
        if let Some(tx) = self.tx.take() {
            if self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
                while !self.signals.interrupted() {
                    let Some(value) = self.iter.next() else {
                        break;
                    };
                    // Send the input; if the channel is closed or interrupted, stop immediately.
                    if !send_with_signals(&tx, value, &self.signals) {
                        break;
                    }
                }
            }
            // Close the channel before joining so the tee thread sees EOF.
            drop(tx);
        }

        // Wait for the tee thread to finish so it cannot keep writing (e.g. to
        // the terminal or a file) after the pipeline has completed.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn stderr_misuse<T>(span: Span, head: Span) -> Result<T, ShellError> {
    Err(ShellError::UnsupportedInput {
        msg: "--stderr can only be used on external commands".into(),
        input: "the input to `tee` is not an external command".into(),
        msg_span: head,
        input_span: span,
    })
}

struct IoTee<R: Read> {
    reader: Option<R>,
    sender: Option<SyncSender<Vec<u8>>>,
    thread: Option<JoinHandle<Result<(), ShellError>>>,
    signals: Signals,
}

impl<R: Read> IoTee<R> {
    fn new(reader: R, tee: TeeThread) -> Self {
        Self {
            reader: Some(reader),
            sender: Some(tee.sender),
            thread: Some(tee.thread),
            signals: tee.signals,
        }
    }
}

impl<R: Read> Read for IoTee<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(thread) = self.thread.take() {
            if thread.is_finished() {
                self.sender = None;
                if let Err(err) = thread.join().unwrap_or_else(|_| Err(panic_error())) {
                    return Err(ShellErrorBridge(err).into());
                }
            } else {
                self.thread = Some(thread)
            }
        }
        let Some(reader) = self.reader.as_mut() else {
            return Ok(0);
        };
        let len = reader.read(buf)?;
        if len == 0 {
            if !buf.is_empty() {
                self.sender = None;
                if let Some(thread) = self.thread.take()
                    && let Err(err) = thread.join().unwrap_or_else(|_| Err(panic_error()))
                {
                    return Err(ShellErrorBridge(err).into());
                }
            }
        } else if let Some(sender) = self.sender.as_ref()
            && !send_with_signals(sender, buf[..len].to_vec(), &self.signals)
        {
            self.sender = None;
        }
        Ok(len)
    }
}

impl<R: Read> Drop for IoTee<R> {
    fn drop(&mut self) {
        // Close the channel and upstream reader before joining so the tee
        // thread sees EOF and upstream pipes receive SIGPIPE immediately.
        self.sender = None;
        self.reader = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct TeeThread {
    sender: SyncSender<Vec<u8>>,
    thread: JoinHandle<Result<(), ShellError>>,
    signals: Signals,
}

fn spawn_tee(
    info: StreamInfo,
    running: Option<RunningJob>,
    mut eval_block: impl FnMut(PipelineData) -> Result<(), ShellError> + Send + 'static,
) -> Result<TeeThread, ShellError> {
    let (sender, receiver) = mpsc::sync_channel(TEE_CHANNEL_CAPACITY);
    let span = info.span;
    let signals = info.signals.clone();

    let thread = thread::Builder::new()
        .name("tee".into())
        .spawn(move || {
            let _running = running;
            // Propagate signals so the tee thread stops promptly on interrupt
            // instead of draining buffered chunks while `IoTee::drop` joins it.
            let stream = ByteStream::from_iter(receiver, span, info.signals, info.type_);
            eval_block(PipelineData::byte_stream(stream, info.metadata))
        })
        .map_err(|err| {
            IoError::new_with_additional_context(err, span, None, "Could not spawn tee")
        })?;

    Ok(TeeThread {
        sender,
        thread,
        signals,
    })
}

#[derive(Clone)]
struct StreamInfo {
    span: Span,
    signals: Signals,
    type_: ByteStreamType,
    metadata: Option<PipelineMetadata>,
}

fn copy(src: impl Read, dest: impl Write, info: &StreamInfo) -> Result<(), ShellError> {
    copy_with_signals(src, dest, info.span, &info.signals)?;
    Ok(())
}

#[cfg(feature = "os")]
fn copy_pipe(pipe: ChildPipe, dest: impl Write, info: &StreamInfo) -> Result<(), ShellError> {
    match pipe {
        ChildPipe::Pipe(pipe) => copy(pipe, dest, info),
        ChildPipe::Tee(tee) => copy(tee, dest, info),
    }
}

fn copy_on_thread(
    src: impl Read + Send + 'static,
    dest: impl Write + Send + 'static,
    info: &StreamInfo,
) -> Result<JoinHandle<Result<(), ShellError>>, ShellError> {
    let span = info.span;
    let signals = info.signals.clone();
    thread::Builder::new()
        .name("stderr copier".into())
        .spawn(move || {
            copy_with_signals(src, dest, span, &signals)?;
            Ok(())
        })
        .map_err(|err| {
            IoError::new_with_additional_context(err, span, None, "Could not spawn stderr copier")
                .into()
        })
}

#[cfg(feature = "os")]
fn copy_pipe_on_thread(
    pipe: ChildPipe,
    dest: impl Write + Send + 'static,
    info: &StreamInfo,
) -> Result<JoinHandle<Result<(), ShellError>>, ShellError> {
    match pipe {
        ChildPipe::Pipe(pipe) => copy_on_thread(pipe, dest, info),
        ChildPipe::Tee(tee) => copy_on_thread(tee, dest, info),
    }
}

#[test]
fn tee_copies_values_to_other_thread_and_passes_them_through() {
    let (tx, rx) = mpsc::channel();

    let expected_values = vec![1, 2, 3, 4];

    let my_result = tee(
        expected_values.clone().into_iter(),
        Signals::empty(),
        None,
        move |rx| {
            for val in rx {
                let _ = tx.send(val);
            }
            Ok(())
        },
    )
    .expect("io error")
    .collect::<Result<Vec<i32>, ShellError>>()
    .expect("should not produce error");

    assert_eq!(expected_values, my_result);

    let other_threads_result = rx.into_iter().collect::<Vec<_>>();

    assert_eq!(expected_values, other_threads_result);
}

#[test]
#[serial]
fn tee_forwards_errors_back_immediately() {
    use std::time::Duration;
    let slow_input = (0..100).inspect(|_| std::thread::sleep(Duration::from_millis(1)));
    let iter = tee(slow_input, Signals::empty(), None, |_| {
        Err(ShellError::Io(IoError::new_with_additional_context(
            shell_error::io::ErrorKind::from_std(std::io::ErrorKind::Other),
            Span::test_data(),
            None,
            "test",
        )))
    })
    .expect("io error");
    for result in iter {
        if let Ok(val) = result {
            // should not make it to the end
            assert!(val < 99, "the error did not come early enough");
        } else {
            // got the error
            return;
        }
    }
    panic!("never received the error");
}

#[test]
fn tee_waits_for_the_other_thread() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    let waited = Arc::new(AtomicBool::new(false));
    let waited_clone = waited.clone();
    let iter = tee(0..100, Signals::empty(), None, move |_| {
        std::thread::sleep(Duration::from_millis(10));
        waited_clone.store(true, Ordering::Relaxed);
        Err(ShellError::Io(IoError::new_with_additional_context(
            shell_error::io::ErrorKind::from_std(std::io::ErrorKind::Other),
            Span::test_data(),
            None,
            "test",
        )))
    })
    .expect("io error");
    let last = iter.last();
    assert!(waited.load(Ordering::Relaxed), "failed to wait");
    assert!(
        last.is_some_and(|res| res.is_err()),
        "failed to return error from wait"
    );
}

// avoid regression for bug https://github.com/nushell/nushell/issues/17792
#[test]
fn tee_output_is_ignored_but_other_thread_get_values() {
    let (tx, rx) = mpsc::channel();

    let input = 0u32..100u32;
    let expected_values: Vec<_> = input.clone().collect();

    let my_result = tee(input, Signals::empty(), None, move |rx| {
        for val in rx {
            let _ = tx.send(val);
        }
        Ok(())
    })
    .expect("io error")
    // don't take all values, just the first 2
    .take(2)
    .collect::<Result<Vec<_>, ShellError>>()
    .expect("should not produce error");

    // tee was only able to output 2 entries, the others where ignored by us
    assert_eq!(expected_values[0..my_result.len()], my_result);

    let other_threads_result = rx.into_iter().collect::<Vec<_>>();

    // although tee only was able to output 2 values, the inner closure should
    // receive all the values from the input
    assert_eq!(expected_values, other_threads_result);
}

#[test]
fn tee_other_thread_ignore_values_but_output_all_others() {
    let (tx, rx) = mpsc::channel();

    let input = 0u32..100u32;
    let expected_values: Vec<_> = input.clone().collect();

    let my_result = tee(input, Signals::empty(), None, move |rx| {
        for val in rx {
            let _ = tx.send(val);
        }
        Ok(())
    })
    .expect("io error")
    .collect::<Result<Vec<_>, ShellError>>()
    .expect("should not produce error");

    // tee is expect to output all values
    assert_eq!(expected_values, my_result);

    // the other thread will consume only two values
    let other_threads_result = rx.into_iter().take(2).collect::<Vec<_>>();
    assert_eq!(expected_values[0..2], other_threads_result);
}

#[test]
fn tee_drop_waits_for_other_thread() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let finished = Arc::new(AtomicBool::new(false));
    let finished_clone = finished.clone();

    let my_result = tee(0u32..100u32, Signals::empty(), None, move |rx| {
        let count = rx.into_iter().count();
        assert_eq!(count, 100);
        std::thread::sleep(Duration::from_millis(20));
        finished_clone.store(true, Ordering::Release);
        Ok(())
    })
    .expect("io error")
    .take(1)
    .collect::<Result<Vec<_>, ShellError>>()
    .expect("should not produce error");

    assert_eq!(my_result, vec![0]);
    assert!(
        finished.load(Ordering::Acquire),
        "dropping TeeIterator must join the tee thread before returning"
    );
}

#[test]
fn tee_drop_stops_on_signal_with_infinite_stream() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let ctrlc = Arc::new(AtomicBool::new(false));
    let signals = Signals::new(ctrlc.clone());

    let my_result = tee(0u64.., signals, None, move |rx| {
        // Keep draining `rx` until EOF (never breaking early), triggering the
        // interrupt signal once item 10 arrives. `Drop` must stop feeding `0..`
        // when interrupted and close `tx` so this loop terminates cleanly.
        for val in rx {
            if val == 10 {
                ctrlc.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    })
    .expect("io error")
    .take(1)
    .collect::<Result<Vec<_>, ShellError>>()
    .expect("should not produce error");

    assert_eq!(my_result, vec![0]);
}

#[test]
fn tee_drop_does_not_panic_when_other_thread_panics() {
    let iter = tee(0u32..10u32, Signals::empty(), None, |_rx| {
        panic!("intentional tee panic for test");
    })
    .expect("io error");

    // Dropping without draining must join cleanly without propagating the panic.
    drop(iter);
}

#[test]
fn tee_infinite_stream_early_exit_on_both_sides() {
    let (tx, rx) = mpsc::channel();

    let my_result = tee(0u64.., Signals::empty(), None, move |input| {
        if let Some(first) = input.into_iter().next() {
            let _ = tx.send(first);
        }
        Ok(())
    })
    .expect("io error")
    .take(1)
    .collect::<Result<Vec<_>, ShellError>>()
    .expect("should not produce error");

    assert_eq!(my_result, vec![0]);
    assert_eq!(rx.into_iter().collect::<Vec<_>>(), vec![0]);
}

#[test]
fn tee_next_unblocks_on_signal_when_channel_is_full() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let ctrlc = Arc::new(AtomicBool::new(false));
    let signals = Signals::new(ctrlc.clone());
    let (release_tx, release_rx) = mpsc::channel();

    let mut iter = tee(0u64.., signals, None, move |_rx| {
        // Keep `_rx` alive and undrained until the main thread has unblocked.
        let _ = release_rx.recv();
        Ok(())
    })
    .expect("io error");

    // Fill all bounded channel slots while `_rx` drains nothing.
    for expected in 0..TEE_CHANNEL_CAPACITY as u64 {
        let item = iter
            .next()
            .expect("stream should yield item")
            .expect("should not produce error");
        assert_eq!(item, expected);
    }

    let ctrlc_trigger = ctrlc.clone();
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        ctrlc_trigger.store(true, Ordering::Relaxed);
    });

    // The next item hits a full channel and must unblock promptly when `ctrlc` flips.
    let overflow = iter
        .next()
        .expect("stream should yield overflow item")
        .expect("should not produce error");
    assert_eq!(overflow, TEE_CHANNEL_CAPACITY as u64);

    let _ = release_tx.send(());
    drop(iter);
    trigger.join().expect("trigger thread should finish");
}

#[test]
fn tee_drop_unblocks_on_signal_when_channel_is_full() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Clone)]
    struct TrackedItem {
        id: usize,
        on_drop: Option<mpsc::Sender<()>>,
    }

    impl Drop for TrackedItem {
        fn drop(&mut self) {
            if let Some(tx) = self.on_drop.take() {
                let _ = tx.send(());
            }
        }
    }

    let ctrlc = Arc::new(AtomicBool::new(false));
    let signals = Signals::new(ctrlc.clone());
    let (reached_full_tx, reached_full_rx) = mpsc::channel();
    let (unblocked_tx, unblocked_rx) = mpsc::channel();

    let input = (0usize..).map(move |id| {
        if id == TEE_CHANNEL_CAPACITY {
            let _ = reached_full_tx.send(());
            TrackedItem {
                id,
                on_drop: Some(unblocked_tx.clone()),
            }
        } else {
            TrackedItem { id, on_drop: None }
        }
    });

    let mut iter = tee(input, signals, None, move |_rx| {
        // Keep `_rx` alive and undrained until `TeeIterator::drop` aborts the
        // blocked send and drops the overflow item on interrupt.
        let _ = unblocked_rx.recv();
        Ok(())
    })
    .expect("io error");

    let first = iter
        .next()
        .expect("stream should yield first item")
        .expect("should not produce error");
    assert_eq!(first.id, 0);

    let ctrlc_trigger = ctrlc.clone();
    let trigger = thread::spawn(move || {
        let _ = reached_full_rx.recv();
        thread::sleep(Duration::from_millis(20));
        ctrlc_trigger.store(true, Ordering::Relaxed);
    });

    drop(iter);
    trigger.join().expect("trigger thread should finish");
}

#[test]
fn io_tee_read_unblocks_on_signal_when_channel_is_full() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let ctrlc = Arc::new(AtomicBool::new(false));
    let signals = Signals::new(ctrlc.clone());
    let (release_tx, release_rx) = mpsc::channel();

    let info = StreamInfo {
        span: Span::test_data(),
        signals,
        type_: ByteStreamType::Unknown,
        metadata: None,
    };

    let tee_thread = spawn_tee(info, None, move |_data| {
        // Keep the receiver alive and undrained until `IoTee::read` unblocks.
        let _ = release_rx.recv();
        Ok(())
    })
    .expect("spawn_tee should succeed");

    let mut io_tee = IoTee::new(io::repeat(b'x'), tee_thread);
    let mut buf = [0u8; 8];

    for _ in 0..TEE_CHANNEL_CAPACITY {
        let n = io_tee.read(&mut buf).expect("read should succeed");
        assert_eq!(n, buf.len());
    }

    let ctrlc_trigger = ctrlc.clone();
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        ctrlc_trigger.store(true, Ordering::Relaxed);
    });

    let n = io_tee
        .read(&mut buf)
        .expect("read should unblock on signal");
    assert_eq!(n, buf.len());

    let _ = release_tx.send(());
    drop(io_tee);
    trigger.join().expect("trigger thread should finish");
}

#[test]
fn io_tee_drop_closes_reader_before_joining_tee_thread() {
    struct DropNotifyingReader {
        dropped_tx: Option<mpsc::Sender<()>>,
    }

    impl Read for DropNotifyingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            buf[0] = b'a';
            Ok(1)
        }
    }

    impl Drop for DropNotifyingReader {
        fn drop(&mut self) {
            if let Some(tx) = self.dropped_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let (saw_drop_tx, saw_drop_rx) = mpsc::channel();

    let info = StreamInfo {
        span: Span::test_data(),
        signals: Signals::empty(),
        type_: ByteStreamType::Unknown,
        metadata: None,
    };

    let tee_thread = spawn_tee(info, None, move |_data| {
        // Block until the reader is dropped; this would time out if `IoTee::drop`
        // waited on `thread.join()` before dropping `self.reader`.
        let saw_drop = dropped_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        let _ = saw_drop_tx.send(saw_drop);
        Ok(())
    })
    .expect("spawn_tee should succeed");

    let mut io_tee = IoTee::new(
        DropNotifyingReader {
            dropped_tx: Some(dropped_tx),
        },
        tee_thread,
    );
    let mut buf = [0u8; 1];
    assert_eq!(io_tee.read(&mut buf).expect("read should succeed"), 1);

    drop(io_tee);

    assert!(
        saw_drop_rx.recv().expect("tee thread should report result"),
        "IoTee::drop must drop reader before joining the tee thread"
    );
}

#[test]
fn spawn_tee_propagates_signals_to_byte_stream() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let ctrlc = Arc::new(AtomicBool::new(false));
    let signals = Signals::new(ctrlc.clone());
    let (start_tx, start_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();

    let info = StreamInfo {
        span: Span::test_data(),
        signals,
        type_: ByteStreamType::String,
        metadata: None,
    };

    let tee_thread = spawn_tee(info, None, move |data| {
        let _ = start_rx.recv();
        let PipelineData::ByteStream(stream, _) = data else {
            panic!("expected ByteStream");
        };
        let res = stream.into_bytes();
        let interrupted = matches!(res, Err(ShellError::Interrupted { .. }));
        let _ = result_tx.send(interrupted);
        res.map(|_| ())
    })
    .expect("spawn_tee should succeed");

    let mut io_tee = IoTee::new(io::repeat(b'a'), tee_thread);
    let mut buf = [0u8; 64];
    for _ in 0..16 {
        assert_eq!(
            io_tee.read(&mut buf).expect("read should succeed"),
            buf.len()
        );
    }

    // Trigger Ctrl-C before releasing the tee thread so the buffered ByteStream
    // must abort with an interrupt error rather than draining queued chunks.
    ctrlc.store(true, Ordering::Relaxed);
    let _ = start_tx.send(());
    drop(io_tee);

    assert!(
        result_rx.recv().expect("tee thread should report result"),
        "ByteStream in spawn_tee must observe signals and abort on interrupt"
    );
}

#[test]
fn test_examples() -> nu_test_support::Result {
    nu_test_support::test().examples(Tee)
}
