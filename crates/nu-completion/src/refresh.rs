//! What completion keeps of the tables its sources gave, and when it asks them again.
//!
//! A source (a provider an `extern` names, or the user's own pipeline before the cursor) is
//! kept by [`SourceKey`]: what it is, the values it was given, the directory it ran in and a
//! signature of the environment. How long its rows stay fresh is its [`RefreshPolicy`]; besides that,
//! every file the run was seen to read ([`FileReads`]: `open`, `ls`, `glob`) is stamped, and a
//! change to any of them makes the rows stale.
//!
//! Stale rows are still offered while a run fetches them again in the background
//! (stale-while-revalidate). Lookups belong to the [`Request`] begun on their thread: the line
//! editor's requests supersede one another, and a run that no line editor request asked for
//! since a newer one began, and no script's request is waiting for, is cancelled
//! ([`Request::cancel_unwanted`]). A script's request (`completion preview`, a blocking
//! completion) never cancels the line editor's runs. Whoever answers a request may wait for the
//! runs it is owed ([`Request::wait_for_runs`]) and answer again with their rows.

use crate::router::Freshness;
use nu_protocol::RefreshPolicy;
use nu_utils::time::Instant;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fmt,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// The most sources kept; the one used longest ago goes first.
const CAPACITY: usize = 256;
/// The most entries of a watched directory stamped, at any depth.
const DIRECTORY_ENTRIES: usize = 2_048;
/// The most files a run is traced reading; past it, its reads are not traced at all.
const TRACED_READS: usize = 64;

/// What a source was asked with: the source itself (a provider and a fingerprint of its
/// definition, or the text of a pipeline), the values bound to its parameters, the directory it
/// runs in and a signature of the environment it runs in.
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

/// A file or directory a run read, and whether it read the whole tree below a directory
/// (`glob **/*`) or only what the directory holds (`ls`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    pub path: PathBuf,
    pub deep: bool,
}

#[derive(Debug, Default)]
struct Reads {
    reads: Vec<FileRead>,
    /// More were read than are traced.
    overflowed: bool,
}

/// The files a run reads, as the commands that read them say (`open`, `ls`, `glob`). At most
/// [`TRACED_READS`] are traced; a run that reads more is not traced at all.
#[derive(Debug, Clone, Default)]
pub struct FileReads(Arc<Mutex<Reads>>);

impl FileReads {
    /// Note that `path` was read: a file or what a directory holds, or with `deep` the whole
    /// tree below it.
    pub fn record(&self, path: &Path, deep: bool) {
        let mut reads = lock(&self.0);
        if reads.overflowed {
            return;
        }
        if let Some(read) = reads.reads.iter_mut().find(|read| read.path == path) {
            read.deep |= deep;
        } else if reads.reads.len() >= TRACED_READS {
            reads.overflowed = true;
            reads.reads = Vec::new();
        } else {
            reads.reads.push(FileRead {
                path: path.to_owned(),
                deep,
            });
        }
    }

    /// The files read so far, or `None` when more were read than are traced.
    pub fn traced(&self) -> Option<Vec<FileRead>> {
        let reads = lock(&self.0);
        (!reads.overflowed).then(|| reads.reads.clone())
    }
}

/// A file or directory as it was when rows were fetched: its modification time and size, and
/// for a directory those of what it holds (`deep`: at any depth).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    deep: bool,
    seen: Option<u64>,
}

impl Stamp {
    fn of(read: FileRead) -> Self {
        let seen = seen(&read.path, read.deep);
        Self {
            path: read.path,
            deep: read.deep,
            seen,
        }
    }

    fn changed(&self) -> bool {
        seen(&self.path, self.deep) != self.seen
    }
}

/// A fingerprint of `path` as it is now, `None` if it is not there: of a directory, its own
/// metadata and its entries', those of its subdirectories too when `deep`.
fn seen(path: &Path, deep: bool) -> Option<u64> {
    let metadata = std::fs::metadata(path).ok()?;
    let mut hasher = DefaultHasher::new();
    stamp_into(&metadata, &mut hasher);
    if metadata.is_dir() {
        let mut left = DIRECTORY_ENTRIES;
        let mut pending = vec![path.to_owned()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
            entries.sort();
            for entry in entries {
                if left == 0 {
                    return Some(hasher.finish());
                }
                left -= 1;
                entry.hash(&mut hasher);
                if let Ok(metadata) = std::fs::symlink_metadata(&entry) {
                    stamp_into(&metadata, &mut hasher);
                    if deep && metadata.is_dir() {
                        pending.push(entry);
                    }
                }
            }
        }
    }
    Some(hasher.finish())
}

fn stamp_into(metadata: &std::fs::Metadata, hasher: &mut DefaultHasher) {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .hash(hasher);
    metadata.len().hash(hasher);
}

/// What is kept for a source.
#[derive(Debug, Clone, PartialEq)]
pub enum Kept<V> {
    /// Rows still fresh.
    Fresh(V),
    /// Rows whose time-to-live expired: offered while they are fetched again in the background.
    Stale(V),
    /// Rows invalidated by a changed watched or traced file: callers should wait the foreground
    /// budget for refreshed rows before falling back to the invalidated ones.
    Invalidated(V),
    /// Nothing kept.
    Missing,
}

/// A run of a source started by [`TableCache::start`]: it ends with [`TableCache::finish`]
/// and stops early when `cancel` is set.
#[derive(Debug)]
pub struct Ticket {
    key: SourceKey,
    /// Set when no request wants the run any more; the run should stop.
    pub cancel: Arc<AtomicBool>,
}

impl Ticket {
    /// The source the run fetches.
    pub fn key(&self) -> &SourceKey {
        &self.key
    }
}

/// A source's state, for `completion inspect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: SourceKey,
    pub freshness: Freshness,
    pub refresh: RefreshPolicy,
    /// How long ago the rows were fetched; `None` while the first run is going.
    pub age: Option<Duration>,
    /// The files whose change makes the rows stale.
    pub watched: Vec<PathBuf>,
}

struct Entry<V> {
    value: V,
    fetched: Instant,
    /// When the rows were last looked up.
    used: Instant,
    refresh: RefreshPolicy,
    stamps: Vec<Stamp>,
    /// The requests that wanted the run that fetched it: live rows serve only those.
    requests: Vec<u64>,
}

/// Freshness status of an entry after checking any file stamps outside the cache lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryStatus {
    Fresh,
    Stale,
    Invalidated,
}

/// How fresh an entry is, as far as can be told without touching the file system.
enum Timely {
    Fresh,
    Stale,
    /// Fresh (or TTL-stale when `expired`) unless one of these changed (which invalidates it):
    /// checked outside the cache's lock.
    Unless {
        stamps: Vec<Stamp>,
        expired: bool,
    },
}

impl Timely {
    fn status(self) -> EntryStatus {
        match self {
            Self::Fresh => EntryStatus::Fresh,
            Self::Stale => EntryStatus::Stale,
            Self::Unless { stamps, expired } => {
                if stamps.iter().any(Stamp::changed) {
                    EntryStatus::Invalidated
                } else if expired {
                    EntryStatus::Stale
                } else {
                    EntryStatus::Fresh
                }
            }
        }
    }

    fn fresh(self) -> bool {
        self.status() == EntryStatus::Fresh
    }
}

impl<V> Entry<V> {
    fn timely(&self, request: u64) -> Timely {
        if self.refresh == RefreshPolicy::Live {
            return if self.requests.contains(&request) {
                Timely::Fresh
            } else {
                Timely::Stale
            };
        }
        let expired = self
            .refresh
            .ttl()
            .is_some_and(|ttl| self.fetched.elapsed() >= ttl);
        if !self.stamps.is_empty() {
            Timely::Unless {
                stamps: self.stamps.clone(),
                expired,
            }
        } else if expired {
            Timely::Stale
        } else {
            Timely::Fresh
        }
    }
}

struct Run {
    cancel: Arc<AtomicBool>,
    /// The last line editor request that wanted what the run fetches, 0 if none.
    editor: u64,
    /// The scripts' requests, still going, that wanted it.
    scripts: Vec<u64>,
}

impl Run {
    fn want(&mut self, current: Current) {
        match current.kind {
            RequestKind::Editor => self.editor = self.editor.max(current.id),
            RequestKind::Script if !self.scripts.contains(&current.id) => {
                self.scripts.push(current.id)
            }
            RequestKind::Script => {}
        }
    }

    fn is_wanted_by(&self, current: Current) -> bool {
        match current.kind {
            RequestKind::Editor => self.editor >= current.id,
            RequestKind::Script => self.scripts.contains(&current.id),
        }
    }
}

struct Inner<V> {
    entries: HashMap<SourceKey, Entry<V>>,
    runs: HashMap<SourceKey, Run>,
    /// The line editor's newest request.
    editor: u64,
    /// The requests begun and not yet ended: live rows are kept only while one that wanted
    /// them goes on.
    active: HashSet<u64>,
    /// How many runs have finished, so that waiting can tell whether one did.
    finished: u64,
}

/// Who asks: the line editor, whose newer request supersedes an older one, or a script
/// (`completion preview`, a blocking completion), whose request lasts until it is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Editor,
    Script,
}

/// The request lookups on a thread belong to, and the cache it was begun on.
#[derive(Debug, Clone, Copy)]
struct Current {
    cache: usize,
    id: u64,
    kind: RequestKind,
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static CURRENT: Cell<Option<Current>> = const { Cell::new(None) };
}

/// A request begun by [`TableCache::begin_request`]: the lookups made on its thread until it is
/// dropped belong to it.
pub struct Request<V: Clone> {
    cache: TableCache<V>,
    current: Current,
    /// The request this one interrupts on its thread, current again once it ends.
    previous: Option<Current>,
}

struct Shared<V> {
    inner: Mutex<Inner<V>>,
    /// Signalled whenever a run finishes.
    finished: Condvar,
}

/// The rows completion's sources gave, kept by [`SourceKey`] and refreshed as their [`RefreshPolicy`]
/// says. Clones share what is kept.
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
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    entries: HashMap::new(),
                    runs: HashMap::new(),
                    editor: 0,
                    active: HashSet::new(),
                    finished: 0,
                }),
                finished: Condvar::new(),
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
    fn inner(&self) -> MutexGuard<'_, Inner<V>> {
        lock(&self.shared.inner)
    }

    /// Begin a request on this thread, such as a keystroke's completion: the lookups made on it
    /// belong to the request until it is dropped.
    pub fn begin_request(&self, kind: RequestKind) -> Request<V> {
        let current = Current {
            cache: self.identity(),
            id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
            kind,
        };
        let mut inner = self.inner();
        inner.active.insert(current.id);
        if kind == RequestKind::Editor {
            inner.editor = current.id;
        }
        drop(inner);
        let previous = CURRENT.replace(Some(current));
        Request {
            cache: self.clone(),
            current,
            previous,
        }
    }

    fn identity(&self) -> usize {
        Arc::as_ptr(&self.shared) as *const () as usize
    }

    /// Whether a request is begun on this thread for this cache.
    pub fn in_request(&self) -> bool {
        self.current().is_some()
    }

    /// The request begun on this thread for this cache, if any.
    fn current(&self) -> Option<Current> {
        CURRENT
            .get()
            .filter(|current| current.cache == self.identity())
    }

    /// What is kept for `key`, and how fresh it is. A run for `key` in flight is wanted by the
    /// current request.
    pub fn kept(&self, key: &SourceKey) -> Kept<V> {
        self.lookup(key, false)
    }

    /// What is kept fresh for `key`, looked at only: no run is wanted, and the entry is not
    /// counted as used.
    pub fn peek(&self, key: &SourceKey) -> Option<V> {
        let request = self.current().map_or(0, |current| current.id);
        let inner = self.inner();
        let entry = inner.entries.get(key)?;
        let (value, timely) = (entry.value.clone(), entry.timely(request));
        drop(inner);
        timely.fresh().then_some(value)
    }

    /// What the current request's own live run gave for `key`, if it gave anything: nothing
    /// else kept counts, as when no source may be kept from one request to the next.
    pub fn kept_live(&self, key: &SourceKey) -> Kept<V> {
        self.lookup(key, true)
    }

    fn lookup(&self, key: &SourceKey, live_only: bool) -> Kept<V> {
        let current = self.current();
        let request = current.map_or(0, |current| current.id);
        let mut inner = self.inner();
        if let (Some(run), Some(current)) = (inner.runs.get_mut(key), current) {
            run.want(current);
        }
        let Some(entry) = (inner.entries.get_mut(key))
            .filter(|entry| !live_only || entry.refresh == RefreshPolicy::Live)
        else {
            return Kept::Missing;
        };
        entry.used = Instant::now();
        let (value, live, timely) = (
            entry.value.clone(),
            entry.refresh == RefreshPolicy::Live,
            entry.timely(request),
        );
        drop(inner);
        match timely.status() {
            EntryStatus::Fresh => Kept::Fresh(value),
            _ if live => Kept::Missing,
            EntryStatus::Invalidated => Kept::Invalidated(value),
            EntryStatus::Stale => Kept::Stale(value),
        }
    }

    /// Start a run for `key`, unless one is running already. Either way the current request
    /// wants it.
    pub fn start(&self, key: &SourceKey) -> Option<Ticket> {
        let current = self.current();
        let mut inner = self.inner();
        if let Some(run) = inner.runs.get_mut(key) {
            if let Some(current) = current {
                run.want(current);
            }
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let mut run = Run {
            cancel: Arc::clone(&cancel),
            editor: 0,
            scripts: Vec::new(),
        };
        if let Some(current) = current {
            run.want(current);
        }
        inner.runs.insert(key.clone(), run);
        Some(Ticket {
            key: key.clone(),
            cancel,
        })
    }

    /// End the run of `ticket`, keeping what it fetched, if anything, as `refresh` says, with the
    /// files it read stamped (`None`: its reads were not traced, so the rows go stale after
    /// `untraced` at the latest). A cancelled run keeps nothing.
    pub fn finish(
        &self,
        ticket: Ticket,
        fetched: Option<(V, RefreshPolicy, Option<Vec<FileRead>>)>,
        untraced: Duration,
    ) {
        // Stamping touches the file system: done before the lock is taken.
        let fetched = fetched
            .filter(|_| !ticket.cancel.load(Ordering::Relaxed))
            .map(|(value, refresh, reads)| {
                let refresh = match reads.is_some() {
                    true => refresh,
                    false => refresh.untraced(untraced),
                };
                let mut watched: Vec<FileRead> = (refresh.paths().iter())
                    .map(|path| FileRead {
                        path: path.clone(),
                        deep: true,
                    })
                    .collect();
                for read in reads.into_iter().flatten() {
                    if !watched.iter().any(|seen| seen.path == read.path) {
                        watched.push(read);
                    }
                }
                let stamps: Vec<Stamp> = watched.into_iter().map(Stamp::of).collect();
                (value, refresh, stamps)
            });
        let mut inner = self.inner();
        let wanted = match inner.runs.get(&ticket.key) {
            Some(run) if Arc::ptr_eq(&run.cancel, &ticket.cancel) => {
                let mut wanted = run.scripts.clone();
                wanted.extend((run.editor > 0).then_some(run.editor));
                inner.runs.remove(&ticket.key);
                Some(wanted)
            }
            _ => None,
        };
        // Live rows serve only the requests that wanted them and still go on.
        let wanted = wanted.map(|mut wanted| {
            if fetched
                .as_ref()
                .is_some_and(|(_, refresh, _)| *refresh == RefreshPolicy::Live)
            {
                wanted.retain(|request| inner.active.contains(request));
            }
            wanted
        });
        if let (Some(wanted), Some((value, refresh, stamps))) = (wanted, fetched)
            && !ticket.cancel.load(Ordering::Relaxed)
            && (refresh != RefreshPolicy::Live || !wanted.is_empty())
        {
            if inner.entries.len() >= CAPACITY && !inner.entries.contains_key(&ticket.key) {
                let oldest = (inner.entries.iter())
                    .min_by_key(|(_, entry)| entry.used)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    inner.entries.remove(&oldest);
                }
            }
            let now = Instant::now();
            let entry = Entry {
                value,
                fetched: now,
                used: now,
                refresh,
                stamps,
                requests: wanted,
            };
            inner.entries.insert(ticket.key, entry);
        }
        inner.finished += 1;
        drop(inner);
        self.shared.finished.notify_all();
    }

    /// Give up on the run of `key` whose stop flag is `cancel`: it is stopped, and whatever it
    /// still gives is not kept. Another run of `key` may start at once.
    pub fn abandon(&self, key: &SourceKey, cancel: &Arc<AtomicBool>) {
        cancel.store(true, Ordering::Relaxed);
        let mut inner = self.inner();
        if inner
            .runs
            .get(key)
            .is_some_and(|run| Arc::ptr_eq(&run.cancel, cancel))
        {
            inner.runs.remove(key);
            inner.finished += 1;
        }
        drop(inner);
        self.shared.finished.notify_all();
    }

    /// How many runs have finished so far, for [`Request::wait_for_runs`].
    pub fn runs_finished(&self) -> u64 {
        self.inner().finished
    }

    /// Wait until the run for `key` finishes or `timeout` passes. Whether it finished.
    pub fn wait_for(&self, key: &SourceKey, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.inner();
        loop {
            if !inner.runs.contains_key(key) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            inner = (self.shared.finished)
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// How fresh what is kept for `key` is: [`Freshness::Refreshing`] while a run for it goes.
    pub fn freshness(&self, key: &SourceKey) -> Option<Freshness> {
        let request = self.current().map_or(0, |current| current.id);
        let inner = self.inner();
        let running = inner.runs.contains_key(key);
        let entry = inner.entries.get(key)?;
        let (live, timely) = (entry.refresh == RefreshPolicy::Live, entry.timely(request));
        drop(inner);
        Some(freshness(running, live, timely))
    }

    /// Every source kept or running, the most recently fetched first.
    pub fn entries(&self) -> Vec<CacheEntry> {
        let request = self.current().map_or(0, |current| current.id);
        let inner = self.inner();
        let kept: Vec<(CacheEntry, bool, Timely)> = (inner.entries.iter())
            .map(|(key, entry)| {
                let shown = CacheEntry {
                    key: key.clone(),
                    freshness: Freshness::Fresh,
                    refresh: entry.refresh.clone(),
                    age: Some(entry.fetched.elapsed()),
                    watched: entry.stamps.iter().map(|s| s.path.clone()).collect(),
                };
                (shown, inner.runs.contains_key(key), entry.timely(request))
            })
            .collect();
        let running: Vec<CacheEntry> = (inner.runs.keys())
            .filter(|key| !inner.entries.contains_key(*key))
            .map(|key| CacheEntry {
                key: key.clone(),
                freshness: Freshness::Refreshing,
                refresh: RefreshPolicy::Once,
                age: None,
                watched: Vec::new(),
            })
            .collect();
        drop(inner);
        let mut out: Vec<CacheEntry> = (kept.into_iter())
            .map(|(mut shown, running, timely)| {
                shown.freshness = freshness(running, shown.refresh == RefreshPolicy::Live, timely);
                shown
            })
            .collect();
        out.sort_by_key(|entry| entry.age);
        out.extend(running);
        out
    }

    /// Forget everything kept, and cancel every run.
    pub fn clear(&self) {
        let mut inner = self.inner();
        inner.entries.clear();
        for run in inner.runs.values() {
            run.cancel.store(true, Ordering::Relaxed);
        }
        inner.runs.clear();
        drop(inner);
        self.shared.finished.notify_all();
    }
}

impl<V: Clone> Request<V> {
    /// Cancel the runs that no line editor request has wanted since this one began and that no
    /// script is waiting for. A script's request cancels nothing.
    pub fn cancel_unwanted(&self) {
        if self.current.kind == RequestKind::Script {
            return;
        }
        let mut inner = self.cache.inner();
        let request = self.current.id;
        inner.runs.retain(|_, run| {
            let wanted = run.editor >= request || !run.scripts.is_empty();
            if !wanted {
                run.cancel.store(true, Ordering::Relaxed);
            }
            wanted
        });
        drop(inner);
        self.cache.shared.finished.notify_all();
    }

    /// Whether a run this request wants is still going.
    pub fn owes(&self) -> bool {
        let inner = self.cache.inner();
        inner
            .runs
            .values()
            .any(|run| run.is_wanted_by(self.current))
    }

    /// Wait until a run finishes after the `seen`th ([`TableCache::runs_finished`]), while one
    /// this request wants is going, no newer line editor request superseded it and `timeout`
    /// has not passed. Whether one finished.
    pub fn wait_for_runs(&self, seen: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.cache.inner();
        loop {
            if inner.finished != seen {
                return true;
            }
            let owed = (inner.runs.values()).any(|run| run.is_wanted_by(self.current));
            let superseded =
                self.current.kind == RequestKind::Editor && inner.editor != self.current.id;
            let now = Instant::now();
            if !owed || superseded || now >= deadline {
                return false;
            }
            inner = (self.cache.shared.finished)
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl<V: Clone> Drop for Request<V> {
    fn drop(&mut self) {
        let id = self.current.id;
        let mut inner = self.cache.inner();
        inner.active.remove(&id);
        if self.current.kind == RequestKind::Script {
            for run in inner.runs.values_mut() {
                run.scripts.retain(|script| *script != id);
            }
        }
        // Live rows no request that goes on wanted serve no one any more.
        let Inner {
            entries, active, ..
        } = &mut *inner;
        entries.retain(|_, entry| {
            entry.refresh != RefreshPolicy::Live
                || entry.requests.iter().any(|r| active.contains(r))
        });
        drop(inner);
        CURRENT.set(self.previous);
    }
}

/// How fresh an entry is shown: refreshing while a run for it goes, live if never kept.
fn freshness(running: bool, live: bool, timely: Timely) -> Freshness {
    match () {
        _ if running => Freshness::Refreshing,
        _ if live => Freshness::Live,
        _ if timely.fresh() => Freshness::Fresh,
        _ => Freshness::Stale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTRACED: Duration = Duration::from_secs(2);

    fn key(source: &str) -> SourceKey {
        SourceKey {
            source: source.into(),
            params: Vec::new(),
            cwd: None,
            env: 0,
        }
    }

    fn fetch(cache: &TableCache<u32>, key: &SourceKey, value: u32, refresh: RefreshPolicy) {
        let ticket = cache.start(key).expect("not running");
        cache.finish(ticket, Some((value, refresh, Some(Vec::new()))), UNTRACED);
    }

    #[test]
    fn once_stays_fresh_and_live_serves_only_its_request() {
        let cache = TableCache::default();
        let first = cache.begin_request(RequestKind::Editor);
        fetch(&cache, &key("once"), 1, RefreshPolicy::Once);
        fetch(&cache, &key("live"), 2, RefreshPolicy::Live);
        assert_eq!(cache.kept(&key("live")), Kept::Fresh(2));
        assert_eq!(cache.freshness(&key("live")), Some(Freshness::Live));
        drop(first);
        let _second = cache.begin_request(RequestKind::Script);
        assert_eq!(cache.kept(&key("once")), Kept::Fresh(1));
        // Live rows go with the request that wanted them.
        assert_eq!(cache.kept(&key("live")), Kept::Missing);
        assert_eq!(cache.freshness(&key("live")), None);
    }

    #[test]
    fn keeping_nothing_reads_only_the_requests_own_live_rows() {
        let cache = TableCache::default();
        fetch(&cache, &key("source"), 1, RefreshPolicy::Once);
        let request = cache.begin_request(RequestKind::Editor);
        // Rows kept before are not read when nothing may be kept.
        assert_eq!(cache.kept_live(&key("source")), Kept::Missing);
        let ticket = cache.start(&key("source")).expect("a run");
        cache.finish(ticket, Some((2, RefreshPolicy::Live, None)), UNTRACED);
        assert_eq!(cache.kept_live(&key("source")), Kept::Fresh(2));
        drop(request);
        assert!(cache.entries().is_empty());
        // A live run that ends after every request that wanted it keeps nothing.
        let request = cache.begin_request(RequestKind::Editor);
        let ticket = cache.start(&key("late")).expect("a run");
        drop(request);
        cache.finish(ticket, Some((3, RefreshPolicy::Live, None)), UNTRACED);
        assert!(cache.entries().is_empty());
    }

    #[test]
    fn a_time_to_live_goes_stale_and_is_refreshed() {
        let cache = TableCache::default();
        let ttl = RefreshPolicy::Ttl(Duration::from_millis(20));
        fetch(&cache, &key("ttl"), 1, ttl.clone());
        assert_eq!(cache.kept(&key("ttl")), Kept::Fresh(1));
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(cache.kept(&key("ttl")), Kept::Stale(1));
        let ticket = cache.start(&key("ttl")).expect("a refresh");
        assert_eq!(cache.freshness(&key("ttl")), Some(Freshness::Refreshing));
        // A second asker does not start another run.
        assert!(cache.start(&key("ttl")).is_none());
        cache.finish(ticket, Some((2, ttl, Some(Vec::new()))), UNTRACED);
        assert_eq!(cache.kept(&key("ttl")), Kept::Fresh(2));
    }

    #[test]
    fn a_change_to_a_file_read_makes_the_rows_stale() {
        let dir =
            std::env::temp_dir().join(format!("nu-completion-refresh-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("refs")).expect("a directory");
        let file = dir.join("data.json");
        std::fs::write(&file, "1").expect("written");
        let cache = TableCache::default();
        let ticket = cache.start(&key("read")).expect("a run");
        let read = FileRead {
            path: file.clone(),
            deep: false,
        };
        cache.finish(
            ticket,
            Some((1, RefreshPolicy::Once, Some(vec![read]))),
            UNTRACED,
        );
        let watched = RefreshPolicy::Watch {
            paths: vec![dir.join("refs")],
            ttl: None,
        };
        fetch(&cache, &key("watch"), 1, watched);
        assert_eq!(cache.kept(&key("read")), Kept::Fresh(1));
        assert_eq!(cache.kept(&key("watch")), Kept::Fresh(1));
        std::fs::write(&file, "22").expect("written");
        std::fs::write(dir.join("refs").join("main"), "x").expect("written");
        assert_eq!(cache.kept(&key("read")), Kept::Invalidated(1));
        assert_eq!(cache.kept(&key("watch")), Kept::Invalidated(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_with_ttl_distinguishes_ttl_stale_from_file_invalidation() {
        let dir =
            std::env::temp_dir().join(format!("nu-completion-watch-ttl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        let watched_file = dir.join("index");
        std::fs::write(&watched_file, "v1").expect("written");
        let cache = TableCache::default();
        let policy = RefreshPolicy::Watch {
            paths: vec![watched_file.clone()],
            ttl: Some(Duration::from_millis(20)),
        };
        fetch(&cache, &key("idx"), 1, policy);
        assert_eq!(cache.kept(&key("idx")), Kept::Fresh(1));
        std::thread::sleep(Duration::from_millis(30));
        // TTL expired without any file change -> Stale (background refresh).
        assert_eq!(cache.kept(&key("idx")), Kept::Stale(1));
        // Once the watched file changes, even with an expired TTL -> Invalidated (foreground wait).
        std::fs::write(&watched_file, "v2-changed").expect("written");
        assert_eq!(cache.kept(&key("idx")), Kept::Invalidated(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_listed_directory_is_stamped_one_level_deep() {
        let dir =
            std::env::temp_dir().join(format!("nu-completion-shallow-{}", std::process::id()));
        let inner = dir.join("nested").join("inner");
        std::fs::create_dir_all(&inner).expect("a directory");
        let cache = TableCache::default();
        for (name, deep) in [("listed", false), ("tree", true)] {
            let ticket = cache.start(&key(name)).expect("a run");
            let read = FileRead {
                path: dir.clone(),
                deep,
            };
            cache.finish(
                ticket,
                Some((1, RefreshPolicy::Once, Some(vec![read]))),
                UNTRACED,
            );
        }
        // Changes what `nested/inner` holds, not what `dir` or `nested` do.
        std::fs::write(inner.join("deeper"), "x").expect("written");
        assert_eq!(cache.kept(&key("listed")), Kept::Fresh(1));
        assert_eq!(cache.kept(&key("tree")), Kept::Invalidated(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_that_reads_too_much_is_not_traced() {
        let reads = FileReads::default();
        for i in 0..=TRACED_READS {
            reads.record(Path::new(&format!("/nowhere/{i}")), false);
        }
        assert_eq!(reads.traced(), None);
        let cache = TableCache::default();
        let ticket = cache.start(&key("many")).expect("a run");
        cache.finish(
            ticket,
            Some((1, RefreshPolicy::Once, reads.traced())),
            UNTRACED,
        );
        let entry = cache.entries().pop().expect("kept");
        assert_eq!(entry.refresh, RefreshPolicy::Ttl(UNTRACED));
        assert!(entry.watched.is_empty());
    }

    #[test]
    fn runs_no_request_wants_are_cancelled() {
        let cache: TableCache<u32> = TableCache::default();
        let first = cache.begin_request(RequestKind::Editor);
        let old = cache.start(&key("old")).expect("a run");
        let kept = cache.start(&key("kept")).expect("a run");
        assert!(first.owes());
        drop(first);
        let second = cache.begin_request(RequestKind::Editor);
        // The newer request still wants `kept`.
        assert!(matches!(cache.kept(&key("kept")), Kept::Missing));
        second.cancel_unwanted();
        assert!(old.cancel.load(Ordering::Relaxed));
        assert!(!kept.cancel.load(Ordering::Relaxed));
        // What a cancelled run fetched is not kept.
        cache.finish(
            old,
            Some((1, RefreshPolicy::Once, Some(Vec::new()))),
            UNTRACED,
        );
        assert_eq!(cache.kept(&key("old")), Kept::Missing);
        // Waiting for what the request is owed ends when its run finishes.
        let seen = cache.runs_finished();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| second.wait_for_runs(seen, Duration::from_secs(5)));
            std::thread::sleep(Duration::from_millis(20));
            cache.finish(
                kept,
                Some((2, RefreshPolicy::Once, Some(Vec::new()))),
                UNTRACED,
            );
            assert!(waiter.join().expect("joined"));
        });
        assert_eq!(cache.kept(&key("kept")), Kept::Fresh(2));
        assert!(!second.owes());
    }

    #[test]
    fn the_source_used_longest_ago_is_dropped_first() {
        let cache = TableCache::default();
        for i in 0..CAPACITY as u32 {
            fetch(&cache, &key(&i.to_string()), i, RefreshPolicy::Once);
            // The first is looked up at every turn, as a table asked at every keystroke is.
            assert!(matches!(cache.kept(&key("0")), Kept::Fresh(0)));
        }
        fetch(&cache, &key("more"), 0, RefreshPolicy::Once);
        assert_eq!(cache.kept(&key("0")), Kept::Fresh(0));
        assert_eq!(cache.kept(&key("1")), Kept::Missing);
        assert_eq!(cache.entries().len(), CAPACITY);
    }

    #[test]
    fn a_script_request_neither_cancels_nor_is_cancelled_by_the_line_editor() {
        let cache: TableCache<u32> = TableCache::default();
        let cache = &cache;
        let editor = cache.begin_request(RequestKind::Editor);
        let editors = cache.start(&key("editor's")).expect("a run");
        drop(editor);
        // A script's request, on a thread of its own, cancels none of the line editor's runs.
        let scripts = std::thread::scope(|scope| {
            let script = scope.spawn(|| {
                let script = cache.begin_request(RequestKind::Script);
                let run = cache.start(&key("script's")).expect("a run");
                script.cancel_unwanted();
                run
            });
            script.join().expect("joined")
        });
        assert!(!editors.cancel.load(Ordering::Relaxed));
        // Once the script's request ended, nothing waits for what it started.
        cache.begin_request(RequestKind::Editor).cancel_unwanted();
        assert!(editors.cancel.load(Ordering::Relaxed));
        assert!(scripts.cancel.load(Ordering::Relaxed));
        // While a script waits for a run, a newer line editor request leaves it be.
        let waited = std::thread::scope(|scope| {
            let (started, go) = std::sync::mpsc::channel();
            let (done, finish) = std::sync::mpsc::channel::<()>();
            let script = scope.spawn(move || {
                let _script = cache.begin_request(RequestKind::Script);
                let run = cache.start(&key("waited")).expect("a run");
                started.send(()).expect("sent");
                finish.recv().expect("told");
                run
            });
            go.recv().expect("started");
            cache.begin_request(RequestKind::Editor).cancel_unwanted();
            done.send(()).expect("sent");
            script.join().expect("joined")
        });
        assert!(!waited.cancel.load(Ordering::Relaxed));
    }
}
