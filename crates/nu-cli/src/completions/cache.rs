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
//!   [`AnswerKey`]), keyed by the completer and the line before the token;
//! * what a source closure of a delegated line listed (see [`SourceKey`]), keyed by the closure
//!   and what it was asked.
//!
//! `completions.cache.answers` is the number of custom answers kept, and `0` keeps nothing of
//! the four. A command in `completions.cache.live` has no answer kept. The rows of the providers externs name and of the pipelines value
//! completions read are kept apart from these, in the engine state's table cache, as their
//! refresh policies say (see [`super::tables`]).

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
    collections::{HashMap, hash_map::DefaultHasher},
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

/// Whether `completions.cache.live` names the command of the call that `line` ends in: by its
/// first words, so that `git` names `git checkout` too. Nothing of a live command is kept.
pub(crate) fn is_live(live: &[String], line: &str) -> bool {
    // The words of the call, after whatever the line ran before it.
    let call = line
        .rsplit(['|', ';', '(', '{', '\n'])
        .next()
        .unwrap_or_default();
    live.iter().any(|name| {
        let mut words = call.split_whitespace().map(|w| w.trim_start_matches('^'));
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
            hash_config(config, &mut hasher);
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

fn hash_map_commutative<'a, K, V, H, FK, FV>(
    map: &'a HashMap<K, V>,
    hasher: &mut H,
    mut hash_key: FK,
    mut hash_val: FV,
) where
    H: Hasher,
    FK: FnMut(&'a K, &mut DefaultHasher),
    FV: FnMut(&'a V, &mut DefaultHasher),
{
    map.len().hash(hasher);
    let (mut sum, mut xor) = (0u64, 0u64);
    for (k, v) in map {
        let mut entry = DefaultHasher::new();
        hash_key(k, &mut entry);
        hash_val(v, &mut entry);
        let h = entry.finish();
        sum = sum.wrapping_add(h);
        xor ^= h;
    }
    sum.hash(hasher);
    xor.hash(hasher);
}

/// Exhaustive zero-allocation hash of [`nu_protocol::Config`], hashing all 8 `HashMap` fields
/// commutatively via `(len, sum, xor)` and all 4 `Closure` sites via [`Hash`].
fn hash_config<H: Hasher>(config: &nu_protocol::Config, hasher: &mut H) {
    macro_rules! feed {
        (hash: $($v:expr),+ $(,)?) => { $( $v.hash(hasher); )+ };
        (dbg: $($v:expr),+ $(,)?) => { $( hash_debug($v, hasher); )+ };
        (map: $($m:expr),+ $(,)?) => {
            $( hash_map_commutative($m, hasher, Hash::hash, Hash::hash); )+
        };
    }

    let nu_protocol::Config {
        filesize,
        table,
        ls,
        clip,
        color_config,
        footer_mode,
        float_precision,
        recursion_limit,
        use_ansi_coloring,
        completions,
        edit_mode,
        show_hints,
        hinter,
        status_line,
        history,
        keybindings,
        abbreviations,
        menus,
        hooks,
        rm,
        shell_integration,
        buffer_editor,
        show_banner,
        bracketed_paste,
        auto_pairs,
        explore,
        tui,
        cursor_shape,
        datetime_format,
        error_style,
        error_lines,
        display_errors,
        use_kitty_protocol,
        highlight_resolved_externals,
        auto_cd_implicit,
        duration_max_unit,
        max_last_result_size,
        plugins,
        plugin_gc,
        prompt,
    } = config;
    let nu_protocol::CompletionConfig {
        sort,
        case_sensitive,
        quick,
        partial,
        persistent_menus,
        algorithm,
        external,
        use_ls_colors,
        cache,
        modules,
        previewers,
        opening,
        examples,
    } = completions;
    let nu_protocol::ExternalCompleterConfig {
        enable,
        max_results,
        completer,
    } = external;
    let nu_protocol::HinterConfig {
        closure: hinter_closure,
    } = hinter;
    let nu_protocol::Hooks {
        pre_prompt,
        pre_execution,
        env_change,
        display_output,
        command_not_found,
    } = hooks;
    let nu_protocol::PluginGcConfigs {
        default: gc_default,
        plugins: gc_plugins,
    } = plugin_gc;
    let nu_protocol::PromptConfig {
        left,
        right,
        indicator,
        vi_insert,
        vi_normal,
        vi_visual,
        multiline,
        render_right_on_last_line,
        transient,
    } = prompt;

    feed!(dbg:
        filesize, table, ls, clip, footer_mode, use_ansi_coloring, sort, algorithm, examples,
        edit_mode, status_line, history, rm, shell_integration, show_banner, auto_pairs,
        cursor_shape, datetime_format, error_style, display_errors, duration_max_unit,
    );
    feed!(hash:
        float_precision, recursion_limit, case_sensitive, quick, partial, persistent_menus,
        enable, max_results, completer, use_ls_colors, cache, modules, opening, show_hints,
        hinter_closure, pre_prompt, pre_execution, display_output, command_not_found,
        buffer_editor, bracketed_paste, error_lines, use_kitty_protocol,
        highlight_resolved_externals, auto_cd_implicit, max_last_result_size.get(),
        gc_default.enabled, gc_default.stop_after,
        left, right, indicator, vi_insert, vi_normal, vi_visual, multiline,
        render_right_on_last_line, transient.left, transient.right, transient.indicator,
        transient.vi_insert, transient.vi_normal, transient.vi_visual, transient.multiline,
    );
    // 7 of the 8 HashMaps hash keys and values directly; plugin_gc.plugins hashes its fields below.
    feed!(map: color_config, previewers, abbreviations, env_change, explore, tui, plugins);
    hash_map_commutative(gc_plugins, hasher, Hash::hash, |cfg, h| {
        cfg.enabled.hash(h);
        cfg.stop_after.hash(h);
    });

    keybindings.len().hash(hasher);
    for nu_protocol::ParsedKeybinding {
        name,
        modifier,
        keycode,
        event,
        mode,
    } in keybindings
    {
        feed!(hash: name, modifier, keycode, event, mode);
    }
    menus.len().hash(hasher);
    for nu_protocol::ParsedMenu {
        name,
        marker,
        only_buffer_difference,
        input_mode,
        output_mode,
        style,
        r#type,
        source,
    } in menus
    {
        feed!(hash:
            name, marker, only_buffer_difference, input_mode, output_mode, style, r#type, source,
        );
    }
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

/// A value kept in an LRU with the instant it was stored.
struct TimedEntry<T> {
    value: T,
    at: Instant,
}

/// The custom answers, valid for one environment.
struct Answers {
    env: Option<CacheEnv>,
    entries: LruCache<AnswerKey, TimedEntry<Value>>,
}

impl Answers {
    /// Forgets the answers of another environment: one stale generation clears in O(1).
    fn live(&mut self, env: CacheEnv) {
        if self.env != Some(env) {
            self.env = Some(env);
            self.entries.clear();
        }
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
        lock(&self.inner.answers).entries.clear();
    }

    /// Resize in place; `0` keeps nothing and forgets what was kept. Reapplied each prompt.
    pub(crate) fn set_capacity(&self, size: usize) {
        let inner = &self.inner;
        inner.enabled.store(size > 0, Ordering::Relaxed);
        let mut answers = lock(&inner.answers);
        match NonZeroUsize::new(size) {
            Some(size) => answers.entries.resize(size),
            None => {
                answers.entries.clear();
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

fn get_timed<K: Hash + Eq, T: Clone>(
    entries: &mut LruCache<K, TimedEntry<T>>,
    key: &K,
    trace: Option<&Trace>,
    ttl: impl FnOnce(&T) -> Duration,
) -> Option<T> {
    let fresh = entries
        .get(key)
        .filter(|entry| entry.at.elapsed() < ttl(&entry.value))
        .map(|entry| entry.value.clone());
    if fresh.is_none() {
        entries.pop(key);
    }
    note(
        trace,
        if fresh.is_some() {
            Lookup::Hit
        } else {
            Lookup::Miss
        },
    );
    fresh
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

    pub(crate) fn answer(&self, key: &AnswerKey, trace: Option<&Trace>) -> Option<Value> {
        if !self.cache.enabled() {
            return None;
        }
        let mut answers = lock(&self.cache.inner.answers);
        answers.live(self.env);
        get_timed(&mut answers.entries, key, trace, |_| ANSWER_LIFETIME)
    }

    /// Keeps `value` as the answer for `key` in this environment.
    pub(crate) fn remember(&self, key: AnswerKey, value: Value) {
        if self.cache.enabled() {
            let mut answers = lock(&self.cache.inner.answers);
            answers.live(self.env);
            answers.entries.put(
                key,
                TimedEntry {
                    value,
                    at: Instant::now(),
                },
            );
        }
    }

    /// How many custom answers are kept for this environment, for tests.
    #[cfg(test)]
    pub(crate) fn answers_kept(&self) -> usize {
        let mut answers = lock(&self.cache.inner.answers);
        answers.live(self.env);
        answers.entries.len()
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

    fn names(entries: &[Entry]) -> Vec<&str> {
        let mut names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        names.sort_unstable();
        names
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

    #[test]
    fn directory_listings_path_scans_and_disabled_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        fs::write(dir.path().join("one"), "").unwrap();
        touch(dir.path(), hour_ago);
        let cached = view(10);

        let first = cached.listing(dir.path(), None).expect("listing");
        assert_eq!(names(&first), ["one"]);
        fs::write(dir.path().join("two"), "").unwrap();
        touch(dir.path(), hour_ago);
        assert!(Arc::ptr_eq(
            &first,
            &cached.listing(dir.path(), None).unwrap()
        ));
        touch(dir.path(), hour_ago + Duration::from_secs(60));
        assert_eq!(
            names(&cached.listing(dir.path(), None).unwrap()),
            ["one", "two"]
        );

        let fresh_dir = tempfile::tempdir().unwrap();
        fs::write(fresh_dir.path().join("one"), "").unwrap();
        assert_eq!(
            names(&cached.listing(fresh_dir.path(), None).unwrap()),
            ["one"]
        );
        fs::write(fresh_dir.path().join("two"), "").unwrap();
        assert_eq!(
            names(&cached.listing(fresh_dir.path(), None).unwrap()),
            ["one", "two"]
        );
        assert!(
            cached
                .listing(&fresh_dir.path().join("missing"), None)
                .is_none()
        );

        let off_dir = tempfile::tempdir().unwrap();
        touch(off_dir.path(), hour_ago);
        let off = CacheView::disabled();
        let off_first = off.listing(off_dir.path(), None).unwrap();
        assert!(!Arc::ptr_eq(
            &off_first,
            &off.listing(off_dir.path(), None).unwrap()
        ));
        let key = AnswerKey {
            block: BlockId::new(1),
            before: Arc::from(""),
        };
        off.remember(key.clone(), Value::test_int(1));
        assert_eq!(off.answer(&key, None), None);

        let bin = tempfile::tempdir().unwrap();
        fs::write(bin.path().join("tool"), "").unwrap();
        touch(bin.path(), hour_ago);
        let dirs = vec![bin.path().to_path_buf(), PathBuf::from("/does/not/exist")];
        let p_first = cached.path_entries(&dirs, None);
        assert_eq!(
            p_first.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            ["tool"]
        );
        assert!(Arc::ptr_eq(&p_first, &cached.path_entries(&dirs, None)));

        fs::write(bin.path().join("other"), "").unwrap();
        touch(bin.path(), hour_ago + Duration::from_secs(60));
        let mut again: Vec<_> = cached
            .path_entries(&dirs, None)
            .iter()
            .map(|(n, p)| (n.to_owned(), p))
            .collect();
        again.sort();
        assert_eq!(
            again,
            [
                ("other".into(), bin.path().join("other")),
                ("tool".into(), bin.path().join("tool"))
            ],
        );
        assert!(!Arc::ptr_eq(
            &p_first,
            &cached.path_entries(&dirs[..1], None)
        ));
    }

    #[test]
    fn answers_sources_history_thread_and_config_hash() {
        let cache = CompletionCache::new(2);
        let here = CacheView::new(cache.clone(), CacheEnv::default());
        let akey = |before: &str| AnswerKey {
            block: BlockId::new(1),
            before: Arc::from(before),
        };
        here.remember(akey("a"), Value::test_int(1));
        here.remember(akey("b"), Value::test_int(2));
        assert_eq!(here.answer(&akey("a"), None), Some(Value::test_int(1)));
        here.remember(akey("c"), Value::test_int(3));
        assert_eq!(here.answer(&akey("b"), None), None);
        assert_eq!(here.answer(&akey("c"), None), Some(Value::test_int(3)));
        let elsewhere = CacheView::new(cache, CacheEnv(1));
        assert_eq!(elsewhere.answer(&akey("a"), None), None);
        assert_eq!(here.answer(&akey("c"), None), None);

        let hcache = CompletionCache::new(10);
        let reader: HistoryReader =
            Arc::new(|| Some(Box::new(history(&["ls", "cd", "ls"])) as Box<dyn History>));
        assert!(hcache.usage().is_none());
        hcache.learn_usage(Some(&reader), |_| false);
        let landed = (0..500).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            hcache.usage()
        });
        assert_eq!(landed.map(|u| u.mark().len), Some(3));
        hcache.learn_usage_from(&history(&["ls", "cd", "ls", "pwd"]), |_| false);
        assert_eq!(hcache.usage().map(|u| u.mark().len), Some(4));
        // A history that keeps four lines drops the oldest as it takes a new one: the count is
        // as it was, and the newest line says the history moved on.
        hcache.learn_usage_from(&history(&["cd", "ls", "pwd", "du"]), |_| false);
        let newest = hcache.usage().and_then(|u| u.mark().newest.clone());
        assert_eq!(newest.map(|(_, line)| line).as_deref(), Some("du"));

        let digest = |cfg: &nu_protocol::Config| {
            let mut h = DefaultHasher::new();
            hash_config(cfg, &mut h);
            h.finish()
        };
        let (mut a, mut b) = (
            nu_protocol::Config::default(),
            nu_protocol::Config::default(),
        );
        a.abbreviations
            .extend([("g".into(), "git".into()), ("ll".into(), "ls -l".into())]);
        b.abbreviations
            .extend([("ll".into(), "ls -l".into()), ("g".into(), "git".into())]);
        assert_eq!(digest(&a), digest(&b));
        b.completions.case_sensitive = !a.completions.case_sensitive;
        assert_ne!(digest(&a), digest(&b));
    }
}
