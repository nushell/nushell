use super::util::try_interaction;
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_path::expand_path_with;
use nu_protocol::{
    NuGlob, Signals,
    shell_error::{self, generic::GenericError, io::IoError},
};
#[cfg(unix)]
use std::os::unix::prelude::FileTypeExt;
use std::{
    collections::HashMap,
    fs::FileType,
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
};

const TRASH_SUPPORTED: bool = cfg!(all(
    feature = "trash-support",
    not(any(target_os = "android", target_os = "ios"))
));

/// How many times `rm -r` tries to remove one directory tree before it reports
/// "Directory not empty".
const REMOVE_DIR_ATTEMPTS: usize = 3;

/// Calls `remove` again while it fails with [`ErrorKind::DirectoryNotEmpty`], up to
/// [`REMOVE_DIR_ATTEMPTS`] calls in all.
///
/// [`std::fs::remove_dir_all`] deletes each directory's entries while it reads them and
/// stops at the first error. On macOS one pass can end with "Directory not empty" and leave
/// part of the tree behind, while a second call removes the rest (#19599). Each call opens
/// every directory again. A retry that finds the tree already gone counts as success, since
/// an earlier call removed part of it.
///
/// Each retry walks the whole tree again, so `signals` is checked before every retry. On an
/// interrupt the outer `Err` is [`ShellError::Interrupted`] at `span`, and no further call is
/// made. The first call's result is returned as-is, because the caller checks `signals`
/// before it.
fn retry_on_not_empty(
    signals: &Signals,
    span: Span,
    mut remove: impl FnMut() -> std::io::Result<()>,
) -> Result<std::io::Result<()>, ShellError> {
    let mut result = remove();
    for _ in 1..REMOVE_DIR_ATTEMPTS {
        if !matches!(&result, Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty) {
            break;
        }
        signals.check(&span)?;
        result = match remove() {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    Ok(result)
}

#[derive(Clone)]
pub struct Rm;

impl Command for Rm {
    fn name(&self) -> &str {
        "rm"
    }

    fn description(&self) -> &str {
        "Remove files and directories."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["delete", "remove", "del", "erase"]
    }

    fn signature(&self) -> Signature {
        Signature::build("rm")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (
                    Type::Nothing,
                    Type::Table(
                        vec![
                            ("path".to_string(), Type::String),
                            ("deleted".to_string(), Type::Bool),
                            (
                                "error".to_string(),
                                Type::one_of([Type::Nothing, Type::String]),
                            ),
                        ]
                        .into(),
                    ),
                ),
            ])
            .rest("paths", SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]), "The file paths(s) to remove.")
            .switch(
                "trash",
                "Move to the platform's trash instead of permanently deleting. not used on android and ios.",
                Some('t'),
            )
            .switch(
                "permanent",
                "Delete permanently, ignoring the 'always_trash' config option. always enabled on android and ios.",
                Some('p'),
            )
            .switch("recursive", "Delete subdirectories recursively.", Some('r'))
            .switch("force", "Suppress error when no file.", Some('f'))
            .switch("verbose", "Return a table for each processed path.", Some('v'))
            .switch("interactive", "Ask user to confirm action.", Some('i'))
            .switch(
                "interactive-once",
                "Ask user to confirm action only once.",
                Some('I'),
            )
            .switch("all", "Let glob patterns match hidden names (those starting with '.') at any depth.", Some('a'))
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        rm(engine_state, stack, call)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        let mut examples = vec![Example {
            description: "Delete, or move a file to the trash (based on the 'always_trash' config option).",
            example: "rm file.txt",
            result: None,
        }];
        if TRASH_SUPPORTED {
            examples.append(&mut vec![
                Example {
                    description: "Move a file to the trash.",
                    example: "rm --trash file.txt",
                    result: None,
                },
                Example {
                    description:
                        "Delete a file permanently, even if the 'always_trash' config option is true.",
                    example: "rm --permanent file.txt",
                    result: None,
                },
            ]);
        }
        examples.push(Example {
            description: "Delete a file, ignoring 'file not found' errors.",
            example: "rm --force file.txt",
            result: None,
        });
        examples.push(Example {
            description: "Recursively delete a directory and list every processed path.",
            example: "rm -rv dir",
            result: None,
        });
        examples.push(Example {
            description: "Delete all 0KB files in the current directory.",
            example: "ls | where size == 0KB and type == file | each { rm $in.name } | null",
            result: None,
        });
        examples
    }
}

fn rm(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let trash = call.has_flag(engine_state, stack, "trash")?;
    let permanent = call.has_flag(engine_state, stack, "permanent")?;
    let recursive = call.has_flag(engine_state, stack, "recursive")?;
    let force = call.has_flag(engine_state, stack, "force")?;
    let verbose = call.has_flag(engine_state, stack, "verbose")?;
    let interactive = call.has_flag(engine_state, stack, "interactive")?;
    let interactive_once = call.has_flag(engine_state, stack, "interactive-once")? && !interactive;
    if interactive || interactive_once {
        stack.require_stdin(call.head)?;
    }
    let all = call.has_flag(engine_state, stack, "all")?;
    let paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;

    if paths.is_empty() {
        return Err(ShellError::MissingParameter {
            param_name: "requires file paths".to_string(),
            span: call.head,
        });
    }

    let mut unique_argument_check = None;

    let currentdir_path = engine_state.cwd(Some(stack))?.into_std_path_buf();

    let home: Option<String> = nu_path::home_dir().map(|path| {
        {
            if path.exists() {
                nu_path::absolute_with(&path, &currentdir_path).unwrap_or(path.into())
            } else {
                path.into()
            }
        }
        .to_string_lossy()
        .into()
    });

    for path in &paths {
        if let Some(ref home) = home
            && expand_path_with(path.item.as_ref(), &currentdir_path, path.item.is_expand())
                .to_string_lossy()
                .as_ref()
                == home.as_str()
        {
            unique_argument_check = Some(path.span);
        }
    }

    let span = call.head;
    let rm_always_trash = stack.get_config(engine_state).rm.always_trash;

    if !TRASH_SUPPORTED {
        if rm_always_trash {
            return Err(ShellError::Generic(GenericError::new(
                "Cannot execute `rm`; the current configuration specifies \
                    `always_trash = true`, but the current nu executable was not \
                    built with feature `trash_support`.",
                "trash required to be true but not supported",
                span,
            )));
        } else if trash {
            return Err(ShellError::Generic(GenericError::new(
                "Cannot execute `rm` with option `--trash`; feature `trash-support` not enabled or on an unsupported platform",
                "this option is only available if nu is built with the `trash-support` feature and the platform supports trash",
                span,
            )));
        }
    }

    if paths.is_empty() {
        return Err(ShellError::Generic(GenericError::new(
            "rm requires target paths",
            "needs parameter",
            span,
        )));
    }

    if unique_argument_check.is_some() && !(interactive_once || interactive) {
        return Err(ShellError::Generic(GenericError::new(
            "You are trying to remove your home dir",
            "If you really want to remove your home dir, please use -I or -i",
            unique_argument_check.unwrap_or(call.head),
        )));
    }

    let mut all_targets: HashMap<PathBuf, Span> = HashMap::new();
    let mut verbose_out = Vec::new();
    let mut first_error = None;
    let mut collect_rm_result =
        |path: String, deleted: bool, err: Option<ShellError>, span: Span| {
            if verbose {
                let error = err.map_or_else(
                    || Value::nothing(span),
                    |err| Value::string(err.to_string(), span),
                );
                verbose_out.push(
                    record! {
                        "path" => Value::string(path, span),
                        "deleted" => Value::bool(deleted, span),
                        "error" => error,
                    }
                    .into_value(span),
                );
            } else if let Some(err) = err {
                if first_error.is_none() {
                    first_error = Some(err);
                } else {
                    nu_protocol::report_shell_error(Some(&*stack), engine_state, &err);
                }
            }
        };

    let glob_options = if all {
        None
    } else {
        let glob_options = MatchOptions {
            require_literal_leading_dot: true,
            ..Default::default()
        };

        Some(glob_options)
    };

    for target in paths {
        let path = expand_path_with(
            target.item.as_ref(),
            &currentdir_path,
            target.item.is_expand(),
        );
        let path_string = path.to_string_lossy().into_owned();

        // `rm link/` where `link` is a symlink to a directory
        // should error with "is a directory" rather than removing the underlying directory.
        // A trailing slash forces dereferencing the symlink, which rm should not do.
        let raw = target.item.as_ref();
        if raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR) {
            let without_sep = raw
                .trim_end_matches('/')
                .trim_end_matches(std::path::MAIN_SEPARATOR);
            let symlink_check =
                expand_path_with(without_sep, &currentdir_path, target.item.is_expand());
            if symlink_check
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                collect_rm_result(
                    raw.to_string(),
                    false,
                    Some(ShellError::Generic(
                        GenericError::new(
                            format!("Cannot remove `{}`: is a directory", raw),
                            "is a directory",
                            target.span,
                        )
                        .with_help(format!(
                            "use `rm {}` without the trailing slash to remove the symlink itself",
                            without_sep
                        )),
                    )),
                    call.head,
                );
                continue;
            }
        }

        if currentdir_path.to_string_lossy() == path.to_string_lossy()
            || currentdir_path.starts_with(format!("{}{}", target.item, std::path::MAIN_SEPARATOR))
        {
            collect_rm_result(
                path_string,
                false,
                Some(ShellError::Generic(GenericError::new(
                    "Cannot remove any parent directory",
                    "cannot remove any parent directory",
                    target.span,
                ))),
                call.head,
            );
            continue;
        }

        match nu_engine::glob_from(
            &target,
            &currentdir_path,
            call.head,
            glob_options,
            engine_state.signals().clone(),
        ) {
            Ok((prefix, files)) => {
                let mut target_exists = false;
                let mut saw_glob_error = false;

                for file in files {
                    match file {
                        Ok(f) => {
                            // It is not appropriate to try and remove the
                            // current directory or its parent when using
                            // glob patterns. Split on every platform separator,
                            // since glob results use `\` on Windows.
                            let name = f.display().to_string();
                            if matches!(
                                name.rsplit(std::path::is_separator).next(),
                                Some("." | "..")
                            ) {
                                continue;
                            }

                            // Nor the directory a glob starts from: dc-glob's `**` matches it,
                            // and removing it would take its hidden files along.
                            if prefix.as_deref() == Some(f.as_path()) {
                                continue;
                            }

                            target_exists = true;
                            all_targets
                                .entry(nu_path::expand_path_with(
                                    f,
                                    &currentdir_path,
                                    target.item.is_expand(),
                                ))
                                .or_insert_with(|| target.span);
                        }
                        Err(e) => {
                            saw_glob_error = true;
                            collect_rm_result(
                                path_string.clone(),
                                false,
                                Some(ShellError::Generic(GenericError::new(
                                    format!("Could not remove {:}", path.to_string_lossy()),
                                    e.to_string(),
                                    target.span,
                                ))),
                                call.head,
                            );
                        }
                    }
                }

                if !target_exists && !saw_glob_error && !force {
                    collect_rm_result(
                        path_string,
                        false,
                        Some(ShellError::Generic(GenericError::new(
                            "File(s) not found",
                            "File(s) not found",
                            target.span,
                        ))),
                        call.head,
                    );
                }
            }
            Err(e) => {
                // glob_from may canonicalize path and return an error when a directory is not found
                // nushell should suppress the error if `--force` is used.
                if !(force
                    && matches!(
                        e,
                        ShellError::Io(IoError {
                            kind: shell_error::io::ErrorKind::Std(std::io::ErrorKind::NotFound, ..),
                            ..
                        })
                    ))
                {
                    collect_rm_result(path_string, false, Some(e), call.head);
                }
            }
        };
    }

    if interactive_once && !all_targets.is_empty() {
        let (interaction, confirmed) = match try_interaction(
            interactive_once,
            format!("rm: remove {} files? ", all_targets.len()),
            call.head,
        ) {
            Ok(answer) => answer,
            Err(err) => {
                return stop_early(err, first_error, &verbose_out, engine_state, stack);
            }
        };
        if let Err(e) = interaction {
            return Err(ShellError::Generic(GenericError::new_internal(
                format!("Error during interaction: {e:}"),
                "could not move",
            )));
        } else if !confirmed {
            if verbose {
                return Ok(PipelineData::value(
                    Value::list(verbose_out, call.head),
                    None,
                ));
            }
            return first_error.map_or_else(|| Ok(PipelineData::empty()), Err);
        }
    }

    for (f, span) in all_targets {
        if let Err(err) = engine_state.signals().check(&call.head) {
            return stop_early(err, first_error, &verbose_out, engine_state, stack);
        }

        let is_empty = || match f.read_dir() {
            Ok(mut p) => p.next().is_none(),
            Err(_) => false,
        };

        let metadata = f.symlink_metadata();
        // Another task may have removed the path after it was collected; `--force`
        // ignores files that no longer exist.
        if matches!(&metadata, Err(e) if force && e.kind() == ErrorKind::NotFound) {
            continue;
        }
        if let Ok(metadata) = metadata {
            #[cfg(unix)]
            let is_socket = metadata.file_type().is_socket();
            #[cfg(unix)]
            let is_fifo = metadata.file_type().is_fifo();

            #[cfg(not(unix))]
            let is_socket = false;
            #[cfg(not(unix))]
            let is_fifo = false;

            if metadata.is_file()
                || metadata.file_type().is_symlink()
                || recursive
                || is_socket
                || is_fifo
                || is_empty()
            {
                let (interaction, confirmed) = match try_interaction(
                    interactive,
                    format!("rm: remove '{}'? ", f.to_string_lossy()),
                    call.head,
                ) {
                    Ok(answer) => answer,
                    Err(err) => {
                        return stop_early(err, first_error, &verbose_out, engine_state, stack);
                    }
                };

                if let Err(e) = interaction {
                    let error = ShellError::Io(IoError::new_with_additional_context(
                        shell_error::io::ErrorKind::from_std(ErrorKind::Other),
                        span,
                        f.clone(),
                        e.to_string(),
                    ));
                    collect_rm_result(
                        f.to_string_lossy().into_owned(),
                        false,
                        Some(error),
                        call.head,
                    );
                    continue;
                }

                if interactive && !confirmed {
                    collect_rm_result(f.to_string_lossy().into_owned(), false, None, call.head);
                    continue;
                }

                if TRASH_SUPPORTED && (trash || (rm_always_trash && !permanent)) {
                    #[cfg(all(
                        feature = "trash-support",
                        not(any(target_os = "android", target_os = "ios"))
                    ))]
                    {
                        let mut ctx = VerboseRmContext {
                            span,
                            force,
                            signals: engine_state.signals(),
                            head_span: call.head,
                            on_result: |path, deleted, err| {
                                collect_rm_result(path, deleted, err, call.head);
                            },
                        };
                        let list_descendants =
                            verbose && recursive && !metadata.is_symlink() && metadata.is_dir();
                        if let Err(err) = ctx.trash_path(&f, list_descendants, |p| {
                            trash::delete(p)
                                .map_err(|e: trash::Error| format!("{e:?}\nTry '--permanent' flag"))
                        }) {
                            return stop_early(err, first_error, &verbose_out, engine_state, stack);
                        }
                        continue;
                    }

                    // Should not be reachable since we error earlier if
                    // these options are given on an unsupported platform
                    #[cfg(any(
                        not(feature = "trash-support"),
                        target_os = "android",
                        target_os = "ios"
                    ))]
                    {
                        unreachable!()
                    }
                }

                let is_non_dir =
                    metadata.is_symlink() || metadata.is_file() || is_socket || is_fifo;
                if verbose && recursive && !is_non_dir {
                    let mut ctx = VerboseRmContext {
                        span,
                        force,
                        signals: engine_state.signals(),
                        head_span: call.head,
                        on_result: |path, deleted, err| {
                            collect_rm_result(path, deleted, err, call.head);
                        },
                    };
                    if let Err(err) = ctx.remove_dir_recursive(&f) {
                        return stop_early(err, first_error, &verbose_out, engine_state, stack);
                    }
                    continue;
                }

                let result = if metadata.is_symlink() {
                    remove_symlink(&f, &metadata.file_type())
                } else if metadata.is_file() || is_socket || is_fifo {
                    std::fs::remove_file(&f)
                } else {
                    match retry_on_not_empty(engine_state.signals(), call.head, || {
                        std::fs::remove_dir_all(&f)
                    }) {
                        Ok(result) => result,
                        Err(err) => {
                            return stop_early(err, first_error, &verbose_out, engine_state, stack);
                        }
                    }
                };

                if let Err(e) = result {
                    // The entry may have disappeared between inspecting and removing it,
                    // for example when parallel `rm` calls remove a directory and its children.
                    if !(force && e.kind() == ErrorKind::NotFound) {
                        let original_error = e.to_string();
                        let error = ShellError::Io(IoError::new_with_additional_context(
                            e,
                            span,
                            f.clone(),
                            original_error,
                        ));
                        collect_rm_result(
                            f.to_string_lossy().into_owned(),
                            false,
                            Some(error),
                            call.head,
                        );
                    }
                } else {
                    collect_rm_result(f.to_string_lossy().into_owned(), true, None, call.head);
                }
            } else {
                let error = format!("Cannot remove {:}. try --recursive", f.to_string_lossy());
                collect_rm_result(
                    f.to_string_lossy().into_owned(),
                    false,
                    Some(ShellError::Generic(GenericError::new(
                        error,
                        "cannot remove non-empty directory",
                        span,
                    ))),
                    call.head,
                );
            }
        } else {
            let error = format!("no such file or directory: {:}", f.to_string_lossy());
            collect_rm_result(
                f.to_string_lossy().into_owned(),
                false,
                Some(ShellError::Generic(GenericError::new(
                    error,
                    "no such file or directory",
                    span,
                ))),
                call.head,
            );
        }
    }

    if verbose {
        Ok(PipelineData::value(
            Value::list(verbose_out, call.head),
            None,
        ))
    } else if let Some(err) = first_error {
        Err(err)
    } else {
        Ok(PipelineData::empty())
    }
}

fn remove_symlink(path: &Path, file_type: &FileType) -> std::io::Result<()> {
    // In Windows, a symlink pointing to a directory can be removed using
    // `std::fs::remove_dir` instead of `std::fs::remove_file`.
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if file_type.is_symlink_dir() {
            return std::fs::remove_dir(path);
        }
    }
    #[cfg(not(windows))]
    let _ = file_type;

    std::fs::remove_file(path)
}

#[cfg(windows)]
fn is_windows_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    path.symlink_metadata()
        .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_path: &Path) -> bool {
    false
}

/// One directory currently being traversed by [`VerboseRmContext::remove_dir_recursive`].
struct DirFrame {
    path: PathBuf,
    entries: std::vec::IntoIter<std::fs::DirEntry>,
    attempt: usize,
    had_child_error: bool,
}

enum OpenDirOutcome {
    Frame(DirFrame),
    Done { succeeded: bool },
}

/// Shared state for per-entry verbose removal (permanent recursive walk and trash listing).
struct VerboseRmContext<'a, F> {
    span: Span,
    force: bool,
    signals: &'a Signals,
    head_span: Span,
    on_result: F,
}

impl<F> VerboseRmContext<'_, F>
where
    F: FnMut(String, bool, Option<ShellError>),
{
    fn check_signals(&self) -> Result<(), ShellError> {
        self.signals.check(&self.head_span)
    }

    fn record_ok(&mut self, path: &Path) {
        (self.on_result)(path.to_string_lossy().into_owned(), true, None);
    }

    fn record_io_error(&mut self, path: &Path, err: Error) {
        let original_error = err.to_string();
        let error = ShellError::Io(IoError::new_with_additional_context(
            err,
            self.span,
            path.to_path_buf(),
            original_error,
        ));
        (self.on_result)(path.to_string_lossy().into_owned(), false, Some(error));
    }

    /// On Windows, a directory junction (mount point) reports `is_dir() == true` and
    /// `is_symlink() == false`. Try `remove_dir` directly on reparse points so junctions
    /// are unlinked without descending into their targets. If `remove_dir` reports
    /// `DirectoryNotEmpty` (for example a non-empty cloud placeholder folder), return `None`
    /// so the caller recurses into it normally.
    fn try_remove_reparse_dir(&mut self, path: &Path) -> Option<bool> {
        if !is_windows_reparse_point(path) {
            return None;
        }
        match std::fs::remove_dir(path) {
            Ok(()) => {
                self.record_ok(path);
                Some(true)
            }
            Err(e) if self.force && e.kind() == ErrorKind::NotFound => Some(true),
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => None,
            Err(e) => {
                self.record_io_error(path, e);
                Some(false)
            }
        }
    }

    /// Removes one non-directory entry (regular file, symlink, socket, fifo) and reports it.
    /// Returns `false` if removal failed with a reported error.
    fn remove_non_dir(&mut self, path: &Path, file_type: &FileType) -> bool {
        let result = if file_type.is_symlink() {
            remove_symlink(path, file_type)
        } else {
            std::fs::remove_file(path)
        };
        match result {
            Ok(()) => {
                self.record_ok(path);
                true
            }
            Err(e) if self.force && e.kind() == ErrorKind::NotFound => true,
            Err(e) => {
                self.record_io_error(path, e);
                false
            }
        }
    }

    /// Reads all entries of `path` up front so the `ReadDir` handle is dropped before any
    /// entry is unlinked (avoiding the macOS directory-mutation race, #19599, and keeping
    /// at most one directory descriptor open across deeply nested trees).
    fn open_dir_frame(
        &mut self,
        path: PathBuf,
        attempt: usize,
    ) -> Result<OpenDirOutcome, ShellError> {
        self.check_signals()?;
        if attempt == 0
            && let Some(succeeded) = self.try_remove_reparse_dir(&path)
        {
            return Ok(OpenDirOutcome::Done { succeeded });
        }

        let read_dir = match std::fs::read_dir(&path) {
            Ok(rd) => rd,
            Err(e) if attempt > 0 && e.kind() == ErrorKind::NotFound => {
                self.record_ok(&path);
                return Ok(OpenDirOutcome::Done { succeeded: true });
            }
            Err(e) if self.force && e.kind() == ErrorKind::NotFound => {
                return Ok(OpenDirOutcome::Done { succeeded: true });
            }
            Err(read_err) => {
                // On Unix, an empty directory without read permission (e.g. mode 000) can
                // still be removed directly if its parent directory is writable.
                if attempt == 0 && read_err.kind() == ErrorKind::PermissionDenied {
                    match std::fs::remove_dir(&path) {
                        Ok(()) => {
                            self.record_ok(&path);
                            return Ok(OpenDirOutcome::Done { succeeded: true });
                        }
                        Err(e) if self.force && e.kind() == ErrorKind::NotFound => {
                            return Ok(OpenDirOutcome::Done { succeeded: true });
                        }
                        Err(_) => {}
                    }
                }
                self.record_io_error(&path, read_err);
                return Ok(OpenDirOutcome::Done { succeeded: false });
            }
        };

        let mut entries = Vec::new();
        let mut had_child_error = false;
        for entry in read_dir {
            self.check_signals()?;
            match entry {
                Ok(entry) => entries.push(entry),
                Err(e) if self.force && e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    had_child_error = true;
                    self.record_io_error(&path, e);
                }
            }
        }

        Ok(OpenDirOutcome::Frame(DirFrame {
            path,
            entries: entries.into_iter(),
            attempt,
            had_child_error,
        }))
    }

    /// Recursively removes `dir` in depth-first post-order (children before their parent)
    /// and reports every processed file, symlink, and subdirectory.
    fn remove_dir_recursive(&mut self, dir: &Path) -> Result<(), ShellError> {
        let mut stack = match self.open_dir_frame(dir.to_path_buf(), 0)? {
            OpenDirOutcome::Frame(frame) => vec![frame],
            OpenDirOutcome::Done { .. } => return Ok(()),
        };

        while let Some(frame) = stack.last_mut() {
            if let Some(entry) = frame.entries.next() {
                self.check_signals()?;
                let entry_path = entry.path();
                let file_type = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(e) if self.force && e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => {
                        frame.had_child_error = true;
                        self.record_io_error(&entry_path, e);
                        continue;
                    }
                };

                if file_type.is_symlink() || !file_type.is_dir() {
                    if !self.remove_non_dir(&entry_path, &file_type) {
                        frame.had_child_error = true;
                    }
                } else {
                    match self.open_dir_frame(entry_path, 0)? {
                        OpenDirOutcome::Frame(child) => stack.push(child),
                        OpenDirOutcome::Done { succeeded } => {
                            if !succeeded {
                                frame.had_child_error = true;
                            }
                        }
                    }
                }
            } else {
                self.check_signals()?;
                match std::fs::remove_dir(&frame.path) {
                    Ok(()) => {
                        self.record_ok(&frame.path);
                        stack.pop();
                    }
                    Err(e) if frame.attempt > 0 && e.kind() == ErrorKind::NotFound => {
                        self.record_ok(&frame.path);
                        stack.pop();
                    }
                    Err(e) if self.force && e.kind() == ErrorKind::NotFound => {
                        stack.pop();
                    }
                    Err(e)
                        if !frame.had_child_error
                            && e.kind() == ErrorKind::DirectoryNotEmpty
                            && frame.attempt + 1 < REMOVE_DIR_ATTEMPTS =>
                    {
                        let path = frame.path.clone();
                        let next_attempt = frame.attempt + 1;
                        match self.open_dir_frame(path, next_attempt)? {
                            OpenDirOutcome::Frame(retry_frame) => {
                                *frame = retry_frame;
                            }
                            OpenDirOutcome::Done { succeeded } => {
                                stack.pop();
                                if !succeeded && let Some(parent) = stack.last_mut() {
                                    parent.had_child_error = true;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        self.record_io_error(&frame.path, e);
                        stack.pop();
                        if let Some(parent) = stack.last_mut() {
                            parent.had_child_error = true;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Moves `path` to the trash as a single item so directory structure is preserved in
    /// the trash. When `list_descendants` is true (i.e. `rm -rtv` on a directory), pre-collects
    /// descendant paths without following symlinks and reports them only if trashing succeeds.
    #[cfg(any(
        test,
        all(
            feature = "trash-support",
            not(any(target_os = "android", target_os = "ios"))
        )
    ))]
    fn trash_path(
        &mut self,
        path: &Path,
        list_descendants: bool,
        delete: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), ShellError> {
        let descendants = if list_descendants {
            collect_descendants_for_trash(path, self.signals, self.head_span)?
        } else {
            Vec::new()
        };
        self.check_signals()?;

        match delete(path) {
            Ok(()) => {
                for descendant in descendants {
                    self.record_ok(&descendant);
                }
                self.record_ok(path);
            }
            Err(msg) => {
                let error = ShellError::Io(IoError::new_with_additional_context(
                    shell_error::io::ErrorKind::from_std(ErrorKind::Other),
                    self.span,
                    path.to_path_buf(),
                    msg,
                ));
                (self.on_result)(path.to_string_lossy().into_owned(), false, Some(error));
            }
        }
        Ok(())
    }
}

/// Collects all entries under `dir` (excluding `dir` itself) in bottom-up order without
/// following symlinks or Windows directory junctions.
///
/// Read errors on subdirectories are ignored because the OS trash operation itself
/// determines whether moving `dir` succeeds.
#[cfg(any(
    test,
    all(
        feature = "trash-support",
        not(any(target_os = "android", target_os = "ios"))
    )
))]
fn collect_descendants_for_trash(
    dir: &Path,
    signals: &Signals,
    head_span: Span,
) -> Result<Vec<PathBuf>, ShellError> {
    let mut descendants = Vec::new();
    if is_windows_reparse_point(dir) {
        return Ok(descendants);
    }

    let mut stack = vec![(dir.to_path_buf(), false)];
    while let Some((path, visited)) = stack.pop() {
        signals.check(&head_span)?;
        if visited {
            if path != dir {
                descendants.push(path);
            }
            continue;
        }
        stack.push((path.clone(), true));

        let Ok(read_dir) = std::fs::read_dir(&path) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in read_dir {
            signals.check(&head_span)?;
            let Ok(entry) = entry else {
                continue;
            };
            let entry_path = entry.path();
            let is_real_dir = entry.file_type().is_ok_and(|ft| {
                !ft.is_symlink() && ft.is_dir() && !is_windows_reparse_point(&entry_path)
            });
            if is_real_dir {
                subdirs.push(entry_path);
            } else {
                descendants.push(entry_path);
            }
        }
        for subdir in subdirs {
            stack.push((subdir, false));
        }
    }
    Ok(descendants)
}

/// `rm` keeps the first error, or with `--verbose` the table of results, to return it at the end.
/// When it stops early because of `err`, print them instead, so they aren't lost.
fn stop_early(
    err: ShellError,
    first_error: Option<ShellError>,
    verbose_out: &[Value],
    engine_state: &EngineState,
    stack: &Stack,
) -> Result<PipelineData, ShellError> {
    if let Some(first_error) = first_error {
        nu_protocol::report_shell_error(Some(stack), engine_state, &first_error);
    }
    for row in verbose_out.iter().filter_map(|row| row.as_record().ok()) {
        let path = row.get("path").and_then(|path| path.as_str().ok());
        let error = row.get("error").and_then(|error| error.as_str().ok());
        let deleted = row.get("deleted").is_some_and(Value::is_true);
        match (path, error) {
            (Some(path), Some(error)) => eprintln!("rm: could not remove '{path}': {error}"),
            (Some(path), None) if deleted => eprintln!("rm: removed '{path}'"),
            _ => {}
        }
    }
    Err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    use ErrorKind::{DirectoryNotEmpty, NotFound, PermissionDenied};
    use std::sync::{Arc, atomic::AtomicBool};

    /// Runs [`retry_on_not_empty`] with a fake removal that returns `results` in order,
    /// one per call. Returns the outcome and how many calls were made.
    fn run_with(
        signals: &Signals,
        results: &[Result<(), ErrorKind>],
    ) -> (Result<std::io::Result<()>, ShellError>, usize) {
        let mut calls = 0;
        let result = retry_on_not_empty(signals, Span::test_data(), || {
            calls += 1;
            results[calls - 1].map_err(Error::from)
        });
        (result, calls)
    }

    /// [`run_with`] without an interrupt. Returns the error kind and how many calls were made.
    fn run(results: &[Result<(), ErrorKind>]) -> (Result<(), ErrorKind>, usize) {
        let (result, calls) = run_with(&Signals::empty(), results);
        let result = result.expect("not interrupted");
        (result.map_err(|e| e.kind()), calls)
    }

    /// Signals with Ctrl-C already pressed.
    fn interrupted() -> Signals {
        Signals::new(Arc::new(AtomicBool::new(true)))
    }

    #[test]
    fn interrupt_stops_the_retry() {
        let (result, calls) = run_with(&interrupted(), &[Err(DirectoryNotEmpty)]);
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(calls, 1);
    }

    #[test]
    fn interrupt_keeps_a_first_call_result_that_needs_no_retry() {
        for first in [Ok(()), Err(PermissionDenied)] {
            let (result, calls) = run_with(&interrupted(), &[first]);
            let result = result.expect("no retry, so no interrupt check");
            assert_eq!((result.map_err(|e| e.kind()), calls), (first, 1));
        }
    }

    #[test]
    fn retries_after_directory_not_empty() {
        assert_eq!(run(&[Err(DirectoryNotEmpty), Ok(())]), (Ok(()), 2));
    }

    #[test]
    fn gives_up_after_the_last_attempt() {
        assert_eq!(
            run(&[Err(DirectoryNotEmpty); REMOVE_DIR_ATTEMPTS]),
            (Err(DirectoryNotEmpty), REMOVE_DIR_ATTEMPTS)
        );
    }

    #[test]
    fn other_errors_are_not_retried() {
        assert_eq!(run(&[Err(PermissionDenied)]), (Err(PermissionDenied), 1));
    }

    #[test]
    fn tree_gone_on_retry_is_success() {
        assert_eq!(run(&[Err(DirectoryNotEmpty), Err(NotFound)]), (Ok(()), 2));
    }

    #[test]
    fn not_found_on_first_call_is_an_error() {
        assert_eq!(run(&[Err(NotFound)]), (Err(NotFound), 1));
    }

    #[test]
    fn remove_dir_recursive_interrupt_before_start_deletes_nothing() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub"))?;
        std::fs::write(tree.join("a.txt"), "")?;
        std::fs::write(tree.join("sub/b.txt"), "")?;

        let mut rows = Vec::new();
        let signals = interrupted();
        let mut ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                rows.push((path, deleted, err.is_some()));
            },
        };

        let result = ctx.remove_dir_recursive(&tree);
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(rows.is_empty());
        assert!(tree.join("a.txt").exists());
        assert!(tree.join("sub/b.txt").exists());
        Ok(())
    }

    #[test]
    fn remove_dir_recursive_interrupt_mid_tree_stops_and_keeps_prior_results() -> std::io::Result<()>
    {
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub"))?;
        std::fs::write(tree.join("a.txt"), "")?;
        std::fs::write(tree.join("b.txt"), "")?;
        std::fs::write(tree.join("sub/c.txt"), "")?;

        let flag = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&flag);
        let signals = Signals::new(flag);
        let mut rows = Vec::new();
        let mut ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                rows.push((path, deleted, err.is_some()));
                trigger.store(true, Ordering::SeqCst);
            },
        };

        let result = ctx.remove_dir_recursive(&tree);
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1);
        assert!(!rows[0].2);
        // The interrupted tree and at least two remaining files must still exist.
        assert!(tree.exists());
        let remaining = [
            tree.join("a.txt").exists(),
            tree.join("b.txt").exists(),
            tree.join("sub/c.txt").exists(),
        ]
        .into_iter()
        .filter(|&exists| exists)
        .count();
        assert_eq!(remaining, 2);
        Ok(())
    }

    #[test]
    fn remove_dir_recursive_force_ignores_missing_directory() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("missing");

        let mut force_rows = Vec::new();
        let signals = Signals::empty();
        let mut force_ctx = VerboseRmContext {
            span: Span::test_data(),
            force: true,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                force_rows.push((path, deleted, err.is_some()));
            },
        };
        force_ctx
            .remove_dir_recursive(&missing)
            .expect("not interrupted");
        assert!(force_rows.is_empty());

        let mut strict_rows = Vec::new();
        let mut strict_ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                strict_rows.push((path, deleted, err.is_some()));
            },
        };
        strict_ctx
            .remove_dir_recursive(&missing)
            .expect("not interrupted");
        assert_eq!(strict_rows.len(), 1);
        assert!(!strict_rows[0].1);
        assert!(strict_rows[0].2);
        Ok(())
    }

    #[test]
    fn trash_path_lists_descendants_bottom_up_without_following_symlinks() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub/empty"))?;
        std::fs::write(tree.join("a.txt"), "")?;
        std::fs::write(tree.join("sub/b.txt"), "")?;

        #[cfg(unix)]
        {
            let outside = dir.path().join("outside");
            std::fs::create_dir_all(&outside)?;
            std::fs::write(outside.join("keep.txt"), "")?;
            std::os::unix::fs::symlink(&outside, tree.join("link"))?;
        }

        let signals = Signals::empty();
        let mut rows = Vec::new();
        let mut deleted_targets = Vec::new();
        let mut ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                rows.push((PathBuf::from(path), deleted, err.is_some()));
            },
        };

        ctx.trash_path(&tree, true, |p| {
            deleted_targets.push(p.to_path_buf());
            Ok(())
        })
        .expect("not interrupted");

        // Trash must be called once on the top-level directory, not per child.
        assert_eq!(deleted_targets, vec![tree.clone()]);
        assert!(
            rows.iter()
                .all(|(_, deleted, has_err)| *deleted && !has_err)
        );

        let paths: Vec<&Path> = rows.iter().map(|(p, _, _)| p.as_path()).collect();
        let pos = |p: PathBuf| {
            paths
                .iter()
                .position(|item| *item == p.as_path())
                .expect("expected path in verbose output")
        };

        assert!(pos(tree.join("a.txt")) < pos(tree.clone()));
        assert!(pos(tree.join("sub/b.txt")) < pos(tree.join("sub")));
        assert!(pos(tree.join("sub/empty")) < pos(tree.join("sub")));
        assert!(pos(tree.join("sub")) < pos(tree.clone()));
        assert_eq!(paths.last().copied(), Some(tree.as_path()));

        #[cfg(unix)]
        {
            assert!(pos(tree.join("link")) < pos(tree.clone()));
            assert!(
                !paths
                    .iter()
                    .any(|p| p.to_string_lossy().contains("keep.txt"))
            );
            assert_eq!(paths.len(), 6);
        }
        #[cfg(not(unix))]
        {
            assert_eq!(paths.len(), 5);
        }
        Ok(())
    }

    #[test]
    fn trash_path_reports_only_root_when_delete_fails() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub"))?;
        std::fs::write(tree.join("a.txt"), "")?;
        std::fs::write(tree.join("sub/b.txt"), "")?;

        let signals = Signals::empty();
        let mut rows = Vec::new();
        let mut ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                rows.push((PathBuf::from(path), deleted, err.is_some()));
            },
        };

        ctx.trash_path(&tree, true, |_| Err("trash unavailable".to_string()))
            .expect("not interrupted");

        assert_eq!(rows, vec![(tree, false, true)]);
        Ok(())
    }

    #[test]
    fn trash_path_interrupt_skips_delete() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&tree)?;
        std::fs::write(tree.join("a.txt"), "")?;

        let signals = interrupted();
        let mut rows = Vec::new();
        let mut called = false;
        let mut ctx = VerboseRmContext {
            span: Span::test_data(),
            force: false,
            signals: &signals,
            head_span: Span::test_data(),
            on_result: |path, deleted, err: Option<ShellError>| {
                rows.push((path, deleted, err.is_some()));
            },
        };

        let result = ctx.trash_path(&tree, true, |_| {
            called = true;
            Ok(())
        });

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(!called);
        assert!(rows.is_empty());
        Ok(())
    }
}
