use std::sync::Arc;
#[cfg(unix)]
use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicU32, Ordering},
};

use std::io;

use std::process::{Child, Command};

use crate::ExitStatus;

#[cfg(unix)]
use std::io::IsTerminal;

#[cfg(unix)]
pub use child_pgroup::{exec_with_default_signals, stdin_fd};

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

    /// Spawn `command` in the process group of this pipeline and count it, also if it fails.
    ///
    /// The first child creates the group. That and recording the group happen under the lock,
    /// otherwise externals spawned at the same time, as in `par-each`, each create their own group
    /// and Ctrl+C only reaches one of them. Children that join a group don't wait for each other.
    #[cfg(unix)]
    fn spawn(&self, command: &mut Command, background: bool) -> io::Result<Child> {
        // The child reads the group from here, so that `command` can be spawned again.
        let group = Arc::new(AtomicU32::new(0));
        child_pgroup::prepare_command(command, group.clone(), background);

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.count += 1;

        if inner.pgrp != 0 {
            let existing = inner.pgrp;
            drop(inner);
            group.store(existing, Ordering::Relaxed);
            match command.spawn() {
                Err(err) if child_pgroup::is_group_gone(&err) => {}
                child => return child,
            }

            // All other processes in the group have ended before the child joined it. Another
            // thread may have replaced the group since. If not, replace it here.
            inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pgrp != existing && inner.pgrp != 0 {
                group.store(inner.pgrp, Ordering::Relaxed);
                match command.spawn() {
                    Err(err) if child_pgroup::is_group_gone(&err) => {}
                    child => return child,
                }
            }
        }

        group.store(0, Ordering::Relaxed);
        let child = command.spawn()?;
        inner.pgrp = child.id();
        if !background {
            // The child can only do this itself if its stdin is the terminal.
            child_pgroup::set_foreground(Pid::from_raw(child.id() as i32));
        }
        Ok(child)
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

/// Spawn `command` so that it keeps running after this process and its terminal are gone.
///
/// Caller must keep all of its stdio off the terminal.
pub fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    settle_before_fork();

    #[cfg(unix)]
    child_pgroup::prepare_detached_command(command);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        // With a console of its own that has no window, closing the terminal doesn't end it.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP.0 | CREATE_NO_WINDOW.0);
    }

    command.spawn()
}

#[cfg(unix)]
use nix::{
    sys::signal,
    sys::termios::{SetArg, Termios, tcgetattr, tcsetattr},
    sys::wait,
    unistd::Pid,
};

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
        // On macOS, Rust std creates pipes without `O_CLOEXEC` before forking when a `pre_exec`
        // hook is set. Serialize spawning so another child cannot inherit a pipe write-end
        // between `pipe()` and `fcntl(FD_CLOEXEC)`, which can deadlock both spawns and waits.
        #[cfg(target_os = "macos")]
        let _spawn_guard = macos_spawn_lock();

        let interactive = interactive && io::stdin().is_terminal();
        settle_before_fork();

        let uses_dedicated_process_group = interactive || background;

        if uses_dedicated_process_group {
            let child = pipeline_state.spawn(&mut command, background);
            if child.is_err() {
                pipeline_state.release(interactive);
            }
            child.map(|child| Self {
                inner: child,
                pipeline_state: Some(pipeline_state.clone()),
                interactive,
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

            unix_wait(child_pid, self.interactive).inspect(|result| {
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
fn unix_wait(child_pid: Pid, foreground: bool) -> std::io::Result<ForegroundWaitStatus> {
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
                return Ok(Frozen(UnfreezeHandle {
                    child_pid,
                    // Only a process that had the terminal has set its modes.
                    terminal_modes: foreground.then(|| tcgetattr(io::stdin()).ok()).flatten(),
                }));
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
    /// The modes the process had set when it was frozen, since the prompt changes them.
    #[cfg(unix)]
    terminal_modes: Option<Termios>,
}

impl UnfreezeHandle {
    #[cfg(unix)]
    pub fn unfreeze(
        self,
        pipeline_state: Option<Arc<ForegroundState>>,
    ) -> io::Result<ForegroundWaitStatus> {
        // bring child's process group back into foreground and continue it

        let foreground = pipeline_state.is_some();
        if foreground && let Some(modes) = &self.terminal_modes {
            let _ = tcsetattr(io::stdin(), SetArg::TCSANOW, modes);
        }

        // we only keep the guard for its drop impl
        let _guard = pipeline_state.map(|pipeline_state| {
            ForegroundGuard::new(self.child_pid.as_raw() as u32, &pipeline_state)
        });

        if let Err(err) = signal::killpg(self.child_pid, signal::SIGCONT) {
            return Err(err.into());
        }

        let child_pid = self.child_pid;

        unix_wait(child_pid, foreground)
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

/// Serialize spawning processes on macOS.
///
/// Rust std creates pipes without `O_CLOEXEC` on macOS, so a concurrent `fork()` can give a
/// child another spawn's pipe write-end. The child then keeps that pipe alive and can deadlock
/// the spawn waiting for EOF, or another process waiting for the child's stdin to close.
/// Hold this lock around creating any pipe in the shell as well as around spawning.
#[cfg(target_os = "macos")]
pub fn macos_spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    static SPAWN_LOCK: Mutex<()> = Mutex::new(());
    SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Have the system libraries ready for a fork that follows. On macOS, the system spawns most
/// commands without forking, but std forks one that [`child_pgroup`] prepares, and one whose
/// program is looked up in a `PATH` of its own, such as a script plugin's interpreter. Elsewhere
/// this does nothing.
pub fn settle_before_fork() {
    #[cfg(target_os = "macos")]
    before_fork::settle();
}

/// What a fork waits for on macOS.
///
/// The child of a fork runs the handlers of the system libraries before anything else, and the
/// one of `libnotify` reads what the library sets up the first time it is used. A fork that is
/// made while another thread is setting it up gives the child the half of it, held by a thread
/// the child does not have: the child is ended there ("os_once_t is corrupt"), and is seen as
/// a program that a signal killed before it ran. The library is first used by whichever
/// thread first reads the accounts of the system, the zone of the clock or the preferences
/// of the log, long after the shell has other threads.
#[cfg(target_os = "macos")]
mod before_fork {
    use std::{
        ffi::{c_char, c_int},
        sync::Once,
    };

    unsafe extern "C" {
        fn notify_register_check(name: *const c_char, token: *mut c_int) -> u32;
        fn notify_cancel(token: c_int) -> u32;
    }

    /// Have `libnotify` set up before the caller forks. Asking the library for anything sets
    /// it up, and waits for a thread that is doing so: no fork the caller makes afterwards can
    /// fall within it. A name that starts with `self.` is kept by the library itself, so
    /// asking for it sets the library up without a round trip to `notifyd`.
    pub fn settle() {
        static SETTLED: Once = Once::new();
        SETTLED.call_once(|| {
            let mut token = 0;
            // SAFETY: the name is a C string and the token is written to where it is read from;
            // a token is cancelled once, and only where one was given.
            unsafe {
                if notify_register_check(c"self.nushell.before-fork".as_ptr(), &mut token) == 0 {
                    notify_cancel(token);
                }
            }
        });
    }
}

// It's a simpler version of fish shell's external process handling.
#[cfg(unix)]
mod child_pgroup {
    use nix::{
        errno::Errno,
        sys::signal::{SaFlags, SigAction, SigHandler, SigSet, SigmaskHow, Signal, sigaction},
        unistd::{self, Pid},
    };
    use std::{
        io::{self, Write},
        os::{
            fd::{AsFd, BorrowedFd},
            unix::prelude::CommandExt,
        },
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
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

    /// Like [`prepare_isolated_command`], with the signals that the shell ignores set back.
    pub fn prepare_detached_command(command: &mut Command) {
        prepare_isolated_command(command);
        // SAFETY: `sigaction` is async-signal-safe, see `prepare_command`.
        unsafe {
            command.pre_exec(|| {
                reset_signals(false);
                Ok(())
            });
        }
    }

    /// `terminal.rs` makes the shell process ignore some signals, so we set them to their default
    /// behavior for our child. A child in the background ignores SIGTTIN and SIGTTOU, so that a
    /// terminal access fails or goes through instead of freezing the child. The shell may have
    /// them at their default itself, as in a script started from another shell, so they are set
    /// here and not just inherited. Async-signal-safe.
    fn reset_signals(background: bool) {
        let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        for signal in [Signal::SIGQUIT, Signal::SIGTSTP, Signal::SIGTERM] {
            let _ = unsafe { sigaction(signal, &default) };
        }
        let terminal_access = if background {
            SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty())
        } else {
            default
        };
        for signal in [Signal::SIGTTIN, Signal::SIGTTOU] {
            let _ = unsafe { sigaction(signal, &terminal_access) };
        }
    }

    /// Replace this process with `command`, restoring signal actions if the exec fails.
    ///
    /// The signal dispositions are process-wide, so other threads also see the defaults until
    /// the exec succeeds or the original actions are restored.
    pub fn exec_with_default_signals(command: &mut Command) -> io::Error {
        // CommandExt::exec also resets SIGPIPE before it can fail, so restore that one too.
        let signals = [
            Signal::SIGQUIT,
            Signal::SIGTSTP,
            Signal::SIGTERM,
            Signal::SIGTTIN,
            Signal::SIGTTOU,
            Signal::SIGPIPE,
        ];
        let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        // SAFETY: the default disposition installs no callback.
        let previous = signals.map(|signal| unsafe { sigaction(signal, &default) });
        let error = command.exec();
        for (signal, action) in signals.into_iter().zip(previous) {
            if let Ok(action) = action {
                // SAFETY: restore the action that was installed before this call.
                let _ = unsafe { sigaction(signal, &action) };
            }
        }
        error
    }

    /// Returned from `pre_exec` if the group to join has no processes left. `exec` never fails with
    /// this error.
    const GROUP_GONE: Errno = Errno::ESRCH;

    pub fn is_group_gone(err: &io::Error) -> bool {
        err.raw_os_error() == Some(GROUP_GONE as i32)
    }

    /// Put the command in the process group `group` when it's spawned, or in a new one if it's 0.
    pub fn prepare_command(
        external_command: &mut Command,
        group: Arc<AtomicU32>,
        background: bool,
    ) {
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
                // `Command::spawn` returns once this has run, so the parent doesn't have to set the
                // group as well.
                let foreground = join_group(group.load(Ordering::Relaxed), background)?;

                // A group without the terminal keeps them ignored, or a terminal access stops it.
                reset_signals(!foreground);

                Ok(())
            });
        }
    }

    /// Returns whether the group has the terminal.
    fn join_group(existing_pgrp: u32, background: bool) -> io::Result<bool> {
        // Safety: needs to be async-signal-safe.
        // `getpid`, `setpgid` and `tcsetpgrp` are async-signal-safe, and an `io::Error` from an
        // error number doesn't allocate.

        // `existing_pgrp` is 0 when we don't have an existing foreground process in the pipeline.
        let pid = Pid::this();
        let pgrp = if existing_pgrp == 0 {
            pid
        } else {
            Pid::from_raw(existing_pgrp as i32)
        };
        if unistd::setpgid(pid, pgrp).is_err() && existing_pgrp != 0 {
            return Err(GROUP_GONE.into());
        }

        // `ForegroundState::spawn` gives a new group the terminal under its lock, so count a
        // child joining one as having it. A new group only gets it here if stdin is the
        // terminal, else from the parent once `spawn` returns.
        Ok(!background && (existing_pgrp != 0 || set_foreground(pgrp)))
    }

    /// Give the terminal to the process group, if stdin is a terminal. Async-signal-safe.
    pub fn set_foreground(pgrp: Pid) -> bool {
        unistd::tcsetpgrp(unsafe { stdin_fd() }, pgrp).is_ok()
    }

    /// Reset the foreground process group to the shell
    pub fn reset() {
        // This shell may be in the background, where tcsetpgrp would send it SIGTTOU.
        let old_mask = SigSet::from(Signal::SIGTTOU).thread_swap_mask(SigmaskHow::SIG_BLOCK);
        let result = unistd::tcsetpgrp(unsafe { stdin_fd() }, unistd::getpgrp());
        if let Ok(old_mask) = old_mask {
            let _ = old_mask.thread_set_mask();
        }
        if let Err(e) = result {
            // Use write_all instead of eprintln! to avoid panicking (and
            // subsequently aborting due to a double-panic) when stderr is
            // unavailable — e.g. the terminal has already been torn down.
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: reset foreground id failed, tcsetpgrp result: {e:?}"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::unistd::getpgid;
    use std::{process::Stdio, sync::Barrier, thread};

    /// `par-each` starts externals from several threads at once. Ctrl+C has to reach all of them.
    #[test]
    fn children_spawned_at_the_same_time_share_a_group() {
        const CHILDREN: usize = 8;
        let state = Arc::new(ForegroundState::new());
        let start = Barrier::new(CHILDREN);

        let mut children: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = (0..CHILDREN)
                .map(|_| {
                    scope.spawn(|| {
                        let mut command = Command::new("cat");
                        command.stdin(Stdio::piped()).stdout(Stdio::null());
                        start.wait();
                        ForegroundChild::spawn(command, false, true, &state)
                            .expect("cat should start")
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().expect("spawning should not panic"))
                .collect()
        });

        let group = state.pgrp();
        let groups: Vec<_> = children
            .iter()
            .map(|child| getpgid(Some(Pid::from_raw(child.pid() as i32))))
            .collect();
        for child in &mut children {
            drop(child.as_mut().stdin.take());
        }
        for child in &mut children {
            let _ = child.wait();
        }

        assert_ne!(group, 0);
        assert_eq!(groups, vec![Ok(Pid::from_raw(group as i32)); CHILDREN]);

        drop(children);
        assert_eq!(state.pgrp(), 0);
    }

    /// A group can lose its last process just before another external joins it. Ctrl+C has to
    /// reach that external as well.
    #[test]
    fn a_child_replaces_a_group_with_no_processes_left() {
        let state = Arc::new(ForegroundState::new());
        let spawn = |program| {
            let mut command = Command::new(program);
            command.stdin(Stdio::piped()).stdout(Stdio::null());
            ForegroundChild::spawn(command, false, true, &state).expect("the child should start")
        };

        // `first` has ended and been reaped, but its handle keeps its group recorded.
        let mut first = spawn("true");
        let _ = first.wait();
        let mut second = spawn("cat");
        let group = getpgid(Some(Pid::from_raw(second.pid() as i32)));
        drop(second.as_mut().stdin.take());
        let _ = second.wait();
        assert_eq!(group, Ok(Pid::from_raw(state.pgrp() as i32)));
    }

    #[test]
    fn failed_spawn_leaves_the_state_idle() {
        let state = Arc::new(ForegroundState::new());
        let command = Command::new("this-command-does-not-exist");
        assert!(ForegroundChild::spawn(command, false, true, &state).is_err());
        assert_eq!(state.pgrp(), 0);
        state.wait();
    }
}
