use crate::{Signals, Span};
use os_pipe::PipeReader;
use std::{
    io::{self, Read},
    process::Stdio,
    sync::{Arc, atomic::AtomicBool},
};

/// The read end of a pipe that a child process writes to.
///
/// A process that the child leaves running in the background can keep the pipe open after the child
/// has exited, and without an [`OpenPipeInterrupt`] a read then waits for that process too.
#[derive(Debug)]
pub struct ChildPipeReader {
    pipe: PipeReader,
    #[cfg_attr(not(unix), allow(dead_code))]
    interrupt: Option<OpenPipeInterrupt>,
}

/// Lets an interrupt end reads after exit or handoff to a stopped job.
///
/// While the pipeline still owns the child, it gets Ctrl+C itself, and what
/// it writes in response still has to be read. Only implemented on Unix.
#[derive(Debug, Clone)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) struct OpenPipeInterrupt {
    pub signals: Signals,
    pub pipeline_done: Arc<AtomicBool>,
    pub span: Span,
    /// How much was read since the interrupt.
    pub read_since: usize,
}

impl ChildPipeReader {
    pub(super) fn set_interrupt(&mut self, interrupt: OpenPipeInterrupt) {
        self.interrupt = Some(interrupt);
    }
}

impl From<PipeReader> for ChildPipeReader {
    fn from(pipe: PipeReader) -> Self {
        Self {
            pipe,
            interrupt: None,
        }
    }
}

impl From<ChildPipeReader> for Stdio {
    fn from(reader: ChildPipeReader) -> Self {
        reader.pipe.into()
    }
}

impl Read for ChildPipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        if let Some(interrupt) = &mut self.interrupt {
            interrupt.wait_readable(&self.pipe)?;
            let read = self.pipe.read(buf)?;
            interrupt.count(read);
            return Ok(read);
        }
        self.pipe.read(buf)
    }
}

#[cfg(unix)]
impl OpenPipeInterrupt {
    /// Linux's default `pipe-max-size`, the most a child without privileges can make a pipe hold.
    /// The child can't have left more than this behind.
    const MAX_LEFT_IN_PIPE: usize = 1024 * 1024;

    /// Wait until `pipe` has data or is closed. Fails if interrupted after exit or handoff,
    /// once everything the child wrote has been read.
    fn wait_readable(&self, pipe: &PipeReader) -> io::Result<()> {
        use crate::shell_error::bridge::ShellErrorBridge;
        use nix::{
            errno::Errno,
            poll::{PollFd, PollFlags, PollTimeout, poll},
        };
        use std::os::fd::AsFd;

        /// How long an interrupt can go unnoticed, in milliseconds.
        const INTERVAL: u8 = 50;

        loop {
            // Check before polling, so that nothing the child wrote can be missed.
            let stop = self.is_interrupted();
            if stop && self.read_since >= Self::MAX_LEFT_IN_PIPE {
                break;
            }
            let timeout = if stop {
                PollTimeout::ZERO
            } else {
                INTERVAL.into()
            };
            match poll(&mut [PollFd::new(pipe.as_fd(), PollFlags::POLLIN)], timeout) {
                Ok(0) if stop => break,
                Ok(0) | Err(Errno::EINTR) => {}
                // The read reports what is wrong with the pipe.
                Ok(_) | Err(_) => return Ok(()),
            }
        }
        self.signals
            .check(&self.span)
            .map_err(|err| ShellErrorBridge(err).into())
    }

    fn count(&mut self, read: usize) {
        if self.is_interrupted() {
            self.read_since = self.read_since.saturating_add(read);
        }
    }

    fn is_interrupted(&self) -> bool {
        self.signals.interrupted()
            && self
                .pipeline_done
                .load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{ShellError, shell_error::bridge::ShellErrorBridge};
    use std::{io::Write, sync::atomic::Ordering, thread, time::Duration};

    fn pipe(pipeline_done: bool) -> (ChildPipeReader, os_pipe::PipeWriter, OpenPipeInterrupt) {
        let (reader, writer) = os_pipe::pipe().expect("pipe");
        let interrupt = OpenPipeInterrupt {
            signals: Signals::new(Arc::new(AtomicBool::new(false))),
            pipeline_done: Arc::new(AtomicBool::new(pipeline_done)),
            span: Span::test_data(),
            read_since: 0,
        };
        let mut reader = ChildPipeReader::from(reader);
        reader.set_interrupt(interrupt.clone());
        (reader, writer, interrupt)
    }

    fn assert_interrupted(err: io::Error) {
        let err = ShellErrorBridge::unpack(err, Span::test_data());
        assert!(matches!(err, ShellError::Interrupted { .. }), "{err:?}");
    }

    #[test]
    fn interrupt_ends_a_blocked_read_after_the_child_exited() {
        let (mut reader, _writer, interrupt) = pipe(true);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            interrupt.signals.trigger();
        });
        assert_interrupted(reader.read(&mut [0; 8]).expect_err("interrupt"));
        trigger.join().expect("join");
    }

    #[test]
    fn interrupt_keeps_what_the_child_wrote() {
        let (mut reader, mut writer, interrupt) = pipe(true);
        writer.write_all(b"last words").expect("write");
        interrupt.signals.trigger();

        let mut output = Vec::new();
        assert_interrupted(reader.read_to_end(&mut output).expect_err("interrupt"));
        assert_eq!(output, b"last words");
    }

    #[test]
    fn interrupt_waits_for_a_running_child() {
        let (mut reader, mut writer, interrupt) = pipe(false);
        interrupt.signals.trigger();
        let child = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            writer.write_all(b"summary").expect("write");
            interrupt.pipeline_done.store(true, Ordering::Release);
        });

        let mut output = Vec::new();
        reader.read_to_end(&mut output).expect("read");
        assert_eq!(output, b"summary");
        child.join().expect("join");
    }

    #[test]
    fn interrupt_ends_endless_output() {
        let (mut reader, mut writer, interrupt) = pipe(true);
        interrupt.signals.trigger();
        // Stops when the reader is dropped.
        let writer = thread::spawn(move || while writer.write_all(&[b'y'; 4096]).is_ok() {});
        assert_interrupted(io::copy(&mut reader, &mut io::sink()).expect_err("interrupt"));
        drop(reader);
        writer.join().expect("join");
    }
}
