//! Unified background worker host for completion, speculative data evaluation, preview, and
//! status-line work.
//!
//! Replaces the scattered per-feature `thread::Builder::new().stack_size(...)` spawners with
//! one bounded 32 MiB-stack worker primitive supporting cooperative cancellation and timeouts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::completions::EVALUATION_STACK_SIZE;

/// A single-lane background worker with a 32 MiB stack and cooperative latest-wins cancellation.
///
/// Submitting a new job cancels any in-flight job's [`CancelFlag`] and replaces any queued job
/// before the worker picks it up, so typing fast never piles up stale threads.
pub(crate) struct WorkerLane<Req> {
    shared: Arc<LaneShared<Req>>,
}

/// Cooperative cancellation handle passed into each job.
#[derive(Clone, Default)]
pub(crate) struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Pending<Req> {
    req: Req,
    cancel: CancelFlag,
}

struct LaneState<Req> {
    pending: Option<Pending<Req>>,
    active_cancel: Option<CancelFlag>,
    shutdown: bool,
}

struct LaneShared<Req> {
    state: Mutex<LaneState<Req>>,
    wake_worker: Condvar,
}

impl<Req: Send + 'static> WorkerLane<Req> {
    /// Spawn a dedicated 32 MiB-stack worker thread running `handler(req, cancel)`.
    pub(crate) fn spawn(
        name: &str,
        mut handler: impl FnMut(Req, CancelFlag) + Send + 'static,
    ) -> Option<Self> {
        let shared = Arc::new(LaneShared {
            state: Mutex::new(LaneState {
                pending: None,
                active_cancel: None,
                shutdown: false,
            }),
            wake_worker: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        thread::Builder::new()
            .name(name.to_owned())
            .stack_size(EVALUATION_STACK_SIZE)
            .spawn(move || {
                loop {
                    let job = {
                        let Ok(mut st) = worker_shared.state.lock() else {
                            return;
                        };
                        while st.pending.is_none() && !st.shutdown {
                            let Ok(guard) = worker_shared.wake_worker.wait(st) else {
                                return;
                            };
                            st = guard;
                        }
                        if st.shutdown {
                            return;
                        }
                        let job = st.pending.take();
                        st.active_cancel = job.as_ref().map(|j| j.cancel.clone());
                        job
                    };
                    let Some(job) = job else { continue };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handler(job.req, job.cancel);
                    }));
                    if let Ok(mut st) = worker_shared.state.lock() {
                        st.active_cancel = None;
                    }
                }
            })
            .ok()?;
        Some(Self { shared })
    }

    /// Submit `req` asynchronously (latest-wins).
    pub(crate) fn submit(&self, req: Req) -> bool {
        let Ok(mut st) = self.shared.state.lock() else {
            return false;
        };
        if let Some(prev) = st.pending.take() {
            prev.cancel.cancel();
        }
        if let Some(active) = &st.active_cancel {
            active.cancel();
        }
        st.pending = Some(Pending {
            req,
            cancel: CancelFlag::default(),
        });
        self.shared.wake_worker.notify_one();
        true
    }
}

impl<Req> Drop for WorkerLane<Req> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.shutdown = true;
            if let Some(prev) = st.pending.take() {
                prev.cancel.cancel();
            }
            if let Some(active) = &st.active_cancel {
                active.cancel();
            }
            self.shared.wake_worker.notify_all();
        }
    }
}

/// How long a script that asks for completions waits for an evaluation, where the line editor
/// waits only `budget`: a script asked for the answer and takes it whenever it comes, so what it
/// gets doesn't depend on how loaded the machine is.
const PATIENT_BUDGET: Duration = Duration::from_secs(10);

thread_local! {
    static PATIENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with evaluations on this thread waiting [`PATIENT_BUDGET`] rather than their own.
pub(crate) fn patiently<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PATIENT.with(|patient| patient.set(self.0));
        }
    }
    let _restore = Restore(PATIENT.with(|patient| patient.replace(true)));
    f()
}

/// How long an evaluation whose own limit is `budget` is waited for on this thread.
pub(crate) fn budget(budget: Duration) -> Duration {
    match PATIENT.with(std::cell::Cell::get) {
        true => budget.max(PATIENT_BUDGET),
        false => budget,
    }
}

/// Run a one-shot closure on a 32 MiB-stack thread with a hard wait timeout.
///
/// Used when a call needs a fresh thread (e.g. arbitrary `FnOnce` capturing non-reusable state)
/// without duplicating `thread::Builder` + `mpsc` boilerplate.
pub(crate) fn run_with_timeout<T: Send + 'static>(
    name: &str,
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::Builder::new()
        .name(name.to_owned())
        .stack_size(EVALUATION_STACK_SIZE)
        .spawn(move || {
            let _ = tx.send(f());
        })
        .ok()?;
    rx.recv_timeout(timeout).ok()
}

type BgTask = Box<dyn FnOnce() + Send>;

/// A persistent FIFO background queue backed by a single 32 MiB-stack thread, spawned lazily on
/// first submission. Replaces per-request `thread::Builder::spawn` for async cache fills.
pub(crate) struct BgQueue {
    name: &'static str,
    tx: Mutex<Option<std::sync::mpsc::Sender<BgTask>>>,
}

impl BgQueue {
    pub(crate) const fn new(name: &'static str) -> Self {
        Self {
            name,
            tx: Mutex::new(None),
        }
    }

    fn spawn_worker(&self) -> std::sync::mpsc::Sender<BgTask> {
        let (tx, rx) = std::sync::mpsc::channel::<BgTask>();
        let _ = thread::Builder::new()
            .name(self.name.to_owned())
            .stack_size(EVALUATION_STACK_SIZE)
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                }
            });
        tx
    }

    /// Enqueue a task on the worker thread (spawning or respawning it if needed).
    pub(crate) fn push(&self, job: impl FnOnce() + Send + 'static) {
        let Ok(mut slot) = self.tx.lock() else {
            return;
        };
        let tx = slot.get_or_insert_with(|| self.spawn_worker());
        if let Err(std::sync::mpsc::SendError(job)) = tx.send(Box::new(job)) {
            let fresh = self.spawn_worker();
            let _ = fresh.send(job);
            *slot = Some(fresh);
        }
    }
}
