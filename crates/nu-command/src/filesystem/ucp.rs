use super::util::{
    confirm, entry_exists, is_directory, is_same_entry, is_same_file, run_interruptible,
};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_protocol::{
    NuGlob, Signals,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
    collections::{HashMap, HashSet},
    path::{MAIN_SEPARATOR, Path, PathBuf},
};
use uu_cp::{BackupMode, CopyMode, UpdateMode};
use uucore::{fs::FileInformation, localized_help_template, translate};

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
                description: "Recursively copy the contents of dir_a into an existing dir_b.",
                example: "cp -r dir_a/. dir_b",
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
        let dereference = (!recursive || link) && !no_dereference;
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
        let target_path = PathBuf::from(target.item.as_ref());
        let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();
        let target_path = nu_path::expand_path_with(target_path, &cwd, target.item.is_expand());
        // A trailing separator means "copy into this directory". Reject that before
        // source globbing when the copy is not recursive, or when the destination
        // exists and is not a directory, or its parent directory is missing.
        // Whether a recursive copy onto a missing destination is allowed depends
        // on the expanded sources, below.
        // `exists`/`is_dir` on the expanded path follow a trailing separator, so a
        // file looks missing; the separator-stripped path is what actually exists.
        let target_ends_with_separator = target.item.as_ref().ends_with(MAIN_SEPARATOR);
        let destination_missing = target_ends_with_separator && {
            let stripped = nu_path::strip_trailing_slash(&target_path);
            stripped
                .symlink_metadata()
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                && stripped.parent().is_some_and(Path::is_dir)
        };
        if target_ends_with_separator
            && !target_path.is_dir()
            && (!recursive || !destination_missing)
        {
            return Err(not_a_directory(target.span));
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
            let copy_contents = ends_with_dot_component(p.item.as_ref());
            let mut app_vals: Vec<PathBuf> = Vec::new();
            for v in exp_files {
                let mut path = v?;
                // Expanding the path removed the `.` or resolved the `..`. `uu_cp` needs a dot
                // at the end to copy the contents of the directory instead of the directory.
                if copy_contents && path.is_dir() {
                    path.push(".");
                }
                if !recursive && source_path_is_dir(&path, dereference) {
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

        // `expand_path_with` keeps the trailing separator. Strip it only for a
        // copy of exactly one directory onto a path that does not exist yet, so
        // `uu_cp` receives the same path as the no-slash command and creates that
        // directory. Any other missing destination is still "copy into this
        // directory". Follow source symlinks only when `uu_cp` itself will
        // dereference them (e.g. `-r -l` without `--no-dereference`).
        let target_path = if !destination_missing {
            target_path
        } else if sources.len() == 1 && source_path_is_dir(&sources[0], dereference) {
            nu_path::strip_trailing_slash(&target_path).into_owned()
        } else {
            return Err(not_a_directory(target.span));
        };

        let attributes = make_attributes(preserve)?;

        let options = uu_cp::Options {
            overwrite,
            reflink_mode,
            recursive,
            debug,
            attributes,
            verbose: verbose || debug,
            dereference,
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

/// Returns whether `sources` should be passed to a single [`uu_cp::copy`] call.
fn should_copy_as_single_batch(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
) -> bool {
    // `uu_cp` rejects several sources that are not copied into a directory.
    // Let it validate the whole list once so the error stays unchanged.
    if sources.len() > 1 && !target.is_dir() {
        return true;
    }
    if matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_)) {
        return false;
    }
    // Keep uu_cp's symlink history when trees overlap or names can alias.
    let fold_case = cfg!(any(windows, target_os = "macos"));
    if sources.len() > 1 && (options.recursive || (fold_case && !options.dereference)) {
        let mut destinations = HashMap::new();
        for source in sources {
            if ends_with_dot_path(source) {
                return true;
            }
            let dest = destination_for(source, target, true);
            let name = dest.file_name().unwrap_or_default();
            // Filesystem Unicode normalization and folding vary by volume.
            if fold_case && !name.as_encoded_bytes().is_ascii() {
                return true;
            }
            let key = if fold_case {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            // Exact non-recursive duplicates get a specific error in copy_sources.
            if let Some(previous) = destinations.insert(key, name.to_owned())
                && (options.recursive || previous != name)
            {
                return true;
            }
        }
    }
    // Preserve cross-source hard links (`uu_cp`'s inode map is per call) and
    // draw a single unified progress bar when `--progress` is requested.
    options.progress_bar || matches!(options.attributes.links, uu_cp::Preserve::Yes { .. })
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

    if should_copy_as_single_batch(sources, target, options) {
        return copy_batch(sources, target, options, span);
    }

    let target_is_dir = target.is_dir();
    let mut seen_sources = HashSet::new();
    let mut written_destinations = HashSet::new();
    let mut created_links = HashSet::new();

    run_interruptible(sources, signals, span, |source| {
        if !seen_sources.insert(source.clone()) {
            return Ok(());
        }

        let dest = destination_for(source, target, target_is_dir);
        let is_dir_merge = options.recursive
            && source_path_is_dir(source, options.dereference)
            && (ends_with_dot_path(source) || is_directory(&dest));

        // Even --no-clobber must report collisions between new files.
        if target_is_dir && !is_dir_merge && written_destinations.contains(&dest) {
            return Err(ShellError::Generic(GenericError::new(
                format!(
                    "will not overwrite just-created '{}' with '{}'",
                    dest.display(),
                    source.display()
                ),
                "will not overwrite just-created file",
                span,
            )));
        }

        let existed_before = entry_exists(&dest);
        let wrote_dest = if matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_)) {
            copy_source_interactive(source, target, options, signals, span, &mut created_links)?
        } else {
            check_created_link(source, &dest, &created_links, span)?;
            copy_batch(std::slice::from_ref(source), target, options, span)?;
            if !options.dereference && source.is_symlink() && !existed_before {
                record_created_link(&dest, &mut created_links, span)?;
            }
            !matches!(options.overwrite, uu_cp::OverwriteMode::NoClobber) || !existed_before
        };

        if target_is_dir && wrote_dest {
            written_destinations.insert(dest);
        }
        Ok(())
    })
}

// Track only links written by this invocation, including approved replacements.
#[derive(Default)]
struct CopyPlan {
    approved: Vec<(PathBuf, PathBuf)>,
    missing_links: Vec<PathBuf>,
    visited: HashSet<PathBuf>,
}

/// Copies one source interactively, asking a [`Signals`]-aware prompt before
/// overwriting existing files.
///
/// Confirmed overwrites are copied first. The source tree is then copied with
/// `--no-clobber`, which fills in every destination that does not exist yet
/// (or was just confirmed) and leaves declined files untouched.
///
/// Returns `Ok(true)` if the top-level destination was created or overwritten.
fn copy_source_interactive(
    source: &Path,
    target: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    created_links: &mut HashSet<FileInformation>,
) -> Result<bool, ShellError> {
    signals.check(&span)?;

    let source = source.to_path_buf();
    let dest = destination_for(&source, target, target.is_dir());
    let existed_before = entry_exists(&dest);

    let mut plan = CopyPlan::default();
    collect_approved_overwrites(
        &source,
        &dest,
        options,
        signals,
        span,
        created_links,
        &mut plan,
    )?;
    let approved = plan.approved;
    let approved_result = run_interruptible(&approved, signals, span, |(src, dst)| {
        copy_approved_file(src, dst, options, span)?;
        if !options.dereference && src.is_symlink() {
            record_created_link(dst, created_links, span)?;
        }
        Ok(())
    });
    if let Err(err @ ShellError::Interrupted { .. }) = approved_result {
        return Err(err);
    }

    signals.check(&span)?;
    let no_clobber = uu_cp::Options {
        overwrite: uu_cp::OverwriteMode::NoClobber,
        ..options.clone()
    };
    let copied = copy_batch(std::slice::from_ref(&source), target, &no_clobber, span);
    signals.check(&span)?;
    // run_interruptible continues after errors, even if only part of a tree was copied.
    for link in plan.missing_links {
        record_created_link(&link, created_links, span)?;
    }

    approved_result.and(copied)?;

    let wrote_dest = (!existed_before && entry_exists(&dest))
        || approved
            .iter()
            .any(|(_, approved_dest)| approved_dest == &dest);
    Ok(wrote_dest)
}

/// Mirrors `uu_cp`'s destination path computation for a single source.
fn destination_for(source: &Path, target: &Path, target_is_dir: bool) -> PathBuf {
    if !target_is_dir || ends_with_dot_path(source) {
        return target.to_path_buf();
    }
    let root = source.parent().unwrap_or(source);
    uu_cp::localize_to_target(root, source, target).unwrap_or_else(|_| target.to_path_buf())
}

/// Returns whether `path` ends with a literal `.` component (such as `dir/.`),
/// which `Path::parent` and `Path::file_name` normalize away.
fn ends_with_dot_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes == b"." || bytes.ends_with(b"/.") || (cfg!(windows) && bytes.ends_with(b"\\."))
}

fn record_created_link(
    dest: &Path,
    created_links: &mut HashSet<FileInformation>,
    span: Span,
) -> Result<(), ShellError> {
    if dest.is_symlink() {
        created_links.insert(
            FileInformation::from_path(dest, false)
                .map_err(|err| ShellError::Io(IoError::new(err, span, dest.to_path_buf())))?,
        );
    }
    Ok(())
}

fn check_created_link(
    source: &Path,
    dest: &Path,
    created_links: &HashSet<FileInformation>,
    span: Span,
) -> Result<(), ShellError> {
    // Check each component as we descend, before asking or following a directory link.
    if !created_links.is_empty() && dest.is_symlink() {
        let info = FileInformation::from_path(dest, false)
            .map_err(|err| ShellError::Io(IoError::new(err, span, dest.to_path_buf())))?;
        if created_links.contains(&info) {
            return Err(ShellError::Generic(GenericError::new(
                format!(
                    "will not copy '{}' through just-created symlink '{}'",
                    source.display(),
                    dest.display()
                ),
                "Not all files were copied",
                span,
            )));
        }
    }
    Ok(())
}

/// Walks the source tree and asks the user about every destination that already
/// exists, collecting the overwrites that were confirmed.
fn collect_approved_overwrites(
    source: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    created_links: &HashSet<FileInformation>,
    plan: &mut CopyPlan,
) -> Result<(), ShellError> {
    signals.check(&span)?;

    check_created_link(source, dest, created_links, span)?;
    if source.symlink_metadata().is_err() {
        // Let `uu_cp` report missing sources while copying the tree.
        return Ok(());
    }
    if !source_path_is_dir(source, options.dereference) {
        return plan_file_overwrite(source, dest, options, signals, span, plan);
    }
    // A symlinked destination is only followed for a top-level `dir/.` source, and
    // on Windows not even then. A non-directory destination holds nothing to ask about.
    if !options.recursive
        || (dest.is_symlink() && (!ends_with_dot_path(source) || dest.join("").is_symlink()))
        || is_dest_inside_source(source, dest)
    {
        return Ok(());
    }
    let visited_dir = if options.dereference {
        let Ok(canonical) = source.canonicalize() else {
            return Ok(());
        };
        if !plan.visited.insert(canonical.clone()) {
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
                created_links,
                plan,
            )?;
        }
    }

    if let Some(canonical) = visited_dir {
        plan.visited.remove(&canonical);
    }
    Ok(())
}

/// Only non-directory sources can reach the approved overwrite pass.
fn plan_file_overwrite(
    source: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    plan: &mut CopyPlan,
) -> Result<(), ShellError> {
    let copies_link = !options.dereference && source.is_symlink();
    if !entry_exists(dest) {
        if copies_link {
            plan.missing_links.push(dest.to_path_buf());
        }
        return Ok(());
    }
    if is_same_copy_target(source, dest, options) {
        // The no-clobber pass reports the same-file error from `uu_cp`.
        return Ok(());
    }
    if is_directory(dest) {
        // Copying a file over a directory is an error in `uu_cp`; copy it
        // directly so that error is reported instead of treated as declined.
        plan.approved
            .push((source.to_path_buf(), dest.to_path_buf()));
        return Ok(());
    }
    if dest.is_symlink() && !dest.exists() && (options.dereference || !source.is_symlink()) {
        // `uu_cp` refuses to write through a dangling symlink regardless of the
        // answer, so skip prompting and let the no-clobber pass handle it.
        return Ok(());
    }
    if should_prompt_for_overwrite(source, dest, options) && confirm_overwrite(dest, signals, span)?
    {
        plan.approved
            .push((source.to_path_buf(), dest.to_path_buf()));
    }
    Ok(())
}

/// Returns whether `dest` is inside `source` lexically or after resolving symlinks.
fn is_dest_inside_source(source: &Path, dest: &Path) -> bool {
    if dest.starts_with(source) {
        return true;
    }
    let Ok(canonical_source) = source.canonicalize() else {
        return false;
    };
    let canonical_dest = dest.canonicalize().ok().or_else(|| {
        dest.parent()
            .and_then(|parent| parent.canonicalize().ok())
            .map(|parent| {
                dest.file_name()
                    .map_or_else(|| parent.clone(), |name| parent.join(name))
            })
    });
    canonical_dest.is_some_and(|dest| dest.starts_with(&canonical_source))
}

/// Returns whether `uu_cp` treats `source` and `dest` as the same file.
///
/// With `--no-dereference`, two distinct symlinks that point to the same target
/// are separate entries, not the same file.
fn is_same_copy_target(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    if !options.dereference && source.is_symlink() && dest.is_symlink() {
        is_same_entry(source, dest)
    } else {
        is_same_file(source, dest)
    }
}

/// Whether `uu_cp` would ask before overwriting `dest` for `source`.
fn should_prompt_for_overwrite(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    match options.update {
        UpdateMode::IfOlder => {
            let source_metadata = if options.dereference {
                source.metadata()
            } else {
                source.symlink_metadata()
            };
            let newer = source_metadata
                .and_then(|metadata| metadata.modified())
                .and_then(|source_time| {
                    // uu_cp compares the link's own timestamp.
                    dest.symlink_metadata()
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
    span: Span,
) -> Result<(), ShellError> {
    // -T follows a directory link during validation. Let uu_cp derive
    // the same basename instead. Keep recursion for FIFOs and device nodes.
    let parent = dest
        .parent()
        .filter(|_| source.file_name() == dest.file_name() && dest.is_symlink() && dest.is_dir());
    let options = uu_cp::Options {
        no_target_dir: parent.is_none(),
        parents: false,
        progress_bar: false,
        ..clobber_options(options)
    };
    let source = source.to_path_buf();
    copy_batch(
        std::slice::from_ref(&source),
        parent.unwrap_or(dest),
        &options,
        span,
    )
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

/// Runs [`uu_cp::copy`], mapping errors to [`ShellError`].
fn copy_batch(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
    span: Span,
) -> Result<(), ShellError> {
    if let Err(error) = uu_cp::copy(sources, target, options) {
        return Err(ShellError::Generic(GenericError::new(
            format!("{error}"),
            translate!(&error.to_string()),
            span,
        )));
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

fn not_a_directory(span: Span) -> ShellError {
    ShellError::Generic(GenericError::new(
        "is not a directory",
        "is not a directory",
        span,
    ))
}

/// Checks whether the last component of a source is made of dots only, like `.` in `dir/.`.
/// `...` and longer stand for `../..`, quoted or not.
fn ends_with_dot_component(source: &str) -> bool {
    let name = source
        .trim_end_matches(std::path::is_separator)
        .rsplit(std::path::is_separator)
        .next()
        .unwrap_or_default();
    !name.is_empty() && name.chars().all(|c| c == '.')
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
            &mut HashSet::new(),
        );

        let err = result.expect_err("copying a file onto itself must fail");
        assert!(
            !matches!(err, ShellError::Interrupted { .. }),
            "should not have prompted: {err}"
        );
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
            &mut HashSet::new(),
        );

        let err = result.expect_err("copying a file over a directory must fail");
        assert!(
            !matches!(err, ShellError::Interrupted { .. }),
            "should not have prompted: {err}"
        );
        assert!(source.exists());
        assert!(target.join("item").is_dir());
    }

    #[test]
    fn interactive_copy_skips_prompt_for_dangling_symlink() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        let link = dir.path().join("dangling");
        if crate::filesystem::util::create_dangling_symlink(&link).is_err() {
            return;
        }

        let result = copy_source_interactive(
            &source,
            &link,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
            &mut HashSet::new(),
        );

        assert!(
            !matches!(result, Err(ShellError::Interrupted { .. })),
            "should not have prompted for a dangling symlink: {result:?}"
        );
    }

    #[test]
    fn destination_for_dot_source_targets_directory_directly() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source_contents = dir.path().join("src").join(".");
        let target = dir.path().join("dst");
        assert_eq!(destination_for(&source_contents, &target, true), target);
        assert_eq!(destination_for(Path::new("."), &target, true), target);
        assert_eq!(
            destination_for(Path::new("a/sub/"), &target, true),
            target.join("sub")
        );
    }

    // Cover collisions across separate source copies.
    #[test]
    fn no_clobber_only_rejects_a_just_created_destination() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let sources = ["a", "b"].map(|name| {
            let parent = dir.path().join(name);
            std::fs::create_dir(&parent).unwrap();
            std::fs::write(parent.join("x"), name).unwrap();
            parent.join("x")
        });
        let options = uu_cp::Options {
            overwrite: uu_cp::OverwriteMode::NoClobber,
            ..copy_options()
        };
        let copy = || {
            copy_sources(
                &sources,
                &out,
                &options,
                &Signals::empty(),
                Span::test_data(),
            )
        };
        assert!(copy().unwrap_err().to_string().contains("just-created"));
        assert_eq!(std::fs::read_to_string(out.join("x")).unwrap(), "a");
        std::fs::write(out.join("x"), "original").unwrap();
        copy().unwrap();
        assert_eq!(std::fs::read_to_string(out.join("x")).unwrap(), "original");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn case_aliases_share_symlink_history() {
        let dir = tempfile::tempdir().unwrap();
        for (recursive, first, second) in [(true, "a/Sub", "b/sub"), (false, "a/L", "b/l")] {
            let options = uu_cp::Options {
                recursive,
                dereference: false,
                ..copy_options()
            };
            let sources = [dir.path().join(first), dir.path().join(second)];
            assert!(should_copy_as_single_batch(&sources, dir.path(), &options));
        }
    }

    #[cfg(windows)]
    #[test]
    fn interactive_no_dereference_tracks_case_aliased_links() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let dest = dir.path().join("L");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        assert!(create_dir_link(&outside, &source));
        let mut plan = CopyPlan::default();
        let span = Span::test_data();
        let options = uu_cp::Options {
            recursive: false,
            dereference: false,
            ..interactive_copy_options()
        };
        plan_file_overwrite(&source, &dest, &options, &Signals::empty(), span, &mut plan).unwrap();
        assert_eq!(plan.missing_links, std::slice::from_ref(&dest));
        assert!(create_dir_link(&outside, &dest));
        let mut links = HashSet::new();
        record_created_link(&plan.missing_links[0], &mut links, span).unwrap();
        let alias = dir.path().join("l");
        let path = if alias.is_symlink() { &alias } else { &dest };
        assert!(check_created_link(&source, path, &links, span).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn interactive_no_dereference_refuses_just_created_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        let link = dir.path().join("link");
        let file = dir.path().join("file");
        let dest = dir.path().join("dest");
        std::fs::write(&outside, "precious").unwrap();
        std::fs::write(&file, "B").unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let options = uu_cp::Options {
            recursive: false,
            dereference: false,
            ..interactive_copy_options()
        };
        let mut links = HashSet::new();
        let mut copy = |source: &Path| {
            copy_source_interactive(
                source,
                &dest,
                &options,
                &signals_interrupted_later(),
                Span::test_data(),
                &mut links,
            )
        };
        copy(&link).unwrap();
        assert!(
            copy(&file)
                .unwrap_err()
                .to_string()
                .contains("just-created symlink")
        );
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "precious");
    }

    #[test]
    fn recursive_merge_refuses_just_created_links() {
        for options in [copy_options(), interactive_copy_options()] {
            for (first, second) in [
                ("a/sub/", "b/sub"),
                ("a/sub/.", "b/sub/."),
                ("a/sub/.", "b/sub/l"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                for name in ["a/sub", "b/sub", "out"] {
                    std::fs::create_dir_all(root.join(name)).unwrap();
                }
                let outside = root.join("outside.txt");
                std::fs::write(&outside, "precious").unwrap();
                std::fs::write(root.join("b/sub/l"), "B").unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink(&outside, root.join("a/sub/l")).unwrap();
                #[cfg(windows)]
                if std::os::windows::fs::symlink_file(&outside, root.join("a/sub/l")).is_err() {
                    return;
                }
                let result = copy_sources(
                    &[root.join(first), root.join(second)],
                    &root.join("out"),
                    &uu_cp::Options {
                        recursive: true,
                        ..options.clone()
                    },
                    &signals_interrupted_later(),
                    Span::test_data(),
                );
                assert_eq!(std::fs::read_to_string(&outside).unwrap(), "precious");
                let err = result.unwrap_err();
                if matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_)) {
                    assert!(err.to_string().contains("just-created symlink"), "{err:?}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn approved_recursive_fifo_overwrite_recreates_fifo() {
        use std::os::unix::fs::FileTypeExt;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        for path in [&src, &dst] {
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(path)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let options = uu_cp::Options {
            recursive: true,
            ..interactive_copy_options()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let dest = dst.clone();
        std::thread::spawn(move || {
            tx.send(copy_approved_file(&src, &dest, &options, Span::test_data()))
                .unwrap();
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(dst.symlink_metadata().unwrap().file_type().is_fifo());
    }

    #[test]
    fn approved_recursive_directory_link_overwrite_replaces_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["src", "dst", "new", "old"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let src = root.join("src").join("l");
        let dst = root.join("dst").join("l");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("new"), &src).unwrap();
            std::os::unix::fs::symlink(root.join("old"), &dst).unwrap();
        }
        #[cfg(windows)]
        if !create_dir_link(&root.join("new"), &src) || !create_dir_link(&root.join("old"), &dst) {
            return;
        }
        let options = uu_cp::Options {
            recursive: true,
            ..interactive_copy_options()
        };
        let result = copy_approved_file(&src, &dst, &options, Span::test_data());
        // Windows uu_cp uses remove_file, which can reject directory reparse
        // points. A failed replacement must leave the original link intact.
        #[cfg(windows)]
        if result.is_err() {
            assert!(dst.is_symlink());
            assert_eq!(
                dst.canonicalize().unwrap(),
                root.join("old").canonicalize().unwrap()
            );
            return;
        }
        result.unwrap();
        assert_eq!(std::fs::read_link(&dst).unwrap(), root.join("new"));
        assert!(root.join("old").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn update_prompt_uses_source_and_destination_link_times() {
        use filetime::{FileTime, set_file_mtime, set_symlink_file_times};
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("s");
        let target = dir.path().join("t");
        let link = dir.path().join("d");
        std::fs::write(&src, "src").unwrap();
        std::fs::write(&target, "old").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let options = uu_cp::Options {
            update: UpdateMode::IfOlder,
            ..interactive_copy_options()
        };
        let time = |sec| FileTime::from_unix_time(sec, 0);
        set_file_mtime(&src, time(200)).unwrap();
        for (link_time, target_time, prompt) in [(100, 300, true), (300, 100, false)] {
            set_file_mtime(&target, time(target_time)).unwrap();
            set_symlink_file_times(&link, time(link_time), time(link_time)).unwrap();
            assert_eq!(should_prompt_for_overwrite(&src, &link, &options), prompt);
            for recursive in [false, true] {
                let no_follow = uu_cp::Options {
                    recursive,
                    dereference: false,
                    ..options.clone()
                };
                assert_eq!(
                    should_prompt_for_overwrite(&link, &src, &no_follow),
                    !prompt
                );
            }
        }
    }

    #[test]
    fn copy_same_name_sources_refuses_to_overwrite_just_created_file() {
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

        let result = copy_sources(
            &[src_a, src_b, src_c],
            &target,
            &copy_options(),
            &Signals::empty(),
            Span::test_data(),
        );

        let err = result.expect_err("duplicate destination must fail");
        assert!(
            err.to_string().contains("will not overwrite just-created"),
            "unexpected error: {err}"
        );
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
    fn copy_same_name_directories_still_merges_recursively() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sub_a = dir.path().join("a").join("sub");
        let sub_b = dir.path().join("b").join("sub");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&sub_a).expect("create sub_a");
        std::fs::create_dir_all(&sub_b).expect("create sub_b");
        std::fs::create_dir_all(&target).expect("create target");
        std::fs::write(sub_a.join("one.txt"), "1").expect("write one");
        std::fs::write(sub_b.join("two.txt"), "2").expect("write two");

        let options = uu_cp::Options {
            recursive: true,
            ..copy_options()
        };
        let result = copy_sources(
            &[sub_a, sub_b],
            &target,
            &options,
            &Signals::empty(),
            Span::test_data(),
        );

        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert_eq!(
            std::fs::read_to_string(target.join("sub").join("one.txt")).expect("read one"),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("sub").join("two.txt")).expect("read two"),
            "2"
        );
    }

    #[test]
    fn copy_repeated_source_succeeds_without_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("a.txt");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target).expect("create target");
        std::fs::write(&src, "hello").expect("write a");

        let result = copy_sources(
            &[src.clone(), src],
            &target,
            &copy_options(),
            &Signals::empty(),
            Span::test_data(),
        );

        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert_eq!(
            std::fs::read_to_string(target.join("a.txt")).expect("read a"),
            "hello"
        );
    }

    // `uu_cp 0.13.0` relies on POSIX trailing-separator `lstat` resolution (`target.join("")`)
    // to traverse a symlinked target directory for `src/.`, which on Windows still reports
    // `is_symlink() == true` and fails with `cannot overwrite non-directory`.
    #[cfg(unix)]
    #[test]
    fn copy_dot_sources_merge_into_symlink_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let real_out = dir.path().join("real-out");
        let out_link = dir.path().join("out-link");
        std::fs::create_dir_all(&a).expect("create a");
        std::fs::create_dir_all(&b).expect("create b");
        std::fs::create_dir_all(&real_out).expect("create real_out");
        std::fs::write(a.join("one.txt"), "1").expect("write one");
        std::fs::write(b.join("two.txt"), "2").expect("write two");

        if std::os::unix::fs::symlink(&real_out, &out_link).is_err() {
            return;
        }

        let options = uu_cp::Options {
            recursive: true,
            ..copy_options()
        };
        let result = copy_sources(
            &[a.join("."), b.join(".")],
            &out_link,
            &options,
            &Signals::empty(),
            Span::test_data(),
        );

        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert_eq!(
            std::fs::read_to_string(real_out.join("one.txt")).expect("read one"),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(real_out.join("two.txt")).expect("read two"),
            "2"
        );
    }

    #[test]
    fn no_dereference_copy_distinguishes_symlinks_with_same_target() {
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

        let options = uu_cp::Options {
            dereference: false,
            ..interactive_copy_options()
        };
        assert!(!is_same_copy_target(&link1, &link2, &options));
        assert!(is_same_copy_target(&link1, &link1, &options));
    }

    #[test]
    fn single_batch_used_for_preserve_links_and_progress_when_not_interactive() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target).expect("create target");
        let sources = vec![dir.path().join("a.txt"), dir.path().join("b.txt")];

        let mut progress_opts = copy_options();
        progress_opts.progress_bar = true;
        assert!(should_copy_as_single_batch(
            &sources,
            &target,
            &progress_opts
        ));

        let mut links_opts = copy_options();
        links_opts.attributes.links = ATTR_SET;
        assert!(should_copy_as_single_batch(&sources, &target, &links_opts));

        let mut interactive_progress = interactive_copy_options();
        interactive_progress.progress_bar = true;
        interactive_progress.attributes.links = ATTR_SET;
        assert!(!should_copy_as_single_batch(
            &sources,
            &target,
            &interactive_progress
        ));
    }

    fn create_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        }
    }

    #[test]
    fn interactive_recursive_copy_does_not_follow_dest_dir_link_or_self_copy() {
        let dir = tempfile::tempdir().expect("temp dir");
        let options = uu_cp::Options {
            recursive: true,
            ..interactive_copy_options()
        };

        // Case 1: destination subdirectory is a symlink/junction pointing outside the tree.
        let outside = dir.path().join("outside");
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&outside).expect("create outside");
        std::fs::create_dir_all(src.join("sub")).expect("create src/sub");
        std::fs::create_dir_all(dst.join("src")).expect("create dst/src");
        std::fs::write(outside.join("secret.txt"), "ORIGINAL").expect("write secret");
        std::fs::write(src.join("sub").join("secret.txt"), "CLOBBERED").expect("write src");
        if !create_dir_link(&outside, &dst.join("src").join("sub")) {
            return;
        }

        let escape_res = copy_sources(
            std::slice::from_ref(&src),
            &dst,
            &options,
            &signals_interrupted_later(),
            Span::test_data(),
        );
        assert!(
            !matches!(escape_res, Err(ShellError::Interrupted { .. })),
            "must not prompt for symlinked dest subdir: {escape_res:?}"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("secret.txt")).expect("read secret"),
            "ORIGINAL"
        );

        // Case 2: copying a directory into itself via a symlink/junction.
        let self_dir = dir.path().join("self_dir");
        std::fs::create_dir_all(self_dir.join("self_dir")).expect("create nested self_dir");
        std::fs::write(self_dir.join("x.txt"), "NEW").expect("write new");
        std::fs::write(self_dir.join("self_dir").join("x.txt"), "OLD").expect("write old");
        let link_to_self = dir.path().join("link_to_self");
        if !create_dir_link(&self_dir, &link_to_self) {
            return;
        }

        let self_res = copy_sources(
            std::slice::from_ref(&self_dir),
            &link_to_self,
            &options,
            &signals_interrupted_later(),
            Span::test_data(),
        );
        assert!(
            !matches!(self_res, Err(ShellError::Interrupted { .. })),
            "must not prompt for symlinked self-copy: {self_res:?}"
        );
        assert!(self_res.is_err(), "expected error, got {self_res:?}");
        assert_eq!(
            std::fs::read_to_string(self_dir.join("self_dir").join("x.txt")).expect("read old"),
            "OLD"
        );

        // Case 3 (Windows): `src/.` into a symlink/junction directory must not prompt
        // or overwrite before `uu_cp` rejects `out_link\`.
        #[cfg(windows)]
        {
            let dot_src = dir.path().join("dot_src");
            let real_out = dir.path().join("real_out");
            let out_link = dir.path().join("out_link");
            std::fs::create_dir_all(&dot_src).expect("create dot_src");
            std::fs::create_dir_all(&real_out).expect("create real_out");
            std::fs::write(dot_src.join("one.txt"), "NEW").expect("write new");
            std::fs::write(real_out.join("one.txt"), "OLD").expect("write old");
            if create_dir_link(&real_out, &out_link) {
                let dot_res = copy_sources(
                    &[dot_src.join(".")],
                    &out_link,
                    &options,
                    &signals_interrupted_later(),
                    Span::test_data(),
                );
                assert!(
                    !matches!(dot_res, Err(ShellError::Interrupted { .. })),
                    "must not prompt for Windows dot-source into symlink/junction: {dot_res:?}"
                );
                assert_eq!(
                    std::fs::read_to_string(real_out.join("one.txt")).expect("read old"),
                    "OLD"
                );
            }
        }
    }
}
