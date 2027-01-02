use super::util::{
    confirm_overwrite, entry_exists, is_directory, names_may_collide, run_interruptible,
};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_path::expand_path_with;
use nu_protocol::{
    NuGlob, Signals, record,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
};
use uu_mv::{BackupMode, UpdateMode};
use uucore::{localized_help_template, translate};

#[derive(Clone)]
pub struct UMv;

impl Command for UMv {
    fn name(&self) -> &str {
        "mv"
    }

    fn description(&self) -> &str {
        "Move files or directories using uutils/coreutils mv."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Rename a file.",
                example: "mv before.txt after.txt",
                result: None,
            },
            Example {
                description: "Move a file into a directory.",
                example: "mv test.txt my/subdirectory",
                result: None,
            },
            Example {
                description: "Move only if source file is newer than target file.",
                example: "mv -u new/test.txt old/",
                result: None,
            },
            Example {
                description: "Move many files into a directory.",
                example: "mv *.txt my/subdirectory",
                result: None,
            },
            Example {
                description: r#"Move a file into the "my" directory two levels up in the directory tree."#,
                example: "mv test.txt .../my/",
                result: None,
            },
            Example {
                description: "Move a file and show what is being done.",
                example: "mv -v before.txt after.txt",
                result: Some(Value::test_list(vec![
                    record! {
                        "source" => Value::string("before.txt", Span::test_data()),
                        "destination" => Value::string("after.txt", Span::test_data()),
                        "message" => Value::string("renamed ", Span::test_data()),
                    }
                    .into_value(Span::test_data()),
                ])),
            },
            Example {
                description: "Replace an existing empty directory instead of moving into it.",
                example: "mv --exact replacement existing-target-dir",
                result: None,
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["move", "file", "files", "coreutils", "rename", "ren"]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("mv")
            .input_output_types(vec![
                (
                    Type::Nothing,
                    Type::Table(
                        vec![
                            ("source".into(), Type::String),
                            ("destination".into(), Type::String),
                            ("message".into(), Type::String),
                        ]
                        .into(),
                    ),
                ),
                (Type::Nothing, Type::Nothing),
            ])
            .switch("force", "Do not prompt before overwriting.", Some('f'))
            .switch("verbose", "Explain what is being done.", Some('v'))
            .switch("progress", "Display a progress bar.", Some('p'))
            .switch("interactive", "Prompt before overwriting.", Some('i'))
            .switch(
                "update",
                "Move and overwrite only when the SOURCE file is newer than the destination file or when the destination file is missing.",
                Some('u')
            )
            .switch("no-clobber", "Do not overwrite an existing file.", Some('n'))
            .switch("all", "Let glob patterns match hidden names (those starting with '.') at any depth.", Some('a'))
            .switch(
                "exact",
                "Treat the destination as a normal file. Replaces an existing empty directory instead of moving into it. Equivalent to --no-target-directory in coreutils.",
                None,
            )
            .param(
                PositionalArg::new(
                    "paths",
                    SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                )
                .desc("Rename SRC to DST, or move SRC to DIR.")
                .completion(Completion::path(PathArg::SourcesThenTarget))
                .rest(),
            )
            .allow_variants_without_examples(true)
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // setup the uutils error translation
        let _ = localized_help_template("mv");

        let interactive = call.has_flag(engine_state, stack, "interactive")?;
        let no_clobber = call.has_flag(engine_state, stack, "no-clobber")?;
        let progress = call.has_flag(engine_state, stack, "progress")?
            && !engine_state.is_editor_owned_output()
            && !stack.is_stderr_suppressed();
        let verbose = call.has_flag(engine_state, stack, "verbose")?;
        let all = call.has_flag(engine_state, stack, "all")?;
        let exact = call.has_flag(engine_state, stack, "exact")?;
        let overwrite = if no_clobber {
            uu_mv::OverwriteMode::NoClobber
        } else if interactive {
            stack.require_stdin(call.head)?;
            uu_mv::OverwriteMode::Interactive
        } else {
            uu_mv::OverwriteMode::Force
        };
        let update_if_older = call.has_flag(engine_state, stack, "update")?;
        let update = if update_if_older {
            UpdateMode::IfOlder
        } else {
            UpdateMode::All
        };

        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let mut paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        if paths.is_empty() {
            return Err(ShellError::Generic(
                GenericError::new("Missing file operand", "Missing file operand", call.head)
                    .with_help("Please provide source and destination paths"),
            ));
        }
        if paths.len() == 1 {
            // expand path for better error message
            return Err(ShellError::Generic(GenericError::new(
                "Missing destination path",
                format!(
                    "Missing destination path operand after {}",
                    expand_path_with(paths[0].item.as_ref(), cwd, paths[0].item.is_expand())
                        .to_string_lossy()
                ),
                paths[0].span,
            )));
        }

        // Do not glob target
        let spanned_target = paths.pop().ok_or(ShellError::NushellFailedSpanned {
            msg: "Missing file operand".into(),
            label: "Missing file operand".into(),
            span: call.head,
        })?;
        let mut files: Vec<(Vec<PathBuf>, bool)> = Vec::new();
        let glob_options = if all {
            None
        } else {
            let glob_options = MatchOptions {
                require_literal_leading_dot: true,
                ..Default::default()
            };
            Some(glob_options)
        };
        for p in paths {
            let exp_files: Vec<Result<PathBuf, ShellError>> = nu_engine::glob_from(
                &p,
                &cwd,
                call.head,
                glob_options,
                engine_state.signals().clone(),
            )
            .map(|f| f.1)?
            .collect();
            if exp_files.is_empty() {
                return Err(ShellError::Io(IoError::new(
                    shell_error::io::ErrorKind::FileNotFound,
                    p.span,
                    PathBuf::from(p.item.to_string()),
                )));
            };
            let mut app_vals: Vec<PathBuf> = Vec::new();
            for v in exp_files {
                let path = v?;
                app_vals.push(path);
            }
            files.push((app_vals, p.item.is_expand()));
        }

        // Make sure to send absolute paths to avoid uu_cp looking for cwd in std::env which is not
        // supported in Nushell
        for (files, need_expand_tilde) in files.iter_mut() {
            for src in files.iter_mut() {
                if !src.is_absolute() {
                    *src = nu_path::expand_path_with(&*src, &cwd, *need_expand_tilde);
                }
            }
        }
        let source_files: Vec<PathBuf> = files.into_iter().flat_map(|x| x.0).collect();

        // Moving a directory that contains the shell's cwd would leave `$env.PWD`
        // pointing at a path that no longer exists, breaking subsequent commands.
        let canonical_cwd = std::fs::canonicalize(&cwd);
        for src in &source_files {
            // `$env.PWD` keeps the symlinks `cd` went through, so compare it as written first.
            // The canonical check only applies to real directories: moving a symlink leaves
            // its target where it is.
            let is_real_dir = std::fs::symlink_metadata(src).is_ok_and(|m| m.is_dir());
            let contains_cwd = cwd.starts_with(src)
                || (is_real_dir
                    && matches!(
                        (&canonical_cwd, std::fs::canonicalize(src)),
                        (Ok(cwd), Ok(src)) if cwd.starts_with(&src)
                    ));
            if contains_cwd {
                return Err(ShellError::Generic(
                    GenericError::new(
                        "Cannot move the current working directory",
                        format!(
                            "`{}` is or contains the current working directory `{}`",
                            src.display(),
                            cwd.display()
                        ),
                        call.head,
                    )
                    .with_help("Change to a directory outside of it with `cd` before moving it"),
                ));
            }
        }

        if exact && source_files.len() > 1 {
            return Err(ShellError::Generic(
                GenericError::new(
                    "--exact takes one source",
                    format!("{} sources given", source_files.len()),
                    call.head,
                )
                .with_help("Drop --exact to move several files into a directory"),
            ));
        }

        // Add back the target after globbing
        let abs_target_path = expand_path_with(
            spanned_target.item.as_ref(),
            &cwd,
            matches!(spanned_target.item, NuGlob::Expand(..)),
        );

        // On case-insensitive filesystems, renaming a path to a different casing
        // (`mv Test test`) resolves the destination to the source itself. uutils
        // would either treat it as moving into the directory or fail with a
        // confusing "same file"/"Invalid input" error, so call `std::fs::rename`
        // directly for the case-only rename. Skip symlinks so a link and its target
        // don't compare equal just because `canonicalize` follows them.
        let case_only_rename = source_files.len() == 1
            && source_files[0] != abs_target_path
            && !source_files[0].is_symlink()
            && !abs_target_path.is_symlink()
            && match (
                std::fs::canonicalize(&source_files[0]),
                std::fs::canonicalize(&abs_target_path),
            ) {
                (Ok(src), Ok(dst)) => src == dst,
                _ => false,
            };

        // Resolve the destinations before the move, while the target is still untouched
        let into_dir = !exact && !case_only_rename && abs_target_path.is_dir();
        let moves: Vec<(PathBuf, PathBuf)> = source_files
            .iter()
            .map(|src| {
                let dest = if into_dir {
                    abs_target_path.join(src.file_name().unwrap_or_default())
                } else {
                    abs_target_path.clone()
                };
                (src.clone(), dest)
            })
            .collect();

        let mut declined = HashSet::new();
        if case_only_rename {
            let src = &source_files[0];
            std::fs::rename(src, &abs_target_path).map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    format!(
                        "cannot move '{}' to '{}'",
                        src.display(),
                        abs_target_path.display()
                    ),
                    err.to_string(),
                ))
            })?;
        } else {
            let options = uu_mv::Options {
                overwrite,
                progress_bar: progress,
                verbose: false,
                suffix: String::from("~"),
                backup: BackupMode::None,
                update,
                target_dir: None,
                no_target_dir: exact,
                strip_slashes: false,
                debug: false,
                context: None,
                exchange: false,
            };
            declined = move_sources(
                &moves,
                &abs_target_path,
                options,
                engine_state.signals(),
                call.head,
            )?;

            // When moving into a directory, uutils prints the error for each file it can't move,
            // but still returns `Ok`. It only notes the failure in a process-wide exit code, which
            // can't tell apart commands that run at the same time, for example in `par-each`. A
            // source that is still there wasn't moved, so check that instead. This has to happen
            // after the move, because a parallel `mv` can create a destination in the meantime.
            let not_moved: Vec<&PathBuf> = moves
                .iter()
                .filter(|(src, dest)| {
                    let skipped = || {
                        let is_older = || update_if_older && !is_newer(src, dest);
                        declined.contains(src) || (dest.exists() && (no_clobber || is_older()))
                    };
                    // In `mv * dir` the glob also matches `dir`. Compare canonical paths, since
                    // the case can differ, but a symlink to `dir` is a source like any other.
                    let is_target = || {
                        !src.is_symlink()
                            && matches!(
                                (std::fs::canonicalize(src), std::fs::canonicalize(&abs_target_path)),
                                (Ok(src), Ok(target)) if src == target
                            )
                    };
                    into_dir && src.symlink_metadata().is_ok() && !skipped() && !is_target()
                })
                .map(|(src, _)| src)
                .collect();
            if !not_moved.is_empty() {
                let label = match not_moved.as_slice() {
                    [src] => format!("could not move '{}'", src.display()),
                    _ => format!(
                        "could not move {} of {} sources",
                        not_moved.len(),
                        moves.len()
                    ),
                };
                return Err(ShellError::Generic(GenericError::new(
                    "Not all files were moved",
                    label,
                    call.head,
                )));
            }
        }

        if !verbose {
            return Ok(PipelineData::empty());
        }

        let output: Vec<Value> = moves
            .into_iter()
            .filter(|(src, _)| !declined.contains(src))
            .map(|(src, dest)| {
                record! {
                    "source" => Value::string(src.display().to_string(), call.head),
                    "destination" => Value::string(dest.display().to_string(), call.head),
                    "message" => Value::string(translate!(
                        "mv-verbose-renamed",
                        "from" => src.display().to_string(),
                        "to" => dest.display().to_string(),
                    ), call.head)
                }
                .into_value(call.head)
            })
            .collect();
        Ok(PipelineData::Value(Value::list(output, call.head), None))
    }
}

/// Whether `src` was modified after `dest`, which is when `mv --update` replaces `dest`.
fn is_newer(src: &Path, dest: &Path) -> bool {
    let modified = |path: &Path| path.metadata().and_then(|metadata| metadata.modified());
    match (modified(src), modified(dest)) {
        (Ok(src), Ok(dest)) => src > dest,
        // `mv` reports an error in this case
        _ => true,
    }
}

/// Moves each source to its destination, one at a time, so that Ctrl+C stops between them and at an
/// overwrite prompt. Returns the sources that the user declined to move.
///
/// `uu_mv` keeps some state per call: what it already moved, hard links and the progress bar.
/// Sources that need it go to `uu_mv` in one call, and `uu_mv` then asks its own questions.
fn move_sources(
    moves: &[(PathBuf, PathBuf)],
    target: &Path,
    mut options: uu_mv::Options,
    signals: &Signals,
    span: Span,
) -> Result<HashSet<PathBuf>, ShellError> {
    let sources: Vec<PathBuf> = moves.iter().map(|(source, _)| source.clone()).collect();
    let interactive = matches!(options.overwrite, uu_mv::OverwriteMode::Interactive);
    let one_call = (sources.len() > 1 && !target.is_dir())
        || names_may_collide(&sources)
        || (options.progress_bar && !interactive)
        || may_share_hard_links(&sources, target);
    let ask = interactive && !one_call;
    if ask {
        options.overwrite = uu_mv::OverwriteMode::Force;
    }
    if sources.len() > 1 && !one_call {
        // With one source and no `target_dir`, `uu_mv` returns some errors that it otherwise prints.
        options.target_dir = Some(target.into());
    }

    let mut declined = HashSet::new();
    let batch_size = if one_call { moves.len().max(1) } else { 1 };
    run_interruptible(moves.chunks(batch_size), signals, span, |batch| {
        if let [(source, dest)] = batch
            && ask
            && would_overwrite(source, dest, &options)
            && !confirm_overwrite("mv", dest, span)?
        {
            declined.insert(source.clone());
            return Ok(());
        }
        let target = options.target_dir.is_none().then_some(target);
        let files: Vec<OsString> = batch
            .iter()
            .map(|(source, _)| source.as_path())
            .chain(target)
            .map(OsString::from)
            .collect();
        uu_mv::mv(&files, &options).map_err(|error| {
            let msg = error.to_string();
            let translated = translate!(&msg);
            ShellError::Generic(GenericError::new_internal(msg, translated))
        })
    })?;
    Ok(declined)
}

/// Whether moving `source` replaces `dest`. `uu_mv` skips or refuses the other cases by itself.
fn would_overwrite(source: &Path, dest: &Path, options: &uu_mv::Options) -> bool {
    let is_older =
        options.update == UpdateMode::IfOlder && dest.exists() && !is_newer(source, dest);
    let file_over_dir = is_directory(dest) && !is_directory(source);
    entry_exists(dest) && source != dest && !is_older && !file_over_dir
}

/// Whether `uu_mv` has to move `sources` in one call to keep the hard links between them. It only
/// tracks links when it copies to another filesystem.
#[cfg(unix)]
fn may_share_hard_links(sources: &[PathBuf], target: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(target) = target.metadata() else {
        return false;
    };
    let sources: Vec<_> = sources
        .iter()
        .filter_map(|source| Some((source, source.symlink_metadata().ok()?)))
        .collect();
    // Bind mounts share a device number, but moving between them copies. So don't rely on it here.
    let mut seen = HashSet::new();
    let has_linked_files = sources
        .iter()
        .any(|(_, meta)| !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())));
    // The other link can also be in a directory.
    let may_hold_links = |(source, meta): &&(&PathBuf, std::fs::Metadata)| {
        // On overlayfs, which containers use, a file can have another device number than the
        // directory it's in. So compare directories only.
        let directory = if meta.is_dir() {
            Some(source.as_path())
        } else {
            source.parent()
        };
        let device = directory.and_then(|directory| Some(directory.metadata().ok()?.dev()));
        (meta.is_dir() || meta.nlink() > 1) && device != Some(target.dev())
    };
    has_linked_files || sources.iter().filter(may_hold_links).nth(1).is_some()
}

/// `uu_mv` only keeps hard links on Unix.
#[cfg(not(unix))]
fn may_share_hard_links(_: &[PathBuf], _: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_move_moves_nothing() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (source, dest) = (dir.path().join("source"), dir.path().join("dest"));
        std::fs::write(&source, "hello")?;
        let signals = Signals::new(std::sync::Arc::new(true.into()));

        let moves = [(source.clone(), dest.clone())];
        let result = move_sources(
            &moves,
            &dest,
            uu_mv::Options::default(),
            &signals,
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(source.exists() && !dest.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn finds_sources_that_are_hard_links_to_each_other() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = |name| dir.path().join(name);
        for (file, link) in [("a", "b"), ("c", "d")] {
            std::fs::write(path(file), "")?;
            std::fs::hard_link(path(file), path(link))?;
        }
        assert!(may_share_hard_links(&[path("a"), path("b")], dir.path()));
        // Each has a second link, but it isn't moved.
        assert!(!may_share_hard_links(&[path("a"), path("c")], dir.path()));
        Ok(())
    }
}
