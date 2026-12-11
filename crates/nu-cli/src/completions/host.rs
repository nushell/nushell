//! Off-thread execution primitives for completion, hints, and the status line:
//! - [`patiently`] / [`budget`]: script vs. interactive foreground wait budgets;
//! - [`kickoff`] / [`record_kickoff`]: non-blocking source discovery so all cold or invalidated
//!   sources dispatch at `t = 0` before a single shared barrier;
//! - [`EvalPool`] / [`spawn_eval`]: bounded pool of 32 MiB workers replacing per-miss OS thread
//!   spawning, each of which ends once it has been idle for [`IDLE`];
//! - [`stopped_by`]: an engine whose evaluation ends, with the programs it started, when its run
//!   is stopped, so that no run keeps a worker of the pool for good;
//! - [`LatestSlot`]: persistent single-worker latest-wins coalescing runner for per-keystroke UI
//!   tasks (status line probes, const previews, and history hint validation).

use crate::completions::EVALUATION_STACK_SIZE;
use nu_completion::{SourceKey, Stop};
use nu_protocol::{
    Signals,
    engine::{EngineState, ThreadJob},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// How long a script that asks for completions waits for an evaluation, where the line editor
/// waits only `budget`: a script asked for the answer and takes it whenever it comes, so what it
/// gets doesn't depend on how loaded the machine is.
const PATIENT_BUDGET: Duration = Duration::from_secs(10);

/// Maximum concurrent evaluation workers kept in the global [`EvalPool`].
const EVAL_WORKERS: usize = 4;
/// How long a worker of an [`EvalPool`] waits for a task before it ends, giving back what its
/// stack and its thread's allocator caches hold.
const IDLE: Duration = Duration::from_secs(60);

type BgTask = Box<dyn FnOnce() + Send>;

thread_local! {
    static PATIENT: Cell<bool> = const { Cell::new(false) };
    static KICKOFF: RefCell<Option<Vec<SourceKey>>> = const { RefCell::new(None) };
}

/// A lock that a panic elsewhere has not made unusable: completion never fails for a cache.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A bound on how many runs of one kind go at once.
pub(crate) struct Slots {
    taken: AtomicUsize,
    limit: usize,
}

/// One of [`Slots`], given back when it drops.
pub(crate) struct Slot<'a>(&'a Slots);

impl Slots {
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            taken: AtomicUsize::new(0),
            limit,
        }
    }

    /// A slot, if one is free.
    pub(crate) fn take(&self) -> Option<Slot<'_>> {
        let slot = Slot(self);
        (self.taken.fetch_add(1, Ordering::Relaxed) < self.limit).then_some(slot)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.taken.fetch_sub(1, Ordering::Relaxed);
    }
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
    if PATIENT.with(Cell::get) {
        budget.max(PATIENT_BUDGET)
    } else {
        budget
    }
}

/// Run `f` in a non-blocking source-discovery pass, returning `(out, kicked_keys)` so every cold
/// or invalidated table starts concurrently at `t = 0` before a single shared wait.
pub(crate) fn kickoff<T>(f: impl FnOnce() -> T) -> (T, Vec<SourceKey>) {
    struct Guard(Option<Vec<SourceKey>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            KICKOFF.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _guard = Guard(KICKOFF.with(|slot| slot.borrow_mut().replace(Vec::new())));
    let out = f();
    let kicked = KICKOFF.with(|slot| slot.borrow_mut().take().unwrap_or_default());
    (out, kicked)
}

/// If this thread is inside [`kickoff`], record `key` for the shared barrier and return `true` so
/// the caller skips inline per-source waiting.
pub(crate) fn record_kickoff(key: &SourceKey) -> bool {
    KICKOFF.with(|slot| {
        let mut active = slot.borrow_mut();
        let Some(keys) = active.as_mut() else {
            return false;
        };
        if !keys.contains(key) {
            keys.push(key.clone());
        }
        true
    })
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<BgTask>,
    spawned: usize,
    idle: usize,
}

/// Bounded pool of 32 MiB-stack worker threads, spawned lazily up to `limit` only when queued
/// tasks exceed idle workers, each ending once it has waited [`IDLE`] for a task.
pub(crate) struct EvalPool {
    name: &'static str,
    limit: usize,
    shared: Arc<(Mutex<PoolState>, Condvar)>,
}

impl EvalPool {
    pub(crate) fn new(name: &'static str, limit: usize) -> Self {
        Self {
            name,
            limit: limit.max(1),
            shared: Arc::default(),
        }
    }

    pub(crate) fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let (mutex, cvar) = &*self.shared;
        let mut state = lock(mutex);
        state.queue.push_back(Box::new(job));
        let need_worker = state.spawned < self.limit && state.queue.len() > state.idle;
        if need_worker {
            state.spawned += 1;
        }
        drop(state);

        if need_worker {
            self.spawn_worker();
        } else {
            cvar.notify_one();
        }
    }

    fn spawn_worker(&self) {
        let shared = Arc::clone(&self.shared);
        let builder = thread::Builder::new().name(self.name.to_owned());
        let spawned = builder.stack_size(EVALUATION_STACK_SIZE).spawn(move || {
            let (mutex, cvar) = &*shared;
            let mut state = lock(mutex);
            loop {
                if let Some(task) = state.queue.pop_front() {
                    drop(state);
                    let _ = catch_unwind(AssertUnwindSafe(task));
                    state = lock(mutex);
                } else {
                    state.idle += 1;
                    let waited;
                    (state, waited) = cvar
                        .wait_timeout(state, IDLE)
                        .unwrap_or_else(PoisonError::into_inner);
                    state.idle -= 1;
                    if waited.timed_out() && state.queue.is_empty() {
                        state.spawned -= 1;
                        return;
                    }
                }
            }
        });
        if spawned.is_err() {
            // The job waits for a worker that the next submit tries to start again. It is not
            // run here: this may be the editor's thread, and whoever waits for the job gives up
            // at its budget.
            let (mutex, cvar) = &*self.shared;
            let mut state = lock(mutex);
            state.spawned = state.spawned.saturating_sub(1);
            drop(state);
            cvar.notify_one();
        }
    }
}

/// Submit a background completion or usage evaluation to the shared [`EvalPool`].
pub(crate) fn spawn_eval(job: impl FnOnce() + Send + 'static) {
    static POOL: OnceLock<EvalPool> = OnceLock::new();
    POOL.get_or_init(|| EvalPool::new("completion eval", EVAL_WORKERS))
        .submit(job);
}

/// Make `engine` the engine of a run that `stop` stops. What the run evaluates is interrupted
/// then, as by the signals of any engine, and the programs it has started are ended: nothing
/// else wakes a run that waits to read what a program prints.
///
/// The run is a job that no table lists. A job is what an engine tells of each program it starts
/// ([`ThreadJob::try_spawn`]), and what starts none once it is interrupted.
pub(crate) fn stopped_by(engine: &mut EngineState, stop: &Stop) {
    let signals = Signals::new(Arc::clone(stop.flag()));
    engine.set_signals(signals.clone());
    // Nothing is sent to a job that no table lists.
    let (mail, _) = mpsc::channel();
    let job = ThreadJob::new(signals, None, true, mail);
    engine.current_job.background_thread_job = Some(job.clone());
    // The programs of a job are in a process group of the job's own.
    engine.pipeline_externals_state = Arc::default();
    stop.then(move || end_programs(job.collect_pids()));
}

/// End the programs `pids`, which are running or not yet waited for, with what they started.
#[cfg(unix)]
fn end_programs(pids: Vec<u32>) {
    use nix::{
        sys::signal::{Signal, kill, killpg},
        unistd::Pid,
    };
    // A program that is run without the terminal leads a group of its own, and what it started
    // holds its output open as it does. One that is not is ended alone.
    for pid in pids.into_iter().filter_map(|pid| i32::try_from(pid).ok()) {
        let pid = Pid::from_raw(pid);
        if pid.as_raw() > 0 && killpg(pid, Signal::SIGKILL).is_err() {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
}

/// End the programs `pids`, which are running or not yet waited for.
#[cfg(not(unix))]
fn end_programs(pids: Vec<u32>) {
    if pids.is_empty() {
        return;
    }
    // Ending a program here runs another and waits for it, which whoever stops a run is not to.
    let _ = thread::Builder::new()
        .name("completion stop".into())
        .spawn(move || {
            for pid in pids {
                let _ = nu_system::kill_by_pid(pid.into());
            }
        });
}

#[derive(Default)]
struct LatestState {
    job: Option<BgTask>,
    spawned: bool,
    busy: bool,
    closed: bool,
}

#[derive(Default)]
struct LatestInner {
    state: Mutex<LatestState>,
    ready: Condvar,
    idle: Condvar,
}

/// Persistent single-worker coalescing runner: [`Self::submit`] replaces any not-yet-started job
/// in O(1), preventing stale FIFO backlogs on rapid keystrokes and exiting cleanly on drop.
pub(crate) struct LatestSlot {
    name: &'static str,
    inner: Arc<LatestInner>,
}

impl LatestSlot {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            inner: Arc::default(),
        }
    }

    /// Replace any pending unstarted job with `job`, lazily spawning the worker on first use.
    pub(crate) fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let mut state = lock(&self.inner.state);
        if state.closed {
            return;
        }
        state.job = Some(Box::new(job));
        let start_thread = !state.spawned;
        if start_thread {
            state.spawned = true;
        }
        drop(state);

        if start_thread {
            self.spawn_worker();
        } else {
            self.inner.ready.notify_one();
        }
    }

    /// True while a submitted job is either queued or actively executing on the worker thread.
    pub(crate) fn is_busy(&self) -> bool {
        let state = lock(&self.inner.state);
        state.busy || state.job.is_some()
    }

    #[cfg(test)]
    pub(crate) fn wait_idle(&self) {
        let mut state = lock(&self.inner.state);
        while state.busy || state.job.is_some() {
            state = self
                .inner
                .idle
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn spawn_worker(&self) {
        let inner = Arc::clone(&self.inner);
        let builder = thread::Builder::new().name(self.name.to_owned());
        let spawned = builder.stack_size(EVALUATION_STACK_SIZE).spawn(move || {
            let mut state = lock(&inner.state);
            loop {
                if let Some(task) = state.job.take() {
                    state.busy = true;
                    drop(state);
                    let _ = catch_unwind(AssertUnwindSafe(task));
                    state = lock(&inner.state);
                    state.busy = false;
                    if state.job.is_none() {
                        inner.idle.notify_all();
                    }
                } else if state.closed {
                    state.spawned = false;
                    inner.idle.notify_all();
                    return;
                } else {
                    state = inner
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        });
        if spawned.is_err() {
            let mut state = lock(&self.inner.state);
            state.spawned = false;
            state.job = None;
            self.inner.idle.notify_all();
        }
    }
}

impl Drop for LatestSlot {
    fn drop(&mut self) {
        let mut state = lock(&self.inner.state);
        state.closed = true;
        let dropped = state.job.take();
        drop(state);
        drop(dropped);
        self.inner.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    fn sample_key(name: &str) -> SourceKey {
        SourceKey {
            source: name.to_owned(),
            params: Vec::new(),
            cwd: None,
            env: 0,
        }
    }

    /// What a run evaluates reads the signals of its engine, which are those of the run: what
    /// is stopped is interrupted, whoever stops it.
    #[test]
    fn what_a_run_evaluates_is_interrupted_when_the_run_is_stopped() {
        let (mut engine, stop) = (EngineState::new(), Stop::default());
        stopped_by(&mut engine, &stop);
        assert!(!engine.signals().interrupted());
        stop.clone().stop();
        assert!(engine.signals().interrupted());
    }

    #[test]
    fn kickoff_deduplicates_keys_and_restores_outer_scope() {
        assert!(!record_kickoff(&sample_key("outside")));
        let (val, keys) = kickoff(|| {
            assert!(record_kickoff(&sample_key("branches")));
            assert!(record_kickoff(&sample_key("tags")));
            assert!(record_kickoff(&sample_key("branches")));
            42
        });
        assert_eq!(val, 42);
        assert_eq!(keys, vec![sample_key("branches"), sample_key("tags")]);
        assert!(!record_kickoff(&sample_key("after")));
    }

    #[test]
    fn eval_pool_runs_four_concurrent_jobs_without_serializing() {
        let pool = EvalPool::new("test eval pool", 4);
        let barrier = Arc::new(Barrier::new(5));
        for _ in 0..4 {
            let b = Arc::clone(&barrier);
            pool.submit(move || {
                b.wait();
            });
        }
        barrier.wait();
    }

    #[test]
    fn latest_slot_coalesces_queued_jobs_and_drops_superseded_closures() {
        let slot = LatestSlot::new("test latest slot");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        slot.submit(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx.recv().expect("first job started");
        assert!(slot.is_busy());

        let (ran, dropped) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicUsize::new(0)),
        );
        struct DropCount(Arc<AtomicUsize>);
        impl Drop for DropCount {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        for idx in 1..=20usize {
            let (ran, guard) = (Arc::clone(&ran), DropCount(Arc::clone(&dropped)));
            slot.submit(move || {
                let _keep = guard;
                lock(&ran).push(idx);
            });
        }
        // The 19 overwritten jobs must already have dropped before job 1 even finishes.
        assert_eq!(dropped.load(Ordering::Relaxed), 19);

        drop(release_tx);
        slot.wait_idle();
        assert!(!slot.is_busy());
        assert_eq!(*lock(&ran), vec![20]);
        assert_eq!(dropped.load(Ordering::Relaxed), 20);
    }
}
