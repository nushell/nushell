use super::util::{
    confirm_overwrite, entry_exists, is_directory, is_same_entry, is_same_file, run_interruptible,
    run_with_signals, will_not_overwrite_just_created,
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
            .rest(
                "paths",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                "Rename SRC to DST, or move SRC to DIR.",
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
                (
                    src.clone(),
                    destination_for(src, &abs_target_path, into_dir),
                )
            })
            .collect();

        let declined = if case_only_rename {
            engine_state.signals().check(&call.head)?;
            let src = &source_files[0];
            let renamed = std::fs::rename(src, &abs_target_path);
            engine_state.signals().check(&call.head)?;
            renamed.map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    format!(
                        "cannot move '{}' to '{}'",
                        src.display(),
                        abs_target_path.display()
                    ),
                    err.to_string(),
                ))
            })?;
            HashSet::new()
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
            let declined = move_sources(
                &source_files,
                &abs_target_path,
                &options,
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
            declined
        };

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

/// Returns whether `source_files` should be passed to a single [`uu_mv::mv`] call.
fn should_move_as_single_batch(
    source_files: &[PathBuf],
    target_path: &Path,
    options: &uu_mv::Options,
) -> bool {
    // `uu_mv` only accepts several sources when the target
    // is an existing directory. Let it produce the error for that case.
    if source_files.len() > 1 && !target_path.is_dir() {
        return true;
    }
    if matches!(options.overwrite, uu_mv::OverwriteMode::Interactive) {
        return false;
    }
    // Draw a single unified progress bar when `--progress` is requested, and
    // keep hard-linked sources together so `uu_mv` preserves links across
    // filesystems.
    options.progress_bar
        || (source_files.len() > 1 && sources_may_share_hard_links(source_files, target_path))
}

/// Returns whether `uu_mv` has to move `source_files` in one call to keep the
/// hard links between them. It only tracks links when it copies to another
/// filesystem, and a link only joins entries on one filesystem, so that is when
/// more than one source away from the target's filesystem is a directory or a
/// file with several links. Reads metadata only: opening a FIFO would block.
#[cfg(unix)]
fn sources_may_share_hard_links(source_files: &[PathBuf], target_path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(target_dev) = target_path.metadata().map(|meta| meta.dev()) else {
        return false;
    };
    source_files
        .iter()
        .filter(|source| {
            source
                .symlink_metadata()
                .is_ok_and(|meta| meta.dev() != target_dev && (meta.is_dir() || meta.nlink() > 1))
        })
        .nth(1)
        .is_some()
}

/// `uu_mv` only keeps hard links on Unix.
#[cfg(not(unix))]
fn sources_may_share_hard_links(_: &[PathBuf], _: &Path) -> bool {
    false
}

/// Moves every source to `target`, polling `signals` between files.
///
/// Returns the set of source paths that the user declined to overwrite at an
/// interactive prompt.
fn move_sources(
    source_files: &[PathBuf],
    target_path: &Path,
    options: &uu_mv::Options,
    signals: &Signals,
    span: Span,
) -> Result<HashSet<PathBuf>, ShellError> {
    signals.check(&span)?;

    if should_move_as_single_batch(source_files, target_path, options) {
        let mut files: Vec<OsString> = source_files
            .iter()
            .map(|p| p.as_os_str().to_owned())
            .collect();
        files.push(target_path.as_os_str().to_owned());
        run_with_signals(signals, span, || run_mv(&files, options))?;
        return Ok(HashSet::new());
    }

    let interactive = matches!(options.overwrite, uu_mv::OverwriteMode::Interactive);
    let multiple = source_files.len() > 1;
    if interactive && multiple && sources_may_share_hard_links(source_files, target_path) {
        return move_sources_interactive_batch(
            source_files,
            target_path,
            options,
            signals,
            span,
            |dest| confirm_overwrite("mv", dest, signals, span),
        );
    }

    let target_is_dir = !options.no_target_dir && (multiple || target_path.is_dir());
    let mut options = options.clone();
    if multiple {
        // Keep directory moves on uu_mv's non-fatal per-file error path.
        options.target_dir = Some(target_path.as_os_str().to_owned());
    }
    if interactive {
        options.overwrite = uu_mv::OverwriteMode::Force;
    }

    let mut seen_sources = HashSet::new();
    let mut written_destinations = HashSet::new();
    let mut declined = HashSet::new();

    run_interruptible(source_files, signals, span, |source| {
        if !seen_sources.insert(source.as_path()) {
            return Ok(());
        }

        let dest = destination_for(source, target_path, target_is_dir);

        if written_destinations.contains(&dest) {
            return Err(will_not_overwrite_just_created(&dest, source, span));
        }

        let check = if interactive || options.update == UpdateMode::IfOlder {
            overwrite_check(source, &dest, target_is_dir, &options.update)
        } else {
            OverwriteCheck::NoPrompt
        };
        if interactive
            && check == OverwriteCheck::Prompt
            && !confirm_overwrite("mv", &dest, signals, span)?
        {
            declined.insert(source.clone());
            return Ok(());
        }

        let source_existed = multiple && entry_exists(source);
        signals.check(&span)?;
        let file = source.as_os_str().to_owned();
        let moved = if multiple {
            run_mv(&[file], &options)
        } else {
            run_mv(&[file, target_path.as_os_str().to_owned()], &options)
        };
        // A successful update skip reserves its destination. A missing source
        // (e.g. a/x after moving a) or a failed move does not.
        if moved.is_ok()
            && source_existed
            && (source.symlink_metadata().is_err() || check == OverwriteCheck::UpdateSkip)
        {
            written_destinations.insert(dest);
        }
        moved
    })?;

    Ok(declined)
}

/// Computes the destination path for moving `source` to `target_path`.
fn destination_for(source: &Path, target_path: &Path, target_is_dir: bool) -> PathBuf {
    if target_is_dir {
        source
            .file_name()
            .map_or_else(|| target_path.to_path_buf(), |name| target_path.join(name))
    } else {
        target_path.to_path_buf()
    }
}

/// Keep independent moves together for cross-device hard-link preservation.
/// Only called with several sources, so target_path is an existing directory.
fn move_sources_interactive_batch(
    source_files: &[PathBuf],
    target_path: &Path,
    options: &uu_mv::Options,
    signals: &Signals,
    span: Span,
    mut confirm: impl FnMut(&Path) -> Result<bool, ShellError>,
) -> Result<HashSet<PathBuf>, ShellError> {
    let mut seen_sources = HashSet::new();
    let mut reserved = HashSet::new();
    let mut names = HashSet::new();
    let mut non_ascii = false;
    let mut declined = HashSet::new();
    let mut accepted = Vec::new();
    let mut first_error = None;

    let prompt_result = run_interruptible(source_files, signals, span, |source| {
        if !seen_sources.insert(source.as_path()) {
            return Ok(());
        }

        let dest = destination_for(source, target_path, true);
        let name = source.file_name().unwrap_or_default();
        let folded = name.to_ascii_lowercase();
        let ascii = name.as_encoded_bytes().is_ascii();
        // Resolve children after moving their parent. Do not let Force merge
        // names under filesystem case folding or Unicode normalization.
        if !accepted.is_empty()
            && (non_ascii
                || !ascii
                || names.contains(&folded)
                || source.ancestors().skip(1).any(|p| seen_sources.contains(p)))
        {
            let missing = !entry_exists(&dest);
            names.clear();
            non_ascii = false;
            let moves = std::mem::take(&mut accepted);
            let flush_result = move_accepted_sources(&moves, target_path, options, signals, span);
            if let Err(err @ ShellError::Interrupted { .. }) = flush_result {
                return Err(err);
            }
            for (src, dst, _) in moves {
                if !entry_exists(src) && entry_exists(&dst) {
                    reserved.insert(dst);
                }
            }
            if let Err(err) = flush_result {
                first_error.get_or_insert(err);
            }
            if missing && entry_exists(&dest) {
                first_error
                    .get_or_insert_with(|| will_not_overwrite_just_created(&dest, source, span));
                return Ok(());
            }
        }
        if reserved.contains(&dest) {
            first_error.get_or_insert_with(|| will_not_overwrite_just_created(&dest, source, span));
            return Ok(());
        }

        let check = overwrite_check(source, &dest, true, &options.update);
        match check {
            OverwriteCheck::UpdateSkip => {
                reserved.insert(dest);
                return Ok(());
            }
            // An earlier move may make a dangling source resolve. Never
            // give it another entry's approval. The command checks leftovers.
            OverwriteCheck::NoPrompt => return Ok(()),
            OverwriteCheck::Prompt if !confirm(&dest)? => {
                declined.insert(source.clone());
                return Ok(());
            }
            OverwriteCheck::Prompt | OverwriteCheck::Missing => {}
        }
        accepted.push((source.as_path(), dest, check == OverwriteCheck::Missing));
        non_ascii = !ascii;
        names.insert(folded);
        Ok(())
    });
    if let Err(err @ ShellError::Interrupted { .. }) = prompt_result {
        return Err(err);
    }
    let batch_result = move_accepted_sources(&accepted, target_path, options, signals, span);
    signals.check(&span)?;
    first_error
        .map_or(Ok(()), Err)
        .and(prompt_result)
        .and(batch_result)?;
    Ok(declined)
}

/// Validate planned writes before sharing a single hard-link tracker. Only
/// approved overwrites and destinations still missing may enter a forced batch.
fn move_accepted_sources(
    accepted: &[(&Path, PathBuf, bool)],
    target_path: &Path,
    options: &uu_mv::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    if accepted.is_empty() {
        return Ok(());
    }
    let mut files = Vec::with_capacity(accepted.len());
    let mut overwrite = uu_mv::OverwriteMode::NoClobber;
    for &(source, ref dest, missing) in accepted {
        signals.check(&span)?;
        if !missing {
            overwrite = uu_mv::OverwriteMode::Force;
        } else if entry_exists(dest) {
            return Err(ShellError::Generic(GenericError::new(
                format!(
                    "refusing to overwrite '{}' because it appeared after prompting",
                    dest.display()
                ),
                "destination appeared after prompting",
                span,
            )));
        }
        files.push(source.as_os_str().to_owned());
    }
    let batch_options = uu_mv::Options {
        overwrite,
        target_dir: Some(target_path.as_os_str().to_owned()),
        ..options.clone()
    };
    run_with_signals(signals, span, || run_mv(&files, &batch_options))
}

/// Runs [`uu_mv::mv`], mapping errors to [`ShellError`].
fn run_mv(files: &[OsString], options: &uu_mv::Options) -> Result<(), ShellError> {
    if let Err(error) = uu_mv::mv(files, options) {
        return Err(ShellError::Generic(GenericError::new_internal(
            format!("{error}"),
            translate!(&error.to_string()),
        )));
    }
    Ok(())
}

/// Outcome of checking whether moving `source` onto `dest` would prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverwriteCheck {
    Prompt,
    UpdateSkip,
    Missing,
    NoPrompt,
}

/// Whether `uu_mv` would ask before overwriting `dest` for `source`.
#[cfg(test)]
fn should_prompt_for_overwrite(
    source: &Path,
    dest: &Path,
    target_is_dir: bool,
    update: &UpdateMode,
) -> bool {
    overwrite_check(source, dest, target_is_dir, update) == OverwriteCheck::Prompt
}

/// Classifies whether moving `source` onto `dest` prompts, is skipped by `-u`,
/// or proceeds/fails without prompting.
fn overwrite_check(
    source: &Path,
    dest: &Path,
    target_is_dir: bool,
    update: &UpdateMode,
) -> OverwriteCheck {
    let Ok(source_metadata) = source.symlink_metadata() else {
        return OverwriteCheck::NoPrompt;
    };
    if !entry_exists(dest) {
        return OverwriteCheck::Missing;
    }
    let dest_parent = dest.parent().and_then(|p| p.canonicalize().ok());
    let canonical_dest = dest_parent
        .as_ref()
        .map(|p| p.join(dest.file_name().unwrap_or_default()));

    // Mirror `uu_mv::assert_not_same_file`: a source that resolves to `dest`, or a
    // directory moved into itself or a subdirectory, fails without prompting.
    if let (Ok(src), Some(dst)) = (source.canonicalize(), canonical_dest)
        && (src == dst || (!source_metadata.is_symlink() && dst.starts_with(&src)))
    {
        return OverwriteCheck::NoPrompt;
    }

    // `move_files_into_dir` passes `target_dir` (not `dest`) to `assert_not_same_file`,
    // so hard links in different directories are not rejected as same-file and `uu_mv`
    // prompts before renaming.
    let same = if target_is_dir {
        matches!((source.parent().and_then(|p| p.canonicalize().ok()), dest_parent), (Some(a), Some(b)) if a == b)
    } else if dest.is_symlink() {
        is_same_entry(source, dest)
    } else {
        // On Windows, `uu_mv` asks before replacing a hard link to the source.
        source == dest || (cfg!(unix) && is_same_file(source, dest))
    };
    let file_over_dir = if target_is_dir {
        is_directory(dest) && !source_metadata.is_dir()
    } else {
        dest.is_dir() && !source.is_dir()
    };
    if same || file_over_dir {
        return OverwriteCheck::NoPrompt;
    }
    if update == &UpdateMode::IfOlder && dest.exists() {
        let Ok(source_time) = source.metadata().and_then(|metadata| metadata.modified()) else {
            return OverwriteCheck::NoPrompt;
        };
        let Ok(dest_time) = dest.metadata().and_then(|metadata| metadata.modified()) else {
            return OverwriteCheck::NoPrompt;
        };
        if source_time <= dest_time {
            return OverwriteCheck::UpdateSkip;
        }
    }
    OverwriteCheck::Prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::util::{interrupted_signals, signals_interrupted_later};
    use filetime::{FileTime, set_file_mtime};
    use nu_test_support::TestResultExt;

    fn move_options() -> uu_mv::Options {
        uu_mv::Options {
            overwrite: uu_mv::OverwriteMode::Force,
            ..uu_mv::Options::default()
        }
    }

    fn interactive_move_options() -> uu_mv::Options {
        uu_mv::Options {
            overwrite: uu_mv::OverwriteMode::Interactive,
            ..uu_mv::Options::default()
        }
    }

    #[test]
    fn interrupted_move_returns_interrupted_without_moving() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        let dest = dir.path().join("dest.txt");
        std::fs::write(&source, "hello").expect("write source");

        let result = move_sources(
            std::slice::from_ref(&source),
            &dest,
            &move_options(),
            &interrupted_signals(),
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(source.exists());
        assert!(!dest.exists());
    }

    #[test]
    fn no_clobber_only_rejects_a_just_created_destination() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let sources = [("a", "x"), ("b", "x"), ("c", "y")].map(|(name, file)| {
            let parent = dir.path().join(name);
            std::fs::create_dir(&parent).unwrap();
            std::fs::write(parent.join(file), name).unwrap();
            parent.join(file)
        });
        let options = uu_mv::Options {
            overwrite: uu_mv::OverwriteMode::NoClobber,
            ..move_options()
        };
        let run = || {
            move_sources(
                &sources,
                &out,
                &options,
                &Signals::empty(),
                Span::test_data(),
            )
        };
        assert!(run().unwrap_err().to_string().contains("just-created"));
        assert_eq!(std::fs::read_to_string(out.join("x")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(out.join("y")).unwrap(), "c");
        assert!(!sources[0].exists());
        assert_eq!(std::fs::read_to_string(&sources[1]).unwrap(), "b");
        assert!(!sources[2].exists());
        std::fs::write(&sources[0], "a").unwrap();
        std::fs::write(&sources[2], "c").unwrap();
        std::fs::write(out.join("x"), "original").unwrap();
        run().unwrap();
        assert!(sources.iter().all(|source| source.exists()));
        assert_eq!(std::fs::read_to_string(out.join("x")).unwrap(), "original");
    }

    #[test]
    fn single_batch_used_for_progress_when_not_interactive() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target).expect("create target");
        let sources = vec![dir.path().join("a.txt"), dir.path().join("b.txt")];

        let mut progress_opts = move_options();
        progress_opts.progress_bar = true;
        assert!(should_move_as_single_batch(
            &sources,
            &target,
            &progress_opts
        ));

        let mut interactive_progress = interactive_move_options();
        interactive_progress.progress_bar = true;
        assert!(!should_move_as_single_batch(
            &sources,
            &target,
            &interactive_progress
        ));
    }

    #[test]
    fn prompt_is_skipped_for_file_over_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let existing_dir = dir.path().join("existing-dir");
        std::fs::create_dir(&existing_dir).expect("create existing dir");
        let existing_file = dir.path().join("existing.txt");
        std::fs::write(&existing_file, "old").expect("write existing file");

        assert!(!should_prompt_for_overwrite(
            &source,
            &existing_dir,
            false,
            &UpdateMode::All
        ));
        assert!(should_prompt_for_overwrite(
            &source,
            &existing_file,
            false,
            &UpdateMode::All
        ));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn dangling_symlink_destination_prompts() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let link = dir.path().join("dangling");
        if crate::filesystem::util::create_dangling_symlink(&link).is_err() {
            return;
        }

        assert!(!link.exists());
        assert!(entry_exists(&link));
        assert!(should_prompt_for_overwrite(
            &source,
            &link,
            false,
            &UpdateMode::All
        ));
    }

    #[test]
    fn interactive_move_same_file_returns_error_without_prompting() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");

        let result = move_sources(
            std::slice::from_ref(&source),
            &source,
            &interactive_move_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        let error = result.expect_err("moving a file onto itself must fail");
        assert!(error.to_string().contains("same"), "unexpected: {error}");
        assert!(source.exists());
    }

    #[test]
    fn move_repeated_source_succeeds_without_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("a.txt");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target).expect("create target");
        std::fs::write(&src, "hello").expect("write a");

        let result = move_sources(
            &[src.clone(), src.clone()],
            &target,
            &move_options(),
            &Signals::empty(),
            Span::test_data(),
        );

        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert!(!src.exists());
        assert_eq!(
            std::fs::read_to_string(target.join("a.txt")).expect("read a"),
            "hello"
        );
    }

    #[test]
    fn same_filesystem_hard_links_do_not_require_single_batch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target).expect("create target");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&a, "hello").expect("write a");
        std::fs::write(&b, "other").expect("write b");

        assert!(!should_move_as_single_batch(
            &[a.clone(), b],
            &target,
            &move_options()
        ));

        if std::fs::hard_link(&a, &link).is_ok() {
            #[cfg(unix)]
            let expect_batch = {
                use std::os::unix::fs::MetadataExt;
                // On Linux overlayfs (e.g. Docker CI), a directory and a regular
                // file inside it report different `st_dev` values, so the
                // metadata-only check conservatively treats them as cross-device.
                a.symlink_metadata().expect("source metadata").dev()
                    != target.metadata().expect("target metadata").dev()
            };
            #[cfg(not(unix))]
            let expect_batch = false;

            assert_eq!(
                should_move_as_single_batch(&[a, link], &target, &move_options()),
                expect_batch
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn prompt_is_shown_for_symlink_destination_pointing_to_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("file.txt");
        std::fs::write(&file, "hello").expect("write file");
        let link1 = dir.path().join("link1.txt");
        let link2 = dir.path().join("link2.txt");

        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&file, &link1).is_ok()
            && std::os::unix::fs::symlink(&file, &link2).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&file, &link1).is_ok()
            && std::os::windows::fs::symlink_file(&file, &link2).is_ok();
        if !created {
            return;
        }

        assert!(should_prompt_for_overwrite(
            &file,
            &link1,
            false,
            &UpdateMode::All
        ));
        assert!(should_prompt_for_overwrite(
            &link1,
            &link2,
            false,
            &UpdateMode::All
        ));
        assert!(!should_prompt_for_overwrite(
            &link1,
            &link1,
            false,
            &UpdateMode::All
        ));
    }

    #[test]
    fn prompt_is_shown_for_hard_link_into_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target_dir = dir.path().join("bar");
        std::fs::create_dir(&target_dir).expect("create target dir");
        let source = dir.path().join("a.txt");
        let dest = target_dir.join("a.txt");
        std::fs::write(&source, "hello").expect("write source");
        if std::fs::hard_link(&source, &dest).is_err() {
            return;
        }

        // Moving into a directory prompts even when `bar/a.txt` is a hard link to `a.txt`.
        assert!(should_prompt_for_overwrite(
            &source,
            &dest,
            true,
            &UpdateMode::All
        ));
        // Moving onto the exact same path in the same directory still skips prompting.
        assert!(!should_prompt_for_overwrite(
            &source,
            &source,
            true,
            &UpdateMode::All
        ));
        // Non-directory target skips prompting for hard links on Unix (`assert_not_same_file`),
        // whereas Windows `uucore::fs::are_hardlinks_to_same_file` returns false so `uu_mv` prompts.
        #[cfg(unix)]
        assert!(!should_prompt_for_overwrite(
            &source,
            &dest,
            false,
            &UpdateMode::All
        ));
        #[cfg(not(unix))]
        assert!(should_prompt_for_overwrite(
            &source,
            &dest,
            false,
            &UpdateMode::All
        ));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn prompt_is_skipped_for_self_subdirectory_and_symlink_into_target_dir() {
        let dir = tempfile::tempdir().expect("temp dir");
        let foo = dir.path().join("foo");
        let foo_sub = foo.join("sub");
        std::fs::create_dir_all(&foo_sub).expect("create foo/sub");
        std::fs::write(foo.join("foo"), "inner").expect("write foo/foo");
        std::fs::write(foo_sub.join("foo"), "inner").expect("write foo/sub/foo");

        assert!(!should_prompt_for_overwrite(
            &foo,
            &foo.join("foo"),
            true,
            &UpdateMode::All
        ));
        assert!(!should_prompt_for_overwrite(
            &foo,
            &foo_sub.join("foo"),
            true,
            &UpdateMode::All
        ));
        assert!(!should_prompt_for_overwrite(
            &foo,
            &foo_sub,
            false,
            &UpdateMode::All
        ));

        let bar = dir.path().join("bar");
        std::fs::create_dir(&bar).expect("create bar");
        let target_file = bar.join("x.txt");
        std::fs::write(&target_file, "hello").expect("write bar/x.txt");
        let link = dir.path().join("x.txt");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target_file, &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target_file, &link).is_ok();
        if created {
            assert!(!should_prompt_for_overwrite(
                &link,
                &target_file,
                true,
                &UpdateMode::All
            ));
        }
    }

    #[test]
    fn interactive_move_file_over_directory_is_not_dropped() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("item");
        std::fs::write(&source, "hello").expect("write source");
        let target = dir.path().join("target");
        std::fs::create_dir_all(target.join("item")).expect("create destination directory");

        let result = move_sources(
            std::slice::from_ref(&source),
            &target,
            &interactive_move_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        assert!(
            result
                .expect("uu_mv reports per-file errors separately")
                .is_empty()
        );
        assert!(source.exists());
        assert!(target.join("item").is_dir());
        let err = nu_test_support::test()
            .cwd(dir.path())
            .run("mv -i item target")
            .expect_error()
            .unwrap();
        assert!(err.to_string().contains("Not all files were moved"));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn update_prompt_is_skipped_for_dangling_symlink_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dangling = dir.path().join("dangling_src");
        if crate::filesystem::util::create_dangling_symlink(&dangling).is_err() {
            return;
        }
        let dest = dir.path().join("existing_dst");
        std::fs::write(&dest, "old").expect("write dest");

        assert!(!should_prompt_for_overwrite(
            &dangling,
            &dest,
            false,
            &UpdateMode::IfOlder
        ));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn exact_prompt_is_skipped_for_file_over_symlink_to_dir() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("file.txt");
        let real_dir = dir.path().join("real_dir");
        let out_dir = dir.path().join("out");
        let link_to_dir = out_dir.join("file.txt");
        std::fs::write(&file, "hello").expect("write file");
        std::fs::create_dir(&real_dir).expect("create real_dir");
        std::fs::create_dir(&out_dir).expect("create out_dir");

        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&real_dir, &link_to_dir).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&real_dir, &link_to_dir).is_ok()
            || crate::filesystem::util::create_junction(&real_dir, &link_to_dir).is_ok();
        if !created {
            return;
        }

        // Two-path / `--exact` mode: `uu_mv` rejects non-dir over symlink-to-dir without prompting.
        assert!(!should_prompt_for_overwrite(
            &file,
            &link_to_dir,
            false,
            &UpdateMode::All
        ));
        // Moving into a directory prompts and replaces a symlink-to-dir entry inside it.
        assert!(should_prompt_for_overwrite(
            &file,
            &link_to_dir,
            true,
            &UpdateMode::All
        ));
    }

    #[test]
    fn interactive_batch_move_moves_accepted_sources_and_rejects_collisions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_a = dir.path().join("a").join("x.txt");
        let src_b = dir.path().join("b").join("x.txt");
        let src_c = dir.path().join("c").join("y.txt");
        let target = dir.path().join("out");
        std::fs::create_dir_all(src_a.parent().expect("parent")).expect("create a");
        std::fs::create_dir_all(src_b.parent().expect("parent")).expect("create b");
        std::fs::create_dir_all(src_c.parent().expect("parent")).expect("create c");
        std::fs::create_dir_all(&target).expect("create target");
        std::fs::write(&src_a, "from-a").expect("write a");
        std::fs::write(&src_b, "from-b").expect("write b");
        std::fs::write(&src_c, "from-c").expect("write c");

        let result = move_sources_interactive_batch(
            &[src_a.clone(), src_a.clone(), src_b.clone(), src_c.clone()],
            &target,
            &interactive_move_options(),
            &Signals::empty(),
            Span::test_data(),
            |_| panic!("unexpected prompt"),
        );

        let err = result.expect_err("duplicate destination must fail");
        assert!(
            err.to_string().contains("will not overwrite just-created"),
            "unexpected error: {err}"
        );
        assert!(!src_a.exists());
        assert!(src_b.exists());
        assert!(!src_c.exists());
        assert_eq!(
            std::fs::read_to_string(target.join("x.txt")).expect("read x"),
            "from-a"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("y.txt")).expect("read y"),
            "from-c"
        );
    }

    #[test]
    fn approved_overwrite_does_not_force_case_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for subdir in ["a", "b", "out"] {
            std::fs::create_dir(root.join(subdir)).unwrap();
        }
        let out = root.join("out");
        std::fs::write(root.join("a/x"), "first").unwrap();
        std::fs::write(root.join("b/X"), "second").unwrap();
        std::fs::write(root.join("approved"), "new").unwrap();
        std::fs::write(out.join("approved"), "old").unwrap();
        let aliases = out.join("APPROVED").exists();
        let result = move_sources_interactive_batch(
            &[root.join("approved"), root.join("a/x"), root.join("b/X")],
            &out,
            &interactive_move_options(),
            &Signals::empty(),
            Span::test_data(),
            |path| {
                assert_eq!(path, out.join("approved"));
                Ok(true)
            },
        );
        assert_eq!(std::fs::read(out.join("approved")).unwrap(), b"new");
        assert_eq!(std::fs::read(out.join("x")).unwrap(), b"first");
        if aliases {
            assert!(
                result
                    .expect_err("case collision")
                    .to_string()
                    .contains("just-created")
            );
            assert_eq!(std::fs::read(root.join("b/X")).unwrap(), b"second");
        } else {
            result.unwrap();
            assert_eq!(std::fs::read(out.join("X")).unwrap(), b"second");
        }
    }

    #[cfg(unix)]
    #[test]
    fn approved_batch_does_not_overwrite_for_a_later_resolving_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        let a = root.join("a");
        let b = root.join("b");
        let x = root.join("x");
        std::fs::write(&a, "new").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        std::os::unix::fs::symlink(out.join("b"), &x).unwrap();
        for name in ["a", "x"] {
            std::fs::write(out.join(name), "original").unwrap();
            set_file_mtime(out.join(name), FileTime::from_unix_time(100, 0)).unwrap();
        }
        let options = uu_mv::Options {
            update: UpdateMode::IfOlder,
            ..interactive_move_options()
        };
        let declined = move_sources_interactive_batch(
            &[a, b, x.clone()],
            &out,
            &options,
            &Signals::empty(),
            Span::test_data(),
            |dest| {
                assert_eq!(dest, out.join("a"));
                Ok(true)
            },
        )
        .unwrap();
        assert!(declined.is_empty());
        assert!(is_same_entry(&out.join("a"), &out.join("b")));
        assert_eq!(std::fs::read(&x).unwrap(), b"new");
        assert!(!out.join("x").is_symlink());
        assert_eq!(std::fs::read(out.join("x")).unwrap(), b"original");
    }

    #[test]
    fn approval_does_not_extend_to_an_update_skip_that_becomes_newer() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        let skipped = root.join("skipped");
        for name in ["skipped", "approved"] {
            std::fs::write(root.join(name), "new").unwrap();
            std::fs::write(out.join(name), "old").unwrap();
            set_file_mtime(out.join(name), FileTime::from_unix_time(200, 0)).unwrap();
        }
        set_file_mtime(&skipped, FileTime::from_unix_time(100, 0)).unwrap();
        let options = uu_mv::Options {
            update: UpdateMode::IfOlder,
            ..interactive_move_options()
        };
        let declined = move_sources_interactive_batch(
            &[skipped.clone(), root.join("approved")],
            &out,
            &options,
            &Signals::empty(),
            Span::test_data(),
            |dest| {
                assert_eq!(dest, out.join("approved"));
                set_file_mtime(&skipped, FileTime::from_unix_time(300, 0)).unwrap();
                Ok(true)
            },
        )
        .unwrap();
        assert!(declined.is_empty());
        assert!(skipped.is_file());
        assert_eq!(std::fs::read(out.join("skipped")).unwrap(), b"old");
        assert_eq!(std::fs::read(out.join("approved")).unwrap(), b"new");
    }

    #[test]
    fn interactive_batch_refuses_a_destination_that_appeared_during_prompting() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(root.join("a"), "new").unwrap();
        std::fs::write(root.join("b"), "new").unwrap();
        std::fs::write(out.join("b"), "old").unwrap();
        let err = move_sources_interactive_batch(
            &[root.join("a"), root.join("b")],
            &out,
            &interactive_move_options(),
            &Signals::empty(),
            Span::test_data(),
            |dest| {
                assert_eq!(dest, out.join("b"));
                std::fs::write(out.join("a"), "appeared").unwrap();
                Ok(true)
            },
        )
        .expect_err("newly appeared destination");
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(out.join("a")).unwrap(), b"appeared");
    }

    #[test]
    fn update_skip_reserves_destination_against_later_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("out");
        let dir_a = dir.path().join("a");
        let dir_b = dir.path().join("b");
        std::fs::create_dir_all(&out).expect("create out");
        std::fs::create_dir_all(&dir_a).expect("create a");
        std::fs::create_dir_all(&dir_b).expect("create b");

        let src_a = dir_a.join("x");
        let src_b = dir_b.join("x");
        let dest = out.join("x");
        std::fs::write(&src_a, "older").expect("write a/x");
        set_file_mtime(&src_a, FileTime::from_unix_time(100, 0)).unwrap();
        std::fs::write(&dest, "original").expect("write out/x");
        set_file_mtime(&dest, FileTime::from_unix_time(200, 0)).unwrap();
        std::fs::write(&src_b, "newer").expect("write b/x");
        set_file_mtime(&src_b, FileTime::from_unix_time(300, 0)).unwrap();

        let options = uu_mv::Options {
            update: UpdateMode::IfOlder,
            ..move_options()
        };
        let err = move_sources(
            &[src_a.clone(), src_b.clone()],
            &out,
            &options,
            &Signals::empty(),
            Span::test_data(),
        )
        .expect_err("later newer source must be rejected after -u skip");
        assert!(
            err.to_string().contains("will not overwrite just-created"),
            "unexpected error: {err}"
        );
        assert!(src_a.exists());
        assert!(src_b.exists());
        assert_eq!(
            std::fs::read_to_string(&dest).expect("read out/x"),
            "original"
        );

        // Same reservation applies to interactive batch mode.
        let interactive_update = uu_mv::Options {
            update: UpdateMode::IfOlder,
            ..interactive_move_options()
        };
        let err = move_sources_interactive_batch(
            &[src_a, src_b],
            &out,
            &interactive_update,
            &Signals::empty(),
            Span::test_data(),
            |_| panic!("unexpected prompt"),
        )
        .expect_err("interactive batch must also reject later newer source after -u skip");
        assert!(
            err.to_string().contains("will not overwrite just-created"),
            "unexpected error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&dest).expect("read out/x"),
            "original"
        );
    }

    #[test]
    fn update_same_file_does_not_block_later_newer_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("out");
        let dir_b = dir.path().join("b");
        std::fs::create_dir_all(&out).expect("create out");
        std::fs::create_dir_all(&dir_b).expect("create b");

        let dest = out.join("x");
        let src_b = dir_b.join("x");
        std::fs::write(&dest, "original").expect("write out/x");
        set_file_mtime(&dest, FileTime::from_unix_time(200, 0)).unwrap();
        std::fs::write(&src_b, "newer").expect("write b/x");
        set_file_mtime(&src_b, FileTime::from_unix_time(300, 0)).unwrap();

        let options = uu_mv::Options {
            update: UpdateMode::IfOlder,
            ..move_options()
        };
        move_sources(
            &[dest.clone(), src_b.clone()],
            &out,
            &options,
            &Signals::empty(),
            Span::test_data(),
        )
        .expect("same-file out/x must not block newer b/x from updating out/x");
        assert!(!src_b.exists());
        assert_eq!(
            std::fs::read_to_string(&dest).expect("read updated out/x"),
            "newer"
        );
    }

    #[test]
    fn update_missing_source_does_not_block_later_source() {
        for (batch, existing) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().expect("temp dir");
            let out = dir.path().join("out");
            let dir_a = dir.path().join("a");
            let dir_b = dir.path().join("b");
            std::fs::create_dir_all(&out).expect("create out");
            std::fs::create_dir_all(&dir_a).expect("create a");
            std::fs::create_dir_all(&dir_b).expect("create b");

            let a_x = dir_a.join("x");
            let b_x = dir_b.join("x");
            std::fs::write(&a_x, "from-a").expect("write a/x");
            std::fs::write(&b_x, "from-b").expect("write b/x");

            let dest = out.join("x");
            if existing {
                std::fs::write(&dest, "original").unwrap();
                for (path, time) in [(&a_x, 100), (&dest, 200), (&b_x, 300)] {
                    set_file_mtime(path, FileTime::from_unix_time(time, 0)).unwrap();
                }
            }
            let options = uu_mv::Options {
                update: UpdateMode::IfOlder,
                ..if batch {
                    interactive_move_options()
                } else {
                    move_options()
                }
            };
            // Moving `a` first makes `a/x` disappear before the loop reaches it;
            // the missing `a/x` must not reserve `out/x` and block `b/x`.
            let dir_d = dir.path().join("d");
            std::fs::create_dir(&dir_d).unwrap();
            let sources = [dir_a.clone(), a_x, b_x.clone(), dir_d];
            let result = if batch {
                move_sources_interactive_batch(
                    &sources,
                    &out,
                    &options,
                    &Signals::empty(),
                    Span::test_data(),
                    |path| {
                        assert!(existing);
                        assert_eq!(path, dest);
                        Ok(true)
                    },
                )
            } else {
                move_sources(
                    &sources,
                    &out,
                    &options,
                    &Signals::empty(),
                    Span::test_data(),
                )
            };
            assert!(
                result.is_ok(),
                "missing a/x must not block b/x from moving to out/x: {result:?}"
            );
            assert!(!dir_a.exists());
            assert!(!b_x.exists());
            assert!(out.join("d").is_dir());
            assert_eq!(
                std::fs::read_to_string(out.join("x")).expect("read out/x"),
                "from-b"
            );
        }
    }

    #[test]
    fn interactive_batch_flush_error_still_moves_current_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("out");
        std::fs::create_dir(&out).expect("create out");

        let src_a = dir.path().join("a");
        let src_b = dir.path().join("b");
        let src_non_ascii = dir.path().join("café.txt");
        let dest_a = out.join("a");
        let dest_b = out.join("b");
        std::fs::write(&src_a, "from-a").expect("write a");
        std::fs::write(&src_b, "from-b").expect("write b");
        std::fs::write(&dest_b, "existing-b").expect("write out/b");
        std::fs::write(&src_non_ascii, "from-cafe").expect("write non-ascii");

        let sources = [src_a.clone(), src_b, src_non_ascii.clone()];
        let err = move_sources_interactive_batch(
            &sources,
            &out,
            &interactive_move_options(),
            &Signals::empty(),
            Span::test_data(),
            |path| {
                assert_eq!(path, dest_b);
                // Make earlier expected-missing destination appear before flush.
                std::fs::write(&dest_a, "appeared").expect("write out/a");
                Ok(false)
            },
        )
        .expect_err("flush must fail when expected-missing destination appeared");

        assert!(
            err.to_string().contains("appeared after prompting"),
            "unexpected error: {err}"
        );
        assert_eq!(std::fs::read_to_string(&dest_a).unwrap(), "appeared");
        assert!(src_a.exists());
        assert!(!src_non_ascii.exists());
        assert_eq!(
            std::fs::read_to_string(out.join("café.txt")).unwrap(),
            "from-cafe"
        );
    }
}
