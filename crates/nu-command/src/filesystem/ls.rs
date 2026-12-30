use crate::{DirBuilder, DirInfo, SeenSet};
use nu_engine::{command_prelude::*, glob_from};
use nu_glob::MatchOptions;
use nu_path::{expand_path_with, expand_to_real_path};
use nu_protocol::{
    DateTime, ListStream, NuGlob, PackedPathMeta, PathFileType, PathMetadataCache,
    PipelineMetadata, Signals,
    shell_error::{self, generic::GenericError, io::IoError},
};
use pathdiff::diff_paths;
use rayon::prelude::*;
#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::{
    borrow::Cow,
    cmp::Ordering,
    fs::{DirEntry, Metadata},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{SystemTime, UNIX_EPOCH},
};

type LsEntryIter = Box<dyn Iterator<Item = Result<LsEntry, ShellError>> + Send>;

/// Entry from directory listing with cached metadata/file type to avoid repeated syscalls.
/// On Windows, DirEntry::metadata() is free (no extra syscalls).
/// On Unix, DirEntry::file_type() is usually free, but metadata requires stat().
struct LsEntry {
    path: PathBuf,
    /// Cached metadata - on Windows this is free from DirEntry, on Unix we may need to fetch it later
    #[cfg(windows)]
    metadata: Option<Metadata>,
    /// Cached file type - free on most platforms from DirEntry::file_type()
    #[cfg(not(windows))]
    file_type: Option<std::fs::FileType>,
}

impl LsEntry {
    fn from_dir_entry(entry: &DirEntry) -> Self {
        let path = entry.path();
        #[cfg(windows)]
        {
            // On Windows, DirEntry::metadata() is free (no extra syscalls)
            let metadata = entry.metadata().ok();
            LsEntry { path, metadata }
        }
        #[cfg(not(windows))]
        {
            // On Unix, DirEntry::file_type() is free, but metadata requires stat()
            let file_type = entry.file_type().ok();
            LsEntry { path, file_type }
        }
    }

    fn from_path(path: PathBuf) -> Self {
        LsEntry {
            path,
            #[cfg(windows)]
            metadata: None,
            #[cfg(not(windows))]
            file_type: None,
        }
    }

    /// Check if this is a directory. Uses cached info if available.
    fn is_dir(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(ref md) = self.metadata {
                return md.is_dir();
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(ref ft) = self.file_type {
                return ft.is_dir();
            }
        }
        // Fallback: need to query
        self.path
            .symlink_metadata()
            .map(|m| m.file_type().is_dir())
            .unwrap_or(false)
    }

    /// Check if this is hidden on the current platform.
    #[cfg(windows)]
    fn is_hidden(&self) -> bool {
        use std::os::windows::fs::MetadataExt;
        // https://docs.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if let Some(ref md) = self.metadata {
            (md.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0
        } else {
            // Fallback
            self.path
                .metadata()
                .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0)
                .unwrap_or(false)
        }
    }

    #[cfg(not(windows))]
    fn is_hidden(&self) -> bool {
        self.path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
    }

    /// Take cached metadata by move (avoiding `Metadata::clone()` on Windows),
    /// or fetch it via `symlink_metadata()` if not cached.
    ///
    /// Callers must run [`Self::is_hidden`] / [`Self::is_dir`] before calling this.
    fn take_metadata(&mut self) -> Option<Metadata> {
        #[cfg(windows)]
        {
            self.metadata
                .take()
                .or_else(|| std::fs::symlink_metadata(&self.path).ok())
        }
        #[cfg(not(windows))]
        {
            std::fs::symlink_metadata(&self.path).ok()
        }
    }
}

/// Per-`ls` cache for Unix `uid` -> username and `gid` -> group name lookups when `--long` is set.
#[cfg(unix)]
#[derive(Default)]
struct UserGroupCache {
    users: Mutex<HashMap<u32, Option<String>>>,
    groups: Mutex<HashMap<u32, Option<String>>>,
}

#[cfg(unix)]
impl UserGroupCache {
    /// Looks up `id` in `cache`, invoking `fetch` outside the lock on a miss.
    fn lookup_value(
        cache: &Mutex<HashMap<u32, Option<String>>>,
        id: u32,
        span: Span,
        fetch: impl FnOnce(u32) -> Option<String>,
    ) -> Value {
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(&id) {
                return match cached {
                    Some(name) => Value::string(name, span),
                    None => Value::int(id.into(), span),
                };
            }
        }
        // Release the lock before calling into libc NSS (`getpwuid_r`/`getgrgid_r`).
        let looked_up = fetch(id);
        let val = match &looked_up {
            Some(name) => Value::string(name, span),
            None => Value::int(id.into(), span),
        };
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, looked_up);
        val
    }

    fn user_value(&self, uid: u32, span: Span) -> Value {
        Self::lookup_value(&self.users, uid, span, |id| {
            nu_utils::filesystem::users::get_user_by_uid(id.into()).map(|u| u.name)
        })
    }

    fn group_value(&self, gid: u32, span: Span) -> Value {
        Self::lookup_value(&self.groups, gid, span, |id| {
            nu_utils::filesystem::users::get_group_by_gid(id.into()).map(|g| g.name)
        })
    }
}

#[derive(Clone)]
pub struct Ls;

#[derive(Clone, Copy)]
struct Args {
    all: bool,
    long: bool,
    short_names: bool,
    full_paths: bool,
    du: bool,
    directory: bool,
    use_mime_type: bool,
    use_threads: bool,
    call_span: Span,
}

impl Command for Ls {
    fn name(&self) -> &str {
        "ls"
    }

    fn description(&self) -> &str {
        "List the filenames, sizes, and modification times of items in a directory."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["dir"]
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::ReportedFiles
    }

    fn signature(&self) -> nu_protocol::Signature {
        let maybe = |ty| Type::one_of([ty, Type::Nothing]);
        let signature = Signature::build("ls")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .columns(
                None,
                [
                    ("name", Type::String),
                    ("type", Type::String),
                    ("size", Type::Filesize),
                    ("modified", Type::Date),
                ],
            )
            .column_values("type", FILE_TYPES)
            // Only a symlink has a target.
            .columns(
                Some("long"),
                [("target", maybe(Type::String)), ("readonly", Type::Bool)],
            );
        // A user or group with no name is its id.
        #[cfg(unix)]
        let signature = signature.columns(
            Some("long"),
            [
                ("mode", Type::String),
                ("num_links", Type::Int),
                ("inode", Type::Int),
                ("user", Type::one_of([Type::String, Type::Int])),
                ("group", Type::one_of([Type::String, Type::Int])),
            ],
        );
        signature
            .columns(
                Some("long"),
                [("created", maybe(Type::Date)), ("accessed", maybe(Type::Date))],
            )
            // LsGlobPattern is similar to string, it won't auto-expand
            // and we use it to track if the user input is quoted.
            .param(
                PositionalArg::new(
                    "pattern",
                    SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                )
                .desc("The glob pattern to use.")
                .completion(Completion::path(PathArg::Existing))
                .rest(),
            )
            .switch("all", "Show hidden files.", Some('a'))
            .switch(
                "long",
                "Get all available columns for each entry (slower; columns are platform-dependent).",
                Some('l'),
            )
            .switch(
                "short-names",
                "Only print the file names, and not the path.",
                Some('s'),
            )
            .switch("full-paths", "Display paths as absolute paths.", Some('f'))
            .switch(
                "du",
                "Display the apparent directory size (\"disk usage\") in place of the directory metadata size.",
                Some('d'),
            )
            .switch(
                "directory",
                "List the specified directory itself instead of its contents.",
                Some('D'),
            )
            .switch("mime-type", "Show mime-type in type column instead of 'file' (based on filenames only; files' contents are not examined).", Some('m'))
            .switch("threads", "Use multiple threads to list contents. Output will be non-deterministic.", Some('t'))
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let all = call.has_flag(engine_state, stack, "all")?;
        let long = call.has_flag(engine_state, stack, "long")?;
        let short_names = call.has_flag(engine_state, stack, "short-names")?;
        let full_paths = call.has_flag(engine_state, stack, "full-paths")?;
        let du = call.has_flag(engine_state, stack, "du")?;
        let directory = call.has_flag(engine_state, stack, "directory")?;
        let use_mime_type = call.has_flag(engine_state, stack, "mime-type")?;
        let use_threads = call.has_flag(engine_state, stack, "threads")?;
        let call_span = call.head;
        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();

        let args = Args {
            all,
            long,
            short_names,
            full_paths,
            du,
            directory,
            use_mime_type,
            use_threads,
            call_span,
        };

        let pattern_arg = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        let input_pattern_arg = if !call.has_positional_args(stack, 0) {
            engine_state.record_file_read(&cwd);
            None
        } else {
            for pattern in &pattern_arg {
                super::util::record_pattern_read(engine_state, &cwd, pattern.item.as_ref());
            }
            Some(pattern_arg)
        };

        // Short-name outputs for other directories (`ls -s subdir`) or bare `ls -Ds`
        // emit bare basenames that do not resolve under `cwd`. Keep their per-entry
        // metadata for LS_COLORS/icons, but mark the names as unresolved so viewers do
        // not use them for `cwd`-relative lookups or clickable links.
        let paths_resolvable_from_cwd = !short_names || (input_pattern_arg.is_none() && !directory);
        let path_metadata_cache =
            PathMetadataCache::new(cwd.clone(), !use_mime_type, paths_resolvable_from_cwd);
        let metadata = ls_pipeline_metadata(call_span, long, path_metadata_cache.clone());
        let local_tz = jiff::tz::TimeZone::system();

        match input_pattern_arg {
            None => Ok(ls_for_one_pattern(
                None,
                args,
                engine_state.signals().clone(),
                cwd,
                local_tz,
                path_metadata_cache,
            )?
            .set_metadata(Some(metadata))),
            Some(mut patterns) if patterns.len() == 1 => {
                let pat = patterns.remove(0);
                Ok(ls_for_one_pattern(
                    Some(pat),
                    args,
                    engine_state.signals().clone(),
                    cwd,
                    local_tz,
                    path_metadata_cache,
                )?
                .set_metadata(Some(metadata)))
            }
            Some(pattern) => {
                let signals = engine_state.signals().clone();
                // Reject invalid patterns before yielding anything, like the eager loop did.
                for pat in &pattern {
                    validate_pattern(pat, &cwd, args, &signals)?;
                }

                let stream_signals = signals.clone();

                // Create each pattern's iterator lazily when the previous one has been
                // consumed. Eagerly creating all of them keeps every pattern's open file
                // handles alive at once, which can hit the OS open file limit when `ls`
                // receives a large list of paths.
                let entries = pattern.into_iter().flat_map(move |pat| {
                    ls_for_one_pattern(
                        Some(pat),
                        args,
                        signals.clone(),
                        cwd.clone(),
                        local_tz.clone(),
                        path_metadata_cache.clone(),
                    )
                    .unwrap_or_else(|err| PipelineData::value(Value::error(err, call_span), None))
                });

                Ok(entries.into_pipeline_data_with_metadata(call_span, stream_signals, metadata))
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List visible files in the current directory.",
                example: "ls",
                result: None,
            },
            Example {
                description: "List visible files in a subdirectory.",
                example: "ls subdir",
                result: None,
            },
            Example {
                description: "List visible files with full path in the parent directory.",
                example: "ls -f ..",
                result: None,
            },
            Example {
                description: "List Rust files.",
                example: "ls *.rs",
                result: None,
            },
            Example {
                description: "List files and directories whose name do not contain 'bar'.",
                example: "ls | where name !~ bar",
                result: None,
            },
            Example {
                description: "List the full path of all dirs in your home directory.",
                example: "ls -a ~ | where type == dir",
                result: None,
            },
            Example {
                description: "List only the names (not paths) of all dirs in your home directory which have not been modified in 7 days.",
                example: "ls -as ~ | where type == dir and modified older-than 7day",
                result: None,
            },
            Example {
                description: "Recursively list all files and subdirectories under the current directory using a glob pattern.",
                example: "ls -a **/*",
                result: None,
            },
            Example {
                description: "Recursively list *.rs and *.toml files using the glob command.",
                example: "ls ...(glob **/*.{rs,toml})",
                result: None,
            },
            Example {
                description: "List given paths and show directories themselves.",
                example: "['/path/to/directory' '/path/to/file'] | each {|| ls -D $in } | flatten",
                result: None,
            },
            Example {
                description: "Show the disk usage and MIME type of each entry.",
                example: "ls --du --mime-type | select name size type",
                result: None,
            },
        ]
    }
}

/// Builds `ls` output metadata, including width-priority hints for compact views
/// and the bounded per-entry metadata cache for downstream path column viewers.
fn ls_pipeline_metadata(
    span: Span,
    long: bool,
    path_metadata_cache: PathMetadataCache,
) -> PipelineMetadata {
    let mut metadata = PipelineMetadata {
        path_columns: vec!["name".to_string()],
        path_metadata_cache,
        ..Default::default()
    };

    // Keep long listings close to legacy layout; priority hints are most useful in compact views.
    if !long {
        metadata.set_table_width_priority_columns(span, ["name"]);
    }

    metadata
}

/// Loop-invariant state shared across every entry in a single `ls_for_one_pattern` invocation.
struct EntryContext {
    args: Args,
    cwd: PathBuf,
    absolute_path: bool,
    /// `(prefix, relative_prefix)` precomputed once per pattern so the common bare-`ls`
    /// case avoids per-entry `diff_paths` and `PathBuf::join`.
    prefix: Option<(PathBuf, PathBuf)>,
    signals: Signals,
    local_tz: jiff::tz::TimeZone,
    path_metadata_cache: PathMetadataCache,
    #[cfg(unix)]
    user_group: UserGroupCache,
}

impl EntryContext {
    fn display_name(&self, path: &Path) -> Result<String, ShellError> {
        let Args {
            short_names,
            full_paths,
            directory,
            call_span,
            ..
        } = self.args;

        let name = if short_names {
            path.file_name().map(|os| os.to_string_lossy().into_owned())
        } else if full_paths || self.absolute_path {
            Some(path.to_string_lossy().into_owned())
        } else if let Some((prefix, rel_prefix)) = &self.prefix {
            if let Ok(remainder) = path.strip_prefix(prefix) {
                if directory {
                    // When the path is the same as the cwd, path_diff should be "."
                    let path_diff = if let Some(path_diff_not_dot) = diff_paths(path, &self.cwd) {
                        let path_diff_not_dot = path_diff_not_dot.to_string_lossy();
                        if path_diff_not_dot.is_empty() {
                            ".".to_string()
                        } else {
                            path_diff_not_dot.into_owned()
                        }
                    } else {
                        path.to_string_lossy().into_owned()
                    };

                    Some(path_diff)
                } else if rel_prefix.as_os_str().is_empty() {
                    // A match that is the prefix itself, with the prefix being the cwd,
                    // joins to an empty relative path -> show ".".
                    if remainder.as_os_str().is_empty() {
                        Some(".".to_string())
                    } else {
                        Some(remainder.to_string_lossy().into_owned())
                    }
                } else {
                    let joined = rel_prefix.join(remainder);
                    if joined.as_os_str().is_empty() {
                        Some(".".to_string())
                    } else {
                        Some(joined.to_string_lossy().into_owned())
                    }
                }
            } else {
                Some(path.to_string_lossy().into_owned())
            }
        } else {
            Some(path.to_string_lossy().into_owned())
        };

        name.ok_or_else(|| {
            ShellError::Generic(GenericError::new(
                format!("Invalid file name: {:}", path.to_string_lossy()),
                "invalid file name",
                call_span,
            ))
        })
    }

    /// Converts a non-hidden [`LsEntry`] into its output record [`Value`].
    ///
    /// Callers must finish any hidden-entry checks (`is_hidden` / `is_dir`) before invoking
    /// this method because `take_metadata()` moves cached Windows metadata out of `entry`.
    fn process_entry(&self, mut entry: LsEntry) -> Value {
        let Args {
            long,
            full_paths,
            du,
            use_mime_type,
            call_span,
            ..
        } = self.args;

        let display_name = match self.display_name(&entry.path) {
            Ok(name) => name,
            Err(err) => return Value::error(err, call_span),
        };

        let is_valid_utf8_path = entry.path.to_str().is_some();
        // Use cached metadata from LsEntry when available (free on Windows, taken by move).
        // On Unix, this calls symlink_metadata() once per entry.
        let metadata = entry.take_metadata();
        let path = &entry.path;
        // When full_paths is enabled, ensure path is absolute for symlink target expansion.
        let path_for_dict = if full_paths && !path.is_absolute() {
            Cow::Owned(self.cwd.join(path))
        } else {
            Cow::Borrowed(path.as_path())
        };

        match dir_entry_dict(
            &path_for_dict,
            display_name,
            is_valid_utf8_path,
            metadata.as_ref(),
            call_span,
            long,
            du,
            &self.signals,
            use_mime_type,
            full_paths,
            &self.local_tz,
            &self.path_metadata_cache,
            #[cfg(unix)]
            &self.user_group,
        ) {
            Ok(value) => value,
            Err(err) => Value::error(err, call_span),
        }
    }
}

/// Returns `true` if `entry` is hidden or descends from a previously skipped hidden directory,
/// recording newly encountered hidden directories in `hidden_dirs`.
fn should_skip_hidden(entry: &LsEntry, hidden_dirs: &mut Vec<PathBuf>) -> bool {
    if path_contains_hidden_folder(&entry.path, hidden_dirs) {
        return true;
    }

    if entry.is_hidden() {
        if entry.is_dir() {
            hidden_dirs.push(entry.path.clone());
        }
        return true;
    }

    false
}

fn empty_pattern_error(path: &Spanned<NuGlob>) -> ShellError {
    ShellError::Io(IoError::new_with_additional_context(
        shell_error::io::ErrorKind::from_std(std::io::ErrorKind::NotFound),
        path.span,
        PathBuf::from(path.item.to_string()),
        "empty string('') directory or file does not exist",
    ))
}

fn no_matches_error(pattern: &NuGlob, span: Span) -> ShellError {
    let pattern_str = pattern.as_ref();
    // A string (as opposed to a glob) is taken literally, so `ls '*.rs'` looks for a file
    // named `*.rs`. Say so instead of making it look like the pattern matched nothing.
    let (label, help) = if !pattern.is_expand()
        && nu_glob::is_glob_with_backend(pattern_str)
        && nu_glob::Pattern::new(pattern_str).is_ok()
    {
        // Backtick strings have no escapes, so only offer one when the pattern has no backtick.
        let backticks = if pattern_str.contains('`') {
            String::new()
        } else {
            format!(" or backticks, as in ls `{pattern_str}`")
        };
        (
            "File or folder not found",
            format!(
                "Strings are not expanded as glob patterns. If you meant a glob, use \
                `into glob`{backticks}"
            ),
        )
    } else {
        (
            "Pattern, file or folder not found",
            "no matches found".to_string(),
        )
    };
    ShellError::Generic(
        GenericError::new(format!("No matches found for '{pattern_str}'"), label, span)
            .with_help(help),
    )
}

fn glob_match_options(all: bool) -> Option<MatchOptions> {
    (!all).then(|| MatchOptions {
        recursive_match_hidden_dir: false,
        ..Default::default()
    })
}

/// Whether `pattern` can match other names than itself. One that doesn't parse is a literal name,
/// like `$"(ansi red)dir"`, which has a `[` in its escape sequence.
fn is_valid_glob(pattern: &NuGlob) -> bool {
    pattern.is_expand()
        && nu_glob::is_glob_with_backend(pattern.as_ref())
        && nu_glob::Pattern::new(pattern.as_ref()).is_ok()
}

fn validate_pattern(
    pattern: &Spanned<NuGlob>,
    cwd: &Path,
    args: Args,
    signals: &Signals,
) -> Result<(), ShellError> {
    if pattern.item.as_ref().is_empty() {
        return Err(empty_pattern_error(pattern));
    }
    let is_glob = is_valid_glob(&pattern.item);

    // Resolve the path the way `ls_for_one_pattern` does: open a directory, and look
    // anything else up with `glob_from`. Neither keeps a handle open.
    let path = expand_path_with(pattern.item.as_ref(), cwd, pattern.item.is_expand());
    if !args.directory && path.is_dir() {
        let mut entries = path
            .read_dir()
            .map_err(|err| IoError::new(err, pattern.span, path.clone()))?;
        // An existing directory named like a glob (`[a]`) only lists as one when empty.
        if !is_glob || entries.next().is_none() {
            return Ok(());
        }
    }
    let options = glob_match_options(args.all);
    let (_, mut paths) = glob_from(pattern, cwd, pattern.span, options, signals.clone())?;
    let first = paths.next();
    signals.check(&pattern.span)?;
    match first {
        Some(path) => path.map(drop),
        None => Err(no_matches_error(&pattern.item, pattern.span)),
    }
}
fn ls_for_one_pattern(
    pattern_arg: Option<Spanned<NuGlob>>,
    args: Args,
    signals: Signals,
    cwd: PathBuf,
    local_tz: jiff::tz::TimeZone,
    path_metadata_cache: PathMetadataCache,
) -> Result<PipelineData, ShellError> {
    fn create_pool(num_threads: usize, call_span: Span) -> Result<rayon::ThreadPool, ShellError> {
        rayon::ThreadPoolBuilder::new()
            .num_threads(num_threads)
            .build()
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "Error creating thread pool",
                    e.to_string(),
                    call_span,
                ))
            })
    }

    let Args {
        all,
        directory,
        use_threads,
        call_span,
        ..
    } = args;

    let pattern_arg = if let Some(path) = pattern_arg {
        // it makes no sense to list an empty string.
        if path.item.as_ref().is_empty() {
            return Err(empty_pattern_error(&path));
        }
        Some(path)
    } else {
        None
    };

    let p_tag: Span = pattern_arg.as_ref().map(|p| p.span).unwrap_or(call_span);

    // Resolve either a direct `read_dir` listing (`just_read_dir = true`) or a glob pattern.
    // Direct `read_dir` reads and sorts the directory once and returns an empty `ListStream`
    // immediately if empty (or if all entries were hidden).
    enum PatternSource {
        DirectDir {
            dir: PathBuf,
            hidden_dir_specified: bool,
            absolute_path: bool,
        },
        Glob {
            pattern: NuGlob,
            hidden_dir_specified: bool,
            absolute_path: bool,
        },
    }

    let source = match pattern_arg {
        None if !directory => PatternSource::DirectDir {
            dir: cwd.clone(),
            hidden_dir_specified: false,
            absolute_path: false,
        },
        None => PatternSource::Glob {
            pattern: NuGlob::Expand(".".to_string()),
            hidden_dir_specified: false,
            absolute_path: false,
        },
        Some(pat) => {
            let tmp_expanded =
                nu_path::expand_path_with(pat.item.as_ref(), &cwd, pat.item.is_expand());

            // On Unix, inspect the unexpanded user pattern so `cd /tmp/.hidden; ls .`
            // does not expose dotfiles; on Windows, inspect the expanded path so
            // hidden attributes are resolved against `$env.PWD` rather than OS cwd.
            #[cfg(windows)]
            let hidden_dir_specified = is_hidden_dir(&tmp_expanded);
            #[cfg(not(windows))]
            let hidden_dir_specified = is_hidden_dir(pat.item.as_ref());

            // It's an absolute path if:
            // 1. pattern is absolute.
            // 2. pattern can be expanded, and after expanding to real_path, it's absolute
            //    (e.g., `~/aaa`).
            let absolute_path = Path::new(pat.item.as_ref()).is_absolute()
                || (pat.item.is_expand() && expand_to_real_path(pat.item.as_ref()).is_absolute());

            if !directory && tmp_expanded.is_dir() {
                let is_direct = !is_valid_glob(&pat.item);
                if is_direct {
                    PatternSource::DirectDir {
                        dir: tmp_expanded,
                        hidden_dir_specified,
                        absolute_path,
                    }
                } else {
                    // Rare case: an existing directory whose name contains unquoted glob syntax
                    // (e.g., `[a]`). Probe emptiness without collecting or sorting the directory.
                    signals.check(&p_tag)?;
                    let mut dir_iter = tmp_expanded
                        .read_dir()
                        .map_err(|err| IoError::new(err, p_tag, tmp_expanded.clone()))?;
                    if dir_iter.next().is_none() {
                        return Ok(ListStream::new(std::iter::empty(), call_span, signals).into());
                    }
                    PatternSource::Glob {
                        pattern: pat.item,
                        hidden_dir_specified,
                        absolute_path,
                    }
                }
            } else {
                PatternSource::Glob {
                    pattern: pat.item,
                    hidden_dir_specified,
                    absolute_path,
                }
            }
        }
    };

    let (just_read_dir, hidden_dir_specified, absolute_path, prefix, paths_peek): (
        bool,
        bool,
        bool,
        Option<PathBuf>,
        std::iter::Peekable<LsEntryIter>,
    ) = match source {
        PatternSource::DirectDir {
            dir,
            hidden_dir_specified,
            absolute_path,
        } => {
            let skip_hidden = !all && !hidden_dir_specified;
            let paths = read_dir(
                dir.clone(),
                p_tag,
                use_threads,
                skip_hidden,
                signals.clone(),
                &path_metadata_cache,
            )?;
            let mut paths_peek = paths.peekable();
            let is_empty = paths_peek.peek().is_none();
            signals.check(&call_span)?;
            if is_empty {
                return Ok(ListStream::new(std::iter::empty(), call_span, signals).into());
            }
            (
                true,
                hidden_dir_specified,
                absolute_path,
                Some(dir),
                paths_peek,
            )
        }
        PatternSource::Glob {
            pattern,
            hidden_dir_specified,
            absolute_path,
        } => {
            let path = pattern.into_spanned(p_tag);
            let glob_options = glob_match_options(all);

            let (prefix, glob_paths) =
                glob_from(&path, &cwd, call_span, glob_options, signals.clone())?;
            let paths: LsEntryIter = Box::new(glob_paths.map(|r| r.map(LsEntry::from_path)));
            let mut paths_peek = paths.peekable();
            let no_matches = paths_peek.peek().is_none();
            signals.check(&call_span)?;
            if no_matches {
                return Err(no_matches_error(&path.item, p_tag));
            }
            (
                false,
                hidden_dir_specified,
                absolute_path,
                prefix,
                paths_peek,
            )
        }
    };

    let prefix = prefix.map(|pfx| {
        let rel_pfx = diff_paths(&pfx, &cwd).unwrap_or_else(|| pfx.clone());
        (pfx, rel_pfx)
    });

    // Direct `read_dir` is single-level and already filtered hidden entries pre-sort.
    let check_hidden = !all && !hidden_dir_specified && !just_read_dir;

    let ctx = EntryContext {
        args,
        cwd,
        absolute_path,
        prefix,
        signals: signals.clone(),
        local_tz,
        path_metadata_cache,
        #[cfg(unix)]
        user_group: UserGroupCache::default(),
    };

    if !use_threads {
        let mut hidden_dirs = Vec::new();

        let iter = paths_peek.filter_map(move |x| match x {
            Ok(entry) => {
                if check_hidden && should_skip_hidden(&entry, &mut hidden_dirs) {
                    return ctx
                        .signals
                        .check(&call_span)
                        .err()
                        .map(|err| Value::error(err, call_span));
                }

                Some(ctx.process_entry(entry))
            }
            Err(err) => Some(Value::error(err, call_span)),
        });

        return Ok(iter.into_pipeline_data(call_span, signals));
    }

    let count = std::thread::available_parallelism()
        .map_err(|err| {
            IoError::new_with_additional_context(
                err,
                call_span,
                None,
                "Could not get available parallelism",
            )
        })?
        .get();
    let pool = create_pool(count, call_span)?;
    let (tx, rx) = mpsc::channel();
    let hidden_dirs = Arc::new(Mutex::new(Vec::new()));

    pool.install(|| {
        rayon::spawn(move || {
            let result = paths_peek
                .par_bridge()
                .filter_map(move |x| match x {
                    Ok(entry) => {
                        if check_hidden {
                            let skip = {
                                let mut guard =
                                    hidden_dirs.lock().unwrap_or_else(|e| e.into_inner());
                                should_skip_hidden(&entry, &mut guard)
                            };
                            if skip {
                                return None;
                            }
                        }

                        Some(ctx.process_entry(entry))
                    }
                    Err(err) => Some(Value::error(err, call_span)),
                })
                .try_for_each(|stream| {
                    tx.send(stream).map_err(|e| {
                        ShellError::Generic(GenericError::new(
                            "Error streaming data",
                            e.to_string(),
                            call_span,
                        ))
                    })
                })
                .map_err(|err| {
                    ShellError::Generic(GenericError::new(
                        "Unable to create a rayon pool",
                        err.to_string(),
                        call_span,
                    ))
                });

            if let Err(error) = result {
                let _ = tx.send(Value::error(error, call_span));
            }
        });
    });

    Ok(rx.into_iter().into_pipeline_data(call_span, signals))
}

fn is_hidden_dir(dir: impl AsRef<Path>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        if let Ok(metadata) = dir.as_ref().metadata() {
            let attributes = metadata.file_attributes();
            // https://docs.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants
            (attributes & 0x2) != 0
        } else {
            false
        }
    }

    #[cfg(not(windows))]
    {
        dir.as_ref()
            .file_name()
            .map(|name| name.to_string_lossy().starts_with('.'))
            .unwrap_or(false)
    }
}

fn path_contains_hidden_folder(path: &Path, folders: &[PathBuf]) -> bool {
    folders.iter().any(|p| path.starts_with(p.as_path()))
}

/// Packs `std::fs::Metadata` into a platform-agnostic [`PackedPathMeta`] for
/// downstream `table` `LS_COLORS` rendering without a second `symlink_metadata` call.
fn packed_meta_from_metadata(md: &Metadata) -> PackedPathMeta {
    let ft = md.file_type();
    let file_type = if ft.is_dir() {
        PathFileType::Dir
    } else if ft.is_file() {
        PathFileType::File
    } else if ft.is_symlink() {
        PathFileType::Symlink
    } else {
        #[cfg(unix)]
        {
            if ft.is_fifo() {
                PathFileType::Fifo
            } else if ft.is_socket() {
                PathFileType::Socket
            } else if ft.is_block_device() {
                PathFileType::BlockDevice
            } else if ft.is_char_device() {
                PathFileType::CharDevice
            } else {
                PathFileType::Other
            }
        }
        #[cfg(not(unix))]
        {
            PathFileType::Other
        }
    };

    #[cfg(unix)]
    let (mode, has_multiple_links) = (md.mode(), md.nlink() > 1);
    #[cfg(not(unix))]
    let (mode, has_multiple_links) = (0, false);

    PackedPathMeta {
        file_type,
        mode,
        has_multiple_links,
    }
}

/// What [`get_file_type`] says of an entry, unless it is asked for the mime type of a file.
#[cfg(unix)]
const FILE_TYPES: &[&str] = &[
    "file",
    "dir",
    "symlink",
    "socket",
    "pipe",
    "char device",
    "block device",
];
#[cfg(not(unix))]
const FILE_TYPES: &[&str] = &["file", "dir", "symlink"];

pub fn get_file_type(md: &std::fs::Metadata, display_name: &str, use_mime_type: bool) -> String {
    let ft = md.file_type();
    let mut file_type = "unknown";
    if ft.is_dir() {
        file_type = "dir";
    } else if ft.is_file() {
        file_type = "file";
    } else if ft.is_symlink() {
        file_type = "symlink";
    } else {
        #[cfg(unix)]
        {
            if ft.is_block_device() {
                file_type = "block device";
            } else if ft.is_char_device() {
                file_type = "char device";
            } else if ft.is_fifo() {
                file_type = "pipe";
            } else if ft.is_socket() {
                file_type = "socket";
            }
        }
    }
    if use_mime_type && file_type == "file" {
        match mime_guess::from_path(display_name).first() {
            Some(mime_type) => mime_type.essence_str().to_string(),
            None => "unknown".to_string(),
        }
    } else {
        file_type.to_string()
    }
}

/// Escape control characters in filenames so they are displayed visibly
/// rather than being interpreted by the terminal.
///
/// Returns `Cow::Borrowed` when no control characters are present so callers can
/// avoid allocating a copy of the filename.
fn escape_filename_control_chars(name: &str) -> Cow<'_, str> {
    if !name.chars().any(|c| c.is_control()) {
        return Cow::Borrowed(name);
    }

    let mut buf = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() {
            buf.extend(c.escape_unicode());
        } else {
            buf.push(c);
        }
    }
    Cow::Owned(buf)
}

#[allow(clippy::too_many_arguments)]
fn dir_entry_dict(
    filename: &std::path::Path, // absolute path
    display_name: String,       // file name to be displayed
    is_valid_utf8_path: bool,
    metadata: Option<&std::fs::Metadata>,
    span: Span,
    long: bool,
    du: bool,
    signals: &Signals,
    use_mime_type: bool,
    full_symlink_target: bool,
    local_tz: &jiff::tz::TimeZone,
    path_metadata_cache: &PathMetadataCache,
    #[cfg(unix)] user_group: &UserGroupCache,
) -> Result<Value, ShellError> {
    #[cfg(windows)]
    if metadata.is_none() {
        return Ok(windows_helper::dir_entry_dict_windows_fallback(
            filename,
            display_name,
            span,
            long,
            local_tz,
        ));
    }

    let (escaped_owned, display_name_escaped) = match escape_filename_control_chars(&display_name) {
        Cow::Borrowed(_) => (None, false),
        Cow::Owned(escaped) => (Some(escaped), true),
    };

    if !display_name_escaped
        && is_valid_utf8_path
        && let Some(md) = metadata
    {
        path_metadata_cache.insert(&display_name, packed_meta_from_metadata(md), filename);
    }

    let type_val = match metadata {
        Some(md) => Value::string(get_file_type(md, &display_name, use_mime_type), span),
        None => Value::nothing(span),
    };

    let capacity = if long {
        if cfg!(unix) { 13 } else { 8 }
    } else {
        4
    };
    let mut record = Record::with_capacity(capacity);

    record.push(
        "name",
        Value::string(escaped_owned.unwrap_or(display_name), span),
    );
    record.push("type", type_val);

    if long && let Some(md) = metadata {
        record.push(
            "target",
            if md.file_type().is_symlink() {
                if let Ok(path_to_link) = filename.read_link() {
                    if full_symlink_target && let Some(parent) = filename.parent() {
                        Value::string(
                            expand_path_with(path_to_link, parent, true).to_string_lossy(),
                            span,
                        )
                    } else {
                        Value::string(path_to_link.to_string_lossy(), span)
                    }
                } else {
                    Value::string("Could not obtain target file's path", span)
                }
            } else {
                Value::nothing(span)
            },
        )
    }

    if long && let Some(md) = metadata {
        record.push("readonly", Value::bool(md.permissions().readonly(), span));

        #[cfg(unix)]
        {
            let mode = md.permissions().mode();
            record.push(
                "mode",
                Value::string(umask::Mode::from(mode).to_string(), span),
            );

            let nlinks = md.nlink();
            record.push("num_links", Value::int(nlinks as i64, span));

            let inode = md.ino();
            record.push("inode", Value::int(inode as i64, span));

            record.push("user", user_group.user_value(md.uid(), span));
            record.push("group", user_group.group_value(md.gid(), span));
        }
    }

    record.push(
        "size",
        if let Some(md) = metadata {
            let ft = md.file_type();
            #[cfg(unix)]
            let zero_sized =
                ft.is_fifo() || ft.is_socket() || ft.is_char_device() || ft.is_block_device();
            #[cfg(not(unix))]
            let zero_sized = false;

            if md.is_dir() {
                if du {
                    let params = DirBuilder::new(Span::new(0, 2), None, false, None, false);
                    // Fresh per directory: a link is counted once inside each
                    // directory whose size is reported here.
                    let mut seen = SeenSet::default();
                    let dir_size =
                        DirInfo::new(filename, &params, None, span, signals, &mut seen)?.get_size();

                    Value::filesize(dir_size as i64, span)
                } else {
                    Value::filesize(md.len() as i64, span)
                }
            } else if md.is_file() || ft.is_symlink() {
                // `md` is already symlink metadata on both Unix and Windows.
                Value::filesize(md.len() as i64, span)
            } else if zero_sized {
                Value::filesize(0, span)
            } else {
                Value::nothing(span)
            }
        } else {
            Value::nothing(span)
        },
    );

    if let Some(md) = metadata {
        if long {
            record.push("created", {
                let mut val = Value::nothing(span);
                if let Ok(c) = md.created()
                    && let Some(local) = try_convert_to_local_date_time(c, local_tz)
                {
                    val = Value::date(local, span);
                }
                val
            });

            record.push("accessed", {
                let mut val = Value::nothing(span);
                if let Ok(a) = md.accessed()
                    && let Some(local) = try_convert_to_local_date_time(a, local_tz)
                {
                    val = Value::date(local, span)
                }
                val
            });
        }

        record.push("modified", {
            let mut val = Value::nothing(span);
            if let Ok(m) = md.modified()
                && let Some(local) = try_convert_to_local_date_time(m, local_tz)
            {
                val = Value::date(local, span);
            }
            val
        })
    } else {
        if long {
            record.push("created", Value::nothing(span));
            record.push("accessed", Value::nothing(span));
        }

        record.push("modified", Value::nothing(span));
    }

    Ok(Value::record(record, span))
}

// TODO: can we get away from local times in `ls`? internals might be cleaner if we worked in UTC
// and left the conversion to local time to the display layer
fn try_convert_to_local_date_time(
    t: SystemTime,
    local_tz: &jiff::tz::TimeZone,
) -> Option<DateTime> {
    // An unset Windows file time (0) is 1601-01-01, 11644473600 seconds before the Unix epoch;
    // it has no local time to look up.
    const UNSET_FILE_TIME: std::time::Duration = std::time::Duration::from_secs(11_644_473_600);
    if t.duration_since(UNIX_EPOCH)
        .is_err_and(|before| before.duration() == UNSET_FILE_TIME)
    {
        return None;
    }
    DateTime::from_system_time_in_time_zone(t, local_tz)
}

// #[cfg(windows)] is just to make Clippy happy, remove if you ever want to use this on other platforms
#[cfg(windows)]
fn unix_time_to_local_date_time(secs: i64, local_tz: &jiff::tz::TimeZone) -> Option<DateTime> {
    DateTime::from_unix_seconds(secs, 0, jiff::tz::Offset::UTC).map(|dt| dt.to_time_zone(local_tz))
}

#[cfg(windows)]
mod windows_helper {
    use super::*;

    use nu_protocol::shell_error;
    use std::os::windows::prelude::OsStrExt;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FindClose,
        FindFirstFileW, WIN32_FIND_DATAW,
    };
    use windows::Win32::System::SystemServices::{
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
    };

    /// A secondary way to get file info on Windows, for when std::fs::symlink_metadata() fails.
    /// dir_entry_dict depends on metadata, but that can't be retrieved for some Windows system files:
    /// https://github.com/rust-lang/rust/issues/96980
    pub fn dir_entry_dict_windows_fallback(
        filename: &Path,
        display_name: String,
        span: Span,
        long: bool,
        local_tz: &jiff::tz::TimeZone,
    ) -> Value {
        let mut record = Record::with_capacity(if long { 8 } else { 4 });

        let name = match escape_filename_control_chars(&display_name) {
            Cow::Borrowed(_) => display_name,
            Cow::Owned(escaped) => escaped,
        };
        record.push("name", Value::string(name, span));

        let find_data = match find_first_file(filename, span) {
            Ok(fd) => fd,
            Err(e) => {
                // Sometimes this happens when the file name is not allowed on Windows (ex: ends with a '.', pipes)
                // For now, we just log it and give up on returning metadata columns
                // TODO: find another way to get this data (like cmd.exe, pwsh, and MINGW bash can)
                log::error!("ls: '{}' {}", filename.to_string_lossy(), e);
                return Value::record(record, span);
            }
        };

        record.push(
            "type",
            Value::string(get_file_type_windows_fallback(&find_data), span),
        );

        if long {
            record.push(
                "target",
                if is_symlink(&find_data) {
                    if let Ok(path_to_link) = filename.read_link() {
                        Value::string(path_to_link.to_string_lossy(), span)
                    } else {
                        Value::string("Could not obtain target file's path", span)
                    }
                } else {
                    Value::nothing(span)
                },
            );

            record.push(
                "readonly",
                Value::bool(
                    find_data.dwFileAttributes & FILE_ATTRIBUTE_READONLY.0 != 0,
                    span,
                ),
            );
        }

        let file_size = ((find_data.nFileSizeHigh as u64) << 32) | find_data.nFileSizeLow as u64;
        record.push("size", Value::filesize(file_size as i64, span));

        if long {
            record.push("created", {
                let mut val = Value::nothing(span);
                let seconds_since_unix_epoch = unix_time_from_filetime(&find_data.ftCreationTime);
                if let Some(local) =
                    unix_time_to_local_date_time(seconds_since_unix_epoch, local_tz)
                {
                    val = Value::date(local, span);
                }
                val
            });

            record.push("accessed", {
                let mut val = Value::nothing(span);
                let seconds_since_unix_epoch = unix_time_from_filetime(&find_data.ftLastAccessTime);
                if let Some(local) =
                    unix_time_to_local_date_time(seconds_since_unix_epoch, local_tz)
                {
                    val = Value::date(local, span);
                }
                val
            });
        }

        record.push("modified", {
            let mut val = Value::nothing(span);
            let seconds_since_unix_epoch = unix_time_from_filetime(&find_data.ftLastWriteTime);
            if let Some(local) = unix_time_to_local_date_time(seconds_since_unix_epoch, local_tz) {
                val = Value::date(local, span);
            }
            val
        });

        Value::record(record, span)
    }

    fn unix_time_from_filetime(ft: &FILETIME) -> i64 {
        /// January 1, 1970 as Windows file time
        const EPOCH_AS_FILETIME: u64 = 116444736000000000;
        const HUNDREDS_OF_NANOSECONDS: u64 = 10000000;

        let time_u64 = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        if time_u64 > 0 {
            let rel_to_linux_epoch = time_u64.saturating_sub(EPOCH_AS_FILETIME);
            let seconds_since_unix_epoch = rel_to_linux_epoch / HUNDREDS_OF_NANOSECONDS;
            return seconds_since_unix_epoch as i64;
        }
        0
    }

    // wrapper around the FindFirstFileW Win32 API
    fn find_first_file(filename: &Path, span: Span) -> Result<WIN32_FIND_DATAW, ShellError> {
        unsafe {
            let mut find_data = WIN32_FIND_DATAW::default();
            // The windows crate really needs a nicer way to do string conversions
            let filename_wide: Vec<u16> = filename
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            match FindFirstFileW(
                windows::core::PCWSTR(filename_wide.as_ptr()),
                &mut find_data,
            ) {
                Ok(handle) => {
                    // Don't forget to close the Find handle
                    // https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilew#remarks
                    // Assumption: WIN32_FIND_DATAW is a pure data struct, so we can let our
                    // find_data outlive the handle.
                    let _ = FindClose(handle);
                    Ok(find_data)
                }
                Err(e) => Err(ShellError::Io(IoError::new_with_additional_context(
                    shell_error::io::ErrorKind::from_std(std::io::ErrorKind::Other),
                    span,
                    PathBuf::from(filename),
                    format!("Could not read metadata: {e}"),
                ))),
            }
        }
    }

    fn get_file_type_windows_fallback(find_data: &WIN32_FIND_DATAW) -> String {
        if find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return "dir".to_string();
        }

        if is_symlink(find_data) {
            return "symlink".to_string();
        }

        "file".to_string()
    }

    fn is_symlink(find_data: &WIN32_FIND_DATAW) -> bool {
        if find_data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            // Follow Golang's lead in treating mount points as symlinks.
            // https://github.com/golang/go/blob/016d7552138077741a9c3fdadc73c0179f5d3ff7/src/os/types_windows.go#L104-L105
            if find_data.dwReserved0 == IO_REPARSE_TAG_SYMLINK
                || find_data.dwReserved0 == IO_REPARSE_TAG_MOUNT_POINT
            {
                return true;
            }
        }
        false
    }
}

fn read_dir(
    f: PathBuf,
    span: Span,
    use_threads: bool,
    skip_hidden: bool,
    signals: Signals,
    path_metadata_cache: &PathMetadataCache,
) -> Result<LsEntryIter, ShellError> {
    let dir_iter = f
        .read_dir()
        .map_err(|err| IoError::new(err, span, f.clone()))?;

    if !use_threads {
        let mut collected = Vec::new();
        for entry in dir_iter {
            signals.check(&span)?;
            match entry {
                Ok(entry) => {
                    let ls_entry = LsEntry::from_dir_entry(&entry);
                    if skip_hidden && ls_entry.is_hidden() {
                        continue;
                    }
                    collected.push(Ok(ls_entry));
                }
                Err(err) => {
                    collected.push(Err(ShellError::from(IoError::new(err, span, f.clone()))));
                }
            }
        }
        signals.check(&span)?;
        // Every entry shares the same parent directory `f`, so comparing `file_name()`
        // matches `Path::cmp` without re-parsing identical parent components O(N log N) times.
        collected.sort_by(|a, b| match (a, b) {
            (Ok(a), Ok(b)) => a.path.file_name().cmp(&b.path.file_name()),
            (Ok(_), Err(_)) => Ordering::Greater,
            (Err(_), Ok(_)) => Ordering::Less,
            (Err(_), Err(_)) => Ordering::Equal,
        });
        path_metadata_cache.reserve(collected.len());
        return Ok(Box::new(collected.into_iter()));
    }

    let items = dir_iter.filter_map(move |d| {
        if let Err(err) = signals.check(&span) {
            return Some(Err(err));
        }
        match d {
            Ok(entry) => {
                let ls_entry = LsEntry::from_dir_entry(&entry);
                if skip_hidden && ls_entry.is_hidden() {
                    return None;
                }
                Some(Ok(ls_entry))
            }
            Err(err) => Some(Err(ShellError::from(IoError::new(err, span, f.clone())))),
        }
    });
    Ok(Box::new(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_filename_control_chars_renders_control_chars_visibly() {
        // Normal filenames pass through unchanged (zero-copy borrow)
        assert!(matches!(
            escape_filename_control_chars("hello.txt"),
            Cow::Borrowed("hello.txt")
        ));
        // ESC (0x1b) is escaped to its unicode representation
        assert_eq!(escape_filename_control_chars("hooks\x1bE"), "hooks\\u{1b}E");
        // NUL byte
        assert_eq!(
            escape_filename_control_chars("file\x00name"),
            "file\\u{0}name"
        );
        // Multiple control characters
        assert_eq!(
            escape_filename_control_chars("\x01a\x02b"),
            "\\u{1}a\\u{2}b"
        );
    }

    #[test]
    fn display_name_returns_dot_when_path_equals_cwd_prefix() {
        let cwd = PathBuf::from("/tmp/work");
        let ctx = EntryContext {
            args: Args {
                all: false,
                long: false,
                short_names: false,
                full_paths: false,
                du: false,
                directory: false,
                use_mime_type: false,
                use_threads: false,
                call_span: Span::test_data(),
            },
            cwd: cwd.clone(),
            absolute_path: false,
            prefix: Some((cwd.clone(), PathBuf::new())),
            signals: Signals::empty(),
            local_tz: jiff::tz::TimeZone::UTC,
            path_metadata_cache: PathMetadataCache::default(),
            #[cfg(unix)]
            user_group: UserGroupCache::default(),
        };

        assert_eq!(ctx.display_name(&cwd).unwrap(), ".");
        assert_eq!(ctx.display_name(&cwd.join("foo.rs")).unwrap(), "foo.rs");
    }

    #[cfg(unix)]
    #[test]
    fn user_group_cache_memoizes_hits_and_misses() {
        let cache = UserGroupCache::default();
        let mut calls = 0;

        let first_hit = UserGroupCache::lookup_value(&cache.users, 1000, Span::test_data(), |id| {
            calls += 1;
            assert_eq!(id, 1000);
            Some("alice".into())
        });
        assert_eq!(first_hit, Value::test_string("alice"));
        assert_eq!(calls, 1);

        let second_hit =
            UserGroupCache::lookup_value(&cache.users, 1000, Span::test_data(), |_| {
                calls += 1;
                Some("should_not_run".into())
            });
        assert_eq!(second_hit, Value::test_string("alice"));
        assert_eq!(calls, 1);

        let first_miss =
            UserGroupCache::lookup_value(&cache.groups, 9999, Span::test_data(), |id| {
                calls += 1;
                assert_eq!(id, 9999);
                None
            });
        assert_eq!(first_miss, Value::test_int(9999));
        assert_eq!(calls, 2);

        let second_miss =
            UserGroupCache::lookup_value(&cache.groups, 9999, Span::test_data(), |_| {
                calls += 1;
                Some("should_not_run".into())
            });
        assert_eq!(second_miss, Value::test_int(9999));
        assert_eq!(calls, 2);
    }
}
