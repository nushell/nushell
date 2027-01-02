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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SendError, SyncSender, sync_channel};

use anyhow::anyhow;

// Spawn Rayon tasks near the top of the tree, then recurse inline to reduce
// scheduler overhead for deeply nested directory-heavy traversals.
const PARALLEL_DEPTH_CUTOFF: usize = 2;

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
    pub ignore_permission_errors: bool,
}

/// An interrupt flag that can be set to stop an in-progress glob traversal.
///
/// When the flag is set to `true` the background rayon thread will stop spawning
/// new work and close the channel, which causes the consumer iterator to drain and
/// end naturally.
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

pub fn glob_with_options(
    relative_to: impl Into<PathBuf>,
    program: Arc<Program>,
    options: TraversalOptions,
    exclude_patterns: Vec<DcPattern>,
    interrupt: InterruptFlag,
    fast_path: Option<RecursiveFastPath>,
) -> impl Iterator<Item = anyhow::Result<PathBuf>> + Send {
    let (tx, rx) = sync_channel(4096);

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

    rayon::spawn(move || {
        if interrupt.is_set() {
            return;
        }
        // A relative pattern still matches against the original base directory,
        // even when traversal starts at a deeper literal prefix.
        let match_relative_to = if program.absolute_prefix.is_some() {
            Path::new("")
        } else {
            &base_dir
        };
        let needs_parent_probe = program
            .instructions
            .iter()
            .any(|instruction| matches!(instruction, Instruction::ParentDir));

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
        let state = WalkState {
            tx: &tx,
            interrupt: &interrupt,
            match_relative_to,
            options,
            absolute_excludes: &absolute_excludes,
            relative_excludes: &relative_excludes,
            has_excludes,
            needs_parent_probe,
            literal_prefix_depth: left_to_matcher,
            program: &program,
            fast_path: fast_path.as_ref(),
        };

        // A literal pattern names the start path itself. A wildcard pattern, a trailing `**`
        // included, never matches the walk root.
        if literal_pattern {
            maybe_emit_start(&current_dir, &state);
        } else {
            glob_to(&current_dir, 0, state, WalkAncestors::Untracked, None, None)
        }
    });
    rx.into_iter()
}

/// Emit the traversal-start path for a literal pattern, which names it.
///
/// Walk depth for this candidate is 0 (the walk root). Uses the same exclude
/// and `max_depth` gates as [`handle_path_candidate`].
fn maybe_emit_start(current_dir: &Path, state: &WalkState<'_>) {
    let program = state.program;
    let match_path = if program.absolute_prefix.is_some() {
        current_dir.to_path_buf()
    } else {
        current_dir
            .strip_prefix(state.match_relative_to)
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
        return;
    }

    if state.is_excluded(current_dir, &match_path) {
        return;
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
        Ok(metadata) if program.dirs_only && !metadata.is_dir() => return,
        Ok(_) => {}
        Err(err) => {
            // Missing literal paths are ordinary non-matches. Other failures
            // must still reach callers.
            if !matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                let _ = state
                    .tx
                    .send(Err(anyhow!("{}: {}", current_dir.display(), err)));
            }
            return;
        }
    }

    let _ = state.tx.send(Ok(output_path));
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
/// matcher, which compares path components without regard to case.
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
                if program.case_insensitive && !parent_follows(&program.instructions, i) {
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
                if program.case_insensitive {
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

fn glob_to(
    target: &Path,
    depth: usize,
    state: WalkState<'_>,
    ancestors: WalkAncestors,
    symlink_target: Option<&fs::Metadata>,
    mut resume: Option<Arc<WalkResume>>,
) {
    let ancestors = match ancestors {
        // Only a recursive walk that follows links can cycle, so only it tracks directories.
        WalkAncestors::Untracked
            if state.program.is_recursive
                && state.options.follow_symlinks
                && depth >= state.literal_prefix_depth =>
        {
            WalkAncestors::BeforeLink(LazyAncestors::root())
        }
        WalkAncestors::Untracked => WalkAncestors::Untracked,
        WalkAncestors::BeforeLink(parent) => WalkAncestors::BeforeLink(parent.child()),
        WalkAncestors::FollowingLink(ancestors) => {
            let directory_metadata;
            let metadata = match symlink_target {
                Some(metadata) => Some(metadata),
                None => {
                    directory_metadata = fs::metadata(target).ok();
                    directory_metadata.as_ref()
                }
            };
            match metadata {
                Some(metadata) => {
                    let walk_depth = depth - state.literal_prefix_depth;
                    let mut remaining = None;
                    let Some(branch) =
                        ancestors.enter_with(target, metadata, walk_depth, |previous| {
                            // A recursive basename fast path has the same continuation
                            // at every depth.
                            if state.fast_path.is_some() && !state.program.case_insensitive {
                                return true;
                            }
                            let Some(parent) = target.ancestors().nth(walk_depth - previous) else {
                                return false;
                            };
                            let positions = remaining.get_or_insert_with(|| {
                                state.continuations(target, resume.as_deref())
                            });
                            positions.subtract(&state.continuations(parent, resume.as_deref()));
                            positions.is_empty()
                        })
                    else {
                        return;
                    };
                    if let Some(remaining) = remaining {
                        resume = Some(Arc::new(WalkResume {
                            root: target.to_owned(),
                            depth: state.match_path(target).components().count(),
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

    match fs::read_dir(target) {
        Ok(results) => rayon::scope(|scope| -> Result<(), SendError<_>> {
            let branch = WalkBranch { ancestors, resume };
            // Parent-path probing is only needed for patterns containing `..`.
            if depth > 0 && state.needs_parent_probe {
                if state.interrupt.is_set() {
                    return Ok(());
                }
                let parent_path = target.join("..");

                handle_path_candidate(&parent_path, None, depth, true, state, &branch, scope)?;
            }

            // All of the real results from the directory listing, streamed in the order the
            // filesystem returns them. Sorting would buffer the whole directory first.
            for result in results {
                if state.interrupt.is_set() {
                    break;
                }
                match result {
                    Ok(dir_entry) => {
                        let dir_entry_path = dir_entry.path();
                        let file_type = match dir_entry.file_type() {
                            Ok(file_type) => file_type,
                            Err(err) => {
                                if state.options.ignore_permission_errors
                                    && err.kind() == std::io::ErrorKind::PermissionDenied
                                {
                                    continue;
                                }
                                let wrapped_err = anyhow!("{}: {}", dir_entry_path.display(), err);
                                state.tx.send(Err(wrapped_err))?;
                                continue;
                            }
                        };

                        handle_path_candidate(
                            &dir_entry_path,
                            Some(file_type),
                            depth,
                            false,
                            state,
                            &branch,
                            scope,
                        )?;
                    }
                    Err(err) => {
                        if state.options.ignore_permission_errors
                            && err.kind() == std::io::ErrorKind::PermissionDenied
                        {
                            continue;
                        }
                        let wrapped_err = anyhow!("{}: {}", target.display(), err);
                        state.tx.send(Err(wrapped_err))?;
                    }
                }
            }

            Ok(())
        })
        .unwrap_or(()),
        Err(err) => {
            // A missing walk root is an ordinary non-match. The legacy glob
            // backend returns an empty list for a path that does not exist, so
            // the wildcard and the literal form of a pattern agree.
            if depth == 0
                && matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
            {
                return;
            }
            if state.options.ignore_permission_errors
                && err.kind() == std::io::ErrorKind::PermissionDenied
            {
                return;
            }
            let wrapped_err = anyhow!("{}: {}", target.display(), err);
            let _ = state.tx.send(Err(wrapped_err));
        }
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

#[derive(Clone, Copy)]
struct WalkState<'a> {
    tx: &'a SyncSender<anyhow::Result<PathBuf>>,
    interrupt: &'a InterruptFlag,
    match_relative_to: &'a Path,
    options: TraversalOptions,
    absolute_excludes: &'a [(Pattern, crate::MatchOptions)],
    relative_excludes: &'a [(Pattern, crate::MatchOptions)],
    has_excludes: bool,
    needs_parent_probe: bool,
    // Case-insensitive literal components are discovered by the matcher. Each
    // matching directory at this depth is the root of its own wildcard walk.
    literal_prefix_depth: usize,
    program: &'a Program,
    fast_path: Option<&'a RecursiveFastPath>,
}

impl WalkState<'_> {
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
        let path = if self.needs_parent_probe {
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
        path.strip_prefix(self.match_relative_to).unwrap_or(path)
    }

    fn continuations(&self, path: &Path, resume: Option<&WalkResume>) -> Continuations {
        let (suffix, start) = resume.and_then(|resume| resume.input(path)).map_or_else(
            || (self.match_path(path), None),
            |(path, start)| (path, Some((&start.remaining, start.depth))),
        );
        continuation_positions(suffix, self.program, start)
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

fn basename_pattern_matches(name: &[u8], tokens: &[BasenameToken]) -> bool {
    let mut name_index = 0usize;
    let mut token_index = 0usize;
    let mut star_state = None;

    while name_index < name.len() {
        match tokens.get(token_index) {
            Some(BasenameToken::Literal(literal)) if name[name_index..].starts_with(literal) => {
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
    is_parent: bool,
    is_dir: bool,
    skip_hidden_in_recursion: bool,
) -> MatchResult {
    // The `**` reaches every candidate below the literal prefix, so when it has to skip hidden
    // directories, it drops them here as the matcher's `NotHiddenDir` would: no descent, no
    // match.
    let hidden_dir = skip_hidden_in_recursion
        && is_dir
        && path
            .file_name()
            .is_some_and(|name| is_hidden(name.as_encoded_bytes()));
    let valid_as_complete_match = !is_parent
        && !hidden_dir
        && path.file_name().is_some_and(|name| match fast_path {
            RecursiveFastPath::Suffix(suffix) => name.as_encoded_bytes().ends_with(suffix),
            RecursiveFastPath::BasenamePattern(tokens) => {
                basename_pattern_matches(name.as_encoded_bytes(), tokens)
            }
        });

    MatchResult {
        // For recursive basename-pattern fast paths, every directory is a valid
        // prefix because deeper descendants can still satisfy the file-name match.
        valid_as_prefix: !hidden_dir,
        valid_as_complete_match,
    }
}

fn handle_path_candidate<'a>(
    path: &Path,
    file_type: Option<fs::FileType>,
    depth: usize,
    is_parent: bool,
    state: WalkState<'a>,
    branch: &WalkBranch,
    scope: &rayon::Scope<'a>,
) -> Result<(), SendError<anyhow::Result<PathBuf>>> {
    let options = state.options;
    let program = state.program;
    let fast_path = state.fast_path.filter(|_| !program.case_insensitive);

    let match_path_candidate = state.match_path(path);
    let candidate_depth = if is_parent {
        depth.saturating_sub(1)
    } else {
        depth + 1
    };

    let file_type = match file_type {
        Some(file_type) => file_type,
        None => match fs::symlink_metadata(path) {
            Ok(metadata) => metadata.file_type(),
            Err(err) => {
                let wrapped_err = anyhow!("{}: {}", path.display(), err);
                state.tx.send(Err(wrapped_err))?;
                return Ok(());
            }
        },
    };

    let is_symlink = file_type.is_symlink();
    // A literal prefix left to the matcher under `-i` is still named literally
    // by the pattern, so follow symlinks there just as `traversal_start_dir`
    // does without `-i`.
    let follow_symlink =
        options.follow_symlinks || (!is_parent && candidate_depth <= state.literal_prefix_depth);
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

    let result = if let Some(fast_path) = fast_path {
        recursive_fast_path_match(
            match_path_candidate,
            fast_path,
            is_parent,
            is_dir,
            program.skip_hidden_in_recursion,
        )
    } else if let Some((suffix, start)) = branch
        .resume
        .as_deref()
        .and_then(|resume| resume.input(path))
    {
        path_matches_from(suffix, is_dir, program, &start.remaining)
    } else {
        path_matches(match_path_candidate, is_dir, program)
    };
    let excluded = state.is_excluded(path, match_path_candidate);
    let should_prune = if is_dir && state.has_excludes && !excluded {
        let probe = path.join("__dc_glob_probe__");
        state.is_excluded(&probe, state.match_path(&probe))
    } else {
        excluded
    };

    // If it is a valid prefix and a dir, recurse
    if is_dir
        && !is_parent
        && !should_prune
        && result.valid_as_prefix
        && options.max_depth.is_none_or(|max| candidate_depth < max)
    {
        let ancestors = match &branch.ancestors {
            WalkAncestors::BeforeLink(parent) if is_symlink => {
                parent.for_link(path).map(WalkAncestors::FollowingLink)
            }
            ancestors => Some(ancestors.clone()),
        };
        // A repeated directory blocks descent. The link can still match below.
        if let Some(ancestors) = ancestors {
            let resume = branch.resume.clone();
            if candidate_depth <= PARALLEL_DEPTH_CUTOFF {
                let path = path.to_owned();
                scope.spawn(move |_| {
                    glob_to(
                        &path,
                        candidate_depth,
                        state,
                        ancestors,
                        symlink_target.as_ref(),
                        resume,
                    )
                });
            } else {
                glob_to(
                    path,
                    candidate_depth,
                    state,
                    ancestors,
                    symlink_target.as_ref(),
                    resume,
                );
            }
        }
    }

    // If it is valid as a complete match, send it out.
    // A trailing bare `**` or separator is directory-only (matches rust-lang/glob and nu-glob).
    if result.valid_as_complete_match
        && !excluded
        && options.max_depth.is_none_or(|max| candidate_depth <= max)
        && (!program.dirs_only || is_dir)
    {
        let output_path = if program.absolute_prefix.is_some() {
            path
        } else {
            match_path_candidate
        };
        state.tx.send(Ok(output_path.to_owned()))?;
    }

    Ok(())
}
