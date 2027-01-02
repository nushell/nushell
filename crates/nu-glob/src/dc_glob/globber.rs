use super::DcPattern;
use super::compiler::{Instruction, Program};
use super::matcher::{
    Continuations, MatchResult, continuation_positions, is_hidden, path_matches, path_matches_from,
};
use crate::Pattern;
use crate::ancestors::{LazyAncestors, WalkAncestors};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};

use anyhow::anyhow;
use rayon::{ThreadPool, ThreadPoolBuilder};

// Stop reading ahead once this many entries wait for the iterator, which bounds the memory a
// slow consumer costs. Unit tests use a tiny limit, so their walks pause and resume.
const READ_AHEAD: usize = if cfg!(test) { 4 } else { 32 * 1024 };

#[derive(Debug, Clone)]
pub(crate) enum RecursiveFastPath {
    Suffix(Box<[u8]>),
    BasenamePattern(Box<[BasenameToken]>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BasenameToken {
    Literal(Box<[u8]>),
    Wildcard,
    AnyCharacter,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TraversalOptions {
    pub max_depth: Option<usize>,
    pub follow_symlinks: bool,
}

/// An interrupt flag that can be set to stop an in-progress glob traversal.
///
/// When the flag is set to `true` the readers stop and the iterator ends, without an error. A
/// caller that needs every match has to check the flag after the last one.
#[derive(Debug, Clone, Default)]
pub struct InterruptFlag(pub Option<Arc<AtomicBool>>);

impl InterruptFlag {
    /// Return `true` if the interrupt has been signalled.
    #[inline]
    pub fn is_set(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
}

/// Walk the tree and return its matches in sorted order: each directory's entries by name, and
/// each directory followed by what is below it, as nu-glob returns them.
///
/// Directories are read ahead in parallel, but the iterator takes the listings in order. A
/// directory nobody has started on when the iterator gets to it is read right there, so the
/// iterator never waits for work that is still queued.
pub fn glob_with_options(
    relative_to: impl Into<PathBuf>,
    program: Arc<Program>,
    options: TraversalOptions,
    exclude_patterns: Vec<DcPattern>,
    interrupt: InterruptFlag,
    fast_path: Option<RecursiveFastPath>,
) -> impl Iterator<Item = anyhow::Result<PathBuf>> + Send {
    let base_dir = relative_to.into();
    let traversal_base = program
        .absolute_prefix
        .clone()
        .unwrap_or_else(|| base_dir.clone());
    let (current_dir, literal_pattern, left_to_matcher) =
        traversal_start_dir(&program, &traversal_base);
    // The walk starts `left_to_matcher` levels higher than it would without `-i`,
    // so the depth budget grows by the same amount to keep `--depth` counting
    // from the same place.
    let options = TraversalOptions {
        max_depth: options.max_depth.map(|max| max + left_to_matcher),
        ..options
    };
    // A relative pattern still matches against the original base directory,
    // even when traversal starts at a deeper literal prefix.
    let match_relative_to = if program.absolute_prefix.is_some() {
        PathBuf::new()
    } else {
        base_dir
    };
    let has_parent = program.instructions.contains(&Instruction::ParentDir);
    let looks_up_names = looks_up_names(&program);

    // A brace group can mix absolute and relative patterns. Choose the
    // candidate for each alternative once, before walking the tree.
    let has_excludes = !exclude_patterns.is_empty();
    let (absolute_excludes, relative_excludes): (Vec<_>, Vec<_>) = exclude_patterns
        .into_iter()
        .flat_map(|exclude| {
            let options = exclude.options;
            exclude
                .choices
                .into_iter()
                .map(move |choice| (choice, options))
        })
        .partition(|(choice, _)| Path::new(choice.as_str()).is_absolute());
    let walk = Arc::new(Walk {
        interrupt,
        match_relative_to,
        options,
        absolute_excludes,
        relative_excludes,
        has_excludes,
        has_parent,
        looks_up_names,
        literal_prefix_depth: left_to_matcher,
        program,
        // It compares only file names, so the walk has to start below the literal prefix.
        fast_path: fast_path.filter(|_| left_to_matcher == 0),
        unread: Mutex::default(),
        readers: AtomicUsize::new(0),
        waiting: AtomicUsize::new(0),
        dropped: AtomicBool::new(false),
    });

    // A literal pattern names the start path itself. A wildcard pattern, a trailing `**`
    // included, never matches the walk root.
    let (levels, next_dir) = if literal_pattern {
        let found = literal_match(&current_dir, &walk).map(|found| Entry {
            name: OsString::new(),
            found: Some(found),
            below: None,
        });
        (vec![Vec::from_iter(found).into_iter()], None)
    } else {
        let unread = Unread {
            depth: 0,
            ancestors: WalkAncestors::Untracked,
            symlink_target: None,
            resume: None,
        };
        let root = Directory::new(current_dir, unread);
        (Vec::new(), Some(Arc::new(root)))
    };
    Matches {
        walk,
        levels,
        next_dir,
    }
}

/// The matches of a walk, in order.
struct Matches {
    walk: Arc<Walk>,
    /// What is left of the listing of each directory from the walk root down to the current one.
    levels: Vec<std::vec::IntoIter<Entry>>,
    /// The directory to go through before the rest of `levels`.
    next_dir: Option<Arc<Directory>>,
}

impl Iterator for Matches {
    type Item = anyhow::Result<PathBuf>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.walk.interrupt.is_set() {
                return None;
            }
            if let Some(directory) = self.next_dir.take() {
                self.levels.push(directory.take(&self.walk).into_iter());
            }
            let Some(entry) = self.levels.last_mut()?.next() else {
                self.levels.pop();
                continue;
            };
            self.next_dir = entry.below;
            if entry.found.is_some() {
                return entry.found;
            }
        }
    }
}

impl Drop for Matches {
    fn drop(&mut self) {
        self.walk.dropped.store(true, Ordering::Relaxed);
    }
}

/// A directory entry that matches, leads to matches, or both.
struct Entry {
    /// What a listing is sorted by. Empty for `..` and for errors, which go first.
    name: OsString,
    found: Option<anyhow::Result<PathBuf>>,
    below: Option<Arc<Directory>>,
}

/// A directory of the walk. Whoever gets to it first reads it, a reader or the iterator.
struct Directory {
    path: PathBuf,
    state: Mutex<DirectoryState>,
    listed: Condvar,
}

enum DirectoryState {
    Unread(Unread),
    Reading,
    Listed(Vec<Entry>),
}

/// What [`Walk::list`] needs to read a directory, besides its path.
struct Unread {
    depth: usize,
    ancestors: WalkAncestors,
    symlink_target: Option<fs::Metadata>,
    resume: Option<Arc<WalkResume>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `err` says that nothing is at a path. A walk takes that as no match.
fn is_missing(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// The directories in `entries`, the first one last.
fn directories_below(entries: &[Entry]) -> Vec<Arc<Directory>> {
    let below = entries.iter().rev().filter_map(|entry| entry.below.clone());
    below.collect()
}

impl Directory {
    fn new(path: PathBuf, unread: Unread) -> Self {
        Directory {
            path,
            state: Mutex::new(DirectoryState::Unread(unread)),
            listed: Condvar::new(),
        }
    }

    /// Read the directory ahead of the iterator, unless someone else got to it first. Returns the
    /// directories to read next.
    fn read_ahead(&self, walk: &Walk) -> Vec<Arc<Directory>> {
        let mut state = lock(&self.state);
        let unread = match std::mem::replace(&mut *state, DirectoryState::Reading) {
            DirectoryState::Unread(unread) => unread,
            other => {
                *state = other;
                return Vec::new();
            }
        };
        drop(state);
        let entries = walk.list(&self.path, unread);
        let below = directories_below(&entries);
        walk.waiting.fetch_add(entries.len(), Ordering::Relaxed);
        *lock(&self.state) = DirectoryState::Listed(entries);
        self.listed.notify_one();
        below
    }

    /// Take the listing for the iterator. Waits only for a reader that is already reading it.
    fn take(&self, walk: &Arc<Walk>) -> Vec<Entry> {
        let mut state = lock(&self.state);
        loop {
            match std::mem::replace(&mut *state, DirectoryState::Reading) {
                DirectoryState::Unread(unread) => {
                    drop(state);
                    let entries = walk.list(&self.path, unread);
                    let below = directories_below(&entries);
                    // Most globs end here, without starting the threads of the pool.
                    if !below.is_empty() {
                        walk.share(below);
                    }
                    return entries;
                }
                DirectoryState::Listed(mut entries) => {
                    drop(state);
                    walk.waiting.fetch_sub(entries.len(), Ordering::Relaxed);
                    walk.start_readers();
                    // Whoever takes the matches may have removed the directory since it was read,
                    // as in `glob **/target | each {|dir| rm -r $dir }`. The directories below
                    // are still gone through, so that what was read there is taken off `waiting`.
                    if entries.iter().any(|entry| entry.found.is_some())
                        && fs::metadata(&self.path).is_err_and(|err| is_missing(&err))
                    {
                        entries.retain_mut(|entry| {
                            entry.found = None;
                            entry.below.is_some()
                        });
                    }
                    return entries;
                }
                DirectoryState::Reading => {
                    state = self
                        .listed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }
}

/// Return the traversal-start path of a literal pattern, which names it, if it exists.
///
/// Walk depth for this candidate is 0 (the walk root). Uses the same exclude
/// and `max_depth` gates as [`Walk::candidate`].
fn literal_match(current_dir: &Path, walk: &Walk) -> Option<anyhow::Result<PathBuf>> {
    let program = &walk.program;
    let match_path = if program.absolute_prefix.is_some() {
        current_dir.to_path_buf()
    } else {
        current_dir
            .strip_prefix(&walk.match_relative_to)
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    };
    let output_path = if program.absolute_prefix.is_some() {
        current_dir.to_path_buf()
    } else {
        match_path.clone()
    };

    // A literal pattern has no `**`, so the matcher never asks whether the path is a directory.
    let result = path_matches(&match_path, false, program);
    if !result.valid_as_complete_match {
        return None;
    }

    if walk.is_excluded(current_dir, &match_path) {
        return None;
    }

    // Walk depth for the start directory is 0. `max_depth` is `Option<usize>`,
    // so depth 0 is always within range (same as `candidate_depth <= max` with 0).

    // Literal paths may name files or symlinks, unless a trailing separator asks for a
    // directory, which a symlink can lead to.
    let metadata = if program.dirs_only {
        fs::metadata(current_dir)
    } else {
        fs::symlink_metadata(current_dir)
    };
    match metadata {
        Ok(metadata) if program.dirs_only && !metadata.is_dir() => None,
        Ok(_) => Some(Ok(output_path)),
        // Missing literal paths are ordinary non-matches. Other failures
        // must still reach callers.
        Err(err) if is_missing(&err) => None,
        Err(err) => Some(Err(anyhow!("{}: {}", current_dir.display(), err))),
    }
}

/// Compute the directory the traversal starts from, and whether the pattern
/// names that path literally.
///
/// A literal pattern can be answered by looking at the path itself instead of
/// walking a directory tree, but only when the whole pattern was consumed as
/// literal path components. Deriving both answers from the same walk keeps
/// them from drifting apart.
///
/// With case-insensitive matching the pattern may spell a path component
/// differently than the filesystem does, so the literal prefix is left to the
/// matcher, which compares path components without regard to case. Not so with
/// `names_as_typed`, where the filesystem ignores case itself.
fn traversal_start_dir(program: &Program, base: &Path) -> (PathBuf, bool, usize) {
    let mut out = base.to_path_buf();
    let mut i = 0;
    while i < program.instructions.len() {
        match &program.instructions[i] {
            // Already represented in `base`
            Instruction::RootDir | Instruction::Prefix(_) => {
                i += 1;
            }
            Instruction::Separator => {
                i += 1;
            }
            // Collect literal path components until the first pattern component.
            Instruction::LiteralString(bytes) => {
                // If this LiteralString is part of a pattern component (contains
                // dynamic instructions before the next Separator or end), stop
                // here rather than including it in the traversal start directory.
                if !component_is_purely_literal(&program.instructions, i) {
                    break;
                }
                let component = String::from_utf8_lossy(bytes);
                if component.is_empty() {
                    break;
                }
                if program.finds_names_by_listing() && !parent_follows(&program.instructions, i) {
                    // The pattern may spell this component differently than the
                    // filesystem does, so the directory to walk from is not
                    // known here. Leave the component to the matcher, which
                    // compares path components without regard to case.
                    return (out, false, literal_components_from(program, i));
                }
                // A `..` after this component has to be resolved by the
                // filesystem, so the component cannot be left to the matcher
                // either: the traversal start directory has to carry the `..`
                // for the walk to reach the parent. Under case-insensitive
                // matching the pattern may spell the component differently
                // from the directory entry, so push the real spelling instead:
                // a wrongly-cased `<out>/..` does not exist on a case-sensitive
                // filesystem and the walk would find nothing.
                if program.finds_names_by_listing() {
                    match case_insensitive_component(&out, &component) {
                        Some(name) => out.push(name),
                        None => out.push(component.as_ref()),
                    }
                } else {
                    out.push(component.as_ref());
                }
                i += 1;
            }
            Instruction::CurDir => {
                i += 1;
            }
            Instruction::ParentDir => {
                // Keep the lexical component so paths stripped relative to
                // the original base still match `../` in the program. This
                // also lets the filesystem resolve parents through symlinks.
                out.push("..");
                i += 1;
            }
            // The pattern was consumed entirely as literal path components.
            Instruction::Complete => {
                return (out, program.instructions.len() > 1, 0);
            }
            // A dynamic instruction: the pattern has to be matched by walking.
            _ => break,
        }
    }

    (out, false, 0)
}

/// Whether a `..` component follows the literal at `start` within the
/// consecutive literal prefix (before the first pattern component).
///
/// A `..` after a literal component has to be resolved by the filesystem, so
/// the literal cannot be left to the matcher: the traversal start directory
/// has to carry the `..` for the walk to reach the parent. A `..` after a
/// wildcard component is reached by the walk instead, so it does not force the
/// literals of the prefix into the start directory.
fn parent_follows(instructions: &[Instruction], start: usize) -> bool {
    for instruction in &instructions[start..] {
        match instruction {
            Instruction::ParentDir => return true,
            // The first dynamic instruction ends the consecutive literal
            // prefix; anything after it belongs to the walk.
            Instruction::AnyCharacter
            | Instruction::AnyString
            | Instruction::Characters { .. }
            | Instruction::Alternative(_)
            | Instruction::Jump(_)
            | Instruction::ComponentBoundary
            | Instruction::ComponentEnd
            | Instruction::NotHiddenDir
            | Instruction::Complete => return false,
            Instruction::LiteralString(_)
            | Instruction::Separator
            | Instruction::CurDir
            | Instruction::RootDir
            | Instruction::Prefix(_) => {}
        }
    }
    false
}

/// Return the real spelling of `component` among the entries of `dir` when it
/// differs by ASCII case at most. An exact match wins before any folded entry,
/// including a symlink, so an exact valid path and the filesystem's own `..`
/// resolution through a symlink are preserved. For an ambiguous folded pair,
/// prefer a directory whose continuation can be walked (a real directory or a
/// symlink to one), and among those the smallest name wins, so the choice does
/// not depend on directory iteration order. `None` means `dir` could not be
/// read or no entry matches, so callers fall back to the pattern's spelling.
fn case_insensitive_component(dir: &Path, component: &str) -> Option<OsString> {
    let mut folded: Option<OsString> = None;
    let mut folded_dir: Option<OsString> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if !bytes.eq_ignore_ascii_case(component.as_bytes()) {
            continue;
        }
        if bytes == component.as_bytes() {
            return Some(name);
        }
        // `is_dir` follows symlinks, so a link to a directory can carry a `..`
        // too. Broken links and loops are left to the walk, which reports them.
        let current = if dir.join(&name).is_dir() {
            &mut folded_dir
        } else {
            &mut folded
        };
        if current
            .as_ref()
            .is_none_or(|best| bytes < best.as_encoded_bytes())
        {
            *current = Some(name);
        }
    }
    folded_dir.or(folded)
}

/// How many literal path components the matcher has to compare, starting at `start`.
///
/// These are the components the traversal could not push into the start
/// directory, so each one takes a level of walk depth that it would not take
/// otherwise.
fn literal_components_from(program: &Program, start: usize) -> usize {
    let mut count = 0;
    let mut i = start;
    while i < program.instructions.len() {
        match &program.instructions[i] {
            Instruction::LiteralString(bytes) => {
                // A literal that is part of a pattern component is not a path
                // component of its own.
                if !component_is_purely_literal(&program.instructions, i) {
                    break;
                }
                let component = String::from_utf8_lossy(bytes);
                if component.is_empty() {
                    break;
                }
                count += 1;
                i += 1;
            }
            Instruction::Separator => {
                i += 1;
            }
            _ => break,
        }
    }
    count
}

/// Check whether the instruction at `start` is part of a purely literal path
/// component (i.e., contains no dynamic pattern instructions before the next
/// `Separator` or `Complete`). Returns `false` if any non-literal instruction
/// is found within the same component, indicating we have entered a file-name
/// pattern component and should not include its literals in the start directory.
fn component_is_purely_literal(instructions: &[Instruction], start: usize) -> bool {
    let mut j = start;
    while j < instructions.len() {
        match &instructions[j] {
            Instruction::LiteralString(_) => {
                j += 1;
            }
            // End of this component; all instructions so far were literal. The separator
            // before a trailing `**` compiles to `ComponentEnd`, so in `link/**` the literal
            // `link` is a whole component and the walk starts inside it, even when it is a
            // symlink to a directory.
            Instruction::Separator
            | Instruction::Complete
            | Instruction::ComponentEnd
            | Instruction::ComponentBoundary => {
                return true;
            }
            // Any other instruction (Alternative, Jump, AnyCharacter, AnyString,
            // Characters) is dynamic — this is a pattern component.
            _ => return false,
        }
    }
    true
}

/// Whether the walk has names to look up, or a `..`, rather than only listings to match.
///
/// What the pattern spells out before its first wildcard doesn't count, since the walk starts
/// below it. Neither does a name right after a `**`.
fn looks_up_names(program: &Program) -> bool {
    let instructions = &program.instructions;
    let wildcard = instructions.iter().position(|instruction| {
        !matches!(
            instruction,
            Instruction::Prefix(_)
                | Instruction::RootDir
                | Instruction::CurDir
                | Instruction::ParentDir
                | Instruction::LiteralString(_)
                | Instruction::Separator
        )
    });
    wildcard.is_some_and(|wildcard| {
        (wildcard..instructions.len()).any(|index| {
            let starts_component = index == wildcard
                || instructions[index - 1] == Instruction::Separator
                || instructions[index] == Instruction::ParentDir;
            starts_component && program.looks_up(index)
        })
    })
}

/// The threads that read directories ahead, for every walk in the process. `None` if they can't
/// be started, which leaves all the reading to the iterator.
///
/// `rayon::spawn` would put the readers into the pool of the thread that runs the iterator. In
/// `glob ... | par-each` that is the pool of `par-each`, whose threads are all busy with the
/// matches, or waiting for the next one.
fn reader_pool() -> Option<&'static ThreadPool> {
    static POOL: LazyLock<Option<ThreadPool>> = LazyLock::new(|| {
        ThreadPoolBuilder::new()
            .thread_name(|index| format!("glob reader {index}"))
            .build()
            .ok()
    });
    POOL.as_ref()
}

/// A walk in progress, shared by the iterator and the readers.
struct Walk {
    interrupt: InterruptFlag,
    match_relative_to: PathBuf,
    options: TraversalOptions,
    absolute_excludes: Vec<(Pattern, crate::MatchOptions)>,
    relative_excludes: Vec<(Pattern, crate::MatchOptions)>,
    has_excludes: bool,
    /// Whether the pattern has a `..`.
    has_parent: bool,
    looks_up_names: bool,
    // Case-insensitive literal components are discovered by the matcher. Each
    // matching directory at this depth is the root of its own wildcard walk.
    literal_prefix_depth: usize,
    program: Arc<Program>,
    fast_path: Option<RecursiveFastPath>,
    /// Directories to read ahead, the one the iterator needs first on top.
    unread: Mutex<Vec<Arc<Directory>>>,
    /// How many readers are running.
    readers: AtomicUsize,
    /// Entries read ahead that the iterator hasn't taken yet.
    waiting: AtomicUsize,
    /// Whether the iterator is gone.
    dropped: AtomicBool,
}

impl Walk {
    fn is_stopped(&self) -> bool {
        self.dropped.load(Ordering::Relaxed) || self.interrupt.is_set()
    }

    /// Whether readers may go on, or have to wait for the iterator to catch up.
    fn has_room(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) < READ_AHEAD
    }

    /// Whether another reader could run.
    fn has_idle_reader(&self) -> bool {
        reader_pool()
            .is_some_and(|pool| self.readers.load(Ordering::Relaxed) < pool.current_num_threads())
    }

    /// Queue `directories` for any reader, the one the iterator needs first last.
    fn share(self: &Arc<Self>, directories: impl IntoIterator<Item = Arc<Directory>>) {
        lock(&self.unread).extend(directories);
        self.start_readers();
    }

    /// Start readers for the queued directories, unless enough of them run or enough entries
    /// are waiting already.
    fn start_readers(self: &Arc<Self>) {
        let Some(pool) = reader_pool().filter(|_| self.has_idle_reader() && self.has_room()) else {
            return;
        };
        // Counted first: a guard in the loop head would hold the lock until the loop ends.
        let queued = lock(&self.unread).len();
        for _ in 0..queued {
            if self.readers.fetch_add(1, Ordering::Relaxed) >= pool.current_num_threads() {
                self.readers.fetch_sub(1, Ordering::Relaxed);
                break;
            }
            let walk = Arc::clone(self);
            pool.spawn(move || {
                walk.run_reader();
                walk.readers.fetch_sub(1, Ordering::Relaxed);
            });
        }
    }

    /// The work of one reader: read directories until none are left, or the iterator has to
    /// catch up.
    ///
    /// A reader keeps the directories it finds to itself, so that it rarely needs the lock, and
    /// shares them once another reader has run out.
    fn run_reader(self: &Arc<Self>) {
        let mut found = Vec::new();
        while !self.is_stopped() && self.has_room() {
            if found.len() > 1 && self.has_idle_reader() {
                self.share(found.drain(..));
            }
            let Some(directory) = found.pop().or_else(|| lock(&self.unread).pop()) else {
                return;
            };
            found.extend(directory.read_ahead(self));
        }
        lock(&self.unread).append(&mut found);
    }

    /// Read the directory `target` and return the entries that matter, sorted by name.
    fn list(&self, target: &Path, unread: Unread) -> Vec<Entry> {
        let Unread {
            depth,
            ancestors,
            symlink_target,
            mut resume,
        } = unread;
        let ancestors = match ancestors {
            // Only a recursive walk that follows links can cycle, so only it tracks directories.
            WalkAncestors::Untracked
                if self.program.is_recursive
                    && self.options.follow_symlinks
                    && depth >= self.literal_prefix_depth =>
            {
                WalkAncestors::BeforeLink(LazyAncestors::root(depth - self.literal_prefix_depth))
            }
            WalkAncestors::Untracked => WalkAncestors::Untracked,
            WalkAncestors::BeforeLink(parent) => WalkAncestors::BeforeLink(parent.child()),
            WalkAncestors::FollowingLink(ancestors) => {
                let directory_metadata;
                let metadata = match &symlink_target {
                    Some(metadata) => Some(metadata),
                    None => {
                        directory_metadata = fs::metadata(target).ok();
                        directory_metadata.as_ref()
                    }
                };
                match metadata {
                    Some(metadata) => {
                        let walk_depth = depth - self.literal_prefix_depth;
                        let mut remaining = None;
                        let Some(branch) =
                            ancestors.enter_with(target, metadata, walk_depth, |previous| {
                                // A recursive basename fast path has the same continuation
                                // at every depth.
                                if self.fast_path.is_some() {
                                    return true;
                                }
                                let Some(parent) = target.ancestors().nth(walk_depth - previous)
                                else {
                                    return false;
                                };
                                let positions = remaining.get_or_insert_with(|| {
                                    self.continuations(target, resume.as_deref())
                                });
                                positions.subtract(&self.continuations(parent, resume.as_deref()));
                                positions.is_empty()
                            })
                        else {
                            return Vec::new();
                        };
                        if let Some(remaining) = remaining {
                            resume = Some(Arc::new(WalkResume {
                                root: target.to_owned(),
                                depth: self.match_path(target).components().count(),
                                remaining,
                                parent: resume,
                            }));
                        }
                        WalkAncestors::FollowingLink(branch)
                    }
                    None => WalkAncestors::FollowingLink(ancestors),
                }
            }
        };

        let branch = WalkBranch { ancestors, resume };
        let next = self
            .looks_up_names
            .then(|| self.continuations(target, branch.resume.as_deref()));
        let needs_listing = next.as_ref().is_none_or(|next| {
            next.instructions()
                .any(|start| self.program.spelled_out(start).is_none())
        });
        let mut entries = if needs_listing {
            self.list_matches(target, depth, &branch)
        } else {
            Vec::new()
        };
        if let Some(mut next) = next {
            if needs_listing {
                next.retain(|start| self.program.looks_up(start));
            }
            self.look_up_names(target, depth, &branch, next, &mut entries);
        }
        // Only what the pattern keeps is sorted, so a selective pattern sorts little.
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    /// Match everything that is in the directory `target`.
    fn list_matches(&self, target: &Path, depth: usize, branch: &WalkBranch) -> Vec<Entry> {
        // A missing walk root is an ordinary non-match, as with nu-glob, so the wildcard and the
        // literal form of a pattern agree. So is a directory that is removed during the walk.
        let error = |path: &Path, err: std::io::Error| {
            (!is_missing(&err)).then(|| Entry {
                name: OsString::new(),
                found: Some(Err(anyhow!("{}: {}", path.display(), err))),
                below: None,
            })
        };
        let results = match fs::read_dir(target) {
            Ok(results) => results,
            Err(err) => return Vec::from_iter(error(target, err)),
        };
        let mut entries = Vec::new();
        for result in results {
            if self.is_stopped() {
                break;
            }
            match result {
                Ok(dir_entry) => {
                    let path = dir_entry.path();
                    match dir_entry.file_type() {
                        Ok(file_type) => {
                            entries.extend(self.candidate(&path, file_type, depth, false, branch))
                        }
                        Err(err) => entries.extend(error(&path, err)),
                    }
                }
                Err(err) => entries.extend(error(target, err)),
            }
        }
        entries
    }

    /// Look up the names that the pattern spells out for the next level below the directory
    /// `target`, where the pattern goes on at `next`. Adds the matches to `entries`, which has
    /// those from the listing.
    ///
    /// The filesystem decides whether such a name is there, as it does for nu-glob: `*/readme.md`
    /// finds `README.md` where case doesn't matter, and the directory may be one that can't be
    /// listed. A `..` is in no listing at all.
    fn look_up_names(
        &self,
        target: &Path,
        depth: usize,
        branch: &WalkBranch,
        next: Continuations,
        entries: &mut Vec<Entry>,
    ) {
        let is_in = |entries: &[Entry], name: &OsString| {
            let name = name.as_encoded_bytes();
            entries.iter().any(|entry| {
                let other = entry.name.as_encoded_bytes();
                same_bytes(other, name, self.program.case_insensitive)
            })
        };
        let mut names: Vec<_> = next
            .instructions()
            .filter_map(|start| self.program.spelled_out(start))
            .flatten()
            // A listing has the name already, unless it is stored in another spelling.
            .filter(|name| !is_in(entries, name))
            .collect();
        if names.is_empty() {
            return;
        }
        names.sort_unstable();
        names.dedup();

        // A `**` goes through the same directories under the names they are stored with. Below
        // the names looked up here, only what the pattern has after them is left to match.
        let branch = WalkBranch {
            ancestors: branch.ancestors.clone(),
            resume: Some(Arc::new(WalkResume {
                root: target.to_owned(),
                depth: self.match_path(target).components().count(),
                remaining: next,
                parent: branch.resume.clone(),
            })),
        };
        for name in names {
            // Two names that differ only in case can be the same file.
            if is_in(entries, &name) {
                continue;
            }
            let path = target.join(&name);
            // As with nu-glob, a name that can't be looked up is no match, whatever the reason.
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                let is_parent = name == "..";
                entries.extend(self.candidate(
                    &path,
                    metadata.file_type(),
                    depth,
                    is_parent,
                    &branch,
                ));
            }
        }
    }

    /// Match one path of the directory `branch` is in, and return it if it matches or leads to
    /// matches.
    fn candidate(
        &self,
        path: &Path,
        file_type: fs::FileType,
        depth: usize,
        is_parent: bool,
        branch: &WalkBranch,
    ) -> Option<Entry> {
        let options = self.options;
        let program = &self.program;
        let match_path_candidate = self.match_path(path);
        let candidate_depth = depth + 1;

        let is_symlink = file_type.is_symlink();
        // A literal prefix left to the matcher under `-i` is still named literally
        // by the pattern, so follow symlinks there just as `traversal_start_dir`
        // does without `-i`.
        let follow_symlink =
            options.follow_symlinks || candidate_depth <= self.literal_prefix_depth;
        let symlink_target = if is_symlink && follow_symlink {
            fs::metadata(path).ok()
        } else {
            None
        };
        let is_dir = if is_symlink {
            symlink_target.as_ref().is_some_and(fs::Metadata::is_dir)
        } else {
            file_type.is_dir()
        };

        let result = if let Some(fast_path) = &self.fast_path {
            recursive_fast_path_match(match_path_candidate, fast_path, is_dir, program)
        } else if let Some((suffix, start)) = branch
            .resume
            .as_deref()
            .and_then(|resume| resume.input(path))
        {
            path_matches_from(suffix, is_dir, program, &start.remaining)
        } else {
            path_matches(match_path_candidate, is_dir, program)
        };
        let excluded = self.is_excluded(path, match_path_candidate);
        let should_prune = if is_dir && self.has_excludes && !excluded {
            let probe = path.join("__dc_glob_probe__");
            self.is_excluded(&probe, self.match_path(&probe))
        } else {
            excluded
        };

        // If it is a valid prefix and a dir, recurse
        let below = if is_dir
            && !should_prune
            && result.valid_as_prefix
            && options.max_depth.is_none_or(|max| candidate_depth < max)
        {
            let ancestors = match &branch.ancestors {
                // `a/..` repeats the directory above `a`, which is no cycle: the walk takes only
                // as many `..` as the pattern has. What is below it is tracked from there.
                _ if is_parent => Some(WalkAncestors::Untracked),
                WalkAncestors::BeforeLink(parent) if is_symlink => {
                    parent.for_link(path).map(WalkAncestors::FollowingLink)
                }
                ancestors => Some(ancestors.clone()),
            };
            // A repeated directory blocks descent. The link can still match below.
            ancestors.map(|ancestors| {
                let unread = Unread {
                    depth: candidate_depth,
                    ancestors,
                    symlink_target,
                    resume: branch.resume.clone(),
                };
                Arc::new(Directory::new(path.to_owned(), unread))
            })
        } else {
            None
        };

        // A trailing bare `**` or separator is directory-only (matches rust-lang/glob and nu-glob).
        let found = (result.valid_as_complete_match
            && !excluded
            && options.max_depth.is_none_or(|max| candidate_depth <= max)
            && (!program.dirs_only || is_dir))
            .then(|| {
                let output_path = if program.absolute_prefix.is_some() {
                    path
                } else {
                    match_path_candidate
                };
                Ok(output_path.to_owned())
            });

        (found.is_some() || below.is_some()).then(|| Entry {
            name: path.file_name().unwrap_or_default().to_owned(),
            found,
            below,
        })
    }

    fn is_excluded(&self, path: &Path, match_path: &Path) -> bool {
        if self
            .relative_excludes
            .iter()
            .any(|(p, options)| p.matches_path_with(match_path, *options))
        {
            return true;
        }
        if self.absolute_excludes.is_empty() {
            return false;
        }

        // Fold parents lexically for absolute excludes only. The walk and
        // relative matching still need the original path, including `..`.
        let mut normalized;
        let path = if self.has_parent {
            normalized = PathBuf::with_capacity(path.as_os_str().len());
            for component in path.components() {
                match component {
                    Component::ParentDir => {
                        normalized.pop();
                    }
                    Component::CurDir => {}
                    _ => normalized.push(component),
                }
            }
            normalized.as_path()
        } else {
            path
        };
        self.absolute_excludes
            .iter()
            .any(|(p, options)| p.matches_path_with(path, *options))
    }

    fn match_path<'p>(&self, path: &'p Path) -> &'p Path {
        path.strip_prefix(&self.match_relative_to).unwrap_or(path)
    }

    fn continuations(&self, path: &Path, resume: Option<&WalkResume>) -> Continuations {
        let (suffix, start) = resume.and_then(|resume| resume.input(path)).map_or_else(
            || (self.match_path(path), None),
            |(path, start)| (path, Some((&start.remaining, start.depth))),
        );
        continuation_positions(suffix, &self.program, start)
    }
}

struct WalkBranch {
    ancestors: WalkAncestors,
    resume: Option<Arc<WalkResume>>,
}

/// Matching below a repeated directory resumes from the continuations that
/// its ancestors have yet to explore.
struct WalkResume {
    root: PathBuf,
    // Number of consumed components in the match path at this checkpoint.
    depth: usize,
    remaining: Continuations,
    parent: Option<Arc<Self>>,
}

impl WalkResume {
    fn input<'p>(&self, path: &'p Path) -> Option<(&'p Path, &Self)> {
        let mut resume = Some(self);
        while let Some(current) = resume {
            if let Ok(suffix) = path.strip_prefix(&current.root) {
                return Some((suffix, current));
            }
            resume = current.parent.as_deref();
        }
        None
    }
}

#[inline]
fn basename_length_of_first_char(string: &[u8]) -> Option<usize> {
    string.utf8_chunks().next().map(|chunk| {
        chunk
            .valid()
            .chars()
            .next()
            .map(|ch| ch.len_utf8())
            .unwrap_or(1)
    })
}

/// Whether `a` and `b` are equal, when asked to apart from the case of ASCII letters.
fn same_bytes(a: &[u8], b: &[u8], ignore_case: bool) -> bool {
    a == b || ignore_case && a.eq_ignore_ascii_case(b)
}

fn basename_pattern_matches(name: &[u8], tokens: &[BasenameToken], ignore_case: bool) -> bool {
    let mut name_index = 0usize;
    let mut token_index = 0usize;
    let mut star_state = None;

    while name_index < name.len() {
        match tokens.get(token_index) {
            Some(BasenameToken::Literal(literal))
                if name[name_index..]
                    .get(..literal.len())
                    .is_some_and(|start| same_bytes(start, literal, ignore_case)) =>
            {
                name_index += literal.len();
                token_index += 1;
            }
            Some(BasenameToken::AnyCharacter) => {
                let Some(length) = basename_length_of_first_char(&name[name_index..]) else {
                    return false;
                };
                name_index += length;
                token_index += 1;
            }
            Some(BasenameToken::Wildcard) => {
                star_state = Some((token_index, name_index));
                token_index += 1;
            }
            _ => {
                let Some((star_token_index, star_name_index)) = star_state else {
                    return false;
                };
                let Some(length) = basename_length_of_first_char(&name[star_name_index..]) else {
                    return false;
                };
                let next_name_index = star_name_index + length;
                star_state = Some((star_token_index, next_name_index));
                token_index = star_token_index + 1;
                name_index = next_name_index;
            }
        }
    }

    while matches!(tokens.get(token_index), Some(BasenameToken::Wildcard)) {
        token_index += 1;
    }

    token_index == tokens.len()
}

#[inline]
fn recursive_fast_path_match(
    path: &Path,
    fast_path: &RecursiveFastPath,
    is_dir: bool,
    program: &Program,
) -> MatchResult {
    let ignore_case = program.case_insensitive;
    // The `**` reaches every candidate below the literal prefix, so when it has to skip hidden
    // directories, it drops them here as the matcher's `NotHiddenDir` would: no descent, no
    // match.
    let hidden_dir = program.skip_hidden_in_recursion
        && is_dir
        && path
            .file_name()
            .is_some_and(|name| is_hidden(name.as_encoded_bytes()));
    let valid_as_complete_match = !hidden_dir
        && path.file_name().is_some_and(|name| {
            let name = name.as_encoded_bytes();
            match fast_path {
                RecursiveFastPath::Suffix(suffix) => name
                    .len()
                    .checked_sub(suffix.len())
                    .is_some_and(|start| same_bytes(&name[start..], suffix, ignore_case)),
                RecursiveFastPath::BasenamePattern(tokens) => {
                    basename_pattern_matches(name, tokens, ignore_case)
                }
            }
        });

    MatchResult {
        // For recursive basename-pattern fast paths, every directory is a valid
        // prefix because deeper descendants can still satisfy the file-name match.
        valid_as_prefix: !hidden_dir,
        valid_as_complete_match,
    }
}
