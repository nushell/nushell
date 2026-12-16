use super::util::{confirm, entry_exists, is_directory, is_same_file, run_interruptible};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_path::expand_path_with;
use nu_protocol::{
    NuGlob, Signals, record,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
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
        let update = if call.has_flag(engine_state, stack, "update")? {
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
        for mut p in paths {
            p.item = p.item.strip_ansi_string_unlikely();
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
            nu_utils::strip_ansi_string_unlikely(spanned_target.item.to_string()),
            &cwd,
            matches!(spanned_target.item, NuGlob::Expand(..)),
        );

        // Collect verbose messages before the move
        let verbose = verbose.then(|| {
            let into_dir = !exact && abs_target_path.is_dir();

            source_files
                .iter()
                .map(|src| {
                    let dest = if into_dir {
                        abs_target_path.join(src.file_name().unwrap_or_default())
                    } else {
                        abs_target_path.clone()
                    };
                    (src.clone(), dest)
                })
                .collect::<Vec<_>>()
        });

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
        move_sources(
            &source_files,
            &abs_target_path,
            exact,
            &options,
            engine_state.signals(),
            call.head,
        )?;

        let Some(verbose) = verbose else {
            return Ok(PipelineData::empty());
        };

        let output: Vec<Value> = verbose
            .into_iter()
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

/// Moves every source to `target`, polling `signals` between files.
fn move_sources(
    source_files: &[PathBuf],
    target_path: &Path,
    exact: bool,
    options: &uu_mv::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    signals.check(&span)?;

    // Without `--exact`, `uu_mv` only accepts several sources when the target
    // is an existing directory. Let it produce the error for that case.
    if source_files.len() > 1 && !exact && !target_path.is_dir() {
        return move_batch(source_files, target_path, options);
    }

    let interactive = matches!(options.overwrite, uu_mv::OverwriteMode::Interactive);
    let target_is_dir = !exact && target_path.is_dir();

    run_interruptible(source_files, signals, span, |source| {
        let dest = if target_is_dir {
            source
                .file_name()
                .map_or_else(|| target_path.to_path_buf(), |name| target_path.join(name))
        } else {
            target_path.to_path_buf()
        };

        let mut options = options.clone();
        if interactive {
            if should_prompt_for_overwrite(source, &dest, &options.update)
                && !confirm_overwrite(&dest, signals, span)?
            {
                return Ok(());
            }
            // The overwrite was already confirmed with a `Signals`-aware prompt.
            options.overwrite = uu_mv::OverwriteMode::Force;
        }

        move_one(source, target_path, target_is_dir, &options)
    })
}

/// Moves one source with the same `uu_mv` entry point a batch move would use.
fn move_one(
    source: &Path,
    target_path: &Path,
    target_is_dir: bool,
    options: &uu_mv::Options,
) -> Result<(), ShellError> {
    if target_is_dir {
        // Passing the target as `target_dir` reaches `move_files_into_dir` for a
        // single source too, so per-file errors stay non-fatal like a batch move.
        let mut options = options.clone();
        options.target_dir = Some(target_path.to_path_buf().into_os_string());
        run_mv(&[source.to_path_buf().into_os_string()], &options)
    } else {
        let files = [
            source.to_path_buf().into_os_string(),
            target_path.to_path_buf().into_os_string(),
        ];
        run_mv(&files, options)
    }
}

/// Moves the given sources with a single call, appending `target_path`.
fn move_batch(
    source_files: &[PathBuf],
    target_path: &Path,
    options: &uu_mv::Options,
) -> Result<(), ShellError> {
    let mut files = source_files
        .iter()
        .cloned()
        .map(PathBuf::into_os_string)
        .collect::<Vec<OsString>>();
    files.push(target_path.to_path_buf().into_os_string());
    run_mv(&files, options)
}

fn run_mv(files: &[OsString], options: &uu_mv::Options) -> Result<(), ShellError> {
    if let Err(error) = uu_mv::mv(files, options) {
        return Err(ShellError::Generic(GenericError::new_internal(
            format!("{error}"),
            translate!(&error.to_string()),
        )));
    }
    Ok(())
}

/// Whether `uu_mv` would ask before overwriting `dest` for `source`.
fn should_prompt_for_overwrite(source: &Path, dest: &Path, update: &UpdateMode) -> bool {
    let Ok(source_metadata) = source.symlink_metadata() else {
        return false;
    };
    if !entry_exists(dest) {
        return false;
    }
    if is_same_file(source, dest) || (is_directory(dest) && !source_metadata.is_dir()) {
        return false;
    }
    if update == &UpdateMode::IfOlder {
        let source_time = source.metadata().and_then(|metadata| metadata.modified());
        let dest_time = dest.metadata().and_then(|metadata| metadata.modified());
        if let (Ok(source_time), Ok(dest_time)) = (source_time, dest_time)
            && source_time <= dest_time
        {
            return false;
        }
    }
    true
}

fn confirm_overwrite(dest: &Path, signals: &Signals, span: Span) -> Result<bool, ShellError> {
    confirm(
        format!("mv: overwrite '{}'?", dest.display()),
        signals,
        span,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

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

    fn interrupted_signals() -> Signals {
        Signals::new(Arc::new(AtomicBool::new(true)))
    }

    /// Fails a prompt quickly if one is shown, instead of blocking on the TTY.
    fn signals_interrupted_later() -> Signals {
        let flag = Arc::new(AtomicBool::new(false));
        let signals = Signals::new(flag.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            flag.store(true, Ordering::Relaxed);
        });
        signals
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
            false,
            &move_options(),
            &interrupted_signals(),
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(source.exists());
        assert!(!dest.exists());
    }

    #[test]
    fn interrupted_interactive_move_returns_interrupted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        let dest = dir.path().join("dest.txt");
        std::fs::write(&source, "hello").expect("write source");
        std::fs::write(&dest, "old").expect("write dest");

        let result = move_sources(
            std::slice::from_ref(&source),
            &dest,
            false,
            &interactive_move_options(),
            &interrupted_signals(),
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(source.exists());
        assert_eq!(std::fs::read_to_string(&dest).expect("read dest"), "old");
    }

    #[test]
    fn confirm_overwrite_aborts_when_interrupted() {
        let dest = Path::new("existing.txt");
        let result = confirm_overwrite(dest, &interrupted_signals(), Span::test_data());
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
    }

    #[test]
    fn prompt_is_skipped_for_same_file_and_file_over_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let existing_dir = dir.path().join("existing-dir");
        std::fs::create_dir(&existing_dir).expect("create existing dir");
        let existing_file = dir.path().join("existing.txt");
        std::fs::write(&existing_file, "old").expect("write existing file");

        assert!(!should_prompt_for_overwrite(
            &source,
            &source,
            &UpdateMode::All
        ));
        assert!(!should_prompt_for_overwrite(
            &source,
            &existing_dir,
            &UpdateMode::All
        ));
        assert!(should_prompt_for_overwrite(
            &source,
            &existing_file,
            &UpdateMode::All
        ));
    }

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
            false,
            &interactive_move_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        let error = result.expect_err("moving a file onto itself must fail");
        assert!(error.to_string().contains("same"), "unexpected: {error}");
        assert!(source.exists());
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
            false,
            &interactive_move_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        assert!(result.is_ok());
        assert!(source.exists());
        assert!(target.join("item").is_dir());
    }
}
