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
struct RequestId(u64);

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

/// What is kept for a source, as the request that asks for it finds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Kept<V> {
    /// What a run gave that this request wanted. It is the request's answer whatever has become
    /// of the source since.
    Own(V),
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

/// A run of a source started by [`Request::start`], which [`finish`](Self::finish) ends with what
/// it gave. A ticket that is dropped before stops the run and ends it with nothing.
pub struct Ticket<V> {
    cache: TableCache<V>,
    key: SourceKey,
    /// What stops the run, which the cache does when no request wants it any more.
    pub stop: Stop,
    finished: bool,
}

impl<V> fmt::Debug for Ticket<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket")
            .field("key", &self.key)
            .field("stop", &self.stop)
            .finish()
    }
}

impl<V> Ticket<V> {
    pub fn key(&self) -> &SourceKey {
        &self.key
    }
}

impl<V: Weigh> Ticket<V> {
    /// End the run with what it gave, if it gave anything and was not stopped.
    pub fn finish(mut self, given: Option<Given<V>>) {
        self.finished = true;
        let given = given.filter(|_| !self.stop.is_stopped());
        self.cache.end(&self.key, &self.stop, given);
    }

    /// What ends the run from another thread, with something to keep instead of what it gives:
    /// what says why it gave nothing. It is handed what stops the run, which it does not hold.
    pub fn expiry(&self) -> impl FnOnce(&Stop, Given<V>) + use<V> {
        let (cache, key) = (self.cache.clone(), self.key.clone());
        move |stop, instead| {
            stop.stop();
            cache.end(&key, stop, Some(instead));
        }
    }
}

impl<V> Drop for Ticket<V> {
    fn drop(&mut self) {
        if !self.finished {
            self.stop.stop();
            self.cache.end_with(&self.key, &self.stop, |_, _| {});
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

/// What a run gave: a value, when it is to be fetched again, and the files whose change says so
/// before then, beside those the policy watches.
pub type Given<V> = (V, RefreshPolicy, Vec<FileRead>);

/// A value that is kept, and what says how long it is good.
struct Entry<V> {
    value: V,
    /// What the value [weighs](Weigh).
    cells: usize,
    fetched: Instant,
    used: Instant,
    refresh: RefreshPolicy,
    reads: Arc<[FileRead]>,
    /// The active requests the value was fetched for.
    wanted: Vec<RequestId>,
    /// Whether the value is to be fetched again before it is offered as fresh, as if a file it
    /// was read from had changed: see [`TableCache::invalidate`].
    invalidated: bool,
}

/// What is found kept while the cache is locked, and the files that make less of it where they
/// have changed, which [`Found::looked_at`] looks at once it is not.
struct Found<V>(Kept<V>, Arc<[FileRead]>);

impl<V> Found<V> {
    fn looked_at(self) -> Kept<V> {
        match self {
            Self(Kept::Fresh(value) | Kept::Stale(value), reads)
                if reads.iter().any(FileRead::changed) =>
            {
                Kept::Invalidated(value)
            }
            Self(kept, _) => kept,
        }
    }
}

impl<V: Clone> Entry<V> {
    /// What `request` finds, or a request that is yet to be made.
    fn found_by(&self, request: Option<RequestId>) -> Found<V> {
        let value = self.value.clone();
        let kept = if request.is_some_and(|id| self.wanted.contains(&id)) {
            Kept::Own(value)
        } else if self.refresh == RefreshPolicy::Live {
            Kept::Missing
        } else if self.invalidated {
            Kept::Invalidated(value)
        } else {
            let expired = (self.refresh.ttl()).is_some_and(|ttl| self.fetched.elapsed() >= ttl);
            let kept = if expired { Kept::Stale } else { Kept::Fresh };
            return Found(kept(value), Arc::clone(&self.reads));
        };
        Found(kept, Arc::default())
    }
}

/// A run under way, and the requests that want what it gives. A run that a script wants goes on
/// until it ends; one that only the line editor wants is stopped by a newer request of the editor
/// that does not want it: see [`Request::cancel_unwanted`].
struct Run {
    stop: Stop,
    wanted: Vec<(RequestId, RequestKind)>,
}

/// What has been run for a request that is not over.
#[derive(Default)]
struct Active {
    /// The sources it had run, each of which it has run once.
    ran: Vec<SourceKey>,
    /// The sources it found nothing good of, whose runs it waits for before it is answered.
    awaited: Vec<SourceKey>,
    /// How many of the runs it wanted have ended, its own or another's.
    ended: u64,
}

struct Inner<V> {
    entries: HashMap<SourceKey, Entry<V>>,
    runs: HashMap<SourceKey, Run>,
    /// The newest request of the line editor, which supersedes those before it.
    editor: Option<RequestId>,
    /// The requests that are not over.
    active: HashMap<RequestId, Active>,
    /// The most sources, and cells of their rows in all, that are kept: [`CAPACITY`] and
    /// [`CELLS`] until [set](TableCache::set_limits) otherwise.
    limits: (usize, usize),
}

impl<V> Inner<V> {
    /// Forget the entries used longest ago that are past the limits, but for what a request that
    /// is not over was given: it reads its rows here for as long as it asks.
    fn keep_within_limits(&mut self) {
        let (sources, cells) = self.limits;
        let mut kept: usize = self.entries.values().map(|entry| entry.cells).sum();
        while self.entries.len() > sources || kept > cells {
            let unwanted = (self.entries.iter()).filter(|(_, entry)| entry.wanted.is_empty());
            let oldest = unwanted.min_by_key(|(_, entry)| entry.used);
            let oldest = oldest.map(|(key, _)| key.clone());
            let Some(gone) = oldest.and_then(|key| self.entries.remove(&key)) else {
                break;
            };
            kept -= gone.cells;
        }
    }

    /// End the run of `key` that `stop` stops: the requests not over that wanted it, or `None`
    /// where the run is not under way any more.
    fn end(&mut self, key: &SourceKey, stop: &Stop) -> Option<Vec<RequestId>> {
        if !self.runs.get(key)?.stop.is(stop) {
            return None;
        }
        let run = self.runs.remove(key)?;
        let mut wanted: Vec<_> = run.wanted.into_iter().map(|(id, _)| id).collect();
        wanted.retain(|id| {
            let active = self.active.get_mut(id);
            active.map(|request| request.ended += 1).is_some()
        });
        Some(wanted)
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
///
/// Everything a cache is asked is asked by a request, which a source is run for once: what the
/// run gives is the request's [own](Kept::Own), however soon it is past its time, and a request
/// that is answered again whenever a run ends does not have sources run without end.
pub struct Request<V: Clone> {
    cache: TableCache<V>,
    id: RequestId,
    pub kind: RequestKind,
}

struct Shared<V> {
    inner: Mutex<Inner<V>>,
    /// Woken when a run ends, and when a request of the line editor supersedes another.
    changed: Condvar,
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
            active: HashMap::new(),
            limits: (CAPACITY, CELLS),
        };
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(inner),
                changed: Condvar::new(),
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

impl<V> TableCache<V> {
    fn inner(&self) -> MutexGuard<'_, Inner<V>> {
        lock(&self.shared.inner)
    }

    /// End the run of `key` that `stop` stops, unless it has ended: `keep` what it gave for the
    /// requests that wanted it.
    fn end_with(
        &self,
        key: &SourceKey,
        stop: &Stop,
        keep: impl FnOnce(&mut Inner<V>, Vec<RequestId>),
    ) {
        let mut inner = self.inner();
        if let Some(wanted) = inner.end(key, stop) {
            keep(&mut inner, wanted);
            drop(inner);
            self.shared.changed.notify_all();
        }
    }

    /// Keep no more than `sources` sources, and `cells` cells of their rows in all, from one
    /// request to the next.
    pub fn set_limits(&self, sources: usize, cells: usize) {
        let mut inner = self.inner();
        inner.limits = (sources, cells);
        inner.keep_within_limits();
    }

    /// Have every source that is kept fetched again the next time it is asked for: its rows are
    /// offered after a short wait for new ones, as when a file they were read from changed.
    pub fn invalidate(&self) {
        let mut inner = self.inner();
        inner
            .entries
            .values_mut()
            .for_each(|entry| entry.invalidated = true);
    }
}

impl<V: Clone> TableCache<V> {
    /// Begin a request of `kind`, returning its guard handle.
    pub fn begin_request(&self, kind: RequestKind) -> Request<V> {
        let id = RequestId(NEXT_REQUEST.fetch_add(1, Ordering::Relaxed));
        let mut inner = self.inner();
        inner.active.insert(id, Active::default());
        if kind == RequestKind::Editor {
            inner.editor = inner.editor.max(Some(id));
            self.shared.changed.notify_all();
        }
        drop(inner);
        Request {
            cache: self.clone(),
            id,
            kind,
        }
    }

    /// The state of every source, for `debug complete`: those kept, the newest first, and those
    /// that run for the first time.
    pub fn entries(&self) -> Vec<CacheEntry> {
        let inner = self.inner();
        let kept: Vec<_> = (inner.entries.iter())
            .map(|(key, entry)| {
                let state = CacheEntry {
                    key: key.clone(),
                    freshness: if inner.runs.contains_key(key) {
                        Freshness::Refreshing
                    } else if entry.refresh == RefreshPolicy::Live {
                        Freshness::Live
                    } else {
                        Freshness::Stale
                    },
                    refresh: entry.refresh.clone(),
                    age: Some(entry.fetched.elapsed()),
                    watched: entry.reads.iter().map(|read| read.path.clone()).collect(),
                };
                (state, entry.found_by(None))
            })
            .collect();
        let running: Vec<_> = (inner.runs.keys())
            .filter(|key| !inner.entries.contains_key(key))
            .map(|key| CacheEntry {
                key: key.clone(),
                freshness: Freshness::Refreshing,
                refresh: RefreshPolicy::Once,
                age: None,
                watched: Vec::new(),
            })
            .collect();
        drop(inner);
        let mut entries: Vec<_> = (kept.into_iter())
            .map(|(mut state, found)| {
                if state.freshness == Freshness::Stale
                    && matches!(found.looked_at(), Kept::Fresh(_))
                {
                    state.freshness = Freshness::Fresh;
                }
                state
            })
            .collect();
        entries.sort_by_key(|entry| entry.age);
        entries.extend(running);
        entries
    }
}

impl<V: Weigh> TableCache<V> {
    /// The files are looked at outside the cache lock.
    fn end(&self, key: &SourceKey, stop: &Stop, given: Option<Given<V>>) {
        let given = given.map(|(value, refresh, reads)| (value, stamps(&refresh, reads), refresh));
        self.end_with(key, stop, |inner, wanted| {
            if let Some((value, reads, refresh)) = given
                && (refresh != RefreshPolicy::Live || !wanted.is_empty())
            {
                let now = Instant::now();
                let entry = Entry {
                    cells: value.cells(),
                    value,
                    fetched: now,
                    used: now,
                    refresh,
                    reads: reads.into(),
                    wanted,
                    invalidated: false,
                };
                inner.entries.insert(key.clone(), entry);
                inner.keep_within_limits();
            }
        });
    }
}

impl<V: Clone> Request<V> {
    /// What is kept of `key` for this request, which wants the run of it under way: to be
    /// answered with, where nothing good is kept, and else for a later answer.
    pub fn kept(&self, key: &SourceKey) -> Kept<V> {
        let mut inner = self.cache.inner();
        self.want(&mut inner, key);
        let found = inner.entries.get_mut(key).map(|entry| {
            entry.used = Instant::now();
            entry.found_by(Some(self.id))
        });
        drop(inner);
        let kept = found.map_or(Kept::Missing, Found::looked_at);
        if matches!(kept, Kept::Invalidated(_) | Kept::Missing) {
            let mut inner = self.cache.inner();
            let awaited = &mut inner.active.entry(self.id).or_default().awaited;
            if !awaited.contains(key) {
                awaited.push(key.clone());
            }
        }
        kept
    }

    /// Start a run of `key` for this request, once: the ticket of the run, unless one is running,
    /// which the request then wants as well.
    pub fn start(&self, key: &SourceKey) -> Option<Ticket<V>> {
        let mut inner = self.cache.inner();
        if self.want(&mut inner, key) {
            return None;
        }
        let ran = &mut inner.active.entry(self.id).or_default().ran;
        if ran.contains(key) {
            return None;
        }
        ran.push(key.clone());
        let stop = Stop::default();
        let run = Run {
            stop: stop.clone(),
            wanted: vec![(self.id, self.kind)],
        };
        inner.runs.insert(key.clone(), run);
        Some(Ticket {
            cache: self.cache.clone(),
            key: key.clone(),
            stop,
            finished: false,
        })
    }

    /// Have this request want the run of `key` under way: whether there is one.
    fn want(&self, inner: &mut Inner<V>, key: &SourceKey) -> bool {
        let Some(run) = inner.runs.get_mut(key) else {
            return false;
        };
        if !run.wanted.contains(&(self.id, self.kind)) {
            run.wanted.push((self.id, self.kind));
        }
        true
    }

    fn is_superseded(&self, inner: &Inner<V>) -> bool {
        self.kind == RequestKind::Editor && inner.editor > Some(self.id)
    }

    /// Whether a run that this request wants is under way. A request that is superseded is owed
    /// nothing any more.
    fn is_owed(&self, inner: &Inner<V>) -> bool {
        !self.is_superseded(inner)
            && (inner.runs.values()).any(|run| run.wanted.contains(&(self.id, self.kind)))
    }

    /// Stop the runs that no request wants but those of the line editor before this one.
    pub fn cancel_unwanted(&self) {
        if self.kind == RequestKind::Script {
            return;
        }
        let mut inner = self.cache.inner();
        inner.runs.retain(|_, run| {
            let wanted =
                (run.wanted.iter()).any(|&(id, kind)| kind == RequestKind::Script || id >= self.id);
            if !wanted {
                run.stop.stop();
            }
            wanted
        });
        drop(inner);
        self.cache.shared.changed.notify_all();
    }

    /// Wait until `done`, no longer than `timeout` nor than until this request is superseded:
    /// whether it is done.
    fn wait_until(&self, timeout: Duration, done: impl Fn(&Inner<V>) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.cache.inner();
        loop {
            if done(&inner) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.is_superseded(&inner) {
                return false;
            }
            inner = (self.cache.shared.changed.wait_timeout(inner, left))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// What `answer` makes of the rows that are there within `wait`, and how many of the runs
    /// this request wanted it has the rows of (see [`runs_ended`](Self::runs_ended)). It is made
    /// again once the sources it found nothing good of have run, which share the one wait: those
    /// it starts at first, and those that the rows of others lead to.
    pub fn settled<T>(&self, wait: Duration, mut answer: impl FnMut() -> T) -> (u64, T) {
        let deadline = Instant::now() + wait;
        loop {
            let seen = self.runs_ended();
            let answered = answer();
            self.cancel_unwanted();
            let left = deadline.saturating_duration_since(Instant::now());
            self.wait_until(left, |inner| {
                let awaited = inner.active.get(&self.id).map(|request| &request.awaited);
                !(awaited.into_iter().flatten()).any(|key| inner.runs.contains_key(key))
            });
            if self.runs_ended() == seen {
                return (seen, answered);
            }
        }
    }

    /// How many of the runs this request wanted have ended: an answer made after this was asked
    /// has the rows of that many.
    pub fn runs_ended(&self) -> u64 {
        self.ended(&self.cache.inner())
    }

    fn ended(&self, inner: &Inner<V>) -> u64 {
        inner
            .active
            .get(&self.id)
            .map_or(0, |request| request.ended)
    }

    /// Whether an answer with the rows of `seen` runs is all there is to this request: none of
    /// the runs it wanted has [ended](Self::runs_ended) since, and it is owed none.
    pub fn is_over(&self, seen: u64) -> bool {
        let inner = self.cache.inner();
        self.ended(&inner) == seen && !self.is_owed(&inner)
    }

    /// Wait until more of the runs this request wanted have ended than the `seen` ones or it is
    /// owed none, for no longer than `timeout`: whether there is nothing to wait for.
    pub fn wait_for_runs(&self, seen: u64, timeout: Duration) -> bool {
        self.wait_until(timeout, |inner| {
            self.ended(inner) != seen || !self.is_owed(inner)
        })
    }
}

impl<V: Clone> Drop for Request<V> {
    fn drop(&mut self) {
        let mut inner = self.cache.inner();
        inner.active.remove(&self.id);
        // What the line editor wanted goes on, for its next request to want as well.
        if self.kind == RequestKind::Script {
            for run in inner.runs.values_mut() {
                run.wanted.retain(|&(id, _)| id != self.id);
            }
        }
        inner.entries.retain(|_, entry| {
            entry.wanted.retain(|&id| id != self.id);
            entry.refresh != RefreshPolicy::Live || !entry.wanted.is_empty()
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

    const SOON: Duration = Duration::from_millis(20);
    const LONG: Duration = Duration::from_secs(5);

    fn key(source: &str) -> SourceKey {
        SourceKey {
            source: source.into(),
            params: Vec::new(),
            cwd: None,
            env: 0,
        }
    }

    /// What a request made now finds of each of `sources`.
    fn found<const N: usize>(cache: &TableCache<u32>, sources: [&str; N]) -> [Kept<u32>; N] {
        let request = cache.begin_request(RequestKind::Script);
        sources.map(|source| request.kept(&key(source)))
    }

    /// Have a request that is over by now run `source`, which reads `reads` and gives `value`.
    fn keep(cache: &TableCache<u32>, source: &str, value: u32, policy: RefreshPolicy) {
        keep_read(cache, source, value, policy, Vec::new());
    }

    fn keep_read(
        cache: &TableCache<u32>,
        source: &str,
        value: u32,
        policy: RefreshPolicy,
        reads: Vec<FileRead>,
    ) {
        let request = cache.begin_request(RequestKind::Script);
        let ticket = request.start(&key(source)).expect("started");
        ticket.finish(Some((value, policy, reads)));
        assert_eq!(request.kept(&key(source)), Kept::Own(value));
    }

    /// Whatever its policy, and however lately a file it read has changed, what a run gives is
    /// the answer of the requests that wanted it, which do not have the source run again. The
    /// next request finds it as the policy says.
    #[test]
    fn a_request_is_answered_by_the_one_run_it_waited_for() {
        let file = tempfile::NamedTempFile::new().expect("created");
        let read = || vec![FileRead::now(file.path().to_owned(), false)];
        for (policy, reads, next) in [
            (RefreshPolicy::Once, vec![], Kept::Fresh(1)),
            // Too lately written to tell another change of it.
            (RefreshPolicy::Once, read(), Kept::Invalidated(1)),
            (RefreshPolicy::Ttl(Duration::ZERO), vec![], Kept::Stale(1)),
            (RefreshPolicy::Live, vec![], Kept::Missing),
        ] {
            let (cache, source) = (TableCache::default(), key("source"));
            let [first, joined] = [(); 2].map(|()| cache.begin_request(RequestKind::Editor));
            let ticket = first.start(&source).expect("started");
            assert!(joined.start(&source).is_none() && !joined.is_over(0));
            ticket.finish(Some((1, policy, reads)));
            cache.invalidate();
            for request in [&first, &joined] {
                assert_eq!(request.kept(&source), Kept::Own(1), "{next:?}");
            }
            assert!(first.start(&source).is_none() && joined.is_over(1));
            if let Some(entry) = cache.inner().entries.get_mut(&source) {
                entry.invalidated = false;
            }
            assert_eq!(found(&cache, ["source"]), [next]);
            drop((first, joined));
            assert!(
                cache
                    .begin_request(RequestKind::Script)
                    .start(&source)
                    .is_some()
            );
        }
    }

    /// A run that gave nothing, by its end or by a panic, ends the wait for it and is not made
    /// again for the request.
    #[test]
    fn a_run_that_gives_nothing_is_over() {
        let cache = TableCache::<u32>::default();
        let request = cache.begin_request(RequestKind::Editor);
        for (source, panics) in [("ends", false), ("panics", true)] {
            let (source, seen) = (key(source), request.runs_ended());
            let ticket = request.start(&source).expect("started");
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(SOON);
                    if panics {
                        drop(ticket)
                    } else {
                        ticket.finish(None)
                    }
                });
                assert!(request.wait_for_runs(seen, LONG));
            });
            assert!(request.is_over(seen + 1) && request.start(&source).is_none());
            assert_eq!(request.kept(&source), Kept::Missing);
        }
    }

    /// Runs go on while the newest request of the line editor or any script wants them, and a
    /// request that is superseded waits for nothing.
    #[test]
    fn a_newer_editor_request_supersedes_the_ones_before_it() {
        let cache = TableCache::default();
        let script = cache.begin_request(RequestKind::Script);
        let older = cache.begin_request(RequestKind::Editor);
        let [pinned, taken, dropped] =
            [(&script, "pinned"), (&older, "taken"), (&older, "dropped")]
                .map(|(request, source)| request.start(&key(source)).expect("started"));
        let started = Instant::now();
        let ask = |request: &Request<u32>| request.kept(&key("taken"));
        assert_eq!(older.settled(SOON, || ask(&older)), (0, Kept::Missing));
        assert!(started.elapsed() >= SOON);

        let newer = std::thread::scope(|scope| {
            let older = &older;
            let for_runs = scope.spawn(move || (older.wait_for_runs(0, LONG), older.is_over(0)));
            let settled = scope.spawn(move || older.settled(LONG, || ask(older)));
            std::thread::sleep(SOON);
            let newer = cache.begin_request(RequestKind::Editor);
            assert_eq!(for_runs.join().expect("waited"), (true, true));
            assert_eq!(settled.join().expect("waited"), (0, Kept::Missing));
            newer
        });
        assert!(started.elapsed() < LONG);
        assert_eq!(newer.kept(&key("taken")), Kept::Missing);
        script.cancel_unwanted();
        assert!(!dropped.stop.is_stopped());
        newer.cancel_unwanted();
        let stopped = [&pinned, &taken, &dropped].map(|run| run.stop.is_stopped());
        assert_eq!(stopped, [false, false, true]);

        for (ticket, value) in [(pinned, 1), (taken, 2), (dropped, 3)] {
            ticket.finish(Some((value, RefreshPolicy::Once, Vec::new())));
        }
        assert_eq!(
            found(&cache, ["pinned", "taken", "dropped"]),
            [Kept::Fresh(1), Kept::Fresh(2), Kept::Missing]
        );
    }

    /// Every source an answer finds nothing good of shares the one wait, those its first rows lead
    /// to as well. A stale one is offered as it is, and its new rows come with a later answer.
    #[test]
    fn an_answer_waits_for_what_it_has_nothing_of() {
        let cache = TableCache::default();
        keep(&cache, "stale", 1, RefreshPolicy::Ttl(Duration::ZERO));
        let request = cache.begin_request(RequestKind::Editor);
        std::thread::scope(|scope| {
            let ask = |source: &str, after| {
                let kept = request.kept(&key(source));
                if let Some(ticket) = request.start(&key(source)) {
                    scope.spawn(move || {
                        std::thread::sleep(after);
                        ticket.finish(Some((2, RefreshPolicy::Once, Vec::new())));
                    });
                }
                kept
            };
            let (ended, answered) = request.settled(LONG, || {
                let first = [ask("first", SOON), ask("other", SOON)];
                let led_to = (first[0] == Kept::Own(2)).then(|| ask("led to", SOON));
                (first, led_to, ask("stale", 20 * SOON))
            });
            let own = || Kept::Own(2);
            assert_eq!(answered, ([own(), own()], Some(own()), Kept::Stale(1)));
            assert!(ended == 3 && !request.is_over(ended) && request.wait_for_runs(ended, LONG));
            assert_eq!(request.kept(&key("stale")), own());
        });
    }

    #[test]
    fn room_is_made_by_the_entries_used_longest_ago() {
        let cache = TableCache::default();
        cache.set_limits(2, 10);
        for source in ["a", "b"] {
            keep(&cache, source, 5, RefreshPolicy::Once);
        }
        assert_eq!(found(&cache, ["a"]), [Kept::Fresh(5)]);
        // The third of two sources, and then more cells than are kept.
        keep(&cache, "c", 1, RefreshPolicy::Once);
        assert_eq!(
            found(&cache, ["b", "c", "a"]),
            [Kept::Missing, Kept::Fresh(1), Kept::Fresh(5)]
        );
        keep(&cache, "c", 6, RefreshPolicy::Once);
        assert_eq!(found(&cache, ["a", "c"]), [Kept::Missing, Kept::Fresh(6)]);
        // What does not fit at all is kept alone, and for the request that waits for it.
        keep(&cache, "d", 11, RefreshPolicy::Once);
        assert_eq!(cache.entries().len(), 1);
        cache.set_limits(0, 10);
        assert!(cache.entries().is_empty());
    }

    /// Dates what is in `path` an hour back, so that a change after is told by its stamp (see
    /// [`SETTLE`]).
    fn settle(path: &Path) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).expect("listed").flatten() {
                settle(&entry.path());
            }
        }
        // `filetime` opens a directory as Windows lets one be dated.
        let then = SystemTime::now() - Duration::from_secs(3600);
        filetime::set_file_mtime(path, filetime::FileTime::from_system_time(then)).expect("dated");
    }

    /// A read file, and a watched path with all below it, make rows invalid when they change; a
    /// directory that was only listed does not when something deeper in it changes.
    #[test]
    fn a_changed_file_ends_what_was_read_from_it() {
        let dir = tempfile::tempdir().expect("created");
        let at = |path: &str| dir.path().join(path);
        std::fs::create_dir_all(at("sub/nested")).expect("created");
        for file in ["read", "replaced", "same", "sub/nested/deep"] {
            std::fs::write(at(file), "1").expect("written");
        }
        settle(dir.path());

        let cache = TableCache::default();
        let read = |path, deep| vec![FileRead::now(at(path), deep)];
        let watch = |path, ttl| RefreshPolicy::Watch {
            paths: vec![at(path)],
            ttl,
        };
        let once = RefreshPolicy::Once;
        for (source, policy, reads) in [
            ("read", once.clone(), read("read", false)),
            ("replaced", once.clone(), read("replaced", false)),
            ("same", once.clone(), read("same", false)),
            ("created", once.clone(), read("new", false)),
            ("listed", once.clone(), read("sub", false)),
            ("walked", once, read("sub", true)),
            ("watched", watch("sub", None), vec![]),
            ("expired", watch("same", Some(Duration::ZERO)), vec![]),
            ("both", watch("read", Some(Duration::ZERO)), vec![]),
        ] {
            keep_read(&cache, source, 1, policy, reads);
        }
        std::fs::write(at("read"), "22").expect("written");
        std::fs::write(at("other"), "2").expect("written");
        std::fs::rename(at("other"), at("replaced")).expect("replaced");
        std::fs::write(at("new"), "").expect("written");
        std::fs::write(at("sub/nested/deep"), "22").expect("written");

        let changed = ["read", "replaced", "created", "walked", "watched", "both"];
        assert_eq!(
            found(&cache, changed),
            [(); 6].map(|()| Kept::Invalidated(1))
        );
        assert_eq!(
            found(&cache, ["same", "listed", "expired"]),
            [Kept::Fresh(1), Kept::Fresh(1), Kept::Stale(1)]
        );
    }

    /// Rows of more files than are watched are kept as those of a source that is not traced.
    #[test]
    fn more_reads_than_are_traced_are_not_traced() {
        let reads = FileReads::default();
        (0..TRACED_READS).for_each(|i| reads.record(Path::new(&format!("/nowhere/{i}")), false));
        assert_eq!(reads.traced().map(|reads| reads.len()), Some(TRACED_READS));
        reads.record(Path::new("/nowhere/more"), false);
        assert_eq!(reads.traced(), None);
    }

    #[test]
    fn a_change_is_too_recent_to_tell_for_as_long_as_its_clock_ticks() {
        let now = SystemTime::now();
        let since = (now.duration_since(SystemTime::UNIX_EPOCH)).expect("after the epoch");
        let whole = SystemTime::UNIX_EPOCH + Duration::from_secs(since.as_secs());
        // A whole second a second ago may be a coarse clock's, ticking once in two.
        assert!(is_recent(whole - Duration::from_secs(1)));
        // A fraction of a second only a fine clock keeps.
        assert!(!is_recent(whole - Duration::from_millis(1500)));
        assert!(is_recent(now - Duration::from_millis(10)));
    }

    /// What a run leaves to be done is done each time any clone stops the run, and at once where
    /// it is left to a run that is stopped already.
    #[test]
    fn what_a_run_leaves_is_done_each_time_it_is_stopped() {
        use std::sync::atomic::AtomicUsize;
        let (run, done) = (Stop::default(), Arc::new(AtomicUsize::new(0)));
        let count = || {
            let done = Arc::clone(&done);
            move || {
                done.fetch_add(1, Ordering::Relaxed);
            }
        };
        run.then(count());
        assert!(!run.is_stopped() && done.load(Ordering::Relaxed) == 0);
        run.clone().stop();
        assert!(run.is_stopped() && done.load(Ordering::Relaxed) == 1);
        run.then(count());
        assert_eq!(done.load(Ordering::Relaxed), 2);
        run.stop();
        assert_eq!(done.load(Ordering::Relaxed), 4);
    }
}
