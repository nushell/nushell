use super::pipe::{ChildPipeReader, OpenPipeInterrupt};
use crate::{
    ShellError, Signals, Span,
    byte_stream::convert_file,
    engine::{EngineState, FrozenJob, Job, JobOutputWriter},
    shell_error::{bridge::ShellErrorBridge, generic::GenericError, io::IoError},
};
use nu_system::{ExitStatus, ForegroundChild, ForegroundWaitStatus};

use os_pipe::PipeReader;
use std::{
    fmt::Debug,
    io::{self, IsTerminal, Read, Write},
    sync::mpsc::{self, Receiver, RecvError, TryRecvError},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

/// Check the exit status of each pipeline element.
///
/// This is used to implement pipefail.
#[cfg(feature = "os")]
pub fn check_exit_status_future(
    exit_status: Vec<Option<ExitStatusGuard>>,
) -> Result<(), ShellError> {
    for one_status in exit_status.into_iter().rev().flatten() {
        check_exit_status_future_ok(one_status)?
    }
    Ok(())
}

pub(crate) fn check_exit_status_future_ok(
    exit_status_guard: ExitStatusGuard,
) -> Result<(), ShellError> {
    let ignore_error = {
        let guard = exit_status_guard
            .ignore_error
            .lock()
            .expect("lock ignore_error should success");
        *guard
    };
    let mut future = exit_status_guard
        .exit_status_future
        .lock()
        .expect("lock exit_status_future should success");
    let span = exit_status_guard.span.unwrap_or_default();
    let exit_status = future.wait(span)?;
    check_ok(exit_status, ignore_error, span)
}

pub fn check_ok(status: ExitStatus, ignore_error: bool, span: Span) -> Result<(), ShellError> {
    match status {
        ExitStatus::Exited(exit_code) => {
            if ignore_error {
                Ok(())
            } else if let Ok(exit_code) = exit_code.try_into() {
                Err(ShellError::NonZeroExitCode {
                    exit_code,
                    span,
                    help: None,
                })
            } else {
                Ok(())
            }
        }
        #[cfg(unix)]
        ExitStatus::Signaled {
            signal,
            core_dumped,
        } => {
            use nix::sys::signal::Signal;

            let sig = Signal::try_from(signal);

            if sig == Ok(Signal::SIGPIPE) || (ignore_error && !core_dumped) {
                // Processes often exit with SIGPIPE, but this is not an error condition.
                Ok(())
            } else {
                let signal_name = sig.map(Signal::as_str).unwrap_or("unknown signal").into();
                Err(if core_dumped {
                    ShellError::CoreDumped {
                        signal_name,
                        signal,
                        span,
                    }
                } else {
                    ShellError::TerminatedBySignal {
                        signal_name,
                        signal,
                        span,
                    }
                })
            }
        }
    }
}

/// A wrapper for both `exit_status_future: Arc<Mutex<ExitStatusFuture>>`
/// and `ignore_error: Arc<Mutex<bool>>`
///
/// It's useful for `pipefail` feature, which tracks exit status code with potentially
/// ignore the error.
#[derive(Debug)]
pub struct ExitStatusGuard {
    pub exit_status_future: Arc<Mutex<ExitStatusFuture>>,
    pub ignore_error: Arc<Mutex<bool>>,
    pub span: Option<Span>,
}

impl ExitStatusGuard {
    pub fn new(
        exit_status_future: Arc<Mutex<ExitStatusFuture>>,
        ignore_error: Arc<Mutex<bool>>,
    ) -> Self {
        Self {
            exit_status_future,
            ignore_error,
            span: None,
        }
    }

    pub fn with_span(self, span: Span) -> Self {
        Self {
            exit_status_future: self.exit_status_future,
            ignore_error: self.ignore_error,
            span: Some(span),
        }
    }
}

#[derive(Debug)]
pub enum ExitStatusFuture {
    Finished(Result<ExitStatus, Box<ShellError>>),
    Running(Receiver<io::Result<ExitStatus>>),
}

impl ExitStatusFuture {
    pub fn wait(&mut self, span: Span) -> Result<ExitStatus, ShellError> {
        match self {
            ExitStatusFuture::Finished(Ok(status)) => Ok(*status),
            ExitStatusFuture::Finished(Err(err)) => Err(err.as_ref().clone()),
            ExitStatusFuture::Running(receiver) => {
                let code = match receiver.recv() {
                    #[cfg(unix)]
                    Ok(Ok(
                        status @ ExitStatus::Signaled {
                            core_dumped: true, ..
                        },
                    )) => check_ok(status, false, span).map(|()| status),
                    Ok(Ok(status)) => Ok(status),
                    Ok(Err(err)) => Err(ShellError::Io(IoError::new_with_additional_context(
                        err,
                        span,
                        None,
                        "failed to get exit code",
                    ))),
                    Err(err @ RecvError) => Err(ShellError::Generic(GenericError::new(
                        err.to_string(),
                        "failed to get exit code",
                        span,
                    ))),
                };

                *self = ExitStatusFuture::Finished(code.clone().map_err(Box::new));

                code
            }
        }
    }

    fn try_wait(&mut self, span: Span) -> Result<Option<ExitStatus>, ShellError> {
        match self {
            ExitStatusFuture::Finished(Ok(code)) => Ok(Some(*code)),
            ExitStatusFuture::Finished(Err(err)) => Err(err.as_ref().clone()),
            ExitStatusFuture::Running(receiver) => {
                let code = match receiver.try_recv() {
                    Ok(Ok(status)) => Ok(Some(status)),
                    Ok(Err(err)) => Err(ShellError::Generic(GenericError::new(
                        err.to_string(),
                        "failed to get exit code",
                        span,
                    ))),
                    Err(TryRecvError::Disconnected) => Err(ShellError::Generic(GenericError::new(
                        "receiver disconnected",
                        "failed to get exit code",
                        span,
                    ))),
                    Err(TryRecvError::Empty) => Ok(None),
                };

                if let Some(code) = code.clone().transpose() {
                    *self = ExitStatusFuture::Finished(code.map_err(Box::new));
                }

                code
            }
        }
    }
}

#[derive(derive_more::Debug)]
pub enum ChildPipe {
    #[debug("ChildPipe::Pipe")]
    Pipe(ChildPipeReader),

    #[debug("ChildPipe::Tee")]
    Tee(Box<dyn Read + Send + 'static>),
}

impl From<PipeReader> for ChildPipe {
    fn from(pipe: PipeReader) -> Self {
        Self::Pipe(pipe.into())
    }
}

impl Read for ChildPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            ChildPipe::Pipe(pipe) => pipe.read(buf),
            ChildPipe::Tee(tee) => tee.read(buf),
        }
    }
}

/// How the thread that feeds a child's stdin got on, for a child that has such a thread.
#[derive(Debug, Clone)]
struct StdinFeed {
    /// That thread has nobody to return its error to, so it leaves the error here.
    failure: Arc<OnceLock<ShellError>>,
    /// Set by `do --ignore-errors`. Doesn't apply to `exit`, which isn't an error.
    ignore_errors: bool,
    /// Signals to reset when `do --ignore-errors` swallows an interrupt from feeding stdin.
    ///
    /// `None` when `do --ignore-errors` hands this child's stream to a downstream command:
    /// Ctrl-C must then still stop the downstream command and the script, matching `try`.
    signals: Option<Signals>,
}

impl StdinFeed {
    fn check(&self) -> Result<(), ShellError> {
        let Some(error) = self.failure.get() else {
            return Ok(());
        };
        if !self.ignore_errors
            || error.is_exit()
            || (error.is_interrupt() && crate::termination_pending())
        {
            return Err(error.clone());
        }
        if error.is_ctrl_c() {
            if let Some(signals) = &self.signals {
                signals.reset();
                return Ok(());
            }
            return Err(error.clone());
        }
        Ok(())
    }
}

/// Reads a child's stdout, then fails at the end of it if feeding the child's stdin failed.
struct StdoutThenStdinFeed {
    stdout: ChildPipe,
    /// Check the feed at the first EOF so a reader that retries sees the error only once.
    stdin: Option<StdinFeed>,
}

impl Read for StdoutThenStdinFeed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.stdout.read(buf)?;
        if read == 0
            && !buf.is_empty()
            && let Some(stdin) = self.stdin.take()
        {
            stdin.check().map_err(ShellErrorBridge)?;
        }
        Ok(read)
    }
}

#[derive(Debug)]
pub struct ChildProcess {
    pub stdout: Option<ChildPipe>,
    pub stderr: Option<ChildPipe>,
    exit_status: Arc<Mutex<ExitStatusFuture>>,
    ignore_error: Arc<Mutex<bool>>,
    /// Signals to reset when `do --ignore-errors` swallows a signal-terminated child.
    #[cfg(unix)]
    signals: Signals,
    /// Pid of the process, when it was spawned by the shell. Lets a consumer
    /// that stops reading early (an interactive viewer) kill a producer that
    /// would otherwise keep the pipeline waiting on its exit status.
    pid: Option<u32>,
    /// Set once the process has exited, even if others still have its output pipes open.
    exited: Arc<AtomicBool>,
    stdin: Option<StdinFeed>,
    span: Span,
}

/// A wrapper for a closure that runs once the shell finishes waiting on the process.
#[derive(derive_more::Debug)]
#[debug("<wait_callback>")]
pub struct PostWaitCallback(pub Box<dyn FnOnce(ForegroundWaitStatus) + Send>);

impl PostWaitCallback {
    pub fn new<F>(f: F) -> Self
    where
        F: FnOnce(ForegroundWaitStatus) + Send + 'static,
    {
        PostWaitCallback(Box::new(f))
    }

    /// Creates a PostWaitCallback that creates a frozen job in the job table
    /// if the incoming wait status indicates that the job was frozen.
    ///
    /// If `child_pid` is provided, the returned callback will also remove
    /// it from the pid list of the current running job.
    ///
    /// The given `description` argument will be used as the description for the newly created job table entry.
    pub fn for_job_control(
        engine_state: &EngineState,
        child_pid: Option<u32>,
        description: Option<String>,
    ) -> Self {
        let this_job = engine_state.current_thread_job().cloned();
        let jobs = engine_state.jobs.clone();
        let is_interactive = engine_state.is_interactive;
        let job_output = engine_state
            .routes_output_to_job_output()
            .then(|| Arc::clone(&engine_state.job_output));

        PostWaitCallback::new(move |status| {
            if let (Some(this_job), Some(child_pid)) = (this_job, child_pid) {
                this_job.remove_pid(child_pid);
            }

            if let ForegroundWaitStatus::Frozen(unfreeze) = status {
                let mut jobs = jobs.lock().expect("jobs lock is poisoned!");

                let job_id = jobs.add_job(Job::Frozen(FrozenJob {
                    unfreeze,
                    description,
                }));

                if is_interactive {
                    let mut writer =
                        JobOutputWriter::new(job_output.as_deref(), std::io::stdout(), |s| {
                            s.is_terminal() && std::io::stderr().is_terminal()
                        });
                    let _ =
                        writer.write_all(format!("\nJob {} is frozen\n", job_id.get()).as_bytes());
                    let _ = writer.flush();
                }
            }
        })
    }
}

impl ChildProcess {
    pub fn new(
        mut child: ForegroundChild,
        reader: Option<PipeReader>,
        swap: bool,
        span: Span,
        callback: Option<PostWaitCallback>,
    ) -> Result<Self, ShellError> {
        let (stdout, stderr) = match reader {
            Some(combined) => (Some(combined), None),
            None => {
                let stdout = child.as_mut().stdout.take().map(convert_file);
                let stderr = child.as_mut().stderr.take().map(convert_file);

                if swap {
                    (stderr, stdout)
                } else {
                    (stdout, stderr)
                }
            }
        };
        let pid = child.pid();

        // Create a thread to wait for the exit status.
        let (exit_status_sender, exit_status) = mpsc::channel();
        let exited = Arc::new(AtomicBool::new(false));
        let set_exited = exited.clone();

        thread::Builder::new()
            .name("exit status waiter".into())
            .spawn(move || {
                let matched = match child.wait() {
                    // there are two possible outcomes when we `wait` for a process to finish:
                    // 1. the process finishes as usual
                    // 2. (unix only) the process gets signaled with SIGTSTP
                    //
                    // in the second case, although the process may still be alive in a
                    // cryonic state, we explicitly treat as it has finished with exit code 0
                    // for the sake of the current pipeline
                    Ok(wait_status) => {
                        let next = match &wait_status {
                            ForegroundWaitStatus::Frozen(_) => ExitStatus::Exited(0),
                            ForegroundWaitStatus::Finished(exit_status) => *exit_status,
                        };

                        if let Some(callback) = callback {
                            (callback.0)(wait_status);
                        }

                        Ok(next)
                    }
                    Err(err) => Err(err),
                };

                // Drop `ForegroundChild` before signaling exit so the terminal is already
                // back with Nu when a waiter unblocks.
                drop(child);
                set_exited.store(true, Ordering::Release);
                exit_status_sender.send(matched)
            })
            .map_err(|err| {
                IoError::new_with_additional_context(
                    err,
                    span,
                    None,
                    "Could now spawn exit status waiter",
                )
            })?;

        let mut this = Self::from_raw(stdout, stderr, Some(exit_status), span);
        this.pid = Some(pid);
        this.exited = exited;
        Ok(this)
    }

    pub fn from_raw(
        stdout: Option<PipeReader>,
        stderr: Option<PipeReader>,
        exit_status: Option<Receiver<io::Result<ExitStatus>>>,
        span: Span,
    ) -> Self {
        Self {
            stdout: stdout.map(Into::into),
            stderr: stderr.map(Into::into),
            exit_status: Arc::new(Mutex::new(
                exit_status
                    .map(ExitStatusFuture::Running)
                    .unwrap_or(ExitStatusFuture::Finished(Ok(ExitStatus::Exited(0)))),
            )),
            ignore_error: Arc::new(Mutex::new(false)),
            #[cfg(unix)]
            signals: Signals::empty(),
            pid: None,
            exited: Arc::new(AtomicBool::new(false)),
            stdin: None,
            span,
        }
    }

    /// The process id, if this child was spawned by the shell.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Lets an interrupt end reads of stdout and stderr once the process has exited.
    ///
    /// Something the process left running in the background can keep the pipes open for as long as
    /// it likes. Without this, there is no way to stop waiting for it. Only works on Unix.
    pub fn with_signals(mut self, signals: &Signals) -> Self {
        let interrupt = OpenPipeInterrupt {
            signals: signals.clone(),
            child_exited: self.exited.clone(),
            span: self.span,
            read_since: 0,
        };
        for pipe in [&mut self.stdout, &mut self.stderr].into_iter().flatten() {
            if let ChildPipe::Pipe(pipe) = pipe {
                pipe.set_interrupt(interrupt.clone());
            }
        }
        self
    }

    /// Reports `failure`, once it's set, as the failure of this child, after the child finishes.
    ///
    /// This is for a thread that feeds the child's stdin. To make sure the failure is seen, set it
    /// before closing stdin: a child can't get to the end of its input before that. A child that
    /// exits without reading its input isn't held up, so a later failure then goes unreported.
    pub fn with_stdin_failure(mut self, failure: Option<Arc<OnceLock<ShellError>>>) -> Self {
        self.stdin = failure.map(|failure| StdinFeed {
            failure,
            ignore_errors: false,
            signals: None,
        });
        self
    }

    /// Whether the shell feeds this child's stdin, as set up by
    /// [`with_stdin_failure`](Self::with_stdin_failure).
    pub fn is_stdin_fed(&self) -> bool {
        self.stdin.is_some()
    }

    /// Stops reporting a failure to feed stdin, unless the failure is an `exit` or Ctrl-C.
    ///
    /// Call [`reset_signals_on_interrupt`](Self::reset_signals_on_interrupt) as well when
    /// `do --ignore-errors` drains the child itself and should also swallow Ctrl-C.
    pub fn ignore_stdin_errors(&mut self) {
        if let Some(stdin) = &mut self.stdin {
            stdin.ignore_errors = true;
        }
    }

    /// Resets `signals` when an ignored interrupt ends this process or its stdin feed, so later
    /// commands aren't interrupted by the same signal.
    pub fn reset_signals_on_interrupt(&mut self, signals: Signals) {
        #[cfg(unix)]
        {
            if let Some(stdin) = &mut self.stdin {
                stdin.signals = Some(signals.clone());
            }
            self.signals = signals;
        }
        #[cfg(not(unix))]
        if let Some(stdin) = &mut self.stdin {
            stdin.signals = Some(signals);
        }
    }

    /// Takes stdout for a reader that won't wait for the process. Since nothing will check on the
    /// process after that, a failure to feed stdin comes at the end of what stdout reads.
    pub(crate) fn take_stdout_to_read(&mut self) -> Option<ChildPipe> {
        let stdout = self.stdout.take()?;
        Some(match self.stdin.clone() {
            Some(stdin) => ChildPipe::Tee(Box::new(StdoutThenStdinFeed {
                stdout,
                stdin: Some(stdin),
            })),
            None => stdout,
        })
    }

    pub fn ignore_error(&mut self, ignore: bool) -> &mut Self {
        {
            let mut ignore_error = self.ignore_error.lock().expect("lock should success");
            *ignore_error = ignore;
        }
        self
    }

    /// Whether a failure of the process is ignored.
    pub fn ignores_error(&self) -> bool {
        *self.ignore_error.lock().expect("lock should success")
    }

    pub fn span(&self) -> Span {
        self.span
    }

    pub fn into_bytes(mut self) -> Result<Vec<u8>, ShellError> {
        if self.stderr.is_some() {
            debug_assert!(false, "stderr should not exist");
            return Err(ShellError::Generic(GenericError::new(
                "internal error",
                "stderr should not exist",
                self.span,
            )));
        }

        let bytes = (self.stdout.take())
            .map(collect_bytes)
            .transpose()
            .map_err(|err| ShellErrorBridge::unpack(err, self.span))?
            .unwrap_or_default();

        self.check_exit()?;

        Ok(bytes)
    }

    pub fn wait(mut self) -> Result<(), ShellError> {
        let span = self.span;
        let from_io_error = |err| ShellErrorBridge::unpack(err, span);
        if let Some(stdout) = self.stdout.take() {
            let stderr = self
                .stderr
                .take()
                .map(|stderr| {
                    thread::Builder::new()
                        .name("stderr consumer".into())
                        .spawn(move || consume_pipe(stderr))
                })
                .transpose()
                .map_err(from_io_error)?;

            let res = consume_pipe(stdout);

            if let Some(handle) = stderr {
                handle
                    .join()
                    .map_err(|e| match e.downcast::<io::Error>() {
                        Ok(io) => from_io_error(*io),
                        Err(err) => ShellError::Generic(GenericError::new(
                            "Unknown error",
                            format!("{err:?}"),
                            self.span,
                        )),
                    })?
                    .map_err(from_io_error)?;
            }

            res.map_err(from_io_error)?;
        } else if let Some(stderr) = self.stderr.take() {
            consume_pipe(stderr).map_err(from_io_error)?;
        }
        self.check_exit()
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, ShellError> {
        let mut exit_status = self
            .exit_status
            .lock()
            .expect("lock exit_status future should success");
        exit_status.try_wait(self.span)
    }

    pub fn wait_with_output(self) -> Result<ProcessOutput, ShellError> {
        let (stdout, stderr) = collect_pipes(self.stdout, self.stderr, self.span)?;

        let mut exit_status = self
            .exit_status
            .lock()
            .expect("lock exit_status future should success");
        let exit_status = exit_status.wait(self.span)?;

        if let Some(stdin) = &self.stdin {
            stdin.check()?;
        }

        Ok(ProcessOutput {
            stdout,
            stderr,
            exit_status,
        })
    }

    /// Reads stdout and stderr to the end and waits for the child, then puts what was read
    /// back so it can still be read, e.g. by a command that wants the stderr of a child whose
    /// output had to be collected first. Fails like [`into_bytes`](Self::into_bytes) if the
    /// child did.
    pub fn buffer_output(&mut self) -> Result<(), ShellError> {
        self.buffer_pipes()?;
        // The process has exited, so there is nothing left to kill.
        self.pid = None;

        self.check_exit()
    }

    /// Reads stdout and stderr to the end, without waiting for the child, and puts what was read
    /// back so it can still be read. Both are read at the same time, so the child can't block on
    /// one pipe while the other one is being read.
    pub fn buffer_pipes(&mut self) -> Result<(), ShellError> {
        let (stdout, stderr) = collect_pipes(self.stdout.take(), self.stderr.take(), self.span)?;
        self.stdout = stdout.map(replay);
        self.stderr = stderr.map(replay);
        Ok(())
    }

    /// A copy of the process without its stderr, which reads the same stdout from memory and
    /// shares the exit status. Both pipes are read into memory to make it, so the child can't
    /// block, and they still read the same afterwards.
    pub fn copy_stdout(&mut self) -> Result<Self, ShellError> {
        let (stdout, stderr) = collect_pipes(self.stdout.take(), self.stderr.take(), self.span)?;
        self.stdout = stdout.clone().map(replay);
        self.stderr = stderr.map(replay);
        Ok(Self {
            stdout: stdout.map(replay),
            stderr: None,
            exit_status: self.exit_status.clone(),
            ignore_error: self.ignore_error.clone(),
            #[cfg(unix)]
            signals: self.signals.clone(),
            pid: None,
            exited: self.exited.clone(),
            stdin: self.stdin.clone(),
            span: self.span,
        })
    }

    /// Wait for the process, then return an error if it failed, unless its errors are ignored.
    ///
    /// A failure to feed its stdin comes first, as it may be why the process failed. It isn't the
    /// process's own error, so ignoring those doesn't ignore it.
    fn check_exit(&self) -> Result<(), ShellError> {
        let ignore_error = self.ignores_error();
        let mut exit_status = self
            .exit_status
            .lock()
            .expect("lock exit_status future should success");
        let exit_status = exit_status.wait(self.span)?;

        if let Some(stdin) = &self.stdin {
            stdin.check()?;
        }

        let result = check_ok(exit_status, ignore_error, self.span);
        #[cfg(unix)]
        if result.is_ok()
            && ignore_error
            && matches!(
                exit_status,
                ExitStatus::Signaled {
                    signal,
                    core_dumped: false,
                } if signal != nix::libc::SIGPIPE
            )
            && !crate::termination_pending()
        {
            self.signals.reset();
        }
        result
    }

    pub fn clone_exit_status_future(&self) -> Arc<Mutex<ExitStatusFuture>> {
        self.exit_status.clone()
    }

    pub fn clone_ignore_error(&self) -> Arc<Mutex<bool>> {
        self.ignore_error.clone()
    }
}

/// Stdout and stderr as read by [`collect_pipes`], for the pipes the child had.
type PipeOutput = (Option<Vec<u8>>, Option<Vec<u8>>);

/// Reads both pipes to the end. With two, stderr is read on its own thread, so a child that
/// fills one pipe can't block while the other one is being read.
fn collect_pipes(
    stdout: Option<ChildPipe>,
    stderr: Option<ChildPipe>,
    span: Span,
) -> Result<PipeOutput, ShellError> {
    let from_io_error = |err| ShellErrorBridge::unpack(err, span);

    Ok(match (stdout, stderr) {
        (None, None) => (None, None),
        (None, Some(stderr)) => (None, Some(collect_bytes(stderr).map_err(from_io_error)?)),
        (Some(stdout), None) => (Some(collect_bytes(stdout).map_err(from_io_error)?), None),
        (Some(stdout), Some(stderr)) => {
            let stderr = thread::Builder::new()
                .spawn(move || collect_bytes(stderr))
                .map_err(from_io_error)?;

            let stdout = collect_bytes(stdout).map_err(from_io_error)?;

            let stderr = stderr
                .join()
                .map_err(|e| match e.downcast::<io::Error>() {
                    Ok(io) => from_io_error(*io),
                    Err(err) => ShellError::Generic(GenericError::new(
                        "Unknown error",
                        format!("{err:?}"),
                        span,
                    )),
                })?
                .map_err(from_io_error)?;

            (Some(stdout), Some(stderr))
        }
    })
}

/// A pipe that reads `buf` from memory, for output that was read ahead of its reader.
fn replay(buf: Vec<u8>) -> ChildPipe {
    ChildPipe::Tee(Box::new(io::Cursor::new(buf)))
}

fn collect_bytes(pipe: ChildPipe) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    match pipe {
        ChildPipe::Pipe(mut pipe) => pipe.read_to_end(&mut buf),
        ChildPipe::Tee(mut tee) => tee.read_to_end(&mut buf),
    }?;
    Ok(buf)
}

fn consume_pipe(pipe: ChildPipe) -> io::Result<()> {
    match pipe {
        ChildPipe::Pipe(mut pipe) => io::copy(&mut pipe, &mut io::sink()),
        ChildPipe::Tee(mut tee) => io::copy(&mut tee, &mut io::sink()),
    }?;
    Ok(())
}

pub struct ProcessOutput {
    pub stdout: Option<Vec<u8>>,
    pub stderr: Option<Vec<u8>>,
    pub exit_status: ExitStatus,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A pipe holding `bytes`, with the write end closed.
    fn pipe_with(bytes: &[u8]) -> PipeReader {
        let (reader, mut writer) = os_pipe::pipe().expect("create pipe");
        writer.write_all(bytes).expect("write pipe");
        reader
    }

    #[test]
    fn stdout_reports_a_failed_stdin_feed_once_at_eof() {
        let span = Span::test_data();
        let failure = Arc::new(OnceLock::from(ShellError::NonUtf8 { span }));
        let mut child = ChildProcess::from_raw(Some(pipe_with(b"x")), None, None, span)
            .with_stdin_failure(Some(failure));
        let mut stdout = child.take_stdout_to_read().expect("stdout");
        let mut buf = [0];
        stdout.read_exact(&mut buf).expect("read stdout");
        assert_eq!(buf, *b"x");
        // Reading into an empty buffer doesn't tell us whether stdout has ended.
        assert_eq!(stdout.read(&mut []).expect("empty read"), 0);
        let err = stdout.read(&mut buf).expect_err("stdin failure");
        assert!(matches!(
            ShellErrorBridge::unpack(err, span),
            ShellError::NonUtf8 { .. }
        ));
        assert_eq!(stdout.read(&mut buf).expect("EOF"), 0);
    }

    #[test]
    fn buffer_pipes_keeps_both_outputs_readable() {
        let mut child = ChildProcess::from_raw(
            Some(pipe_with(b"out")),
            Some(pipe_with(b"err")),
            None,
            Span::test_data(),
        );
        child.buffer_pipes().expect("buffer_pipes");
        let output = child.wait_with_output().expect("wait_with_output");
        assert_eq!(output.stdout.as_deref(), Some(&b"out"[..]));
        assert_eq!(output.stderr.as_deref(), Some(&b"err"[..]));
    }

    #[test]
    fn copy_stdout_leaves_the_process_output_alone() {
        let mut child = ChildProcess::from_raw(
            Some(pipe_with(b"out")),
            Some(pipe_with(b"err")),
            None,
            Span::test_data(),
        );
        let copy = child.copy_stdout().expect("copy stdout");
        assert!(copy.stderr.is_none());
        assert_eq!(copy.into_bytes().expect("copy into_bytes"), b"out");

        let output = child.wait_with_output().expect("wait_with_output");
        assert_eq!(output.stdout.as_deref(), Some(&b"out"[..]));
        assert_eq!(output.stderr.as_deref(), Some(&b"err"[..]));
    }

    #[cfg(unix)]
    #[test]
    fn wait_caches_core_dump_error() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok::<ExitStatus, io::Error>(ExitStatus::Signaled {
            signal: 6,
            core_dumped: true,
        }))
        .expect("send exit status");
        drop(tx);

        let mut future = ExitStatusFuture::Running(rx);
        let span = Span::test_data();

        let first = future.wait(span).expect_err("core dumped error");
        assert!(matches!(first, ShellError::CoreDumped { signal: 6, .. }));
        let second = future.wait(span).expect_err("cached core dumped error");
        assert_eq!(first, second);
        assert_eq!(future.try_wait(span).expect_err("cached poll error"), first);
        assert!(matches!(future, ExitStatusFuture::Finished(Err(_))));
    }

    #[cfg(unix)]
    #[test]
    fn ignored_signaled_child_resets_signals() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok::<ExitStatus, io::Error>(ExitStatus::Signaled {
            signal: nix::libc::SIGINT,
            core_dumped: false,
        }))
        .expect("send exit status");
        drop(tx);

        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let mut child = ChildProcess::from_raw(None, None, Some(rx), Span::test_data());
        child.ignore_error(true);
        child.reset_signals_on_interrupt(signals.clone());

        child.wait().expect("ignored signal should succeed");
        assert!(!signals.interrupted());
    }

    #[cfg(unix)]
    #[test]
    fn sigpipe_child_does_not_reset_signals() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok::<ExitStatus, io::Error>(ExitStatus::Signaled {
            signal: nix::libc::SIGPIPE,
            core_dumped: false,
        }))
        .expect("send exit status");
        drop(tx);

        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let mut child = ChildProcess::from_raw(None, None, Some(rx), Span::test_data());
        child.ignore_error(true);
        child.reset_signals_on_interrupt(signals.clone());

        child.wait().expect("SIGPIPE should succeed");
        assert!(signals.interrupted());
    }

    #[test]
    fn ignored_stdin_interrupt_resets_signals() {
        let failure = Arc::new(OnceLock::new());
        let _ = failure.set(ShellError::Interrupted {
            span: Span::test_data(),
        });
        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let mut child = ChildProcess::from_raw(None, None, None, Span::test_data())
            .with_stdin_failure(Some(failure));
        child.ignore_stdin_errors();
        child.reset_signals_on_interrupt(signals.clone());

        child
            .wait()
            .expect("ignored stdin interrupt should succeed");
        assert!(!signals.interrupted());
    }

    #[test]
    fn ignored_stdin_interrupt_without_signals_returns_error() {
        let failure = Arc::new(OnceLock::new());
        let _ = failure.set(ShellError::Interrupted {
            span: Span::test_data(),
        });
        let mut child = ChildProcess::from_raw(None, None, None, Span::test_data())
            .with_stdin_failure(Some(failure));
        child.ignore_stdin_errors();

        let err = child
            .wait()
            .expect_err("piped do -i must not swallow Ctrl-C from stdin feed");
        assert!(matches!(err, ShellError::Interrupted { .. }));
    }

    #[test]
    fn ignored_stdin_non_ctrl_c_error_without_signals_succeeds() {
        let failure = Arc::new(OnceLock::new());
        let _ = failure.set(ShellError::NonUtf8 {
            span: Span::test_data(),
        });
        let mut child = ChildProcess::from_raw(None, None, None, Span::test_data())
            .with_stdin_failure(Some(failure));
        child.ignore_stdin_errors();

        child
            .wait()
            .expect("piped do -i still ignores ordinary stdin feed errors");
    }
}
