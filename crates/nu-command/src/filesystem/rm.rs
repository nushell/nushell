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
    collections::BTreeMap,
    io::ErrorKind,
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

    let mut all_targets: BTreeMap<PathBuf, Span> = BTreeMap::new();
    let mut verbose_out = Vec::new();
    let mut first_error = None;
    let mut collect_rm_result =
        |path: String, deleted: bool, err: Option<ShellError>, span: Span| {
            if verbose {
                let error = err.map_or_else(
                    || Value::nothing(span),
                    |err| {
                        let reason = match &err {
                            ShellError::Io(IoError {
                                additional_context: Some(context),
                                ..
                            }) => context.to_string(),
                            _ => err.to_string(),
                        };
                        Value::string(reason, span)
                    },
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

    // In reverse, so what's inside a directory goes before the directory itself.
    for (f, span) in all_targets.into_iter().rev() {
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

                let descendants = if verbose && recursive && metadata.is_dir() {
                    match list_descendants(&f, engine_state.signals(), call.head) {
                        Ok(descendants) => descendants,
                        Err(err) => {
                            return stop_early(err, first_error, &verbose_out, engine_state, stack);
                        }
                    }
                } else {
                    Vec::new()
                };

                let result: Result<(), ShellError> =
                    if TRASH_SUPPORTED && (trash || (rm_always_trash && !permanent)) {
                        #[cfg(all(
                            feature = "trash-support",
                            not(any(target_os = "android", target_os = "ios"))
                        ))]
                        {
                            trash::delete(&f).map_err(|e: trash::Error| {
                                ShellError::Io(IoError::new_with_additional_context(
                                    shell_error::io::ErrorKind::from_std(ErrorKind::Other),
                                    span,
                                    f.clone(),
                                    format!("{e:?}\nTry '--permanent' flag"),
                                ))
                            })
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
                    } else {
                        let io_result = if metadata.is_symlink() {
                            // In Windows, symlink pointing to a directory can be removed using
                            // std::fs::remove_dir instead of std::fs::remove_file.
                            #[cfg(windows)]
                            {
                                use std::os::windows::fs::FileTypeExt;
                                if metadata.file_type().is_symlink_dir() {
                                    std::fs::remove_dir(&f)
                                } else {
                                    std::fs::remove_file(&f)
                                }
                            }

                            #[cfg(not(windows))]
                            std::fs::remove_file(&f)
                        } else if metadata.is_file() || is_socket || is_fifo {
                            std::fs::remove_file(&f)
                        } else {
                            match retry_on_not_empty(engine_state.signals(), call.head, || {
                                std::fs::remove_dir_all(&f)
                            }) {
                                Ok(result) => result,
                                Err(err) => {
                                    return stop_early(
                                        err,
                                        first_error,
                                        &verbose_out,
                                        engine_state,
                                        stack,
                                    );
                                }
                            }
                        };

                        io_result.map_err(|e| {
                            let original_error = e.to_string();
                            ShellError::Io(IoError::new_with_additional_context(
                                e,
                                span,
                                f.clone(),
                                original_error,
                            ))
                        })
                    };

                // A removal that fails can still have removed part of the tree.
                if result.is_ok() || f.symlink_metadata().is_ok() {
                    for path in descendants {
                        let is_gone = || {
                            matches!(
                                path.symlink_metadata(),
                                Err(e) if e.kind() == ErrorKind::NotFound
                            )
                        };
                        if result.is_ok() || is_gone() {
                            collect_rm_result(
                                path.to_string_lossy().into_owned(),
                                true,
                                None,
                                call.head,
                            );
                        }
                    }
                }

                if let Err(err) = result {
                    // The entry may have disappeared between inspecting and removing it,
                    // for example when parallel `rm` calls remove a directory and its children.
                    let is_not_found = matches!(
                        &err,
                        ShellError::Io(IoError {
                            kind: shell_error::io::ErrorKind::Std(ErrorKind::NotFound, ..),
                            ..
                        })
                    );
                    if !(force && is_not_found) {
                        collect_rm_result(
                            f.to_string_lossy().into_owned(),
                            false,
                            Some(err),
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

/// Lists everything under `dir`, children before their parent, without following symlinks.
/// A directory that can't be read is listed without its contents.
fn list_descendants(dir: &Path, signals: &Signals, span: Span) -> Result<Vec<PathBuf>, ShellError> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        signals.check(&span)?;
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            signals.check(&span)?;
            let path = entry.path();
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                pending.push(path.clone());
            }
            found.push(path);
        }
    }
    found.reverse();
    Ok(found)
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
    use std::{
        io::Error,
        sync::{Arc, atomic::AtomicBool},
    };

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
    fn list_descendants_orders_children_before_parents_without_following_symlinks()
    -> std::io::Result<()> {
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

        let paths =
            list_descendants(&tree, &Signals::empty(), Span::test_data()).expect("not interrupted");
        let pos = |p: PathBuf| {
            paths
                .iter()
                .position(|item| item == &p)
                .expect("expected path in descendants")
        };

        assert!(pos(tree.join("sub/b.txt")) < pos(tree.join("sub")));
        assert!(pos(tree.join("sub/empty")) < pos(tree.join("sub")));
        assert!(!paths.contains(&tree));
        assert!(paths.contains(&tree.join("a.txt")));

        #[cfg(unix)]
        {
            assert!(paths.contains(&tree.join("link")));
            assert!(
                !paths
                    .iter()
                    .any(|p| p.to_string_lossy().contains("keep.txt"))
            );
            assert_eq!(paths.len(), 5);
        }
        #[cfg(not(unix))]
        {
            assert_eq!(paths.len(), 4);
        }
        Ok(())
    }

    #[test]
    fn list_descendants_stops_on_interrupt() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&tree)?;
        std::fs::write(tree.join("a.txt"), "")?;

        let result = list_descendants(&tree, &interrupted(), Span::test_data());
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        Ok(())
    }
}
