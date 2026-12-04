//! Where completion runs work off the calling thread: one evaluation with a timeout, or a queue
//! that runs one task after another on a single 32 MiB-stack thread.

use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use crate::completions::EVALUATION_STACK_SIZE;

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
