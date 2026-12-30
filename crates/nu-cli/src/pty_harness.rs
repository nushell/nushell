//! A test that drives the line editor on a real terminal: the test runs itself again in a child
//! on a new pseudo-terminal, types into it, and reads what it draws.

use nu_utils::time::Instant;
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

/// How long the child has for each thing it is waited for.
const TIMEOUT: Duration = Duration::from_secs(10);

/// What is waited for after the text [`PtyChild::wait_for`] looks for.
#[derive(Clone, Copy)]
pub(crate) enum Then<'a> {
    /// Nothing: the text is enough.
    Nothing,
    /// A paint that ends after the text, which shows the cursor again.
    Paint,
    /// That paint, which also draws this text.
    PaintShowing(&'a str),
}

/// A test running in a child process, on a terminal the parent holds the other end of.
pub(crate) struct PtyChild {
    child: Child,
    master: File,
}

impl PtyChild {
    /// Types `bytes` into the child's terminal.
    pub(crate) fn write_keys(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("write PTY input");
        self.master.flush().expect("flush PTY input");
    }

    /// Reads what the child draws until it has written `expected` and what `then` asks for after
    /// it, answering its cursor queries meanwhile, and returns all that was read.
    pub(crate) fn wait_for(&mut self, expected: &str, then: Then<'_>) -> Vec<u8> {
        let deadline = Instant::now() + TIMEOUT;
        let mut output = Vec::new();
        let mut answered_queries = 0;
        while Instant::now() < deadline {
            let transcript = String::from_utf8_lossy(&output);
            if let Some(marker) = transcript.find(expected) {
                let after_marker = &transcript[marker + expected.len()..];
                let painted = after_marker.contains("\x1b[?25h");
                match then {
                    Then::Nothing => return output,
                    Then::Paint if painted => return output,
                    Then::PaintShowing(hint) if painted => {
                        assert!(
                            after_marker.contains(hint),
                            "marker {expected:?} did not paint hint {hint:?}; output: {transcript}"
                        );
                        return output;
                    }
                    Then::Paint | Then::PaintShowing(_) => {}
                }
            }
            let mut descriptor = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout_ms = remaining.as_millis().min(100) as i32;
            // SAFETY: `descriptor` points to one initialized pollfd for the live PTY master.
            let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                panic!(
                    "poll PTY output failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            if ready > 0 && descriptor.revents & libc::POLLIN != 0 {
                let mut chunk = [0; 4096];
                match self.master.read(&mut chunk) {
                    Ok(0) => panic!(
                        "PTY child closed output before {expected:?}; output: {}",
                        String::from_utf8_lossy(&output)
                    ),
                    Ok(count) => {
                        output.extend_from_slice(&chunk[..count]);
                        self.answer_cursor_queries(&output, &mut answered_queries);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => panic!("read PTY output failed: {error}"),
                }
            }
            if let Some(status) = self.child.try_wait().expect("check PTY child") {
                panic!(
                    "PTY child exited with {status} before {expected:?}; output: {}",
                    String::from_utf8_lossy(&output)
                );
            }
        }
        panic!(
            "timed out waiting for {expected:?}; output: {}",
            String::from_utf8_lossy(&output)
        );
    }

    fn answer_cursor_queries(&mut self, output: &[u8], answered_queries: &mut usize) {
        let found = output
            .windows(4)
            .filter(|window| *window == b"\x1b[6n")
            .count();
        while *answered_queries < found {
            self.master
                .write_all(b"\x1b[1;1R")
                .expect("answer terminal cursor query");
            self.master.flush().expect("flush cursor response");
            *answered_queries += 1;
        }
    }

    /// Waits for the child to end, and fails unless it passed.
    pub(crate) fn wait_success(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait for PTY child") {
                assert!(status.success(), "PTY child failed with {status}");
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for PTY child");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for PtyChild {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Runs the test `filter` again in a child on a new terminal, with `key` set to `scenario` for
/// it to read which part to play.
pub(crate) fn spawn_pty_test(filter: &str, key: &str, scenario: &str) -> PtyChild {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // macOS takes mutable termios/winsize pointers; Linux accepts them as const pointers.
    // SAFETY: openpty initializes both output descriptors and receives valid pointers to
    // writable descriptor integers, an optional null name/termios, and a writable winsize.
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        )
    };
    assert_eq!(
        result,
        0,
        "open PTY failed: {}",
        std::io::Error::last_os_error()
    );

    // SAFETY: openpty returned newly owned descriptors that are transferred to these Files.
    let master = unsafe { File::from_raw_fd(master) };
    // SAFETY: openpty returned a distinct newly owned slave descriptor.
    let slave = unsafe { File::from_raw_fd(slave) };
    let mut command = Command::new(std::env::current_exe().expect("test executable path"));
    command
        .arg("--exact")
        .arg(filter)
        .arg("--test-threads")
        .arg("1")
        .arg("--no-capture")
        .env(key, scenario)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(
            slave.try_clone().expect("clone PTY slave for stdin"),
        ))
        .stdout(Stdio::from(
            slave.try_clone().expect("clone PTY slave for stdout"),
        ))
        .stderr(Stdio::from(slave));
    let child = command.spawn().expect("spawn PTY child");
    PtyChild { child, master }
}
