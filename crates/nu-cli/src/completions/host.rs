//! Off-thread execution primitives for completion, hints, and the status line:
//! - [`EvalPool`] / [`spawn_eval`]: bounded pool of 32 MiB workers replacing per-miss OS thread
//!   spawning, each of which ends once it has been idle for [`IDLE`];
//! - [`run_within`]: a run of a source on that pool, stopped once its time is up, whether a
//!   worker runs it by then or not, by the one thread of [`stop_after`];
//! - [`stopped_by`]: an engine whose evaluation ends, with the programs it started, when its run
//!   is stopped, so that no run keeps a worker of the pool for good;
//! - [`LatestSlot`]: persistent single-worker latest-wins coalescing runner for per-keystroke UI
//!   tasks (status line probes, const previews, history hint validation, and the completion
//!   modules a line names).
//!
//! A job that cannot be run, as where no thread can be started for it, is dropped: what it holds
//! is let go of, as a [`Ticket`](nu_completion::Ticket) that ends its run with nothing. One that
//! panics is let go of as well, and its thread goes on with the next.

use crate::completions::{EVALUATION_STACK_SIZE, catch_completion_panic};
use nu_completion::{Stop, WeakStop};
use nu_protocol::{
    Signals,
    engine::{EngineState, ThreadJob},
};
use nu_utils::time::Instant;
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// Maximum concurrent evaluation workers kept in the global [`EvalPool`].
const EVAL_WORKERS: usize = 4;
/// How long a worker of an [`EvalPool`] waits for a task before it ends, giving back what its
/// stack and its thread's allocator caches hold.
const IDLE: Duration = Duration::from_secs(60);

type BgTask = Box<dyn FnOnce() + Send>;

/// What starts the thread of a worker: [`thread::Builder::spawn`], which a test has fail.
type Spawn = fn(thread::Builder, BgTask) -> io::Result<()>;

fn spawn_thread(builder: thread::Builder, task: BgTask) -> io::Result<()> {
    builder.spawn(task).map(drop)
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
    spawn: Spawn,
}

impl EvalPool {
    pub(crate) fn new(name: &'static str, limit: usize) -> Self {
        Self {
            name,
            limit: limit.max(1),
            shared: Arc::default(),
            spawn: spawn_thread,
        }
    }

    /// Queue `job` for a worker. Where there is none, and none can be started, the jobs that
    /// wait are dropped, outside the pool's lock: no worker would run them.
    pub(crate) fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let (mutex, cvar) = &*self.shared;
        let mut state = lock(mutex);
        state.queue.push_back(Box::new(job));
        let need_worker = state.spawned < self.limit && state.queue.len() > state.idle;
        if need_worker {
            state.spawned += 1;
        }
        drop(state);

        if !need_worker {
            cvar.notify_one();
        } else if let Err(err) = self.spawn_worker() {
            log::warn!("no thread for {}: {err}", self.name);
            let mut state = lock(mutex);
            state.spawned -= 1;
            let stranded = match state.spawned {
                0 => std::mem::take(&mut state.queue),
                _ => VecDeque::new(),
            };
            drop(state);
            drop(stranded);
        }
    }

    fn spawn_worker(&self) -> io::Result<()> {
        let shared = Arc::clone(&self.shared);
        let builder = thread::Builder::new().name(self.name.to_owned());
        (self.spawn)(
            builder.stack_size(EVALUATION_STACK_SIZE),
            Box::new(move || {
                let (mutex, cvar) = &*shared;
                let mut state = lock(mutex);
                loop {
                    if let Some(task) = state.queue.pop_front() {
                        drop(state);
                        let _ = catch_completion_panic(task);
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
            }),
        )
    }

    /// Run `job` for the run that `stop` stops, which `expire` is called with once `limit` has
    /// passed since now, unless the run ended first: a job that waits for a worker is as late as
    /// one that runs. A run that nothing could stop in time is not run: `job` is dropped.
    pub(crate) fn run_within(
        &self,
        limit: Duration,
        stop: &Stop,
        expire: impl FnOnce(&Stop) + Send + 'static,
        job: impl FnOnce() + Send + 'static,
    ) {
        if stop_after(limit, stop, expire) {
            self.submit(job);
        }
    }
}

/// The shared [`EvalPool`] of background completion and usage evaluation.
fn pool() -> &'static EvalPool {
    static POOL: OnceLock<EvalPool> = OnceLock::new();
    POOL.get_or_init(|| EvalPool::new("completion eval", EVAL_WORKERS))
}

/// Submit a background completion or usage evaluation to the shared [`EvalPool`].
pub(crate) fn spawn_eval(job: impl FnOnce() + Send + 'static) {
    pool().submit(job);
}

/// [`EvalPool::run_within`] on the shared pool.
pub(crate) fn run_within(
    limit: Duration,
    stop: &Stop,
    expire: impl FnOnce(&Stop) + Send + 'static,
    job: impl FnOnce() + Send + 'static,
) {
    pool().run_within(limit, stop, expire, job);
}

type ExpireFn = Box<dyn FnOnce(&Stop) + Send>;

/// When a run is out of time.
struct Deadline {
    at: Instant,
    /// The run, for as long as it has not ended.
    run: WeakStop,
    expire: ExpireFn,
}

/// The deadlines of runs, and whether the one thread that stops the runs that outlast them,
/// rather than a thread waiting beside each run, is watching them.
struct Deadlines {
    pending: Mutex<(Vec<Deadline>, bool)>,
    added: Condvar,
}

static DEADLINES: Deadlines = Deadlines {
    pending: Mutex::new((Vec::new(), false)),
    added: Condvar::new(),
};

/// Have `expire` called with `run` once `after` has passed, unless the run ended first: whether
/// it will be, as there may be no thread to watch the time.
#[must_use]
pub(crate) fn stop_after(
    after: Duration,
    run: &Stop,
    expire: impl FnOnce(&Stop) + Send + 'static,
) -> bool {
    let mut pending = lock(&DEADLINES.pending);
    if !pending.1 {
        let spawned = thread::Builder::new()
            .name("completion deadlines".into())
            .spawn(|| watch(&DEADLINES));
        match spawned {
            Ok(_) => pending.1 = true,
            Err(err) => {
                log::warn!("no thread to stop sources that outlast their time: {err}");
                return false;
            }
        }
    }
    pending.0.push(Deadline {
        at: Instant::now() + after,
        run: run.downgrade(),
        expire: Box::new(expire),
    });
    DEADLINES.added.notify_one();
    true
}

/// Take from `pending` the runs that are out of time at `now`, with what is called for each,
/// and forget those that ended.
fn due(pending: &mut Vec<Deadline>, now: Instant) -> Vec<(Stop, ExpireFn)> {
    pending.retain(|deadline| deadline.run.upgrade().is_some());
    (pending.extract_if(.., |deadline| deadline.at <= now))
        .filter_map(|deadline| Some((deadline.run.upgrade()?, deadline.expire)))
        .collect()
}

fn watch(deadlines: &Deadlines) {
    let mut pending = lock(&deadlines.pending);
    loop {
        let now = Instant::now();
        let expired = due(&mut pending.0, now);
        if !expired.is_empty() {
            drop(pending);
            for (run, expire) in expired {
                let _ = catch_completion_panic(|| expire(&run));
            }
            pending = lock(&deadlines.pending);
            continue;
        }
        let next = pending.0.iter().map(|deadline| deadline.at).min();
        pending = match next {
            Some(next) => {
                (deadlines.added)
                    .wait_timeout(pending, next.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => (deadlines.added.wait(pending)).unwrap_or_else(PoisonError::into_inner),
        };
    }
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
        let superseded = state.job.replace(Box::new(job));
        let start_thread = !state.spawned;
        if start_thread {
            state.spawned = true;
        }
        drop(state);
        drop(superseded);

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

    /// Wait until every job submitted is over, `patience` at most: whether they are.
    pub(crate) fn wait_idle(&self, patience: Duration) -> bool {
        let state = lock(&self.inner.state);
        let working = |state: &mut LatestState| state.busy || state.job.is_some();
        let waited = self.inner.idle.wait_timeout_while(state, patience, working);
        let (_state, timeout) = waited.unwrap_or_else(PoisonError::into_inner);
        !timeout.timed_out()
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
                    let _ = catch_completion_panic(task);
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
            let dropped = state.job.take();
            drop(state);
            drop(dropped);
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

    /// A run is due once its time is up, and one that ended is forgotten.
    #[test]
    fn a_run_out_of_time_is_due_and_an_ended_one_is_forgotten() {
        let now = Instant::now();
        let (late, early, ended) = (Stop::default(), Stop::default(), Stop::default());
        let deadline = |run: &Stop, after| Deadline {
            at: now + after,
            run: run.downgrade(),
            expire: Box::new(Stop::stop),
        };
        let mut pending = vec![
            deadline(&late, Duration::ZERO),
            deadline(&early, Duration::from_secs(60)),
            deadline(&ended, Duration::ZERO),
        ];
        drop(ended);
        for (run, expire) in due(&mut pending, now) {
            expire(&run);
        }
        assert!(late.is_stopped() && !early.is_stopped() && pending.len() == 1);
    }

    /// A job that no worker can be started for is dropped, with what it holds, and the next one
    /// starts a worker again.
    #[test]
    fn a_job_no_worker_can_run_is_dropped() {
        static FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let pool = EvalPool {
            spawn: |builder, task| match FAILS.swap(false, Ordering::Relaxed) {
                true => Err(io::Error::other("no threads")),
                false => spawn_thread(builder, task),
            },
            ..EvalPool::new("test eval pool", 1)
        };
        let held = Arc::new(());
        let holds = Arc::clone(&held);
        pool.submit(move || drop(holds));
        assert_eq!(Arc::strong_count(&held), 1);
        let (ran, done) = mpsc::channel();
        pool.submit(move || ran.send(()).expect("sent"));
        done.recv_timeout(Duration::from_secs(10)).expect("ran");
    }

    /// A run that waits for a worker is out of time as one that runs is.
    #[test]
    fn a_queued_run_expires_without_a_worker() {
        let pool = EvalPool::new("test eval pool", 1);
        let (release, busy) = mpsc::channel::<()>();
        pool.submit(move || {
            let _ = busy.recv();
        });
        let (expired, expiry) = mpsc::channel();
        let run = Stop::default();
        let expire = move |_: &Stop| expired.send(()).expect("sent");
        pool.run_within(Duration::ZERO, &run, expire, || {});
        expiry
            .recv_timeout(Duration::from_secs(10))
            .expect("expired");
        drop(release);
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
        assert!(slot.wait_idle(Duration::from_secs(10)) && !slot.is_busy());
        assert_eq!(*lock(&ran), vec![20]);
        assert_eq!(dropped.load(Ordering::Relaxed), 20);
    }
}
