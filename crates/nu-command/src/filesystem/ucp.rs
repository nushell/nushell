use super::util::{confirm, entry_exists, is_directory, is_same_file, run_interruptible};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_protocol::{
    NuGlob, Signals,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
    collections::HashSet,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};
use uu_cp::{BackupMode, CopyMode, CpError, UpdateMode};
use uucore::{localized_help_template, translate};

// TODO: related to uucore::error::set_exit_code(EXIT_ERR)
// const EXIT_ERR: i32 = 1;

#[derive(Clone)]
pub struct UCp;

impl Command for UCp {
    fn name(&self) -> &str {
        "cp"
    }

    fn description(&self) -> &str {
        "Copy files using uutils/coreutils cp."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["copy", "file", "files", "coreutils"]
    }

    fn signature(&self) -> Signature {
        Signature::build("cp")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .switch("recursive", "Copy directories recursively.", Some('r'))
            .switch(
                "no-dereference",
                "Copy symbolic links as symbolic links instead of their targets.",
                Some('P'),
            )
            .switch("verbose", "Explicitly state what is being done.", Some('v'))
            .switch(
                "force",
                "If an existing destination file cannot be opened, remove it and try
                    again (this option is ignored when the -n option is also used).
                    Currently not implemented for windows.",
                Some('f'),
            )
            .switch("interactive", "Ask before overwriting files.", Some('i'))
            .switch(
                "update",
                "Copy only when the SOURCE file is newer than the destination file or when the destination file is missing.",
                Some('u')
            )
            .switch("progress", "Display a progress bar.", Some('p'))
            .switch("no-clobber", "Do not overwrite an existing file.", Some('n'))
            .switch(
                "link",
                "Create hard links to regular files instead of copying. Symbolic links are \
                    followed and their targets are linked (use --no-dereference to link the \
                    links themselves).",
                Some('l'),
            )
            .named(
                "preserve",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Preserve only the specified attributes (empty list means no attributes preserved)
                    if not specified only mode is preserved
                    possible values: mode, ownership (unix only), timestamps, context, link, links, xattr.",
                None
            )
            .switch("debug", "Explain how a file is copied. Implies -v.", None)
            .switch("all", "Let glob patterns match hidden names (those starting with '.') at any depth.", Some('a'))
            .rest("paths", SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]), "Copy SRC file/s to DEST.")
            .allow_variants_without_examples(true)
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Copy myfile to dir_b.",
                example: "cp myfile dir_b",
                result: None,
            },
            Example {
                description: "Recursively copy dir_a to dir_b.",
                example: "cp -r dir_a dir_b",
                result: None,
            },
            Example {
                description: "Recursively copy dir_a to dir_b, and print the feedbacks.",
                example: "cp -r -v dir_a dir_b",
                result: None,
            },
            Example {
                description: "Move many files into a directory.",
                example: "cp *.txt dir_a",
                result: None,
            },
            Example {
                description: "Copy only if source file is newer than target file.",
                example: "cp -u myfile newfile",
                result: None,
            },
            Example {
                description: "Copy file preserving mode and timestamps attributes.",
                example: "cp --preserve [ mode timestamps ] myfile newfile",
                result: None,
            },
            Example {
                description: "Copy file erasing all attributes.",
                example: "cp --preserve [] myfile newfile",
                result: None,
            },
            Example {
                description: "Copy a symbolic link without copying the target.",
                example: "cp --no-dereference link-to-file newlink",
                result: None,
            },
            Example {
                description: "Recursively create hard links to regular files instead of copying.",
                example: "cp -lr dir_a dir_b",
                result: None,
            },
            Example {
                description: "Copy file to a directory three levels above its current location.",
                example: "cp myfile ....",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // setup the uutils error translation
        let _ = localized_help_template("cp");

        let interactive = call.has_flag(engine_state, stack, "interactive")?;
        let link = call.has_flag(engine_state, stack, "link")?;
        let update_flag = call.has_flag(engine_state, stack, "update")?;
        if link && update_flag {
            return Err(ShellError::IncompatibleParameters {
                left_message: "--link cannot be used with --update".into(),
                left_span: call.get_flag_span(stack, "link").unwrap_or(call.head),
                right_message: "--update cannot be used with --link".into(),
                right_span: call.get_flag_span(stack, "update").unwrap_or(call.head),
            });
        }
        let update = if update_flag {
            UpdateMode::IfOlder
        } else {
            UpdateMode::All
        };
        let copy_mode = if link {
            CopyMode::Link
        } else if update_flag {
            CopyMode::Update
        } else {
            CopyMode::Copy
        };

        let force = call.has_flag(engine_state, stack, "force")?;
        let no_clobber = call.has_flag(engine_state, stack, "no-clobber")?;
        let progress = call.has_flag(engine_state, stack, "progress")?
            && !engine_state.is_editor_owned_output()
            && !stack.is_stderr_suppressed();
        let recursive = call.has_flag(engine_state, stack, "recursive")?;
        let no_dereference = call.has_flag(engine_state, stack, "no-dereference")?;
        let suppress_stdout = engine_state.is_editor_owned_output() || stack.is_stdout_suppressed();
        let verbose = call.has_flag(engine_state, stack, "verbose")? && !suppress_stdout;
        let preserve: Option<Value> = call.get_flag(engine_state, stack, "preserve")?;
        let all = call.has_flag(engine_state, stack, "all")?;

        let debug = call.has_flag(engine_state, stack, "debug")? && !suppress_stdout;
        let overwrite = if no_clobber {
            uu_cp::OverwriteMode::NoClobber
        } else if interactive {
            stack.require_stdin(call.head)?;
            if force {
                uu_cp::OverwriteMode::Interactive(uu_cp::ClobberMode::Force)
            } else {
                uu_cp::OverwriteMode::Interactive(uu_cp::ClobberMode::Standard)
            }
        } else if force {
            uu_cp::OverwriteMode::Clobber(uu_cp::ClobberMode::Force)
        } else {
            uu_cp::OverwriteMode::Clobber(uu_cp::ClobberMode::Standard)
        };
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        let reflink_mode = uu_cp::ReflinkMode::Auto;
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        let reflink_mode = uu_cp::ReflinkMode::Never;
        let mut paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        if paths.is_empty() {
            return Err(ShellError::Generic(
                GenericError::new("Missing file operand", "Missing file operand", call.head)
                    .with_help("Please provide source and destination paths"),
            ));
        }

        if paths.len() == 1 {
            return Err(ShellError::Generic(GenericError::new(
                "Missing destination path",
                format!(
                    "Missing destination path operand after {}",
                    paths[0].item.as_ref()
                ),
                paths[0].span,
            )));
        }
        let target = paths.pop().expect("Should not be reached?");
        let target_path = PathBuf::from(&nu_utils::strip_ansi_string_unlikely(
            target.item.to_string(),
        ));
        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let target_path = nu_path::expand_path_with(target_path, &cwd, target.item.is_expand());
        if target.item.as_ref().ends_with(MAIN_SEPARATOR) && !target_path.is_dir() {
            return Err(ShellError::Generic(GenericError::new(
                "is not a directory",
                "is not a directory",
                target.span,
            )));
        };

        // paths now contains the sources

        let mut sources: Vec<(Vec<PathBuf>, bool)> = Vec::new();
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
                if !recursive && source_path_is_dir(&path, !no_dereference) {
                    return Err(ShellError::Generic(
                        GenericError::new(
                            "could_not_copy_directory",
                            "resolves to a directory (not copied)",
                            p.span,
                        )
                        .with_help("Directories must be copied using \"--recursive\""),
                    ));
                };
                app_vals.push(path)
            }
            sources.push((app_vals, p.item.is_expand()));
        }

        // Make sure to send absolute paths to avoid uu_cp looking for cwd in std::env which is not
        // supported in Nushell
        for (sources, need_expand_tilde) in sources.iter_mut() {
            for src in sources.iter_mut() {
                if !src.is_absolute() {
                    *src = nu_path::expand_path_with(&*src, &cwd, *need_expand_tilde);
                }
            }
        }
        let sources: Vec<PathBuf> = sources.into_iter().flat_map(|x| x.0).collect();

        let attributes = make_attributes(preserve)?;

        let options = uu_cp::Options {
            overwrite,
            reflink_mode,
            recursive,
            debug,
            attributes,
            verbose: verbose || debug,
            dereference: (!recursive || link) && !no_dereference,
            progress_bar: progress,
            attributes_only: false,
            backup: BackupMode::None,
            copy_contents: false,
            cli_dereference: false,
            copy_mode,
            no_target_dir: false,
            one_file_system: false,
            parents: false,
            sparse_mode: uu_cp::SparseMode::Auto,
            strip_trailing_slashes: false,
            backup_suffix: String::from("~"),
            target_dir: None,
            update,
            set_selinux_context: false,
            context: None,
        };

        copy_sources(
            &sources,
            &target_path,
            &options,
            engine_state.signals(),
            call.head,
        )?;
        Ok(PipelineData::empty())
    }
}

/// Copies every source to `target`, polling `signals` between files.
fn copy_sources(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    signals.check(&span)?;

    // `uu_cp` rejects several sources that are not copied into a directory.
    // Let it validate the whole list once so the error stays unchanged.
    if sources.len() > 1 && !target.is_dir() {
        return copy_batch(sources, target, options);
    }

    run_interruptible(sources, signals, span, |source| {
        if matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_)) {
            copy_source_interactive(source, target, options, signals, span)
        } else {
            copy_batch(std::slice::from_ref(source), target, options)
        }
    })
}

/// Copies one source interactively, asking a [`Signals`]-aware prompt before
/// overwriting existing files.
///
/// Confirmed overwrites are copied first. The source tree is then copied with
/// `--no-clobber`, which fills in every destination that does not exist yet
/// (or was just confirmed) and leaves declined files untouched.
fn copy_source_interactive(
    source: &Path,
    target: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    signals.check(&span)?;

    let source = source.to_path_buf();
    let dest = destination_for(&source, target, target.is_dir());
    if skips_interactive_prompt(&source, &dest, options) {
        // `uu_cp` rejects these copies before it would ask to overwrite, so let
        // it report the error instead of swallowing the copy behind a decline.
        return copy_batch(
            std::slice::from_ref(&source),
            target,
            &clobber_options(options),
        );
    }

    let mut approved = Vec::new();
    let mut visited = HashSet::new();
    collect_approved_overwrites(
        &source,
        &dest,
        options,
        signals,
        span,
        &mut visited,
        &mut approved,
    )?;

    for (source, dest) in &approved {
        signals.check(&span)?;
        copy_approved_file(source, dest, options)?;
        signals.check(&span)?;
    }

    signals.check(&span)?;
    let no_clobber = uu_cp::Options {
        overwrite: uu_cp::OverwriteMode::NoClobber,
        ..options.clone()
    };
    copy_batch(std::slice::from_ref(&source), target, &no_clobber)?;
    signals.check(&span)?;
    Ok(())
}

/// Mirrors `uu_cp`'s destination path computation for a single source.
fn destination_for(source: &Path, target: &Path, target_is_dir: bool) -> PathBuf {
    if !target_is_dir {
        return target.to_path_buf();
    }
    if source == Path::new(".") {
        return target.to_path_buf();
    }
    let root = source.parent().unwrap_or(source);
    uu_cp::localize_to_target(root, source, target).unwrap_or_else(|_| target.to_path_buf())
}

/// Walks the source tree and asks the user about every destination that already
/// exists, collecting the overwrites that were confirmed.
fn collect_approved_overwrites(
    source: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    visited: &mut HashSet<PathBuf>,
    approved: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), ShellError> {
    signals.check(&span)?;

    if source.symlink_metadata().is_err() {
        // Let `uu_cp` report missing sources while copying the tree.
        return Ok(());
    }
    let is_dir = source_is_directory(source, options);
    if is_dir {
        if !options.recursive || dest.starts_with(source) {
            return Ok(());
        }
        let visited_dir = if options.dereference {
            let Ok(canonical) = source.canonicalize() else {
                return Ok(());
            };
            if !visited.insert(canonical.clone()) {
                return Ok(());
            }
            Some(canonical)
        } else {
            None
        };

        let entries = std::fs::read_dir(source);
        if let Ok(entries) = entries {
            for entry in entries {
                signals.check(&span)?;
                let Ok(entry) = entry else { continue };
                collect_approved_overwrites(
                    &entry.path(),
                    &dest.join(entry.file_name()),
                    options,
                    signals,
                    span,
                    visited,
                    approved,
                )?;
            }
        }

        if let Some(canonical) = visited_dir {
            visited.remove(&canonical);
        }
        return Ok(());
    }

    if !entry_exists(dest) {
        return Ok(());
    }
    if is_same_file(source, dest) {
        // The no-clobber pass reports the same-file error from `uu_cp`.
        return Ok(());
    }
    if is_directory(dest) && !source_is_directory(source, options) {
        // Copying a file over a directory is an error in `uu_cp`; copy it
        // directly so that error is reported instead of treated as declined.
        approved.push((source.to_path_buf(), dest.to_path_buf()));
        return Ok(());
    }
    if should_prompt_for_overwrite(source, dest, options) && confirm_overwrite(dest, signals, span)?
    {
        approved.push((source.to_path_buf(), dest.to_path_buf()));
    }
    Ok(())
}

fn source_is_directory(source: &Path, options: &uu_cp::Options) -> bool {
    source.is_dir() && (options.dereference || !source.is_symlink())
}

/// Whether `uu_cp` rejects the copy for structural reasons before it would ask
/// about overwriting.
fn skips_interactive_prompt(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    is_same_file(source, dest) || (is_directory(dest) && !source_is_directory(source, options))
}

/// Whether `uu_cp` would ask before overwriting `dest` for `source`.
fn should_prompt_for_overwrite(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    match options.update {
        UpdateMode::IfOlder => {
            let newer = source
                .metadata()
                .and_then(|metadata| metadata.modified())
                .and_then(|source_time| {
                    dest.metadata()
                        .and_then(|metadata| metadata.modified())
                        .map(|dest_time| source_time > dest_time)
                });
            newer.unwrap_or(true)
        }
        // Nushell's `cp` only builds `All` or `IfOlder` (`--update`).
        UpdateMode::All => true,
        _ => false,
    }
}

fn confirm_overwrite(dest: &Path, signals: &Signals, span: Span) -> Result<bool, ShellError> {
    confirm(
        format!("cp: overwrite '{}'?", dest.display()),
        signals,
        span,
    )
}

/// Copies a single file whose overwrite the user confirmed.
fn copy_approved_file(
    source: &Path,
    dest: &Path,
    options: &uu_cp::Options,
) -> Result<(), ShellError> {
    let options = uu_cp::Options {
        // `dest` is already resolved, so copy to that exact path.
        no_target_dir: true,
        recursive: false,
        parents: false,
        progress_bar: false,
        ..clobber_options(options)
    };
    let source = source.to_path_buf();
    copy_batch(std::slice::from_ref(&source), dest, &options)
}

/// Turns the interactive overwrite mode into plain clobbering.
fn clobber_options(options: &uu_cp::Options) -> uu_cp::Options {
    let overwrite = match options.overwrite {
        uu_cp::OverwriteMode::Interactive(clobber) => uu_cp::OverwriteMode::Clobber(clobber),
        overwrite => overwrite,
    };
    uu_cp::Options {
        overwrite,
        ..options.clone()
    }
}

/// Runs [`uu_cp::copy`], ignoring the non-fatal partial-copy result.
fn copy_batch(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
) -> Result<(), ShellError> {
    if let Err(error) = uu_cp::copy(sources, target, options) {
        match error {
            // code should still be EXIT_ERR as does GNU cp
            CpError::NotAllFilesCopied => {}
            _ => {
                return Err(ShellError::Generic(GenericError::new_internal(
                    format!("{error}"),
                    translate!(&error.to_string()),
                )));
            }
        };
        // TODO: What should we do in place of set_exit_code?
        // uucore::error::set_exit_code(EXIT_ERR);
    }
    Ok(())
}

const ATTR_UNSET: uu_cp::Preserve = uu_cp::Preserve::No { explicit: true };
const ATTR_SET: uu_cp::Preserve = uu_cp::Preserve::Yes { required: true };

fn make_attributes(preserve: Option<Value>) -> Result<uu_cp::Attributes, ShellError> {
    if let Some(preserve) = preserve {
        let mut attributes = uu_cp::Attributes {
            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "android",
                target_os = "macos",
                target_os = "netbsd",
                target_os = "openbsd"
            ))]
            ownership: ATTR_UNSET,
            mode: ATTR_UNSET,
            timestamps: ATTR_UNSET,
            context: ATTR_UNSET,
            links: ATTR_UNSET,
            xattr: ATTR_UNSET,
        };
        parse_and_set_attributes_list(&preserve, &mut attributes)?;

        Ok(attributes)
    } else {
        // By default don't preserve anything as per
        // https://docs.rs/uu_cp/latest/uu_cp/struct.Attributes.html
        Ok(uu_cp::Attributes::NONE)
    }
}

fn source_path_is_dir(path: &Path, follow_symlink: bool) -> bool {
    if follow_symlink {
        return path.is_dir();
    }

    matches!(path.symlink_metadata(),
        Ok(metadata) if metadata.file_type().is_dir()
    )
}

fn parse_and_set_attributes_list(
    list: &Value,
    attribute: &mut uu_cp::Attributes,
) -> Result<(), ShellError> {
    match list {
        Value::List { vals, .. } => {
            for val in vals {
                parse_and_set_attribute(val, attribute)?;
            }
            Ok(())
        }
        _ => Err(ShellError::IncompatibleParametersSingle {
            msg: "--preserve flag expects a list of strings".into(),
            span: list.span(),
        }),
    }
}

fn parse_and_set_attribute(
    value: &Value,
    attribute: &mut uu_cp::Attributes,
) -> Result<(), ShellError> {
    match value {
        Value::String { val, .. } => {
            let attribute = match val.as_str() {
                "mode" => &mut attribute.mode,
                #[cfg(any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "android",
                    target_os = "macos",
                    target_os = "netbsd",
                    target_os = "openbsd"
                ))]
                "ownership" => &mut attribute.ownership,
                "timestamps" => &mut attribute.timestamps,
                "context" => &mut attribute.context,
                "link" | "links" => &mut attribute.links,
                "xattr" => &mut attribute.xattr,
                _ => {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: format!("--preserve flag got an unexpected attribute \"{val}\""),
                        span: value.span(),
                    });
                }
            };
            *attribute = ATTR_SET;
            Ok(())
        }
        _ => Err(ShellError::IncompatibleParametersSingle {
            msg: "--preserve flag expects a list of strings".into(),
            span: value.span(),
        }),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    fn copy_options() -> uu_cp::Options {
        uu_cp::Options {
            overwrite: uu_cp::OverwriteMode::Clobber(uu_cp::ClobberMode::Standard),
            ..uu_cp::Options::default()
        }
    }

    fn interactive_copy_options() -> uu_cp::Options {
        uu_cp::Options {
            overwrite: uu_cp::OverwriteMode::Interactive(uu_cp::ClobberMode::Standard),
            ..uu_cp::Options::default()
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
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UCp)
    }

    #[test]
    fn interrupted_copy_returns_interrupted_without_copying() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        let dest = dir.path().join("dest.txt");
        std::fs::write(&source, "hello").expect("write source");

        let result = copy_sources(
            std::slice::from_ref(&source),
            &dest,
            &copy_options(),
            &interrupted_signals(),
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(!dest.exists());
    }

    #[test]
    fn interrupted_interactive_copy_returns_interrupted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        let dest = dir.path().join("dest.txt");
        std::fs::write(&source, "hello").expect("write source");
        std::fs::write(&dest, "old").expect("write dest");

        let result = copy_sources(
            std::slice::from_ref(&source),
            &dest,
            &interactive_copy_options(),
            &interrupted_signals(),
            Span::test_data(),
        );

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(std::fs::read_to_string(&dest).expect("read dest"), "old");
    }

    #[test]
    fn confirm_overwrite_aborts_when_interrupted() {
        let dest = Path::new("existing.txt");
        let result = confirm_overwrite(dest, &interrupted_signals(), Span::test_data());
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
    }

    #[test]
    fn interactive_prompt_skips_same_file_and_directory_destination() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let dest_dir = dir.path().join("dest-dir");
        std::fs::create_dir(&dest_dir).expect("create dest dir");
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "other").expect("write other");

        let options = interactive_copy_options();
        assert!(skips_interactive_prompt(&source, &source, &options));
        assert!(skips_interactive_prompt(&source, &dest_dir, &options));
        assert!(!skips_interactive_prompt(&source, &other, &options));
    }

    #[test]
    fn interactive_copy_does_not_prompt_for_same_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");

        let result = copy_source_interactive(
            &source,
            &source,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        assert!(result.is_ok());
        assert!(source.exists());
    }

    #[test]
    fn interactive_copy_does_not_skip_file_over_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("item");
        std::fs::write(&source, "hello").expect("write source");
        let target = dir.path().join("target");
        std::fs::create_dir_all(target.join("item")).expect("create destination directory");

        let result = copy_source_interactive(
            &source,
            &target,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
        );

        assert!(result.is_ok());
        assert!(source.exists());
        assert!(target.join("item").is_dir());
    }

    #[test]
    fn dangling_symlink_is_an_existing_destination() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let link = dir.path().join("dangling");
        if crate::filesystem::util::create_dangling_symlink(&link).is_err() {
            return;
        }

        assert!(!link.exists());
        assert!(entry_exists(&link));
        assert!(!skips_interactive_prompt(
            &source,
            &link,
            &interactive_copy_options()
        ));
    }
}
