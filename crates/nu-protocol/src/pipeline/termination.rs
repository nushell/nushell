//! Ending a script that was told to stop by a signal such as SIGTERM, but only after its `finally`
//! blocks have run.
//!
//! This is separate from [`Signals`](crate::Signals), because a script can carry on after an
//! interrupt, but not after this. It's global, because a signal is for the whole process.

use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
    },
    thread::ThreadId,
};

/// How many `finally` blocks would run if the script ended now.
static WAITING_FINALLY: AtomicUsize = AtomicUsize::new(0);

/// The signal that ends the script, [`NONE`], or [`TAKEN`].
static SIGNAL: AtomicI32 = AtomicI32::new(NONE);
const NONE: i32 = 0;
const TAKEN: i32 = -1;

/// Whether the interrupt that comes with [`SIGNAL`] has been triggered.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// The thread that runs the script.
static SCRIPT_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// Counts a `finally` block that hasn't run yet, for as long as this value exists.
///
/// A clone doesn't count: a job or a helper thread gets a copy of its caller's stack, but never
/// runs the `finally` blocks on it.
#[derive(Debug)]
pub struct WaitingFinally {
    counted: bool,
}

impl WaitingFinally {
    pub fn new() -> Self {
        WAITING_FINALLY.fetch_add(1, Ordering::SeqCst);
        Self { counted: true }
    }
}

impl Default for WaitingFinally {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for WaitingFinally {
    fn clone(&self) -> Self {
        Self { counted: false }
    }
}

impl Drop for WaitingFinally {
    fn drop(&mut self) {
        if self.counted {
            WAITING_FINALLY.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Make the current thread the one that ends the script. Has to be called before
/// [`request_termination`] is used.
pub fn set_script_thread() {
    let _ = SCRIPT_THREAD.set(std::thread::current().id());
}

/// Ask the script to run its `finally` blocks and end because of `signal`. `interrupt` has to
/// trigger the interrupt that makes it stop what it is doing.
///
/// Returns `false` if there is nothing to wait for: no `finally` block has to run, or an earlier
/// signal already ends the script. The process should then end right away.
#[must_use]
pub fn request_termination(signal: i32, interrupt: impl FnOnce()) -> bool {
    let requested = WAITING_FINALLY.load(Ordering::SeqCst) > 0
        && SIGNAL
            .compare_exchange(NONE, signal, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
    if requested {
        // Set even if `interrupt` panics, or `take_termination` would wait forever.
        struct SetInterrupted;
        impl Drop for SetInterrupted {
            fn drop(&mut self) {
                INTERRUPTED.store(true, Ordering::SeqCst);
            }
        }
        let _interrupted = SetInterrupted;
        interrupt();
    }
    requested
}

/// Whether the script still has to be ended by the current thread.
#[inline]
#[doc(hidden)]
pub fn termination_requested() -> bool {
    #[cold]
    fn on_script_thread() -> bool {
        SCRIPT_THREAD.get() == Some(&std::thread::current().id())
    }

    SIGNAL.load(Ordering::Relaxed) > NONE && on_script_thread()
}

/// The exit code to end the script with, if the current thread has to. Gives it only once, so
/// that the `finally` blocks can handle their own errors.
///
/// The interrupt has been triggered when this returns, so the caller can reset it. Otherwise it
/// could still come later, and stop a `finally` block.
pub fn take_termination() -> Option<i32> {
    if !termination_requested() {
        return None;
    }
    while !INTERRUPTED.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    Some(128 + SIGNAL.swap(TAKEN, Ordering::SeqCst))
}

/// Whether a signal has to end the script, but the script thread hasn't noticed yet.
pub fn termination_pending() -> bool {
    SIGNAL.load(Ordering::SeqCst) > NONE
}

/// Whether the script is ending because of a signal.
pub fn termination_taken() -> bool {
    SIGNAL.load(Ordering::SeqCst) == TAKEN
}
