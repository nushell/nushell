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

/// Each launch has its own identity, even when the OS recycles the PGID.
/// The terminal belongs to the whole group. Any stopped member can resume it.
#[cfg(unix)]
#[derive(Debug)]
struct LaunchGroup {
    id: Pid,
    terminal_modes: Mutex<Option<Termios>>,
}

#[cfg(unix)]
impl LaunchGroup {
    fn new(id: Pid) -> Self {
        Self {
            id,
            terminal_modes: Mutex::new(None),
        }
    }

    fn modes(&self) -> std::sync::MutexGuard<'_, Option<Termios>> {
        self.terminal_modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(unix)]
#[derive(Debug, Default)]
struct ForegroundInner {
    pgrp: u32,
    // A fresh allocation for each group we create, even if the ID is reused.
    origin: Option<Arc<LaunchGroup>>,
    count: u32,
    // A resumed group belongs to a fixed set of waiters. A late spawn
    // cannot join their barrier or replace the group behind their guard.
    resuming: bool,
    // Launch identity only; the selected PID may be gone at final release.
    selected: Option<UnfreezeHandle>,
    anchor: Option<Arc<Mutex<bool>>>,
    cancelled: Option<CancelledReturn>,
}

#[cfg(unix)]
type ReturnAction = Box<dyn FnOnce(&UnfreezeHandle) -> io::Result<()> + Send>;

#[cfg(unix)]
struct CancelledReturn(ReturnAction);

#[cfg(unix)]
impl std::fmt::Debug for CancelledReturn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelledReturn")
    }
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

    /// Reserve a lease before spawning. Rejections before reservation need no release.
    ///
    /// The first child creates the group. That and recording the group happen under the lock,
    /// otherwise externals spawned at the same time, as in `par-each`, each create their own group
    /// and Ctrl+C only reaches one of them. Children that join a group don't wait for each other.
    #[cfg(unix)]
    fn spawn(
        &self,
        command: &mut Command,
        background: bool,
        may_join: bool,
        reserved: &mut bool,
    ) -> io::Result<(Child, Option<Arc<LaunchGroup>>)> {
        use std::os::fd::AsFd;
        // The child reads the group from here, so that `command` can be spawned again.
        let group = Arc::new(AtomicU32::new(0));
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // ThreadJob::try_spawn holds its PID lock. Such callers must never
        // become the last lease and enter the cancellation callback under it.
        if inner.resuming && (!may_join || background || inner.anchor.is_none()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        *reserved = true;
        inner.count += 1;
        if inner.resuming {
            let target = inner.pgrp;
            let origin = inner.origin.clone();
            let anchor = inner.anchor.clone();
            drop(inner);
            let anchor = anchor.ok_or(io::ErrorKind::WouldBlock)?;
            // Reserve only the leader's unreaped PID through pre_exec.
            // The caller releases the lease on any error, without retry.
            let open = anchor.try_lock().map_err(|_| io::ErrorKind::WouldBlock)?;
            if !*open {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let leader = Pid::from_raw(target as i32);
            let tty = std::io::stdin().as_fd().try_clone_to_owned()?;
            if nix::unistd::getpgid(Some(leader))? != leader
                || nix::unistd::tcgetpgrp(&tty)? != leader
            {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            group.store(target, Ordering::Relaxed);
            child_pgroup::prepare_command(command, group, false, Some(tty));
            return command.spawn().map(|child| (child, origin));
        }
        child_pgroup::prepare_command(command, group.clone(), background, None);

        if inner.pgrp != 0 {
            let existing = inner.pgrp;
            let origin = inner.origin.clone();
            drop(inner);
            group.store(existing, Ordering::Relaxed);
            match command.spawn() {
                Err(err) if child_pgroup::is_group_gone(&err) => {}
                child => return child.map(|child| (child, origin)),
            }

            // All other processes in the group have ended before the child joined it. Another
            // thread may have replaced the group since. If not, replace it here.
            inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pgrp != existing && inner.pgrp != 0 {
                group.store(inner.pgrp, Ordering::Relaxed);
                match command.spawn() {
                    Err(err) if child_pgroup::is_group_gone(&err) => {}
                    child => return child.map(|child| (child, inner.origin.clone())),
                }
            }
        }

        group.store(0, Ordering::Relaxed);
        let child = command.spawn()?;
        inner.pgrp = child.id();
        let leader = Pid::from_raw(child.id() as i32);
        // Detached launches can ignore setpgid failure. Never infer a
        // dedicated group from a child PID alone.
        inner.origin = (nix::unistd::getpgid(Some(leader)) == Ok(leader))
            .then(|| Arc::new(LaunchGroup::new(leader)));
        if !background {
            // The child can only do this itself if its stdin is the terminal.
            child_pgroup::set_foreground(Pid::from_raw(child.id() as i32));
        }
        Ok((child, inner.origin.clone()))
    }

    #[cfg(unix)]
    fn release(&self, reset_terminal: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.count = inner.count.saturating_sub(1);
        if inner.count == 0 {
            if let Some(return_terminal) = inner.cancelled.take() {
                // The last lease may belong to a late joiner. Do not use
                // the ordinary unconditional reset after an uncertain stop.
                // Reserve the terminal, but release the mutex before taking
                // Jobs. No spawn, guard or idle waiter can pass this lease.
                inner.count = 1;
                inner.anchor = None;
                let selected = inner.selected.take();
                drop(inner);
                if let Some(selected) = selected
                    && let Err(err) = (return_terminal.0)(&selected)
                {
                    log::warn!("cannot return terminal after cancelled resume: {err}");
                }
                inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.count = 0;
            } else if reset_terminal || inner.resuming {
                child_pgroup::reset();
            }
            inner.pgrp = 0;
            inner.origin = None;
            inner.selected = None;
            inner.resuming = false;
            inner.anchor = None;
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
    origin: Option<Arc<LaunchGroup>>,
    #[cfg(unix)]
    pipeline_state: Option<Arc<ForegroundState>>,

    // this is unix-only since we don't have to deal with process groups in windows
    #[cfg(unix)]
    interactive: bool,
    #[cfg(target_os = "macos")]
    stopped: bool,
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
        command: Command,
        interactive: bool,
        background: bool,
        pipeline_state: &Arc<ForegroundState>,
    ) -> io::Result<Self> {
        Self::spawn_external(command, interactive, background, pipeline_state, false)
    }

    /// Only ordinary interactive externals without a thread-job owner
    /// may share a resumed foreground group.
    #[cfg(unix)]
    pub fn spawn_external(
        mut command: Command,
        interactive: bool,
        background: bool,
        pipeline_state: &Arc<ForegroundState>,
        may_join: bool,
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
            let mut reserved = false;
            let child = pipeline_state.spawn(
                &mut command,
                background,
                interactive && may_join,
                &mut reserved,
            );
            if reserved && child.is_err() {
                pipeline_state.release(interactive);
            }
            child.map(|(child, origin)| Self {
                inner: child,
                origin,
                pipeline_state: Some(pipeline_state.clone()),
                interactive,
                #[cfg(target_os = "macos")]
                stopped: false,
            })
        } else {
            command.spawn().map(|child| Self {
                inner: child,
                origin: None,
                pipeline_state: None,
                interactive,
                #[cfg(target_os = "macos")]
                stopped: false,
            })
        }
    }

    /// Called by the creator if it cannot hand the child to its waiter.
    #[cfg(unix)]
    pub fn abort_start(&mut self) -> io::Result<()> {
        self.inner.kill()?;
        self.inner.wait().map(|_| ())
    }

    /// A stopped child outlives its pipeline. Release the terminal lease
    /// once, without dropping the child or giving away the right to reap it.
    #[cfg(unix)]
    pub fn release_pipeline(&mut self) {
        if let Some(state) = self.pipeline_state.take() {
            state.release(self.interactive);
        }
    }

    #[cfg(unix)]
    pub fn wait_handle(&self) -> UnfreezeHandle {
        UnfreezeHandle {
            child_pid: Pid::from_raw(self.inner.id() as i32),
            origin: self.origin.clone(),
        }
    }

    pub fn wait(&mut self) -> io::Result<ForegroundWaitStatus> {
        #[cfg(unix)]
        {
            unix_wait(self.wait_handle()).inspect(|result| {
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
fn unix_wait(handle: UnfreezeHandle) -> std::io::Result<ForegroundWaitStatus> {
    use ForegroundWaitStatus::*;

    // the child may be stopped multiple times, we loop until it exits
    loop {
        let status = wait::waitpid(handle.child_pid, Some(wait::WaitPidFlag::WUNTRACED));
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
                return Ok(handle.stopped());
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
    #[cfg(unix)]
    origin: Option<Arc<LaunchGroup>>,
}

#[cfg(unix)]
impl ForegroundChild {
    /// A wakeup only: SIGCONT may invalidate the stop before we acquire the
    /// jobs mutex. Never publish an event based on this observation alone.
    pub fn await_change(&self) -> io::Result<()> {
        let handle = self.wait_handle();
        // On macOS, SIGCONT can be pending without waking a blocked waitid.
        // Poll only after a stop, outside Jobs. The waiter still consumes
        // the event under the jobs lock, just as on the blocking path.
        #[cfg(target_os = "macos")]
        if self.stopped {
            while !handle.change_pending()? {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            return Ok(());
        }

        loop {
            match handle.peek_change(0) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                result => return result.map(drop),
            }
        }
    }

    /// Only the original waiter consumes events. The outer None denotes
    /// a stale wakeup; Some(None) denotes a continued child.
    pub fn consume_change(&mut self) -> io::Result<Option<Option<ForegroundWaitStatus>>> {
        use std::os::unix::process::ExitStatusExt;
        // nix can report EINVAL while decoding an unknown signal *after*
        // waitpid reaped the child. Only syscall failures may be retried.
        let mut raw = 0;
        // Linux can retain a continued notification alongside a later
        // stop. Asking for both at once returns STOP first and then the
        // stale CONT. Consume a pending CONT before checking for STOP.
        // Both calls are nonblocking and may also return the final exit.
        for flag in [libc::WCONTINUED, libc::WUNTRACED] {
            // SAFETY: raw is writable and waitpid does not retain its address.
            let rc = unsafe { libc::waitpid(self.pid() as _, &mut raw, libc::WNOHANG | flag) };
            if rc == 0 {
                continue;
            }
            if rc < 0 {
                let err = io::Error::last_os_error();
                return if err.kind() == io::ErrorKind::Interrupted {
                    Ok(None)
                } else {
                    Err(err)
                };
            }
            let status = std::process::ExitStatus::from_raw(raw);
            #[cfg(target_os = "macos")]
            {
                self.stopped = status.stopped_signal().is_some();
            }
            if status.continued() {
                return Ok(Some(None));
            }
            if status.stopped_signal().is_some() {
                return Ok(Some(Some(self.wait_handle().stopped())));
            }
            return Ok(Some(Some(status.into())));
        }
        Ok(None)
    }
}

impl UnfreezeHandle {
    /// A background job can be resumed in the foreground and stop again.
    /// Check which group owns the terminal at this stop, not at spawn time.
    #[cfg(unix)]
    fn stopped(self) -> ForegroundWaitStatus {
        if let Ok(group) = self.launch_group()
            && nix::unistd::tcgetpgrp(io::stdin()) == Ok(group.id)
        {
            // A later stop can observe changes made by another member.
            // Keep the last valid sample if this stop cannot be sampled.
            match tcgetattr(io::stdin()) {
                Ok(modes) => *group.modes() = Some(modes),
                Err(err) => log::warn!("cannot save foreground terminal modes: {err}"),
            }
        }
        ForegroundWaitStatus::Frozen(self)
    }

    /// Probe only. Even an undecodable signal status belongs to the original
    /// waiter, which uses raw waitpid and publishes under the jobs lock.
    #[cfg(unix)]
    pub fn change_pending(&self) -> io::Result<bool> {
        self.peek_change(libc::WNOHANG)
    }

    /// Observe a child event without consuming it. Blocks unless given WNOHANG.
    #[cfg(unix)]
    fn peek_change(&self, flag: libc::c_int) -> io::Result<bool> {
        // POSIX clears si_signo when WNOHANG finds nothing. Zero it also
        // for older kernels, and avoid decoding the child's signal number.
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: aligned, writable siginfo_t; read only its initialized signo.
        unsafe {
            if libc::waitid(
                libc::P_PID,
                self.pid() as _,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WSTOPPED | libc::WCONTINUED | libc::WNOWAIT | flag,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok((*info.as_ptr()).si_signo != 0)
        }
    }

    /// Called with a real member pinned by the jobs table.
    #[cfg(unix)]
    pub fn return_cancelled_terminal(&self) -> io::Result<()> {
        use nix::unistd::{getpgrp, tcgetpgrp, tcsetpgrp};
        // SAFETY: borrow only for the terminal ioctls below.
        let tty = unsafe { stdin_fd() };
        let shell = getpgrp();
        let group = self.original_group()?;
        let current = tcgetpgrp(&tty)?;
        if current == shell {
            return Ok(());
        }
        if current.as_raw() != group {
            return Err(io::Error::other("terminal changed hands"));
        }
        tcsetpgrp(&tty, shell)?;
        Ok(())
    }

    /// The launch group, never a group chosen by the program after exec.
    #[cfg(unix)]
    pub fn original_group(&self) -> io::Result<i32> {
        Ok(self.launch_group()?.id.as_raw())
    }

    #[cfg(unix)]
    fn launch_group(&self) -> io::Result<&LaunchGroup> {
        let group = self
            .origin
            .as_deref()
            .ok_or_else(|| io::Error::other("unknown launch group"))?;
        if self.group()? != group.id.as_raw()
            || nix::unistd::getsid(Some(self.child_pid))? != nix::unistd::getsid(None)?
        {
            return Err(io::Error::other("process changed group or session"));
        }
        Ok(group)
    }

    /// Compare launch generations, not just recyclable numeric PGIDs.
    #[cfg(unix)]
    pub fn same_origin(&self, other: &Self) -> bool {
        matches!((&self.origin, &other.origin), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    #[cfg(unix)]
    pub fn group(&self) -> io::Result<i32> {
        Ok(nix::unistd::getpgid(Some(self.child_pid))?.as_raw())
    }

    /// Unlike a plugin guard, a resume must never join another group.
    #[cfg(unix)]
    pub fn resume_group(
        &self,
        group: i32,
        state: Option<&Arc<ForegroundState>>,
        anchor: Option<Arc<Mutex<bool>>>,
    ) -> io::Result<Option<ForegroundGuard>> {
        use nix::unistd::{getpgrp, tcgetpgrp};
        let target = Pid::from_raw(group);
        let origin = self.launch_group()?;
        if group <= 1 || target == getpgrp() || origin.id != target || self.change_pending()? {
            return Err(io::Error::other("invalid foreground process group"));
        }
        let Some(state) = state else {
            signal::killpg(target, signal::SIGCONT)?;
            *origin.modes() = None;
            return Ok(None);
        };
        // SAFETY: borrowed only for terminal ioctls.
        let terminal = unsafe { stdin_fd() };
        // Jobs and possibly the owner's PID lock are held. Never wait
        // for a concurrent creator to finish spawning under this lock.
        let mut inner = state
            .inner
            .try_lock()
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        if inner.count != 0 || tcgetpgrp(&terminal)? != getpgrp() {
            return Err(io::Error::other("terminal already in use"));
        }
        // Apply the job's modes while Nu still owns the terminal. Keep the
        // shell's modes for rollback if the handoff or SIGCONT fails.
        let mut modes = origin.modes();
        let previous = if let Some(saved) = modes.as_ref() {
            let shell = tcgetattr(&terminal).map_err(|err| {
                io::Error::other(format!("cannot read shell terminal modes: {err}"))
            })?;
            tcsetattr(&terminal, SetArg::TCSANOW, saved).map_err(|err| {
                io::Error::other(format!("cannot apply job terminal modes: {err}"))
            })?;
            Some(shell)
        } else {
            None
        };
        // Publish the lease only on success. An ordinary guard drop
        // would reclaim the terminal even if another group took over.
        let handoff = || -> io::Result<()> {
            nix::unistd::tcsetpgrp(&terminal, target)?;
            if self.original_group()? != group || self.change_pending()? {
                return Err(io::Error::other("process group or state changed"));
            }
            if tcgetpgrp(&terminal)? != target {
                return Err(io::Error::other("failed to acquire foreground group"));
            }
            signal::killpg(target, signal::SIGCONT)?;
            Ok(())
        };
        if let Err(error) = handoff() {
            let error = match self.return_cancelled_terminal() {
                Ok(()) => error,
                Err(rollback) => {
                    io::Error::other(format!("{error}. Terminal rollback failed: {rollback}"))
                }
            };
            if let Some(shell) = previous {
                // Never write the shell's modes into a different foreground job.
                let restored = match tcgetpgrp(&terminal) {
                    Ok(owner) if owner == getpgrp() => {
                        tcsetattr(&terminal, SetArg::TCSANOW, &shell).map_err(io::Error::from)
                    }
                    Ok(_) => Err(io::Error::other("terminal changed hands")),
                    Err(err) => Err(err.into()),
                };
                if let Err(err) = restored {
                    return Err(io::Error::other(format!(
                        "{error}. Cannot restore shell terminal modes: {err}"
                    )));
                }
            }
            return Err(error);
        }
        // A failed handoff can be retried. Only a successful resume consumes the snapshot.
        *modes = None;
        drop(modes);
        inner.pgrp = group as u32;
        inner.origin = self.origin.clone();
        inner.selected = Some(UnfreezeHandle {
            child_pid: self.child_pid,
            origin: self.origin.clone(),
        });
        inner.count = 1;
        inner.resuming = true;
        inner.anchor = anchor;
        drop(inner);
        Ok(Some(ForegroundGuard {
            pgrp: None,
            pipeline_state: state.clone(),
        }))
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
        self.release_pipeline();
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
    /// Install the conservative return policy before releasing this lease.
    /// The final release invokes the callback outside the foreground lock.
    #[cfg(unix)]
    pub fn on_cancel(
        &self,
        action: impl FnOnce(&UnfreezeHandle) -> io::Result<()> + Send + 'static,
    ) {
        let mut inner = self
            .pipeline_state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        inner.anchor = None;
        inner.cancelled = Some(CancelledReturn(Box::new(action)));
    }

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

        if inner.resuming {
            return Err(io::ErrorKind::WouldBlock.into());
        }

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
        sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction},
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
                reset_signals();
                Ok(())
            });
        }
    }

    /// `terminal.rs` makes the shell process ignore some signals, so we set them to their default
    /// behavior for our child. Async-signal-safe.
    fn reset_signals() {
        let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        for signal in [Signal::SIGQUIT, Signal::SIGTSTP, Signal::SIGTERM] {
            let _ = unsafe { sigaction(signal, &default) };
        }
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
        terminal: Option<std::os::fd::OwnedFd>,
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
                let target = group.load(Ordering::Relaxed);
                if let Some(tty) = &terminal {
                    // stdin may now be a pipe. Check the CLOEXEC copy after
                    // joining, without taking the terminal from another group.
                    let group = Pid::from_raw(target as i32);
                    unistd::setpgid(Pid::this(), group)?;
                    if unistd::tcgetpgrp(tty)? != group {
                        return Err(Errno::EAGAIN.into());
                    }
                } else {
                    join_group(target, background)?;
                }

                reset_signals();

                Ok(())
            });
        }
    }

    fn join_group(existing_pgrp: u32, background: bool) -> io::Result<()> {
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

        if !background {
            set_foreground(pgrp);
        }
        Ok(())
    }

    /// Give the terminal to the process group, if stdin is a terminal. Async-signal-safe.
    pub fn set_foreground(pgrp: Pid) {
        let _ = unistd::tcsetpgrp(unsafe { stdin_fd() }, pgrp);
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

    #[test]
    fn busy_or_closed_anchor_does_not_replace_the_group() {
        let state = Arc::new(ForegroundState::new());
        let anchor = Arc::new(Mutex::new(true));
        {
            let mut inner = state.inner.lock().unwrap();
            inner.pgrp = 42;
            inner.count = 1;
            inner.resuming = true;
            inner.anchor = Some(anchor.clone());
        }
        let rejected = || {
            let mut reserved = false;
            assert!(matches!(
                state.spawn(&mut Command::new("true"), false, true, &mut reserved),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock
            ));
            assert!(reserved);
            state.release(false);
            let inner = state.inner.lock().unwrap();
            assert_eq!((inner.pgrp, inner.count), (42, 1));
            assert!(inner.resuming);
        };
        assert!(matches!(
            ForegroundChild::spawn(Command::new("true"), false, true, &state),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        ));
        let mut reservation = anchor.lock().unwrap();
        rejected();
        *reservation = false;
        drop(reservation);
        rejected();
    }

    #[test]
    fn cancelled_return_reserves_the_last_lease_without_holding_the_mutex() {
        let state = Arc::new(ForegroundState::new());
        let guard = ForegroundGuard {
            pgrp: None,
            pipeline_state: state.clone(),
        };
        {
            let mut inner = state.inner.lock().unwrap();
            inner.resuming = true;
            inner.pgrp = 42;
            inner.count = 2;
            inner.selected = Some(UnfreezeHandle {
                child_pid: Pid::from_raw(43),
                origin: Some(Arc::new(LaunchGroup::new(Pid::from_raw(42)))),
            });
        }
        let check = state.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        guard.on_cancel(move |selected| {
            let inner = check.inner.try_lock().unwrap();
            assert_eq!((inner.count, inner.pgrp, selected.pid()), (1, 42, 43));
            assert!(inner.resuming && inner.anchor.is_none());
            drop(inner);
            assert!(matches!(
                ForegroundGuard::new(44, &check),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock
            ));
            let inner = check.inner.try_lock().unwrap();
            assert_eq!((inner.pgrp, inner.count), (42, 1));
            assert!(inner.resuming);
            drop(inner);
            tx.send(()).unwrap();
            Ok(())
        });
        drop(guard);
        assert!(rx.try_recv().is_err());
        state.release(false);
        rx.try_recv().unwrap();
        assert_eq!(state.pgrp(), 0);
    }

    #[test]
    fn failed_handoff_reaps_the_child() -> io::Result<()> {
        let mut command = Command::new("sleep");
        command.arg("60");
        let mut child = ForegroundChild::spawn(command, false, true, &Arc::default())?;
        child.abort_start()?;
        assert!(child.as_mut().try_wait()?.is_some());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn realtime_signal_is_a_consumed_exit() -> io::Result<()> {
        let signal = libc::SIGRTMIN();
        let mut command = Command::new("sh");
        command.args(["-c", &format!("kill -{signal} $$")]);
        let mut child = ForegroundChild::spawn(command, false, true, &Arc::default())?;
        child.await_change()?;
        assert!(matches!(
            child.consume_change()?,
            Some(Some(ForegroundWaitStatus::Finished(ExitStatus::Signaled {
                signal: actual,
                core_dumped: false,
            }))) if actual == signal
        ));
        Ok(())
    }

    #[test]
    fn observe_then_consume_stop_and_reap_after_external_continue() -> io::Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "kill -STOP $$; exit 7"]);
        let state = Arc::default();
        let mut child = ForegroundChild::spawn(command, false, true, &state)?;
        child.await_change()?;
        assert!(matches!(
            child.consume_change()?,
            Some(Some(ForegroundWaitStatus::Frozen(_)))
        ));
        child.release_pipeline();
        assert_eq!(state.pgrp(), 0);
        signal::kill(Pid::from_raw(child.pid() as i32), signal::SIGCONT)?;
        loop {
            child.await_change()?;
            if let Some(Some(ForegroundWaitStatus::Finished(status))) = child.consume_change()? {
                assert!(matches!(status, ExitStatus::Exited(7)));
                break;
            }
        }
        Ok(())
    }
}
