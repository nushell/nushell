//! What completion keeps of the tables its sources gave, and when it asks them again.
//!
//! Sources are keyed by [`SourceKey`] with TTL/watch [`RefreshPolicy`] and traced [`FileReads`].
//! Stale rows serve immediately while revalidating in the background; [`Ticket`] RAII drop reaps
//! unfinished runs and wakes waiters; newer [`RequestKind::Editor`] requests supersede older ones
//! while [`RequestKind::Script`] requests never cancel editor runs.

use crate::router::Freshness;
use nu_protocol::RefreshPolicy;
use nu_utils::time::Instant;
use std::{
    collections::HashMap,
    fmt,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// The most sources whose rows a [`TableCache`] keeps.
const CAPACITY: usize = 256;
/// The most cells of rows a [`TableCache`] keeps in all, by what each [weighs](Weigh): the rows
/// of a couple of sources that give as many as completion reads, or of hundreds that give few.
const CELLS: usize = 250_000;
const DIRECTORY_ENTRIES: usize = 2_048;
const TRACED_READS: usize = 64;
/// How long after a change a file is too recent to tell another change of it by its stamp: the
/// modification times of some file systems are this coarse (FAT keeps two seconds).
const SETTLE: Duration = Duration::from_secs(2);
/// The same for a time with a fraction of a second, which only a finer clock keeps: the clocks
/// that date files tick in milliseconds (a kernel's coarse clock).
const FINE_SETTLE: Duration = Duration::from_millis(100);

/// Unique identifier of an active completion [`Request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(u64);

impl RequestId {
    #[inline]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// What a source was asked with: source identity, parameter bindings, working directory, and env hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceKey {
    pub source: String,
    pub params: Vec<(String, Vec<String>)>,
    pub cwd: Option<PathBuf>,
    pub env: u64,
}

impl fmt::Display for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)?;
        for (name, values) in &self.params {
            write!(f, " {name}={}", values.join(","))?;
        }
        Ok(())
    }
}

/// A file or directory a run read, whether it read the whole tree below (`deep`), and how it
/// looked just before it was read: a change after that is one the run did not see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    pub path: PathBuf,
    pub deep: bool,
    seen: Look,
}

/// How a file or directory looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Nothing was there.
    Missing,
    /// Its times, size and identity, and those of what is in it.
    Stamped(u64),
    /// A directory with more entries than [`DIRECTORY_ENTRIES`], whose change cannot be told.
    TooLarge,
    /// Changed so lately that a change of the same size within the tick of a coarse clock
    /// ([`SETTLE`]) would not change the stamp.
    Recent,
}

impl FileRead {
    /// `path` as it looks now, read shallowly or `deep` across its subtree.
    pub fn now(path: PathBuf, deep: bool) -> Self {
        let seen = look(&path, deep);
        Self { path, deep, seen }
    }

    /// Whether the file looks otherwise than when it was read. One that could not be told by
    /// its look is taken to have changed.
    fn changed(&self) -> bool {
        matches!(self.seen, Look::TooLarge | Look::Recent)
            || look(&self.path, self.deep) != self.seen
    }
}

#[derive(Debug, Default)]
struct Reads {
    reads: Vec<FileRead>,
    overflowed: bool,
}

/// Files read during a provider run (`open`, `ls`, `glob`); at most [`TRACED_READS`] are traced.
#[derive(Debug, Clone, Default)]
pub struct FileReads(Arc<Mutex<Reads>>);

impl FileReads {
    /// Note that `path` is about to be read (shallowly or `deep` across its subtree), as it
    /// looks now. It is looked at outside the lock, as the run reads it right after.
    pub fn record(&self, path: &Path, deep: bool) {
        let known = |reads: &Reads| {
            reads.overflowed
                || reads
                    .reads
                    .iter()
                    .any(|r| r.path == path && (r.deep || !deep))
        };
        if known(&lock(&self.0)) {
            return;
        }
        let read = FileRead::now(path.to_owned(), deep);
        let mut reads = lock(&self.0);
        if known(&reads) {
            return;
        }
        // What cannot all be watched is not watched: the run's rows are kept for a while.
        let overflow = |reads: &mut Reads| (reads.overflowed, _) = (true, reads.reads.clear());
        match reads.reads.iter().position(|r| r.path == path) {
            _ if read.seen == Look::TooLarge => overflow(&mut reads),
            Some(shallow) => reads.reads[shallow] = read,
            None if reads.reads.len() >= TRACED_READS => overflow(&mut reads),
            None => reads.reads.push(read),
        }
    }

    /// The files read so far, or `None` when they cannot all be watched: more were read than
    /// [`TRACED_READS`], or a directory with more entries than are looked at.
    pub fn traced(&self) -> Option<Vec<FileRead>> {
        let reads = lock(&self.0);
        (!reads.overflowed).then(|| reads.reads.clone())
    }
}

fn look(path: &Path, deep: bool) -> Look {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Look::Missing;
    };
    if metadata.modified().ok().is_some_and(is_recent) {
        return Look::Recent;
    }
    let mut hasher = DefaultHasher::new();
    stamp_into(&metadata, &mut hasher);
    if metadata.is_dir() {
        let (mut left, mut pending) = (DIRECTORY_ENTRIES, vec![path.to_owned()]);
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
            entries.sort();
            for entry in entries {
                if left == 0 {
                    return Look::TooLarge;
                }
                left -= 1;
                entry.hash(&mut hasher);
                if let Ok(md) = std::fs::symlink_metadata(&entry) {
                    stamp_into(&md, &mut hasher);
                    if deep && md.is_dir() {
                        pending.push(entry);
                    }
                }
            }
        }
    }
    Look::Stamped(hasher.finish())
}

/// Whether a change at `at` is too recent for the clock that dated it to tell another one.
fn is_recent(at: SystemTime) -> bool {
    let fine = (at.duration_since(SystemTime::UNIX_EPOCH)).is_ok_and(|t| t.subsec_nanos() != 0);
    let settle = if fine { FINE_SETTLE } else { SETTLE };
    SystemTime::now()
        .duration_since(at)
        .is_ok_and(|age| age < settle)
}

fn stamp_into(metadata: &std::fs::Metadata, hasher: &mut DefaultHasher) {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .hash(hasher);
    metadata.len().hash(hasher);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
            .hash(hasher);
    }
}

/// What the files look like that say when `refresh` is over: the paths it watches, and `reads`.
/// What a kept value is watched by: what its run read, as it looked before the run read it,
/// and the paths its policy names, which are looked at now and across their subtrees.
fn stamps(refresh: &RefreshPolicy, mut reads: Vec<FileRead>) -> Vec<FileRead> {
    for path in refresh.paths() {
        match reads.iter_mut().find(|read| &read.path == path) {
            Some(read) if read.deep => {}
            Some(read) => *read = FileRead::now(path.clone(), true),
            None => reads.push(FileRead::now(path.clone(), true)),
        }
    }
    reads
}

/// What is kept for a source.
#[derive(Debug, Clone, PartialEq)]
pub enum Kept<V> {
    Fresh(V),
    Stale(V),
    Invalidated(V),
    Missing,
}

/// What stops one run of a source: a flag that what the run evaluates reads between its steps,
/// and what the run left to be done when it is set. A run that waits on a program it started
/// reads no flag until the program ends, so it leaves the ending of the program here.
///
/// Every clone stops the same run, and a run is stopped more than once: when nothing wants it
/// any more, when it has run too long, when it ends. What was left is done each time, since
/// once may not be enough: a program that is starting another as its group is ended leaves the
/// other behind, for the next time.
///
/// Whoever stops the run does what was left on their own thread, and under the locks they
/// hold: what is left must not wait, nor ask the cache anything.
#[derive(Clone, Default)]
pub struct Stop(Arc<StopState>);

/// What a run leaves to be done when it is stopped.
type Left = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct StopState {
    flag: Arc<AtomicBool>,
    then: Mutex<Vec<Left>>,
}

impl Stop {
    /// The flag, for what reads one: it is set once the run is stopped, and never cleared.
    pub fn flag(&self) -> &Arc<AtomicBool> {
        &self.0.flag
    }

    pub fn is_stopped(&self) -> bool {
        self.0.flag.load(Ordering::Relaxed)
    }

    /// Stop the run, and do what it left to be done: again, where it is stopped already.
    pub fn stop(&self) {
        self.0.flag.store(true, Ordering::Relaxed);
        // Read under the lock and done outside it, so what is done may leave more.
        let left = lock(&self.0.then).clone();
        left.iter().for_each(|then| then());
    }

    /// Have `then` done each time the run is stopped: now as well, if it already is.
    pub fn then(&self, then: impl Fn() + Send + Sync + 'static) {
        let then: Left = Arc::new(then);
        let mut left = lock(&self.0.then);
        left.push(Arc::clone(&then));
        // Read under the lock, which `stop` takes after it sets the flag: a `stop` that did
        // not find `then` there has set the flag that is read here.
        let stopped = self.is_stopped();
        drop(left);
        if stopped {
            then();
        }
    }

    /// A handle that does not keep the run from being forgotten once it ends.
    pub fn downgrade(&self) -> WeakStop {
        WeakStop(Arc::downgrade(&self.0))
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Stop").field(&self.is_stopped()).finish()
    }
}

/// A [`Stop`] that is there for as long as its run is held somewhere: queued, running, or
/// waited for.
pub struct WeakStop(Weak<StopState>);

impl WeakStop {
    pub fn upgrade(&self) -> Option<Stop> {
        self.0.upgrade().map(Stop)
    }
}

/// Type-erased wakeup & dropped-ticket channel shared between [`TableCache`] and [`Ticket`].
#[derive(Default)]
struct Signal {
    dropped: Mutex<Vec<(SourceKey, Stop)>>,
    finished: Condvar,
}

/// A run of a source started by [`TableCache::start`]; dropping an unfinished `Ticket` stops and
/// reaps the run, and wakes waiters.
pub struct Ticket {
    key: SourceKey,
    /// What stops the run, which the cache does when no request wants it any more.
    pub stop: Stop,
    signal: Option<Weak<Signal>>,
}

impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket")
            .field("key", &self.key)
            .field("stop", &self.stop)
            .finish()
    }
}

impl Ticket {
    pub fn key(&self) -> &SourceKey {
        &self.key
    }
}

impl Drop for Ticket {
    /// A ticket that is not finished stops its run, whether or not a cache is still there to be
    /// told.
    fn drop(&mut self) {
        if let Some(signal) = self.signal.take() {
            self.stop.stop();
            if let Some(signal) = signal.upgrade() {
                lock(&signal.dropped).push((self.key.clone(), self.stop.clone()));
                signal.finished.notify_all();
            }
        }
    }
}

/// A source's state, for `debug complete`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: SourceKey,
    pub freshness: Freshness,
    pub refresh: RefreshPolicy,
    pub age: Option<Duration>,
    pub watched: Vec<PathBuf>,
}

struct Entry<V> {
    value: V,
    /// What the value [weighs](Weigh).
    cells: usize,
    fetched: Instant,
    used: Instant,
    refresh: RefreshPolicy,
    stamps: Vec<FileRead>,
    requests: Vec<RequestId>,
    /// Whether the value is to be fetched again before it is offered as fresh, as if a file it
    /// was read from had changed: see [`TableCache::invalidate`].
    invalidated: bool,
}

#[derive(Clone)]
struct EntrySnap {
    expired: bool,
    live: bool,
    invalidated: bool,
    stamps: Vec<FileRead>,
}

impl EntrySnap {
    fn into_kept<V>(self, value: V) -> Kept<V> {
        let changed = self.invalidated
            || (!self.stamps.is_empty() && self.stamps.iter().any(FileRead::changed));
        match (changed, self.expired, self.live) {
            (false, false, _) => Kept::Fresh(value),
            (_, _, true) => Kept::Missing,
            (true, _, false) => Kept::Invalidated(value),
            (false, true, false) => Kept::Stale(value),
        }
    }

    fn freshness(&self, running: bool) -> Freshness {
        if running {
            Freshness::Refreshing
        } else if self.live {
            Freshness::Live
        } else if matches!(self.clone().into_kept(()), Kept::Fresh(())) {
            Freshness::Fresh
        } else {
            Freshness::Stale
        }
    }
}

impl<V> Entry<V> {
    fn snapshot(&self, request: Option<RequestId>) -> EntrySnap {
        let live = self.refresh == RefreshPolicy::Live;
        let expired = if live {
            !request.is_some_and(|id| self.requests.contains(&id))
        } else {
            self.refresh
                .ttl()
                .is_some_and(|ttl| self.fetched.elapsed() >= ttl)
        };
        EntrySnap {
            expired,
            live,
            invalidated: self.invalidated,
            stamps: if live {
                Vec::new()
            } else {
                self.stamps.clone()
            },
        }
    }
}

struct Run {
    stop: Stop,
    editor: Option<RequestId>,
    scripts: Vec<RequestId>,
}

impl Run {
    fn want(&mut self, id: RequestId, kind: RequestKind) {
        match kind {
            RequestKind::Editor => self.editor = Some(self.editor.map_or(id, |prev| prev.max(id))),
            RequestKind::Script if !self.scripts.contains(&id) => self.scripts.push(id),
            RequestKind::Script => {}
        }
    }

    fn is_wanted_by(&self, id: RequestId, kind: RequestKind) -> bool {
        match kind {
            RequestKind::Editor => self.editor.is_some_and(|ed| ed >= id),
            RequestKind::Script => self.scripts.contains(&id),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveRequest {
    id: RequestId,
    kind: RequestKind,
    /// The sources that were run for the request: see [`TableCache::start_for`].
    ran: Vec<SourceKey>,
}

struct Inner<V> {
    entries: HashMap<SourceKey, Entry<V>>,
    runs: HashMap<SourceKey, Run>,
    editor: Option<RequestId>,
    active: Vec<ActiveRequest>,
    finished: u64,
}

impl<V> Inner<V> {
    /// The request `asking` is, while it is active.
    fn resolve_request(&self, asking: Option<RequestId>) -> Option<(RequestId, RequestKind)> {
        let id = asking?;
        let found = self.active.iter().find(|req| req.id == id)?;
        Some((found.id, found.kind))
    }

    fn is_active(&self, id: RequestId) -> bool {
        self.active.iter().any(|req| req.id == id)
    }

    /// Keep `value` for `key`, making room for it by the entries used longest ago: no more than
    /// `sources` of them, of no more than `cells` cells in all.
    fn keep(
        &mut self,
        key: SourceKey,
        value: V,
        refresh: RefreshPolicy,
        stamps: Vec<FileRead>,
        requests: Vec<RequestId>,
        (sources, cells_kept): (usize, usize),
    ) where
        V: Weigh,
    {
        let cells = value.cells();
        self.entries.remove(&key);
        let mut kept: usize = self.entries.values().map(|e| e.cells).sum();
        while !self.entries.is_empty()
            && (self.entries.len() >= sources || kept + cells > cells_kept)
        {
            let Some(oldest) = (self.entries.iter())
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            kept -= self.entries.remove(&oldest).map_or(0, |e| e.cells);
        }
        let now = Instant::now();
        let entry = Entry {
            value,
            cells,
            fetched: now,
            used: now,
            refresh,
            stamps,
            requests,
            invalidated: false,
        };
        self.entries.insert(key, entry);
    }

    fn is_superseded(&self, resolved: Option<(RequestId, RequestKind)>) -> bool {
        matches!(resolved, Some((id, RequestKind::Editor)) if self.editor.is_some_and(|ed| ed > id))
    }
}

/// Who asks: the line editor (newer requests supersede older ones) or a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Editor,
    Script,
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// A request begun by [`TableCache::begin_request`]: active until dropped.
pub struct Request<V: Clone> {
    cache: TableCache<V>,
    id: RequestId,
    kind: RequestKind,
}

struct Shared<V> {
    inner: Mutex<Inner<V>>,
    signal: Arc<Signal>,
    /// The most sources, and cells of their rows in all, that are kept: [`CAPACITY`] and
    /// [`CELLS`] until [set](TableCache::set_limits) otherwise.
    limits: Mutex<(usize, usize)>,
}

/// How much room a value takes in a [`TableCache`]: the cells of the rows it holds.
pub trait Weigh {
    fn cells(&self) -> usize;
}

impl<T: Weigh, E> Weigh for Result<T, E> {
    /// An error weighs one cell.
    fn cells(&self) -> usize {
        self.as_ref().map_or(1, T::cells)
    }
}

impl<T: Weigh> Weigh for Arc<T> {
    fn cells(&self) -> usize {
        T::cells(self)
    }
}

/// The rows completion's sources gave, kept by [`SourceKey`] and refreshed per [`RefreshPolicy`].
pub struct TableCache<V> {
    shared: Arc<Shared<V>>,
}

impl<V> Clone for TableCache<V> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<V> Default for TableCache<V> {
    fn default() -> Self {
        let inner = Inner {
            entries: HashMap::new(),
            runs: HashMap::new(),
            editor: None,
            active: Vec::new(),
            finished: 0,
        };
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(inner),
                signal: Arc::default(),
                limits: Mutex::new((CAPACITY, CELLS)),
            }),
        }
    }
}

impl<V> fmt::Debug for TableCache<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableCache").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<V: Clone> TableCache<V> {
    fn reap_dropped(&self, guard: &mut Inner<V>) {
        for (key, stop) in lock(&self.shared.signal.dropped).drain(..) {
            if guard.runs.get(&key).is_some_and(|run| run.stop.is(&stop)) {
                guard.runs.remove(&key);
            }
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner<V>> {
        let mut guard = lock(&self.shared.inner);
        self.reap_dropped(&mut guard);
        guard
    }

    fn wait_until(
        &self,
        timeout: Duration,
        mut check: impl FnMut(&Inner<V>, Instant, Instant) -> Option<bool>,
    ) -> bool {
        let (deadline, mut inner) = (Instant::now() + timeout, self.inner());
        loop {
            let now = Instant::now();
            if let Some(done) = check(&inner, now, deadline) {
                return done;
            }
            let wait = deadline.saturating_duration_since(now);
            inner = (self.shared.signal.finished.wait_timeout(inner, wait))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            self.reap_dropped(&mut inner);
        }
    }

    /// Begin a request of `kind`, returning its guard handle.
    pub fn begin_request(&self, kind: RequestKind) -> Request<V> {
        let mut inner = self.inner();
        let id = RequestId(NEXT_REQUEST.fetch_add(1, Ordering::Relaxed));
        inner.active.push(ActiveRequest {
            id,
            kind,
            ran: Vec::new(),
        });
        if kind == RequestKind::Editor {
            inner.editor = Some(inner.editor.map_or(id, |prev| prev.max(id)));
        }
        drop(inner);
        if kind == RequestKind::Editor {
            self.shared.signal.finished.notify_all();
        }
        Request {
            cache: self.clone(),
            id,
            kind,
        }
    }

    /// What is kept of `key`, for no request in particular.
    pub fn kept(&self, key: &SourceKey) -> Kept<V> {
        self.lookup(key, None, false)
    }
    /// Start a run of `key` for no request in particular: see [`Request::start`].
    pub fn start(&self, key: &SourceKey) -> Option<Ticket> {
        self.start_for(key, None)
    }
    pub fn runs_finished(&self) -> u64 {
        self.inner().finished
    }
    /// Wait until all `keys` have finished running, or `timeout` elapses.
    pub fn wait_for_all(&self, keys: &[SourceKey], timeout: Duration) -> bool {
        self.wait_for_all_request(keys, None, timeout)
    }

    fn snap_of(&self, key: &SourceKey) -> Option<(V, bool, EntrySnap)> {
        let inner = self.inner();
        let resolved = inner.resolve_request(None).map(|(id, _)| id);
        let entry = inner.entries.get(key)?;
        Some((
            entry.value.clone(),
            inner.runs.contains_key(key),
            entry.snapshot(resolved),
        ))
    }

    pub fn peek(&self, key: &SourceKey) -> Option<V> {
        let (value, _, snap) = self.snap_of(key)?;
        match snap.into_kept(value) {
            Kept::Fresh(v) => Some(v),
            _ => None,
        }
    }

    pub fn freshness(&self, key: &SourceKey) -> Option<Freshness> {
        let (_, running, snap) = self.snap_of(key)?;
        Some(snap.freshness(running))
    }

    fn lookup(&self, key: &SourceKey, request: Option<RequestId>, live_only: bool) -> Kept<V> {
        let mut inner = self.inner();
        let resolved = inner.resolve_request(request);
        if let (Some(run), Some((id, kind))) = (inner.runs.get_mut(key), resolved) {
            run.want(id, kind);
        }
        let Some(entry) = inner
            .entries
            .get_mut(key)
            .filter(|e| !live_only || e.refresh == RefreshPolicy::Live)
        else {
            return Kept::Missing;
        };
        entry.used = Instant::now();
        let (value, snap) = (
            entry.value.clone(),
            entry.snapshot(resolved.map(|(id, _)| id)),
        );
        drop(inner);
        snap.into_kept(value)
    }

    /// Start a run of `key` for `request`: the ticket of the run, unless one is running, which
    /// the request then wants as well.
    ///
    /// A request has a source run for it once. A run that ended with nothing to keep, or with
    /// what is past its time as soon as it is kept, leaves the source to be run again, and a
    /// request that is answered again whenever a run ends would have it run without end.
    fn start_for(&self, key: &SourceKey, request: Option<RequestId>) -> Option<Ticket> {
        let mut inner = self.inner();
        if request.is_some_and(|id| !inner.is_active(id)) {
            return None;
        }
        let resolved = inner.resolve_request(request);
        if let Some(run) = inner.runs.get_mut(key) {
            if let Some((id, kind)) = resolved {
                run.want(id, kind);
            }
            return None;
        }
        let stop = Stop::default();
        let mut run = Run {
            stop: stop.clone(),
            editor: None,
            scripts: Vec::new(),
        };
        if let Some((id, kind)) = resolved {
            let asking = inner.active.iter_mut().find(|r| r.id == id);
            if let Some(ActiveRequest { ran, .. }) = asking {
                if ran.contains(key) {
                    return None;
                }
                ran.push(key.clone());
            }
            run.want(id, kind);
        }
        inner.runs.insert(key.clone(), run);
        Some(Ticket {
            key: key.clone(),
            stop,
            signal: Some(Arc::downgrade(&self.shared.signal)),
        })
    }

    /// Wait until all `keys` have finished running, the editor request `request` is superseded,
    /// or `timeout` elapses.
    fn wait_for_all_request(
        &self,
        keys: &[SourceKey],
        request: Option<RequestId>,
        timeout: Duration,
    ) -> bool {
        if keys.is_empty() {
            return true;
        }
        let mut resolved = None;
        self.wait_until(timeout, |inner, now, deadline| {
            let res = *resolved.get_or_insert_with(|| inner.resolve_request(request));
            if keys.iter().all(|key| !inner.runs.contains_key(key)) {
                Some(true)
            } else if inner.is_superseded(res) || now >= deadline {
                Some(false)
            } else {
                None
            }
        })
    }

    pub fn entries(&self) -> Vec<CacheEntry> {
        let inner = self.inner();
        let resolved = inner.resolve_request(None).map(|(id, _)| id);
        let snaps: Vec<_> = inner
            .entries
            .iter()
            .map(|(k, e)| {
                let watched: Vec<PathBuf> = e.stamps.iter().map(|s| s.path.clone()).collect();
                (
                    k.clone(),
                    e.refresh.clone(),
                    e.fetched.elapsed(),
                    watched,
                    inner.runs.contains_key(k),
                    e.snapshot(resolved),
                )
            })
            .collect();
        let running: Vec<CacheEntry> = inner
            .runs
            .keys()
            .filter(|k| !inner.entries.contains_key(*k))
            .map(|k| CacheEntry {
                key: k.clone(),
                freshness: Freshness::Refreshing,
                refresh: RefreshPolicy::Once,
                age: None,
                watched: Vec::new(),
            })
            .collect();
        drop(inner);
        let mut out: Vec<CacheEntry> = snaps
            .into_iter()
            .map(|(key, refresh, age, watched, running, snap)| CacheEntry {
                key,
                freshness: snap.freshness(running),
                refresh,
                age: Some(age),
                watched,
            })
            .collect();
        out.sort_by_key(|entry| entry.age);
        out.extend(running);
        out
    }

    /// Have every source that is kept fetched again the next time it is asked for: its rows are
    /// offered after a short wait for new ones, as when a file they were read from changed.
    pub fn invalidate(&self) {
        let mut inner = self.inner();
        inner
            .entries
            .values_mut()
            .for_each(|e| e.invalidated = true);
    }

    pub fn clear(&self) {
        let mut inner = self.inner();
        inner.entries.clear();
        inner.runs.values().for_each(|run| run.stop.stop());
        inner.runs.clear();
        drop(inner);
        self.shared.signal.finished.notify_all();
    }
}

impl<V: Clone + Weigh> TableCache<V> {
    /// Keep no more than `sources` sources, and `cells` cells of their rows in all, from the
    /// next one kept on.
    pub fn set_limits(&self, sources: usize, cells: usize) {
        *lock(&self.shared.limits) = (sources, cells);
    }

    /// End the run of `ticket` with what it gave, if it gave anything: a value, when it is to be
    /// fetched again, and the files whose change says so before then, beside those the policy
    /// watches. The files are looked at outside the cache lock.
    pub fn finish(&self, mut ticket: Ticket, fetched: Option<(V, RefreshPolicy, Vec<FileRead>)>) {
        ticket.signal = None;
        let fetched =
            fetched
                .filter(|_| !ticket.stop.is_stopped())
                .map(|(value, refresh, reads)| {
                    let stamps = stamps(&refresh, reads);
                    (value, refresh, stamps)
                });

        let mut inner = self.inner();
        let matched = inner
            .runs
            .get(&ticket.key)
            .is_some_and(|run| run.stop.is(&ticket.stop));
        let wanted = matched
            .then(|| inner.runs.remove(&ticket.key))
            .flatten()
            .map(|mut run| {
                run.scripts.extend(run.editor);
                run.scripts
            });
        if let (Some(mut wanted), Some((value, refresh, stamps))) = (wanted, fetched)
            && !ticket.stop.is_stopped()
        {
            if refresh == RefreshPolicy::Live {
                wanted.retain(|req_id| inner.is_active(*req_id));
            }
            if refresh != RefreshPolicy::Live || !wanted.is_empty() {
                let limits = *lock(&self.shared.limits);
                inner.keep(ticket.key.clone(), value, refresh, stamps, wanted, limits);
            }
        }
        inner.finished += 1;
        drop(inner);
        self.shared.signal.finished.notify_all();
    }

    /// Stop the run of `key` that `stop` stops, without keeping what it gives, and keep
    /// `instead` in its place: what says why it gave nothing, until the policy says to run it
    /// again.
    pub fn abandon(&self, key: &SourceKey, stop: &Stop, instead: Option<(V, RefreshPolicy)>) {
        stop.stop();
        let mut inner = self.inner();
        if inner.runs.get(key).is_some_and(|run| run.stop.is(stop)) {
            inner.runs.remove(key);
            if let Some((value, refresh)) = instead {
                let limits = *lock(&self.shared.limits);
                inner.keep(key.clone(), value, refresh, Vec::new(), Vec::new(), limits);
            }
            inner.finished += 1;
        }
        drop(inner);
        self.shared.signal.finished.notify_all();
    }
}

impl<V: Clone> Request<V> {
    #[inline]
    pub fn id(&self) -> RequestId {
        self.id
    }
    #[inline]
    pub fn kind(&self) -> RequestKind {
        self.kind
    }
    /// What is kept of `key` for this request, which wants the run of it under way.
    pub fn kept(&self, key: &SourceKey) -> Kept<V> {
        self.cache.lookup(key, Some(self.id), false)
    }
    /// What is kept of `key` for this request alone: rows fetched live for it.
    pub fn kept_live(&self, key: &SourceKey) -> Kept<V> {
        self.cache.lookup(key, Some(self.id), true)
    }
    /// Start a run of `key` for this request, once: the ticket of the run, unless one is running,
    /// which the request then wants as well.
    ///
    /// A request has a source run for it once. A run that ended with nothing to keep, or with
    /// what is past its time as soon as it is kept, leaves the source to be run again, and a
    /// request that is answered again whenever a run ends would have it run without end.
    pub fn start(&self, key: &SourceKey) -> Option<Ticket> {
        self.cache.start_for(key, Some(self.id))
    }
    /// Wait until `key` has finished running, this editor request is superseded, or `timeout`
    /// elapses.
    pub fn wait_for(&self, key: &SourceKey, timeout: Duration) -> bool {
        self.wait_for_all(std::slice::from_ref(key), timeout)
    }
    /// Wait until all `keys` have finished running, this editor request is superseded, or
    /// `timeout` elapses.
    pub fn wait_for_all(&self, keys: &[SourceKey], timeout: Duration) -> bool {
        self.cache
            .wait_for_all_request(keys, Some(self.id), timeout)
    }
    pub fn owes(&self) -> bool {
        self.cache
            .inner()
            .runs
            .values()
            .any(|run| run.is_wanted_by(self.id, self.kind))
    }

    /// Cancel runs unwanted since this editor request began and unpinned by any script request.
    pub fn cancel_unwanted(&self) {
        if self.kind == RequestKind::Script {
            return;
        }
        let (mut inner, request) = (self.cache.inner(), self.id);
        inner.runs.retain(|_, run| {
            let wanted = run.editor.is_some_and(|ed| ed >= request) || !run.scripts.is_empty();
            if !wanted {
                run.stop.stop();
            }
            wanted
        });
        drop(inner);
        self.cache.shared.signal.finished.notify_all();
    }

    pub fn wait_for_runs(&self, seen: u64, timeout: Duration) -> bool {
        self.cache.wait_until(timeout, |inner, now, deadline| {
            if inner.finished != seen {
                return Some(true);
            }
            let owed = inner
                .runs
                .values()
                .any(|r| r.is_wanted_by(self.id, self.kind));
            let superseded =
                self.kind == RequestKind::Editor && inner.editor.is_some_and(|ed| ed > self.id);
            (!owed || superseded || now >= deadline).then_some(false)
        })
    }

    /// Wait until every in-flight run currently wanted by this request finishes, this editor
    /// request is superseded by a newer one, or `timeout` elapses. Returns `true` when no wanted
    /// runs remain in flight.
    pub fn settle(&self, timeout: Duration) -> bool {
        self.cache.wait_until(timeout, |inner, now, deadline| {
            let owed = inner
                .runs
                .values()
                .any(|r| r.is_wanted_by(self.id, self.kind));
            if !owed {
                return Some(true);
            }
            let superseded =
                self.kind == RequestKind::Editor && inner.editor.is_some_and(|ed| ed > self.id);
            (superseded || now >= deadline).then_some(false)
        })
    }
}

impl<V: Clone> Drop for Request<V> {
    fn drop(&mut self) {
        let (id, mut inner) = (self.id, self.cache.inner());
        inner.active.retain(|req| req.id != id);
        if self.kind == RequestKind::Script {
            inner
                .runs
                .values_mut()
                .for_each(|r| r.scripts.retain(|s| *s != id));
        }
        let Inner {
            entries, active, ..
        } = &mut *inner;
        entries.retain(|_, entry| {
            entry.refresh != RefreshPolicy::Live
                || entry
                    .requests
                    .iter()
                    .any(|r| active.iter().any(|req| req.id == *r))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A number kept in these tests weighs as many cells as it says.
    impl Weigh for u32 {
        fn cells(&self) -> usize {
            *self as usize
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!("nu-comp-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }
        fn write(&self, rel: &str, contents: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("parent dir");
            }
            std::fs::write(&path, contents).expect("written");
            path
        }
        /// Dates everything in the directory an hour back, so that a change after is told by
        /// its stamp (see [`SETTLE`]).
        fn settle(&self) {
            // `filetime` opens a directory as Windows lets one be dated.
            fn date(path: &Path, then: filetime::FileTime) {
                if path.is_dir() {
                    for entry in std::fs::read_dir(path).expect("listed").flatten() {
                        date(&entry.path(), then);
                    }
                }
                filetime::set_file_mtime(path, then).expect("dated");
            }
            let then = SystemTime::now() - Duration::from_secs(3600);
            date(&self.0, filetime::FileTime::from_system_time(then));
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(source: &str) -> SourceKey {
        SourceKey {
            source: source.into(),
            params: Vec::new(),
            cwd: None,
            env: 0,
        }
    }
    fn run(cache: &TableCache<u32>, src: &str) -> Ticket {
        cache.start(&key(src)).expect("started")
    }
    fn get(cache: &TableCache<u32>, src: &str) -> Kept<u32> {
        cache.kept(&key(src))
    }
    fn put(cache: &TableCache<u32>, src: &str, val: u32, pol: RefreshPolicy, r: Vec<FileRead>) {
        cache.finish(run(cache, src), Some((val, pol, r)));
    }
    fn fetch(cache: &TableCache<u32>, src: &str, val: u32, policy: RefreshPolicy) {
        put(cache, src, val, policy, Vec::new());
    }
    fn put_read(cache: &TableCache<u32>, src: &str, val: u32, path: PathBuf, deep: bool) {
        put(
            cache,
            src,
            val,
            RefreshPolicy::Once,
            vec![FileRead::now(path, deep)],
        );
    }
    fn finish_once(cache: &TableCache<u32>, ticket: Ticket, val: u32) {
        cache.finish(ticket, Some((val, RefreshPolicy::Once, Vec::new())));
    }

    #[test]
    fn explicit_request_id_raii_ticket_drop_and_editor_supersession() {
        let cache: TableCache<u32> = TableCache::default();
        let req = cache.begin_request(RequestKind::Editor);
        let req_id = req.id();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let ticket = req.start(&key("w-live")).expect("started");
                cache.finish(ticket, Some((42, RefreshPolicy::Live, Vec::new())));
                assert_eq!(req.kept(&key("w-live")), Kept::Fresh(42));
            });
        });
        // Rows fetched live are the request's own.
        assert_eq!(get(&cache, "w-live"), Kept::Missing);
        assert!(!req.owes() && req.kept(&key("w-live")) == Kept::Fresh(42));

        let seen = cache.runs_finished();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| req.wait_for_runs(seen, Duration::from_secs(5)));
            let worker = scope.spawn(|| {
                let _ticket = req.start(&key("panicking")).expect("started");
                std::thread::sleep(Duration::from_millis(15));
            });
            worker.join().expect("worker");
            assert!(!waiter.join().expect("waiter"));
        });
        // The run ended with nothing kept: the request that had it run does not run it again.
        assert!(!req.owes() && req.start(&key("panicking")).is_none());
        drop(req);
        fetch(&cache, "panicking", 99, RefreshPolicy::Once);
        assert_eq!(get(&cache, "panicking"), Kept::Fresh(99));
        assert_eq!(get(&cache, "w-live"), Kept::Missing);
        assert!(cache.start_for(&key("after-drop"), Some(req_id)).is_none());

        let script = cache.begin_request(RequestKind::Script);
        let pinned = script.start(&key("shared-slow")).expect("script started");
        let editor1 = cache.begin_request(RequestKind::Editor);
        let start = |src| editor1.start(&key(src)).expect("started");
        let (old, keep) = (start("old"), start("kept"));
        assert!(editor1.kept(&key("shared-slow")) == Kept::Missing && editor1.owes());
        let (seen, started) = (cache.runs_finished(), Instant::now());
        std::thread::scope(|scope| {
            let w1 = scope.spawn(|| editor1.wait_for_runs(seen, Duration::from_secs(5)));
            let w2 = scope.spawn(|| editor1.wait_for(&key("shared-slow"), Duration::from_secs(5)));
            std::thread::sleep(Duration::from_millis(15));
            let editor2 = cache.begin_request(RequestKind::Editor);
            assert!(!w1.join().expect("w1") && !w2.join().expect("w2"));
            // The newer request asks for one of the runs, which it then keeps from being stopped.
            assert_eq!(editor2.kept(&key("kept")), Kept::Missing);
            editor2.cancel_unwanted();
        });
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!pinned.stop.is_stopped());
        assert!(old.stop.is_stopped() && !keep.stop.is_stopped());
        finish_once(&cache, old, 1);
        assert_eq!(get(&cache, "old"), Kept::Missing);
        finish_once(&cache, pinned, 7);
        finish_once(&cache, keep, 2);
        assert_eq!(get(&cache, "kept"), Kept::Fresh(2));
        drop(script);
    }

    #[test]
    fn a_change_is_too_recent_to_tell_for_as_long_as_its_clock_ticks() {
        let now = SystemTime::now();
        let whole = |t: SystemTime| {
            let since = t
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("after the epoch");
            SystemTime::UNIX_EPOCH + Duration::from_secs(since.as_secs())
        };
        // A whole second a second ago may be a coarse clock's, ticking once in two.
        assert!(is_recent(whole(now) - Duration::from_secs(1)));
        // A fraction of a second only a fine clock keeps.
        let fine = whole(now) - Duration::from_millis(1500);
        assert!(!is_recent(fine));
        assert!(is_recent(now - Duration::from_millis(10)));
    }

    #[test]
    fn script_isolation_swr_lru_eviction_and_file_watches() {
        let cache = TableCache::default();
        let ed = cache.begin_request(RequestKind::Editor);
        let ed_run = ed.start(&key("ed-run")).expect("started");
        drop(ed);
        let cache_ref = &cache;
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let sc_handle = scope.spawn(move || {
                let sc = cache_ref.begin_request(RequestKind::Script);
                sc.cancel_unwanted();
                let sc_run = sc.start(&key("sc-run")).expect("started");
                tx.send(()).expect("sent");
                done_rx.recv().expect("recv");
                sc_run
            });
            rx.recv().expect("ready");
            assert!(!ed_run.stop.is_stopped());
            cache.begin_request(RequestKind::Editor).cancel_unwanted();
            assert!(ed_run.stop.is_stopped());
            done_tx.send(()).expect("sent");
            assert!(!sc_handle.join().expect("sc").stop.is_stopped());
        });

        let first = cache.begin_request(RequestKind::Editor);
        fetch(&cache, "once", 1, RefreshPolicy::Once);
        let live = first.start(&key("live")).expect("started");
        cache.finish(live, Some((2, RefreshPolicy::Live, Vec::new())));
        assert_eq!(first.kept_live(&key("once")), Kept::Missing);
        assert_eq!(first.kept_live(&key("live")), Kept::Fresh(2));
        let late = first.start(&key("late-live")).expect("started");
        drop(first);
        cache.finish(late, Some((3, RefreshPolicy::Live, Vec::new())));
        assert_eq!(get(&cache, "once"), Kept::Fresh(1));
        assert_eq!(
            (get(&cache, "live"), get(&cache, "late-live")),
            (Kept::Missing, Kept::Missing)
        );

        let ttl = RefreshPolicy::Ttl(Duration::from_millis(15));
        fetch(&cache, "swr", 10, ttl.clone());
        std::thread::sleep(Duration::from_millis(25));
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let req = cache.begin_request(RequestKind::Script);
                        assert_eq!(req.kept(&key("swr")), Kept::Stale(10));
                        req.start(&key("swr"))
                    })
                })
                .collect();
            let mut tickets: Vec<Ticket> = handles
                .into_iter()
                .filter_map(|h| h.join().expect("j"))
                .collect();
            assert_eq!(tickets.len(), 1);
            assert_eq!(cache.freshness(&key("swr")), Some(Freshness::Refreshing));
            cache.finish(tickets.pop().expect("sole"), Some((20, ttl, Vec::new())));
        });
        assert_eq!(get(&cache, "swr"), Kept::Fresh(20));

        cache.clear();
        for i in 0..CAPACITY as u32 {
            fetch(&cache, &i.to_string(), i, RefreshPolicy::Once);
            assert_eq!(get(&cache, "0"), Kept::Fresh(0));
        }
        fetch(&cache, "overflow", 0, RefreshPolicy::Once);
        assert_eq!(
            (get(&cache, "0"), get(&cache, "1")),
            (Kept::Fresh(0), Kept::Missing)
        );
        assert_eq!(cache.entries().len(), CAPACITY);

        // Room is made by the cells kept as well, the entries used longest ago going first.
        cache.clear();
        let half = (CELLS / 2) as u32;
        fetch(&cache, "a", half, RefreshPolicy::Once);
        fetch(&cache, "b", half, RefreshPolicy::Once);
        assert_eq!(get(&cache, "a"), Kept::Fresh(half));
        fetch(&cache, "c", 1, RefreshPolicy::Once);
        assert_eq!(
            (get(&cache, "a"), get(&cache, "b"), get(&cache, "c")),
            (Kept::Fresh(half), Kept::Missing, Kept::Fresh(1))
        );

        let dir = TempDir::new("watches");
        std::fs::create_dir_all(dir.0.join("refs")).expect("refs");
        std::fs::create_dir_all(dir.0.join("sub/nested/inner")).expect("nested");
        let (file, idx) = (dir.write("data.json", "1"), dir.write("index", "v1"));
        dir.settle();
        put_read(&cache, "read", 1, file, false);
        let watch_refs = RefreshPolicy::Watch {
            paths: vec![dir.0.join("refs")],
            ttl: None,
        };
        let watch_idx = RefreshPolicy::Watch {
            paths: vec![idx],
            ttl: Some(Duration::from_millis(15)),
        };
        fetch(&cache, "watch", 1, watch_refs);
        fetch(&cache, "idx", 1, watch_idx);
        for (n, deep) in [("listed", false), ("tree", true)] {
            put_read(&cache, n, 1, dir.0.join("sub"), deep);
        }
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(get(&cache, "idx"), Kept::Stale(1));
        dir.write("data.json", "22");
        dir.write("refs/main", "x");
        dir.write("index", "v2");
        dir.write("sub/nested/inner/deeper", "x");
        assert_eq!(
            (get(&cache, "read"), get(&cache, "watch")),
            (Kept::Invalidated(1), Kept::Invalidated(1))
        );
        assert_eq!(
            (
                get(&cache, "idx"),
                get(&cache, "listed"),
                get(&cache, "tree")
            ),
            (Kept::Invalidated(1), Kept::Fresh(1), Kept::Invalidated(1))
        );
        #[cfg(unix)]
        {
            let head = dir.write("HEAD", "0123456789abcdef0123456789abcdef01234567\n");
            put_read(&cache, "head", 1, head.clone(), false);
            let lock_file = dir.write("HEAD.lock", "fedcba9876543210fedcba9876543210fedcba98\n");
            std::fs::rename(&lock_file, &head).expect("renamed");
            assert_eq!(get(&cache, "head"), Kept::Invalidated(1));
        }
        let reads = FileReads::default();
        (0..=TRACED_READS).for_each(|i| reads.record(Path::new(&format!("/nowhere/{i}")), false));
        assert_eq!(reads.traced(), None);
    }

    /// A run that kept nothing, and one whose value is stale at once, are not run again for the
    /// request they were run for: the next request runs them.
    /// The limits set are the ones room is made by, and what is invalidated is fetched again
    /// the next time it is asked for, its rows offered meanwhile.
    #[test]
    fn set_limits_and_invalidation() {
        let cache: TableCache<u32> = TableCache::default();
        cache.set_limits(2, CELLS);
        for source in ["a", "b", "c"] {
            fetch(&cache, source, 1, RefreshPolicy::Once);
        }
        assert_eq!(
            (get(&cache, "a"), get(&cache, "b"), get(&cache, "c")),
            (Kept::Missing, Kept::Fresh(1), Kept::Fresh(1))
        );
        cache.set_limits(CAPACITY, 3);
        fetch(&cache, "d", 2, RefreshPolicy::Once);
        assert_eq!(
            (get(&cache, "b"), get(&cache, "c")),
            (Kept::Missing, Kept::Fresh(1))
        );

        cache.set_limits(CAPACITY, CELLS);
        cache.invalidate();
        assert_eq!(
            (get(&cache, "c"), get(&cache, "d")),
            (Kept::Invalidated(1), Kept::Invalidated(2))
        );
        fetch(&cache, "c", 3, RefreshPolicy::Once);
        assert_eq!(
            (get(&cache, "c"), get(&cache, "d")),
            (Kept::Fresh(3), Kept::Invalidated(2))
        );
    }

    #[test]
    fn a_request_has_a_source_run_once() {
        let cache: TableCache<u32> = TableCache::default();
        let stale_at_once = RefreshPolicy::Ttl(Duration::ZERO);
        for fetched in [None, Some((1, stale_at_once, Vec::new()))] {
            let request = cache.begin_request(RequestKind::Script);
            let ticket = request.start(&key("source")).expect("started");
            cache.finish(ticket, fetched);
            assert!(!matches!(request.kept(&key("source")), Kept::Fresh(_)));
            assert!(request.start(&key("source")).is_none() && !request.owes());
            drop(request);
            let next = cache.begin_request(RequestKind::Script);
            drop(
                next.start(&key("source"))
                    .expect("started for the next request"),
            );
        }
    }

    #[test]
    fn settle_and_wait_for_all_overlap_parallel_runs_and_wake_on_supersession() {
        let cache: TableCache<u32> = TableCache::default();
        assert!(cache.wait_for_all(&[], Duration::from_millis(10)));

        // Four 30ms runs launched in parallel settle together inside one shared budget.
        let req = cache.begin_request(RequestKind::Editor);
        assert!(req.settle(Duration::from_millis(10)));
        let keys: Vec<SourceKey> = (0..4).map(|i| key(&format!("par-{i}"))).collect();
        let tickets: Vec<(u32, Ticket)> = keys
            .iter()
            .enumerate()
            .map(|(i, k)| (i as u32, req.start(k).expect("started")))
            .collect();
        let started = Instant::now();
        std::thread::scope(|scope| {
            for (idx, ticket) in tickets {
                let c = &cache;
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(30));
                    finish_once(c, ticket, idx + 10);
                });
            }
            assert!(req.settle(Duration::from_secs(2)));
        });
        assert!(started.elapsed() < Duration::from_secs(1) && !req.owes());
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(req.kept(k), Kept::Fresh(i as u32 + 10));
        }
        drop(req);

        // `TableCache::wait_for_all` waits across K concurrent keys under a single timeout.
        let batch_keys: Vec<SourceKey> = (0..4).map(|i| key(&format!("batch-{i}"))).collect();
        let batch_req = cache.begin_request(RequestKind::Editor);
        let batch_tickets: Vec<(u32, Ticket)> = batch_keys
            .iter()
            .enumerate()
            .map(|(i, k)| (i as u32, batch_req.start(k).expect("batch started")))
            .collect();
        std::thread::scope(|scope| {
            for (idx, ticket) in batch_tickets {
                let c = &cache;
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(25));
                    finish_once(c, ticket, idx + 100);
                });
            }
            assert!(cache.wait_for_all(&batch_keys, Duration::from_secs(2)));
        });
        for (i, k) in batch_keys.iter().enumerate() {
            assert_eq!(batch_req.kept(k), Kept::Fresh(i as u32 + 100));
        }
        drop(batch_req);

        // Both `Request::settle` and `Request::wait_for_all` wake immediately on supersession.
        let ed1 = cache.begin_request(RequestKind::Editor);
        let slow_keys = [key("slow-a"), key("slow-b")];
        let t_a = ed1.start(&slow_keys[0]).expect("slow-a");
        let t_b = ed1.start(&slow_keys[1]).expect("slow-b");
        let sup_started = Instant::now();
        std::thread::scope(|scope| {
            let w_settle = scope.spawn(|| ed1.settle(Duration::from_secs(5)));
            let w_all = scope.spawn(|| ed1.wait_for_all(&slow_keys, Duration::from_secs(5)));
            std::thread::sleep(Duration::from_millis(15));
            let _ed2 = cache.begin_request(RequestKind::Editor);
            assert!(!w_settle.join().expect("settle") && !w_all.join().expect("wait_for_all"));
        });
        assert!(sup_started.elapsed() < Duration::from_secs(1));
        finish_once(&cache, t_a, 1);
        finish_once(&cache, t_b, 2);
    }

    /// What a run leaves to be done is done each time the run is stopped, and at once where it
    /// is left to a run that is stopped already: by every clone, which stops the same run.
    #[test]
    fn what_a_run_leaves_is_done_each_time_it_is_stopped() {
        use std::sync::atomic::AtomicUsize;
        let (run, done) = (Stop::default(), Arc::new(AtomicUsize::new(0)));
        let count = |done: &Arc<AtomicUsize>| {
            let done = Arc::clone(done);
            move || {
                done.fetch_add(1, Ordering::Relaxed);
            }
        };
        run.then(count(&done));
        assert!(!run.is_stopped() && done.load(Ordering::Relaxed) == 0);

        run.clone().stop();
        assert!(run.is_stopped() && run.flag().load(Ordering::Relaxed));
        assert_eq!(done.load(Ordering::Relaxed), 1);

        let late = Arc::new(AtomicUsize::new(0));
        run.then(count(&late));
        assert_eq!(
            late.load(Ordering::Relaxed),
            1,
            "left to a run that is stopped"
        );

        run.stop();
        let both = [&done, &late].map(|done| done.load(Ordering::Relaxed));
        assert_eq!(both, [2, 2], "stopped again");
        assert!(run.downgrade().upgrade().is_some_and(|same| same.is(&run)));
    }
}
