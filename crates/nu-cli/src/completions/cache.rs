//! What completion remembers between requests, keyed by what was asked.
//!
//! The text typed up to the cursor is not a sound key: the same text completes differently in
//! another directory, and a longer text asks the same question as a shorter one. These caches
//! remember the answer to the expensive questions instead, and every request ranks what they
//! hold again, so narrowing the token, or deleting from it, costs a match and not a scan:
//!
//! * the executables on `PATH`, keyed by the `PATH` directories and their modification times;
//! * the entries of a directory, keyed by its path and modification time;
//! * what a custom completer returned, for a completer that the typed token cannot change (see
//!   [`AnswerKey`]), keyed by the completer and the line before the token.
//!
//! `completions.cache.answers` is the number of custom answers kept, and `0` keeps nothing of
//! the three. A command in `completions.cache.live` has no answer kept. The rows of providers,
//! source closures and the pipelines value completions read are kept apart from these, in the
//! engine state's table cache, as their refresh policies say (see [`super::tables`]).

use super::{
    host::{self, lock},
    trace::{Lookup, Trace},
    usage::{HistoryReader, Mark, UsageIndex},
};
use lru::LruCache;
use nu_protocol::{
    BlockId, Value,
    engine::{EngineState, Stack},
};
use nu_utils::time::Instant;
use reedline::History;
use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

/// Custom completer answers kept when `completions.cache.answers` is not set.
pub(crate) const DEFAULT_CACHE_SIZE: usize = 100;
/// Directories whose entries are kept.
const LISTINGS: usize = 64;
/// How long a custom completer's answer is reused. What it lists, such as the branches of a
/// repository, can change without anything the cache can see changing.
const ANSWER_LIFETIME: Duration = Duration::from_secs(30);
/// A directory last modified less than this before it was read may be modified again within the
/// resolution of the clock without its modification time changing, so it is read again next time.
const SETTLE: Duration = Duration::from_secs(2);

/// Whether `completions.cache.live` names the command whose words are `words`, as its call reads
/// them: by its first words, so that `git` names `git checkout` too. Nothing of a live command is
/// kept.
pub(crate) fn is_live(live: &[String], words: &[impl AsRef<str>]) -> bool {
    let Some((head, rest)) = words.split_first() else {
        return false;
    };
    live.iter().any(|name| {
        let head = head.as_ref().trim_start_matches('^').split_whitespace();
        let mut words = head.chain(rest.iter().map(AsRef::as_ref));
        !name.trim().is_empty() && name.split_whitespace().all(|n| words.next() == Some(n))
    })
}

/// The environment a cached answer was computed against.
///
/// Answers depend on cwd, `PATH`, known declarations, and `$env.config`, which change between
/// prompts while the question does not.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CacheEnv(u64);

impl CacheEnv {
    /// Fingerprint the completion-relevant parts of `engine_state`/`stack`, once per completer.
    pub(crate) fn of(engine_state: &EngineState, stack: &Stack) -> Self {
        let mut hasher = DefaultHasher::new();

        // A replaced command is appended and so changes the count. A hidden one does not, but
        // hiding during a prompt is rare enough to leave to the answer's lifetime.
        engine_state.num_decls().hash(&mut hasher);
        stack
            .get_env_var(engine_state, "PATH")
            .map(|path| path.to_expanded_string(":", &stack.get_config(engine_state)))
            .hash(&mut hasher);

        let cwd = engine_state.cwd(Some(stack)).ok();
        // The cwd mtime, so adding/removing files invalidates stale file completions.
        cwd.as_ref()
            .and_then(|cwd| fs::metadata(cwd).ok()?.modified().ok())
            .hash(&mut hasher);
        cwd.hash(&mut hasher);

        engine_state.config_epoch().hash(&mut hasher);
        // Stack-local config changes do not bump the engine epoch.
        stack.config.is_some().hash(&mut hasher);
        if let Some(config) = &stack.config {
            hash_debug(config, &mut hasher);
        }

        Self(hasher.finish())
    }
}

/// Streams `fmt::Write` chunks straight into a [`Hasher`] with zero heap allocation.
struct HashWriter<'a, H>(&'a mut H);

impl<H: Hasher> std::fmt::Write for HashWriter<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

fn hash_debug<T: std::fmt::Debug, H: Hasher>(value: &T, hasher: &mut H) {
    use std::fmt::Write as _;
    let _ = write!(HashWriter(hasher), "{value:?}");
    hasher.write_u8(0xff);
}

/// An entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    /// Whether it is a directory, or a link to one.
    pub(crate) is_dir: bool,
}

/// The executables a `PATH` holds: every entry of its directories, in `PATH` order. Whether an
/// entry is executable is for the reader to ask the file, which can change without the
/// directory showing it.
#[derive(Debug, Default)]
pub(crate) struct PathEntries {
    dirs: Vec<PathBuf>,
    /// File names, each with the index of its directory in `dirs`.
    names: Vec<(String, usize)>,
}

impl PathEntries {
    /// Each file name and its path.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, PathBuf)> {
        self.names
            .iter()
            .map(|(name, dir)| (name.as_str(), self.dirs[*dir].join(name)))
    }

    /// Reads the directories that can be read.
    pub(crate) fn scan(dirs: &[PathBuf]) -> Self {
        let mut scan = Self::default();
        for dir in dirs {
            let Ok(read) = fs::read_dir(dir) else {
                continue;
            };
            let index = scan.dirs.len();
            scan.dirs.push(dir.clone());
            scan.names.extend(
                read.filter_map(Result::ok)
                    .filter_map(|entry| Some((entry.file_name().into_string().ok()?, index))),
            );
        }
        scan
    }
}

/// When a directory was last modified, as far as the file system says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamp {
    /// There is no such directory, which is as it will stay until it is made: a `PATH` often
    /// names directories that do not exist.
    Absent,
    /// The file system does not say.
    Unknown,
    At(SystemTime),
}

impl Stamp {
    fn of(path: &Path) -> Self {
        match fs::metadata(path) {
            Err(_) => Self::Absent,
            Ok(metadata) => metadata.modified().map_or(Self::Unknown, Self::At),
        }
    }

    /// Whether a directory with this stamp, read at `at`, will show a change to it: it was
    /// modified far enough before the read that a later change is not within the same tick of
    /// the clock and leaves its time as it was.
    fn settled(self, at: SystemTime) -> bool {
        match self {
            Self::Absent => true,
            Self::Unknown => false,
            Self::At(modified) => at.duration_since(modified).is_ok_and(|age| age >= SETTLE),
        }
    }
}

/// What was read of the `PATH` directories, and what they looked like.
struct ScannedPath {
    stamp: Vec<(PathBuf, Stamp)>,
    at: SystemTime,
    entries: Arc<PathEntries>,
}

/// A directory as it was read.
struct Listing {
    stamp: Stamp,
    at: SystemTime,
    entries: Arc<[Entry]>,
}

/// What a custom completer's answer is keyed by.
///
/// Only a completer that takes none of `token`, `place` and `buffer` is cached: it is called with
/// nothing the token could change, so its answer is the same for every token after the same line.
/// What it returned is narrowed against the token afterwards, as an uncached one is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AnswerKey {
    /// The completer's block.
    pub(crate) block: BlockId,
    /// The line before the token being completed.
    pub(crate) before: Arc<str>,
}

/// The custom answers, valid for one environment, each with when it was given.
struct Answers {
    env: Option<CacheEnv>,
    entries: LruCache<AnswerKey, (Instant, Value)>,
    /// How many times the answers were forgotten: an answer to a question asked before is not
    /// kept.
    forgotten: u64,
}

impl Answers {
    /// Forgets the answers of another environment: one stale generation clears in O(1).
    fn live(&mut self, env: CacheEnv) {
        if self.env != Some(env) {
            self.env = Some(env);
            self.forget();
        }
    }

    fn forget(&mut self) {
        self.entries.clear();
        self.forgotten += 1;
    }
}

struct Inner {
    /// Whether anything is kept: `completions.cache.answers = 0` says no.
    enabled: AtomicBool,
    answers: Mutex<Answers>,
    path: Mutex<Option<ScannedPath>>,
    listings: Mutex<LruCache<PathBuf, Listing>>,
    /// What the history said the last time it was read; see [`CompletionCache::usage`].
    usage: Mutex<Option<Arc<UsageIndex>>>,
    /// Whether a thread is reading the history for `usage`.
    reading: AtomicBool,
}

/// Cross-prompt completion cache, shared by the completers that are built for each prompt.
#[derive(Clone)]
pub(crate) struct CompletionCache {
    inner: Arc<Inner>,
}

impl Default for CompletionCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_SIZE)
    }
}

impl CompletionCache {
    /// A cache keeping `size` custom answers; `0` keeps nothing.
    pub(crate) fn new(size: usize) -> Self {
        let capacity = |n: usize| NonZeroUsize::new(n).unwrap_or(NonZeroUsize::MIN);
        Self {
            inner: Arc::new(Inner {
                enabled: AtomicBool::new(size > 0),
                answers: Mutex::new(Answers {
                    env: None,
                    entries: LruCache::new(capacity(size)),
                    forgotten: 0,
                }),
                path: Mutex::new(None),
                listings: Mutex::new(LruCache::new(capacity(LISTINGS))),
                usage: Mutex::new(None),
                reading: AtomicBool::new(false),
            }),
        }
    }

    /// The cache of the session `engine_state` belongs to, which its prompts share.
    pub(crate) fn of_session(engine_state: &EngineState) -> Self {
        Self::clone(&engine_state.completion.shared())
    }

    /// Forget every answer kept, so that each completer is asked again.
    pub(crate) fn forget_answers(&self) {
        lock(&self.inner.answers).forget();
    }

    /// Resize in place; `0` keeps nothing and forgets what was kept. Reapplied each prompt.
    pub(crate) fn set_capacity(&self, size: usize) {
        let inner = &self.inner;
        inner.enabled.store(size > 0, Ordering::Relaxed);
        let mut answers = lock(&inner.answers);
        match NonZeroUsize::new(size) {
            Some(size) => answers.entries.resize(size),
            None => {
                answers.forget();
                answers.env = None;
                *lock(&inner.path) = None;
                lock(&inner.listings).clear();
            }
        }
    }

    fn enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    /// What the history last said about how much the user has used each command, argument and
    /// directory, if it was read.
    pub(crate) fn usage(&self) -> Option<Arc<UsageIndex>> {
        lock(&self.inner.usage).clone()
    }

    /// [`Self::learn_usage`] from `history` itself, here: it is scanned again only when it
    /// stands elsewhere than when it was last read, and an index is kept until one is read.
    pub(crate) fn learn_usage_from(
        &self,
        history: &dyn History,
        is_command: impl Fn(&str) -> bool,
    ) {
        relearn(&self.inner, history, is_command);
    }

    /// Brings [`Self::usage`] up to date with the history that `reader` opens on the shared
    /// background pool: the requests that come first use the index of the prompt before. The
    /// history is scanned again only when it stands elsewhere than when it was last read.
    pub(crate) fn learn_usage(
        &self,
        reader: Option<&HistoryReader>,
        is_command: impl Fn(&str) -> bool + Send + 'static,
    ) {
        let Some(reader) = reader else { return };
        if self.inner.reading.swap(true, Ordering::AcqRel) {
            return;
        }
        struct ReadingGuard(Arc<Inner>);
        impl Drop for ReadingGuard {
            fn drop(&mut self) {
                self.0.reading.store(false, Ordering::Release);
            }
        }
        let (guard, reader) = (ReadingGuard(Arc::clone(&self.inner)), Arc::clone(reader));
        host::spawn_eval(move || {
            let inner = &guard.0;
            if let Some(history) = reader() {
                relearn(inner, history.as_ref(), is_command);
            }
        });
    }
}

/// Reads `history` into the usage index of `inner` where the history stands elsewhere than when
/// the index was read. A history that cannot be read leaves the index as it is.
fn relearn(inner: &Inner, history: &dyn History, is_command: impl Fn(&str) -> bool) {
    let Some(mark) = Mark::of(history) else {
        return;
    };
    let current = lock(&inner.usage)
        .as_ref()
        .map(|usage| usage.mark().clone());
    if current.as_ref() != Some(&mark)
        && let Some(usage) = UsageIndex::scan(history, is_command)
    {
        *lock(&inner.usage) = Some(Arc::new(usage));
    }
}

/// Tell a trace, if there is one, what the cache said to the source being asked.
fn note(trace: Option<&Trace>, lookup: Lookup) {
    if let Some(trace) = trace {
        trace.cached(lookup);
    }
}

/// The cache as one completer sees it: with the fingerprint of the environment it runs in, which
/// decides what of the custom answers it may use.
#[derive(Clone)]
pub(crate) struct CacheView {
    cache: CompletionCache,
    env: CacheEnv,
}

impl CacheView {
    /// `cache`, for requests made in the environment `env`.
    pub(crate) fn new(cache: CompletionCache, env: CacheEnv) -> Self {
        Self { cache, env }
    }

    /// A view that keeps nothing: every question is read again.
    pub(crate) fn disabled() -> Self {
        Self::new(CompletionCache::new(0), CacheEnv::default())
    }

    /// The entries of the `PATH` directories `dirs`, read again when one of them was modified.
    pub(crate) fn path_entries(&self, dirs: &[PathBuf], trace: Option<&Trace>) -> Arc<PathEntries> {
        if !self.cache.enabled() {
            return Arc::new(PathEntries::scan(dirs));
        }
        let stamp: Vec<_> = dirs
            .iter()
            .map(|dir| (dir.clone(), Stamp::of(dir)))
            .collect();
        // Look, then scan outside the lock: a directory walk must not hold up a completion on
        // the editor thread.
        if let Some(scanned) = lock(&self.cache.inner.path).as_ref()
            && scanned.stamp == stamp
            && stamp.iter().all(|(_, s)| s.settled(scanned.at))
        {
            note(trace, Lookup::Hit);
            return Arc::clone(&scanned.entries);
        }
        note(trace, Lookup::Miss);
        let at = SystemTime::now();
        let entries = Arc::new(PathEntries::scan(dirs));
        *lock(&self.cache.inner.path) = Some(ScannedPath {
            stamp,
            at,
            entries: Arc::clone(&entries),
        });
        entries
    }

    /// The entries of the directory `dir`, read again when it was modified. `None` when it
    /// cannot be read.
    pub(crate) fn listing(&self, dir: &Path, trace: Option<&Trace>) -> Option<Arc<[Entry]>> {
        let read = || -> Option<Arc<[Entry]>> {
            Some(
                fs::read_dir(dir)
                    .ok()?
                    .filter_map(Result::ok)
                    .map(|entry| Entry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        // `file_type` comes with the directory entry; only a symlink needs the
                        // extra look, as a link to a directory is one for completion.
                        is_dir: entry.file_type().is_ok_and(|ft| {
                            if ft.is_symlink() {
                                entry.path().is_dir()
                            } else {
                                ft.is_dir()
                            }
                        }),
                    })
                    .collect(),
            )
        };
        if !self.cache.enabled() {
            return read();
        }
        let stamp = Stamp::of(dir);
        if let Some(listing) = lock(&self.cache.inner.listings).get(dir)
            && listing.stamp == stamp
            && stamp.settled(listing.at)
        {
            note(trace, Lookup::Hit);
            return Some(Arc::clone(&listing.entries));
        }
        note(trace, Lookup::Miss);
        let at = SystemTime::now();
        let entries = read()?;
        let item = Listing {
            stamp,
            at,
            entries: Arc::clone(&entries),
        };
        lock(&self.cache.inner.listings).put(dir.to_path_buf(), item);
        Some(entries)
    }

    /// The answer kept for `key`, or what keeps the one that is found for it.
    pub(crate) fn answer(
        &self,
        key: AnswerKey,
        trace: Option<&Trace>,
    ) -> Result<Value, Unanswered> {
        let mut answers = lock(&self.cache.inner.answers);
        if self.cache.enabled() {
            answers.live(self.env);
            let fresh =
                (answers.entries.get(&key)).filter(|(at, _)| at.elapsed() < ANSWER_LIFETIME);
            note(trace, fresh.map_or(Lookup::Miss, |_| Lookup::Hit));
            if let Some((_, value)) = fresh {
                return Ok(value.clone());
            }
        }
        Err(Unanswered {
            view: self.clone(),
            key,
            forgotten: answers.forgotten,
        })
    }
}

/// A question the cache had no answer to, for the answer that is found to be kept by.
pub(crate) struct Unanswered {
    view: CacheView,
    key: AnswerKey,
    forgotten: u64,
}

impl Unanswered {
    /// Keep `value` as the answer, unless the answers were forgotten since the question was
    /// asked: it may be of what was forgotten.
    pub(crate) fn remember(self, value: Value) {
        let cache = &self.view.cache;
        let mut answers = lock(&cache.inner.answers);
        answers.live(self.view.env);
        if cache.enabled() && answers.forgotten == self.forgotten {
            answers.entries.put(self.key, (Instant::now(), value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reedline::{FileBackedHistory, History, HistoryItem};

    fn view(size: usize) -> CacheView {
        CacheView::new(CompletionCache::new(size), CacheEnv::default())
    }

    fn touch(dir: &Path, time: SystemTime) {
        // Windows opens a directory only with the flags `filetime` passes.
        filetime::set_file_mtime(dir, filetime::FileTime::from_system_time(time))
            .expect("set mtime");
    }

    fn history(lines: &[&str]) -> FileBackedHistory {
        let mut history = FileBackedHistory::default();
        for line in lines {
            history
                .save(HistoryItem::from_command_line(*line))
                .expect("saves");
        }
        history
    }

    /// A directory is read again once it changed, and each time while it was modified too short
    /// a time before it was read for a change to show, or where nothing is kept.
    #[test]
    fn a_directory_is_read_again_once_it_changed() {
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        for (kept, first, then, read_again) in [
            (10, Some(hour_ago), Some(hour_ago), false),
            (10, Some(hour_ago), Some(hour_ago + SETTLE), true),
            (10, None, None, true),
            (0, Some(hour_ago), Some(hour_ago), true),
        ] {
            let (view, dir) = (view(kept), tempfile::tempdir().expect("tempdir"));
            let dirs = [dir.path().to_path_buf(), dir.path().join("missing")];
            let read = |file: &str, modified: Option<SystemTime>| {
                fs::write(dir.path().join(file), "").expect("a file");
                if let Some(time) = modified {
                    touch(dir.path(), time);
                }
                let listed = view.listing(&dirs[0], None).expect("a directory");
                let programs = view.path_entries(&dirs, None);
                (listed.len(), programs.iter().count())
            };
            assert_eq!(read("one", first), (1, 1));
            let found = if read_again { (2, 2) } else { (1, 1) };
            assert_eq!(read("two", then), found, "{kept} {first:?} {then:?}");
            assert!(view.listing(&dirs[1], None).is_none());
        }
    }

    /// As many answers are kept as there is room for, those of one environment at a time.
    #[test]
    fn answers_are_kept_for_one_environment() {
        let cache = CompletionCache::new(2);
        let [here, elsewhere] = [0, 1].map(|env| CacheView::new(cache.clone(), CacheEnv(env)));
        let key = |before: &str| AnswerKey {
            block: BlockId::new(1),
            before: Arc::from(before),
        };
        let kept = |view: &CacheView| ["a", "b", "c"].map(|k| view.answer(key(k), None).is_ok());
        for k in ["a", "b", "c"] {
            if let Err(unanswered) = here.answer(key(k), None) {
                unanswered.remember(Value::test_int(1));
            }
        }
        assert_eq!(kept(&here), [false, true, true]);
        assert_eq!(kept(&elsewhere), [false; 3]);
        assert_eq!(kept(&here), [false; 3]);
    }

    /// The history is read again when it stands elsewhere, by a thread or here.
    #[test]
    fn a_history_is_read_again_once_it_moved_on() {
        let cache = CompletionCache::new(10);
        let reader: HistoryReader =
            Arc::new(|| Some(Box::new(history(&["ls", "cd", "ls"])) as Box<dyn History>));
        cache.learn_usage(Some(&reader), |_| false);
        let landed = (0..500).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            cache.usage()
        });
        assert_eq!(landed.map(|u| u.mark().len), Some(3));
        cache.learn_usage_from(&history(&["ls", "cd", "ls", "pwd"]), |_| false);
        assert_eq!(cache.usage().map(|u| u.mark().len), Some(4));
        // A history that keeps four lines drops the oldest as it takes a new one: the count is
        // as it was, and the newest line says the history moved on.
        cache.learn_usage_from(&history(&["cd", "ls", "pwd", "du"]), |_| false);
        let newest = cache.usage().and_then(|u| u.mark().newest.clone());
        assert_eq!(newest.map(|(_, line)| line).as_deref(), Some("du"));
    }

    /// An answer found for a question asked before the answers were forgotten is not kept: it
    /// may be of what was forgotten.
    #[test]
    fn an_answer_to_a_question_before_the_answers_were_forgotten_is_not_kept() {
        let cache = CompletionCache::new(2);
        let here = CacheView::new(cache.clone(), CacheEnv(0));
        let key = AnswerKey {
            block: BlockId::new(1),
            before: Arc::from("x"),
        };
        let asked = || here.answer(key.clone(), None);
        let Err(before) = asked() else {
            panic!("nothing is kept yet")
        };
        cache.forget_answers();
        let Err(after) = asked() else {
            panic!("nothing is kept yet")
        };
        before.remember(Value::test_int(1));
        assert!(asked().is_err());
        after.remember(Value::test_int(2));
        assert_eq!(asked().ok(), Some(Value::test_int(2)));
    }
}
