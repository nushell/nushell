use std::sync::Arc;
#[cfg(unix)]
use std::sync::{Condvar, Mutex};

use std::io;

use std::process::{Child, Command};

use crate::ExitStatus;

#[cfg(unix)]
use std::io::IsTerminal;

#[cfg(unix)]
pub use child_pgroup::stdin_fd;

/// Tracks the active foreground process group for a pipeline.
///
/// Holds the group ID and the count of live [`ForegroundChild`] and [`ForegroundGuard`]
/// handles in that group. Dropping the last handle gives the terminal back to the shell
/// and wakes anyone waiting in [`ForegroundState::wait`].
#[derive(Debug, Default)]
pub struct ForegroundState {
    #[cfg(unix)]
    inner: Mutex<ForegroundInner>,
    #[cfg(unix)]
    idle: Condvar,
}

#[cfg(unix)]
#[derive(Debug, Default)]
struct ForegroundInner {
    pgrp: u32,
    count: u32,
}

impl ForegroundState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Active foreground process group ID, or `0` when idle.
    pub fn pgrp(&self) -> u32 {
        #[cfg(unix)]
        {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).pgrp
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    /// Wait until all foreground processes and guards in this group exit (or freeze) and
    /// hand the terminal back to the shell.
    pub fn wait(&self) {
        #[cfg(unix)]
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            while inner.count > 0 {
                inner = self.idle.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    #[cfg(unix)]
    fn release(&self, reset_terminal: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.count = inner.count.saturating_sub(1);
        if inner.count == 0 {
            inner.pgrp = 0;
            if reset_terminal {
                child_pgroup::reset();
            }
            self.idle.notify_all();
        }
    }
}

/// Detach `command` from the parent's controlling terminal/console.
///
/// Used for background completion subprocesses so they cannot call
/// `tcsetattr` / `SetConsoleMode` and corrupt reedline, nor open `/dev/tty`
/// to read keystrokes meant for it. Caller must also keep stdin off the
/// terminal (null or a pipe). No-op on platforms without a process API.
pub fn prepare_background_command(command: &mut Command) {
    #[cfg(unix)]
    child_pgroup::prepare_isolated_command(command);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: run console apps without creating a console window at all
        // (required for non-blocking completions so completer subprocesses cannot
        // SetConsoleMode / AttachConsole / AllocConsole and corrupt the parent's reedline).
        // Do not use DETACHED_PROCESS here: completions rely on CREATE_NO_WINDOW, and
        // MSDN documents that CREATE_NO_WINDOW is ignored when combined with DETACHED_PROCESS.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
}

#[cfg(unix)]
use nix::{sys::signal, sys::wait, unistd::Pid};

/// A simple wrapper for [`std::process::Child`]
///
/// It can only be created by [`ForegroundChild::spawn`].
///
/// # Spawn behavior
/// ## Unix
///
/// For interactive shells, the spawned child process will get its own process group id,
/// and it will be put in the foreground (by making stdin belong to the child's process group).
/// On drop, the calling process's group will become the foreground process group once again.
///
/// For non-interactive mode, processes are spawned normally without any foreground process handling.
///
/// ## Other systems
///
/// It does nothing special on non-unix systems, so `spawn` is the same as [`std::process::Command::spawn`].
pub struct ForegroundChild {
    inner: Child,
    #[cfg(unix)]
    pipeline_state: Option<Arc<ForegroundState>>,

    // this is unix-only since we don't have to deal with process groups in windows
    #[cfg(unix)]
    interactive: bool,
}

impl ForegroundChild {
    #[cfg(not(unix))]
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        command.spawn().map(|child| Self { inner: child })
    }

    /// Spawn with Windows job isolation and optional console detachment.
    ///
    /// A new process group disables CTRL_C_EVENT for background jobs, but unlike Unix process
    /// groups it does not isolate CTRL_BREAK_EVENT. Detached completion and MCP processes also
    /// need CREATE_NO_WINDOW; combine these flags here because creation_flags replaces them.
    /// Callers must not set additional creation flags on the command before calling this method.
    #[cfg(windows)]
    pub fn spawn_with_job_control(
        mut command: Command,
        background: bool,
        detached: bool,
    ) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        let mut flags = 0;
        if background {
            flags |= CREATE_NEW_PROCESS_GROUP.0;
        }
        if detached {
            flags |= CREATE_NO_WINDOW.0;
        }
        command.creation_flags(flags);
        Self::spawn(command)
    }

    #[cfg(unix)]
    pub fn spawn(
        mut command: Command,
        interactive: bool,
        background: bool,
        pipeline_state: &Arc<ForegroundState>,
    ) -> io::Result<Self> {
        let interactive = interactive && io::stdin().is_terminal();

        let uses_dedicated_process_group = interactive || background;

        if uses_dedicated_process_group {
            let existing_pgrp = pipeline_state.pgrp();
            child_pgroup::prepare_command(&mut command, existing_pgrp, background);
            command
                .spawn()
                .map(|child| {
                    child_pgroup::set(&child, existing_pgrp, background);

                    let mut inner = pipeline_state
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    inner.count += 1;
                    if inner.pgrp == 0 {
                        inner.pgrp = child.id();
                    }
                    drop(inner);

                    Self {
                        inner: child,
                        pipeline_state: Some(pipeline_state.clone()),
                        interactive,
                    }
                })
                .inspect_err(|_e| {
                    if interactive && existing_pgrp == 0 {
                        child_pgroup::reset();
                    }
                })
        } else {
            command.spawn().map(|child| Self {
                inner: child,
                pipeline_state: None,
                interactive,
            })
        }
    }

    pub fn wait(&mut self) -> io::Result<ForegroundWaitStatus> {
        #[cfg(unix)]
        {
            let child_pid = Pid::from_raw(self.inner.id() as i32);

            unix_wait(child_pid).inspect(|result| {
                if let (true, ForegroundWaitStatus::Frozen(_)) = (self.interactive, result) {
                    child_pgroup::reset();
                }
            })
        }
        #[cfg(not(unix))]
        self.as_mut().wait().map(Into::into)
    }

    pub fn pid(&self) -> u32 {
        self.inner.id()
    }
}

#[cfg(unix)]
fn unix_wait(child_pid: Pid) -> std::io::Result<ForegroundWaitStatus> {
    use ForegroundWaitStatus::*;

    // the child may be stopped multiple times, we loop until it exits
    loop {
        let status = wait::waitpid(child_pid, Some(wait::WaitPidFlag::WUNTRACED));
        match status {
            Err(e) => {
                return Err(e.into());
            }
            Ok(wait::WaitStatus::Exited(_, status)) => {
                return Ok(Finished(ExitStatus::Exited(status)));
            }
            Ok(wait::WaitStatus::Signaled(_, signal, core_dumped)) => {
                return Ok(Finished(ExitStatus::Signaled {
                    signal: signal as i32,
                    core_dumped,
                }));
            }
            Ok(wait::WaitStatus::Stopped(_, _)) => {
                return Ok(Frozen(UnfreezeHandle { child_pid }));
            }
            Ok(_) => {
                // keep waiting
            }
        };
    }
}

pub enum ForegroundWaitStatus {
    Finished(ExitStatus),
    Frozen(UnfreezeHandle),
}

impl From<std::process::ExitStatus> for ForegroundWaitStatus {
    fn from(status: std::process::ExitStatus) -> Self {
        ForegroundWaitStatus::Finished(status.into())
    }
}

#[derive(Debug)]
pub struct UnfreezeHandle {
    #[cfg(unix)]
    child_pid: Pid,
}

impl UnfreezeHandle {
    #[cfg(unix)]
    pub fn unfreeze(
        self,
        pipeline_state: Option<Arc<ForegroundState>>,
    ) -> io::Result<ForegroundWaitStatus> {
        // bring child's process group back into foreground and continue it

        // we only keep the guard for its drop impl
        let _guard = pipeline_state.map(|pipeline_state| {
            ForegroundGuard::new(self.child_pid.as_raw() as u32, &pipeline_state)
        });

        if let Err(err) = signal::killpg(self.child_pid, signal::SIGCONT) {
            return Err(err.into());
        }

        let child_pid = self.child_pid;

        unix_wait(child_pid)
    }

    pub fn pid(&self) -> u32 {
        #[cfg(unix)]
        {
            self.child_pid.as_raw() as u32
        }

        #[cfg(not(unix))]
        0
    }
}

impl AsMut<Child> for ForegroundChild {
    fn as_mut(&mut self) -> &mut Child {
        &mut self.inner
    }
}

#[cfg(unix)]
impl Drop for ForegroundChild {
    fn drop(&mut self) {
        if let Some(pipeline_state) = self.pipeline_state.as_deref() {
            pipeline_state.release(self.interactive);
        }
    }
}

/// Keeps a specific already existing process in the foreground as long as the [`ForegroundGuard`].
/// If the process needs to be spawned in the foreground, use [`ForegroundChild`] instead. This is
/// used to temporarily bring frozen and plugin processes into the foreground.
///
/// # OS-specific behavior
/// ## Unix
///
/// If there is already a foreground external process running, spawned with [`ForegroundChild`],
/// this expects the process ID to remain in the process group created by the [`ForegroundChild`]
/// for the lifetime of the guard, and keeps the terminal controlling process group set to that.
/// If there is no foreground external process running, this sets the foreground process group to
/// the provided process ID. The process group that is expected can be retrieved with
/// [`.pgrp()`](Self::pgrp) if different from the provided process ID.
///
/// ## Other systems
///
/// It does nothing special on non-unix systems.
#[derive(Debug)]
pub struct ForegroundGuard {
    #[cfg(unix)]
    pgrp: Option<u32>,
    #[cfg(unix)]
    pipeline_state: Arc<ForegroundState>,
}

impl ForegroundGuard {
    /// Move the given process to the foreground.
    #[cfg(unix)]
    pub fn new(
        pid: u32,
        pipeline_state: &Arc<ForegroundState>,
    ) -> std::io::Result<ForegroundGuard> {
        use nix::unistd::{self, Pid};

        let pid_nix = Pid::from_raw(pid as i32);
        let mut inner = pipeline_state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if inner.pgrp == 0 {
            inner.pgrp = pid;
            inner.count += 1;
            drop(inner);

            // We don't need the child to change process group. Make the guard now so that if there
            // is an error, it will be cleaned up
            let guard = ForegroundGuard {
                pgrp: None,
                pipeline_state: pipeline_state.clone(),
            };

            log::trace!("Giving control of the terminal to the process group, pid={pid}");

            // Set the terminal controlling process group to the child process
            unistd::tcsetpgrp(unsafe { stdin_fd() }, pid_nix)?;

            Ok(guard)
        } else {
            inner.count += 1;
            let pgrp = inner.pgrp;
            log::trace!(
                "Will ask the process pid={pid} to join pgrp={pgrp} for control of the \
                terminal"
            );
            Ok(ForegroundGuard {
                pgrp: Some(pgrp),
                pipeline_state: pipeline_state.clone(),
            })
        }
    }

    /// Move the given process to the foreground.
    #[cfg(not(unix))]
    pub fn new(
        pid: u32,
        pipeline_state: &Arc<ForegroundState>,
    ) -> std::io::Result<ForegroundGuard> {
        let _ = (pid, pipeline_state);
        Ok(ForegroundGuard {})
    }

    /// If the child process is expected to join a different process group to be in the foreground,
    /// this returns `Some(pgrp)`. This only ever returns `Some` on Unix.
    pub fn pgrp(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            self.pgrp
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// This should only be called once by `Drop`
    fn reset_internal(&mut self) {
        #[cfg(unix)]
        {
            log::trace!("Leaving the foreground group");

            self.pipeline_state.release(true);
        }
    }
}

impl Drop for ForegroundGuard {
    fn drop(&mut self) {
        self.reset_internal();
    }
}

// It's a simpler version of fish shell's external process handling.
#[cfg(unix)]
mod child_pgroup {
    use nix::{
        sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction},
        unistd::{self, Pid},
    };
    use std::{
        io::Write,
        os::{
            fd::{AsFd, BorrowedFd},
            unix::prelude::CommandExt,
        },
        process::{Child, Command},
    };

    /// Alternative to having to call `std::io::stdin()` just to get the file descriptor of stdin
    ///
    /// # Safety
    /// I/O safety of reading from `STDIN_FILENO` unclear.
    ///
    /// Currently only intended to access `tcsetpgrp` and `tcgetpgrp` with the I/O safe `nix`
    /// interface.
    pub unsafe fn stdin_fd() -> impl AsFd {
        unsafe { BorrowedFd::borrow_raw(nix::libc::STDIN_FILENO) }
    }

    /// `setsid` in `pre_exec`: new session, no controlling terminal.
    ///
    /// Not the same as [`prepare_command`] with `background = true` (that only
    /// skips `tcsetpgrp`; this fully detaches). Completions skip job-control
    /// signal resets intentionally.
    pub fn prepare_isolated_command(command: &mut Command) {
        // SAFETY: `setsid` is async-signal-safe (POSIX signal-safety(7)); legal
        // in `pre_exec` between fork and exec.
        unsafe {
            command.pre_exec(|| {
                // Ignore EPERM if we are already a session leader.
                let _ = unistd::setsid();
                Ok(())
            });
        }
    }

    pub fn prepare_command(external_command: &mut Command, existing_pgrp: u32, background: bool) {
        unsafe {
            // Safety:
            // POSIX only allows async-signal-safe functions to be called.
            // `sigaction` and `getpid` are async-signal-safe according to:
            // https://manpages.ubuntu.com/manpages/bionic/man7/signal-safety.7.html
            // Also, `set_foreground_pid` is async-signal-safe.
            external_command.pre_exec(move || {
                // When this callback is run, std::process has already:
                // - reset SIGPIPE to SIG_DFL

                // According to glibc's job control manual:
                // https://www.gnu.org/software/libc/manual/html_node/Launching-Jobs.html
                // This has to be done *both* in the parent and here in the child due to race conditions.
                set_foreground_pid(Pid::this(), existing_pgrp, background);

                // `terminal.rs` makes the shell process ignore some signals,
                //  so we set them to their default behavior for our child
                let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());

                let _ = sigaction(Signal::SIGQUIT, &default);
                let _ = sigaction(Signal::SIGTSTP, &default);
                let _ = sigaction(Signal::SIGTERM, &default);
                let _ = sigaction(Signal::SIGTTIN, &default);
                let _ = sigaction(Signal::SIGTTOU, &default);

                Ok(())
            });
        }
    }

    pub fn set(process: &Child, existing_pgrp: u32, background: bool) {
        set_foreground_pid(
            Pid::from_raw(process.id() as i32),
            existing_pgrp,
            background,
        );
    }

    fn set_foreground_pid(pid: Pid, existing_pgrp: u32, background: bool) {
        // Safety: needs to be async-signal-safe.
        // `setpgid` and `tcsetpgrp` are async-signal-safe.

        // `existing_pgrp` is 0 when we don't have an existing foreground process in the pipeline.
        // A pgrp of 0 means the calling process's pid for `setpgid`. But not for `tcsetpgrp`.
        let pgrp = if existing_pgrp == 0 {
            pid
        } else {
            Pid::from_raw(existing_pgrp as i32)
        };
        let _ = unistd::setpgid(pid, pgrp);

        if !background {
            let _ = unistd::tcsetpgrp(unsafe { stdin_fd() }, pgrp);
        }
    }

    /// Reset the foreground process group to the shell
    pub fn reset() {
        if let Err(e) = unistd::tcsetpgrp(unsafe { stdin_fd() }, unistd::getpgrp()) {
            // Use write_all instead of eprintln! to avoid panicking (and
            // subsequently aborting due to a double-panic) when stderr is
            // unavailable — e.g. the terminal has already been torn down.
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: reset foreground id failed, tcsetpgrp result: {e:?}"
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const HELPER_ENV: &str = "NU_SYSTEM_SIGNAL_HELPER";
        const SIGNALS: [Signal; 5] = [
            Signal::SIGQUIT,
            Signal::SIGTSTP,
            Signal::SIGTERM,
            Signal::SIGTTIN,
            Signal::SIGTTOU,
        ];

        #[test]
        #[ignore = "helper run in a child process by children_reset_ignored_signals"]
        fn helper_has_default_signal_dispositions() {
            if std::env::var_os(HELPER_ENV).is_none() {
                return;
            }

            let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
            for signal in SIGNALS {
                let old = unsafe { sigaction(signal, &default) }.unwrap();
                assert!(
                    matches!(old.handler(), SigHandler::SigDfl),
                    "{signal:?} was not reset to SIG_DFL"
                );
            }
        }

        #[test]
        fn children_reset_ignored_signals() {
            let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
            let old: Vec<_> = SIGNALS
                .iter()
                .map(|&signal| unsafe { sigaction(signal, &ignore) }.unwrap())
                .collect();

            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--ignored",
                    "--exact",
                    "foreground::child_pgroup::tests::helper_has_default_signal_dispositions",
                    "--nocapture",
                ])
                .env(HELPER_ENV, "1");
            prepare_command(&mut command, 0, true);
            let status = command.status();

            for (signal, action) in SIGNALS.into_iter().zip(old) {
                unsafe { sigaction(signal, &action).unwrap() };
            }

            assert!(
                status.unwrap().success(),
                "child still had ignored job-control signals"
            );
        }
    }
}
