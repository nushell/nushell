use super::util::{
    confirm_overwrite, entry_exists, is_directory, is_same_entry, is_same_file, run_interruptible,
    will_not_overwrite_just_created,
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
    // Linux has case-insensitive directories too (ext4 casefold).
    if sources.len() > 1 && (options.recursive || !options.dereference) {
        let mut destinations = HashMap::new();
        for source in sources {
            if ends_with_dot_path(source) {
                return true;
            }
            let dest = destination_for(source, target, true);
            let name = dest.file_name().unwrap_or_default();
            // Filesystem Unicode normalization and folding vary by volume.
            if !name.as_encoded_bytes().is_ascii() {
                return true;
            }
            // Exact non-recursive duplicates get a specific error in copy_sources.
            if let Some(previous) = destinations.insert(name.to_ascii_lowercase(), name.to_owned())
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
        copy_batch(sources, target, options, span)?;
        return signals.check(&span);
    }

    let target_is_dir = target.is_dir();
    let mut seen_sources = HashSet::new();
    let mut written_destinations = HashSet::new();
    let mut created_links = HashSet::new();
    let mut copied_links = HashMap::new();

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
            return Err(will_not_overwrite_just_created(&dest, source, span));
        }

        let wrote_dest = if matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_)) {
            copy_source_interactive(
                source,
                target,
                &dest,
                options,
                signals,
                span,
                &mut created_links,
                &mut copied_links,
            )?
        } else {
            let existed_before = entry_exists(&dest);
            copy_batch(std::slice::from_ref(source), target, options, span)?;
            !matches!(options.overwrite, uu_cp::OverwriteMode::NoClobber) || !existed_before
        };

        if target_is_dir && wrote_dest {
            written_destinations.insert(dest);
        }
        Ok(())
    })
}

/// Overwrite plan collected while walking one interactive source: confirmed
/// overwrites, symlinks and hard-link candidates the no-clobber pass will
/// create, the first refused entry error, directories currently being walked,
/// and whether Pass 2 (`--no-clobber`) and `--debug` skip suppression apply.
#[derive(Default)]
struct CopyPlan {
    approved: Vec<(PathBuf, PathBuf)>,
    missing_links: Vec<PathBuf>,
    missing_hard_links: Vec<(PathBuf, PathBuf, FileInformation)>,
    refused: Option<ShellError>,
    visited: HashSet<PathBuf>,
    has_handled_existing: bool,
    needs_no_clobber: bool,
}

/// Returns whether interactive copies need explicit hard-link tracking.
fn preserve_hard_links(options: &uu_cp::Options) -> bool {
    matches!(options.attributes.links, uu_cp::Preserve::Yes { .. })
        && options.copy_mode != CopyMode::Link
}

/// Copies one source interactively, asking a [`Signals`]-aware prompt before
/// overwriting existing files.
///
/// Confirmed overwrites are copied first. When needed, the source tree is then
/// copied with `--no-clobber`, which fills in destinations that do not exist
/// yet while skipping already-confirmed and declined entries.
///
/// Returns `Ok(true)` if the top-level destination was created or overwritten.
#[allow(clippy::too_many_arguments)]
fn copy_source_interactive(
    source: &Path,
    target: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    created_links: &mut HashSet<FileInformation>,
    copied_links: &mut HashMap<FileInformation, PathBuf>,
) -> Result<bool, ShellError> {
    signals.check(&span)?;

    let source = source.to_path_buf();
    let existed_before = entry_exists(dest);

    let mut plan = CopyPlan::default();
    collect_approved_overwrites(
        &source,
        dest,
        options,
        signals,
        span,
        created_links,
        &mut plan,
    )?;

    execute_interactive_plan(
        &source,
        target,
        dest,
        existed_before,
        plan,
        options,
        signals,
        span,
        created_links,
        copied_links,
    )
}

/// Executes a collected interactive [`CopyPlan`]: approved overwrites first,
/// followed by `--no-clobber` for remaining missing entries while preserving
/// hard links across passes and sources when requested.
#[allow(clippy::too_many_arguments)]
fn execute_interactive_plan(
    source: &Path,
    target: &Path,
    dest: &Path,
    existed_before: bool,
    plan: CopyPlan,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    created_links: &mut HashSet<FileInformation>,
    copied_links: &mut HashMap<FileInformation, PathBuf>,
) -> Result<bool, ShellError> {
    let preserve_links = preserve_hard_links(options);
    let approved = plan.approved;
    let mut refused = plan.refused;
    let mut wrote_approved_dest = false;
    let approved_result = run_interruptible(&approved, signals, span, |(src, dst)| {
        if let Err(err) = check_created_link(src, dst, created_links, span) {
            refused.get_or_insert(err);
            return Ok(());
        }
        let is_dst_dir = is_directory(dst);
        let link_info = if preserve_links && !is_dst_dir {
            FileInformation::from_path(src, options.dereference).ok()
        } else {
            None
        };
        if let Some(existing) = link_info
            .as_ref()
            .and_then(|info| copied_links.get(info).cloned())
        {
            if !is_same_entry(&existing, dst) {
                invalidate_copied_link(copied_links, dst);
                link_entry_to_existing(&existing, dst, src, options, true, false, true, span)?;
            }
        } else {
            if preserve_links && !is_dst_dir {
                invalidate_copied_link(copied_links, dst);
            }
            copy_approved_file(src, dst, options, span)?;
            if let Some(info) = link_info {
                copied_links.insert(info, dst.to_path_buf());
            }
        }
        if dst == dest {
            wrote_approved_dest = true;
        }
        if !options.dereference && src.is_symlink() {
            record_created_link(dst, created_links, span)?;
        }
        Ok(())
    });
    if let Err(err @ ShellError::Interrupted { .. }) = approved_result {
        return Err(err);
    }

    signals.check(&span)?;
    let mut needs_no_clobber = plan.needs_no_clobber;
    let mut has_handled_existing = plan.has_handled_existing;
    let mut deferred_hard_links = Vec::new();
    let mut pre_link_result = Ok(());
    if preserve_links && !plan.missing_hard_links.is_empty() {
        pre_link_result = run_interruptible(
            &plan.missing_hard_links,
            signals,
            span,
            |(src, dst, info)| {
                if let Some(existing) = copied_links.get(info)
                    && !entry_exists(dst)
                {
                    if let Err(err) = check_created_link(src, dst, created_links, span) {
                        refused.get_or_insert(err);
                        return Ok(());
                    }
                    if let Some(parent) = dst.parent()
                        && !parent.exists()
                        && can_create_parent_dir(dest, parent)
                    {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if dst.parent().is_some_and(|p| {
                        p.is_dir() && (!p.is_symlink() || (p == target && target.is_dir()))
                    }) {
                        link_entry_to_existing(
                            existing, dst, src, options, true, false, false, span,
                        )?;
                        has_handled_existing = true;
                        if !options.dereference && src.is_symlink() {
                            record_created_link(dst, created_links, span)?;
                        }
                        if dst == dest && !source_path_is_dir(source, options.dereference) {
                            needs_no_clobber = false;
                        }
                        return Ok(());
                    }
                }
                deferred_hard_links.push((src.clone(), dst.clone(), info.clone()));
                Ok(())
            },
        );
        if let Err(err @ ShellError::Interrupted { .. }) = pre_link_result {
            return Err(err);
        }
    }

    signals.check(&span)?;
    // Drop deferred hard-link candidates that already exist before Pass 2 runs:
    // they appeared during a later prompt and must not be unlinked by post-link.
    if needs_no_clobber {
        deferred_hard_links.retain(|(_, dst, _)| !entry_exists(dst));
    } else {
        deferred_hard_links.clear();
    }
    let copied = if needs_no_clobber {
        let no_clobber = uu_cp::Options {
            overwrite: uu_cp::OverwriteMode::NoClobber,
            copy_mode: if options.copy_mode == CopyMode::Update {
                CopyMode::Copy
            } else {
                options.copy_mode.clone()
            },
            update: UpdateMode::All,
            debug: options.debug && !has_handled_existing,
            ..options.clone()
        };
        copy_batch(
            std::slice::from_ref(&source.to_path_buf()),
            target,
            &no_clobber,
            span,
        )
    } else {
        Ok(())
    };
    signals.check(&span)?;
    // run_interruptible continues after errors, even if only part of a tree was copied.
    for link in plan.missing_links {
        record_created_link(&link, created_links, span)?;
    }

    let mut post_link_result = Ok(());
    if preserve_links && !deferred_hard_links.is_empty() {
        post_link_result =
            run_interruptible(&deferred_hard_links, signals, span, |(_, dst, info)| {
                if !entry_exists(dst) {
                    return Ok(());
                }
                // Never unlink an unapproved file that may have appeared during Pass 2;
                // only record newly copied representatives for later sources.
                copied_links
                    .entry(info.clone())
                    .or_insert_with(|| dst.clone());
                Ok(())
            });
        if let Err(err @ ShellError::Interrupted { .. }) = post_link_result {
            return Err(err);
        }
    }

    approved_result
        .and(pre_link_result)
        .and(copied)
        .and(post_link_result)?;
    if let Some(err) = refused {
        return Err(err);
    }

    let wrote_dest = (!existed_before && entry_exists(dest)) || wrote_approved_dest;
    Ok(wrote_dest)
}

/// Returns whether `parent` is inside `dest` with no symlink ancestors below `dest`.
fn can_create_parent_dir(dest: &Path, parent: &Path) -> bool {
    parent.starts_with(dest)
        && !parent
            .ancestors()
            .take_while(|ancestor| *ancestor != dest)
            .any(|ancestor| {
                ancestor
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_symlink())
            })
}

/// Drops any cached hard-link representative referring to `dest`, so a later
/// source with the old identity cannot link to overwritten contents.
fn invalidate_copied_link(copied_links: &mut HashMap<FileInformation, PathBuf>, dest: &Path) {
    if copied_links.is_empty() {
        return;
    }
    let dest_info = FileInformation::from_path(dest, false).ok();
    copied_links.retain(|_, cached| {
        cached != dest
            && dest_info.as_ref().is_none_or(|info| {
                FileInformation::from_path(cached, false).ok().as_ref() != Some(info)
            })
    });
}

/// Hard-links `dest` to an already-copied destination `existing` when
/// `--preserve [links]` is active in interactive mode.
///
/// When `allow_overwrite` is `false`, any existing entry at `dest` is left
/// untouched and hard-linking fails closed with `AlreadyExists`.
#[allow(clippy::too_many_arguments)]
fn link_entry_to_existing(
    existing: &Path,
    dest: &Path,
    source: &Path,
    options: &uu_cp::Options,
    print_verbose: bool,
    replace_readonly: bool,
    allow_overwrite: bool,
    span: Span,
) -> Result<(), ShellError> {
    if is_same_entry(existing, dest) {
        return Ok(());
    }
    let do_link = || -> std::io::Result<()> {
        if allow_overwrite && entry_exists(dest) {
            #[cfg(windows)]
            if (replace_readonly
                || matches!(
                    options.overwrite,
                    uu_cp::OverwriteMode::Interactive(uu_cp::ClobberMode::Force)
                ))
                && let Ok(mut perms) = std::fs::metadata(dest).map(|m| m.permissions())
                && perms.readonly()
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(dest, perms);
            }
            #[cfg(not(any(unix, windows)))]
            let _ = replace_readonly;
            std::fs::remove_file(dest)?;
        }
        std::fs::hard_link(existing, dest)
    };
    let result = do_link();
    #[cfg(unix)]
    let result = match result {
        Err(err) if replace_readonly && err.kind() == std::io::ErrorKind::PermissionDenied => {
            use std::os::unix::fs::PermissionsExt;
            if let Some(parent) = dest.parent()
                && let Ok(meta) = std::fs::symlink_metadata(parent)
            {
                let mode = meta.permissions().mode();
                if mode & 0o200 == 0
                    && std::fs::set_permissions(
                        parent,
                        std::fs::Permissions::from_mode(mode | 0o200),
                    )
                    .is_ok()
                {
                    let retry = do_link();
                    let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(mode));
                    retry
                } else {
                    Err(err)
                }
            } else {
                Err(err)
            }
        }
        other => other,
    };
    result.map_err(|err| ShellError::Io(IoError::new(err, span, dest.to_path_buf())))?;
    if print_verbose && options.verbose {
        use uucore::display::Quotable;
        println!("{} -> {}", source.quote(), dest.quote());
    }
    Ok(())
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

/// Records a symlink created by this invocation so later sources will not copy through it.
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

/// Refuses to copy `source` onto a symlink already created by this invocation.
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

    if let Err(err) = check_created_link(source, dest, created_links, span) {
        // Refuse only this entry, as uu_cp does. The no-clobber pass leaves the link alone.
        plan.refused.get_or_insert(err);
        plan.has_handled_existing = true;
        return Ok(());
    }
    if source.symlink_metadata().is_err() {
        // Let `uu_cp` report missing sources while copying the tree.
        plan.needs_no_clobber = true;
        return Ok(());
    }
    if !source_path_is_dir(source, options.dereference) {
        return plan_file_overwrite(source, dest, options, signals, span, plan);
    }
    plan.needs_no_clobber = true;
    // A symlinked destination is only followed for a top-level `dir/.` source, and
    // on Windows not even then. A non-directory destination holds nothing to ask about.
    if !options.recursive
        || (dest.is_symlink() && (!ends_with_dot_path(source) || dest.join("").is_symlink()))
        || (entry_exists(dest) && !dest.is_dir())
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
        plan.needs_no_clobber = true;
        if copies_link {
            plan.missing_links.push(dest.to_path_buf());
        }
        if preserve_hard_links(options)
            && let Ok(info) = FileInformation::from_path(source, options.dereference)
        {
            plan.missing_hard_links
                .push((source.to_path_buf(), dest.to_path_buf(), info));
        }
        return Ok(());
    }
    if is_same_copy_target(source, dest, options) {
        // The no-clobber pass reports the same-file error from `uu_cp`.
        plan.needs_no_clobber = true;
        return Ok(());
    }
    if is_directory(dest) {
        // Copying a file over a directory is an error in `uu_cp`; copy it
        // directly so that error is reported instead of treated as declined.
        plan.approved
            .push((source.to_path_buf(), dest.to_path_buf()));
        plan.has_handled_existing = true;
        return Ok(());
    }
    if dest.is_symlink()
        && !dest.exists()
        && (options.dereference || !source.is_symlink())
        && !uucore::fs::is_symlink_loop(dest)
        && std::env::var_os("POSIXLY_CORRECT").is_none()
    {
        // `uu_cp` refuses to write through a dangling symlink regardless of the
        // answer, so skip prompting and let the no-clobber pass handle it.
        plan.needs_no_clobber = true;
        return Ok(());
    }
    plan.has_handled_existing = true;
    if should_prompt_for_overwrite(source, dest, options)
        && confirm_overwrite("cp", dest, signals, span)?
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

/// Returns whether `uu_cp` treats `source` and `dest` as the same file without prompting.
///
/// Mirrors `uu_cp`'s early return for `--link` symlinks and
/// `is_forbidden_to_copy_to_same_file`. With `--no-dereference`, distinct
/// symlinks to the same target — or distinct-named hard links to the same
/// symlink — are allowed and still prompt.
fn is_same_copy_target(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    let source_is_symlink = source.is_symlink();
    let dest_is_symlink = dest.is_symlink();
    if options.copy_mode == CopyMode::Link {
        return uucore::fs::paths_refer_to_same_file(source, dest, true)
            && source_is_symlink
            && (!dest_is_symlink || !options.dereference);
    }
    let same = if !options.dereference && source_is_symlink && dest_is_symlink {
        is_same_entry(source, dest)
    } else {
        is_same_file(source, dest)
    };
    if !same {
        return false;
    }
    !(dest_is_symlink
        && source_is_symlink
        && source.file_name() != dest.file_name()
        && !options.dereference)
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

    is_directory(path)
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
    use crate::filesystem::util::{interrupted_signals, signals_interrupted_later};
    #[cfg(unix)]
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
            &source,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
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

        let dest = target.join("item");
        let result = copy_source_interactive(
            &source,
            &target,
            &dest,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
        );

        let err = result.expect_err("copying a file over a directory must fail");
        assert!(
            !matches!(err, ShellError::Interrupted { .. }),
            "should not have prompted: {err}"
        );
        assert!(source.exists());
        assert!(target.join("item").is_dir());
    }

    #[cfg(any(unix, windows))]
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
            &link,
            &interactive_copy_options(),
            &signals_interrupted_later(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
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
            std::os::windows::fs::symlink_dir(target, link).is_ok()
                || crate::filesystem::util::create_junction(target, link).is_ok()
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            false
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

    #[cfg(unix)]
    #[test]
    fn interactive_update_does_not_overwrite_declined_or_refused_dangling_symlink() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();

        // Case 1: declined dangling symlink under `cp -i -u -P` must not be
        // overwritten by Pass 2 even when Pass 2 runs.
        let src = root.join("src");
        let dst = root.join("dst");
        std::os::unix::fs::symlink("missing_new", &src).expect("symlink src");
        std::os::unix::fs::symlink("missing_old", &dst).expect("symlink dst");
        let update_no_deref = uu_cp::Options {
            copy_mode: CopyMode::Update,
            update: UpdateMode::IfOlder,
            dereference: false,
            ..interactive_copy_options()
        };
        let plan = CopyPlan {
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &src,
            &dst,
            &dst,
            true,
            plan,
            &update_no_deref,
            &Signals::empty(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
        )
        .expect("no-clobber pass should leave declined dangling symlink untouched");
        assert_eq!(
            std::fs::read_link(&dst).expect("read dst link"),
            Path::new("missing_old")
        );

        // Case 2: refused just-created dangling symlink under `cp -i -u -r`.
        for name in ["a", "b", "out"] {
            std::fs::create_dir(root.join(name)).expect("create dir");
        }
        std::os::unix::fs::symlink("missing_a", root.join("a/l")).expect("symlink a/l");
        std::os::unix::fs::symlink("missing_b", root.join("b/l")).expect("symlink b/l");
        let update_recursive = uu_cp::Options {
            recursive: true,
            copy_mode: CopyMode::Update,
            update: UpdateMode::IfOlder,
            dereference: false,
            ..interactive_copy_options()
        };
        let err = copy_sources(
            &[root.join("a/."), root.join("b/.")],
            &root.join("out"),
            &update_recursive,
            &signals_interrupted_later(),
            Span::test_data(),
        )
        .expect_err("second dangling symlink must be refused");
        assert!(
            err.to_string().contains("just-created symlink"),
            "unexpected error: {err}"
        );
        assert_eq!(
            std::fs::read_link(root.join("out/l")).expect("read out/l"),
            Path::new("missing_a")
        );
    }

    #[test]
    fn interactive_preserve_links_keeps_hard_links_across_sources_and_overwrites() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();

        // Case 1: multi-source `cp -i --preserve [links] a b out`.
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let out = root.join("out");
        std::fs::write(&a, "shared").expect("write a");
        if std::fs::hard_link(&a, &b).is_err() {
            return;
        }
        std::fs::create_dir(&out).expect("create out");

        let mut opts = interactive_copy_options();
        opts.attributes.links = ATTR_SET;
        copy_sources(&[a, b], &out, &opts, &Signals::empty(), Span::test_data())
            .expect("multi-source preserve-links copy");
        assert!(is_same_entry(&out.join("a.txt"), &out.join("b.txt")));

        // Case 2: single-source recursive `cp -i -r --preserve [links] src dst`
        // with one approved overwrite (`dst/src/a`), one sibling (`src/b`), and
        // one link inside a not-yet-created subdir (`src/sub/c`).
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join("sub")).expect("create src/sub");
        std::fs::create_dir_all(dst.join("src")).expect("create dst/src");
        std::fs::write(src.join("a"), "new-content").expect("write src/a");
        std::fs::hard_link(src.join("a"), src.join("b")).expect("link src/b");
        std::fs::hard_link(src.join("a"), src.join("sub/c")).expect("link src/sub/c");
        std::fs::write(dst.join("src/a"), "old-content").expect("write dst/src/a");

        let mut rec_opts = opts;
        rec_opts.recursive = true;
        rec_opts.dereference = false;
        let info = FileInformation::from_path(src.join("a"), false).expect("src/a info");
        let plan = CopyPlan {
            approved: vec![(src.join("a"), dst.join("src/a"))],
            missing_hard_links: vec![
                (src.join("b"), dst.join("src/b"), info.clone()),
                (src.join("sub/c"), dst.join("src/sub/c"), info),
            ],
            has_handled_existing: true,
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &src,
            &dst,
            &dst.join("src"),
            true,
            plan,
            &rec_opts,
            &Signals::empty(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
        )
        .expect("recursive preserve-links copy");

        assert_eq!(
            std::fs::read_to_string(dst.join("src/a")).expect("read dst/src/a"),
            "new-content"
        );
        assert!(is_same_entry(&dst.join("src/a"), &dst.join("src/b")));
        assert!(is_same_entry(&dst.join("src/a"), &dst.join("src/sub/c")));
    }

    #[test]
    fn interactive_preserve_links_invalidates_overwritten_representative() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();

        let a_dir = root.join("A");
        let b_dir = root.join("B");
        let out = root.join("out");
        std::fs::create_dir_all(&a_dir).expect("create A");
        std::fs::create_dir_all(&b_dir).expect("create B");
        std::fs::create_dir_all(&out).expect("create out");

        let a_x = a_dir.join("x");
        let b_x = b_dir.join("x");
        let y = root.join("y");
        let out_x = out.join("x");
        let out_y = out.join("y");
        std::fs::write(&a_x, "from-A").expect("write A/x");
        if std::fs::hard_link(&a_x, &y).is_err() {
            return;
        }
        std::fs::write(&b_x, "from-B").expect("write B/x");

        let mut opts = interactive_copy_options();
        opts.recursive = true;
        opts.dereference = false;
        opts.attributes.links = ATTR_SET;

        let mut created_links = HashSet::new();
        let mut copied_links = HashMap::new();
        let info_a = FileInformation::from_path(&a_x, false).expect("A/x info");

        // 1. Copy A/x -> out/x, caching info(A/x) -> out/x.
        let plan_a = CopyPlan {
            missing_hard_links: vec![(a_x.clone(), out_x.clone(), info_a.clone())],
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &a_dir.join("."),
            &out,
            &out,
            true,
            plan_a,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut created_links,
            &mut copied_links,
        )
        .expect("copy A/x");
        assert_eq!(
            std::fs::read_to_string(&out_x).expect("read out/x"),
            "from-A"
        );

        // 2. Approved overwrite B/x -> out/x must invalidate info(A/x) -> out/x.
        let plan_b = CopyPlan {
            approved: vec![(b_x.clone(), out_x.clone())],
            has_handled_existing: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &b_dir.join("."),
            &out,
            &out,
            true,
            plan_b,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut created_links,
            &mut copied_links,
        )
        .expect("overwrite out/x with B/x");
        assert_eq!(
            std::fs::read_to_string(&out_x).expect("read out/x"),
            "from-B"
        );
        assert!(!copied_links.contains_key(&info_a));

        // 3. Copy y (hard-linked to A/x) -> out/y; it must retain A's content.
        let plan_y = CopyPlan {
            missing_hard_links: vec![(y.clone(), out_y.clone(), info_a.clone())],
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &y,
            &out,
            &out_y,
            false,
            plan_y,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut created_links,
            &mut copied_links,
        )
        .expect("copy y");
        assert_eq!(
            std::fs::read_to_string(&out_x).expect("read out/x"),
            "from-B"
        );
        assert_eq!(
            std::fs::read_to_string(&out_y).expect("read out/y"),
            "from-A"
        );
        assert!(!is_same_entry(&out_x, &out_y));

        // Case 2: approved overwrite via link_entry_to_existing also invalidates.
        let a2 = root.join("a2");
        let y2 = root.join("y2");
        let b2_z = root.join("b2_z");
        let b2_x = root.join("b2_x");
        let out_x2 = out.join("x2");
        let out_z2 = out.join("z2");
        let out_y2 = out.join("y2");
        std::fs::write(&a2, "from-A2").expect("write a2");
        std::fs::hard_link(&a2, &y2).expect("link y2");
        std::fs::write(&b2_z, "from-B2").expect("write b2_z");
        std::fs::hard_link(&b2_z, &b2_x).expect("link b2_x");

        let info_a2 = FileInformation::from_path(&a2, false).expect("a2 info");
        let info_b2 = FileInformation::from_path(&b2_z, false).expect("b2_z info");
        copied_links.clear();
        std::fs::copy(&a2, &out_x2).expect("seed out/x2");
        std::fs::copy(&b2_z, &out_z2).expect("seed out/z2");
        copied_links.insert(info_a2.clone(), out_x2.clone());
        copied_links.insert(info_b2, out_z2.clone());

        let plan_link_overwrite = CopyPlan {
            approved: vec![(b2_x.clone(), out_x2.clone())],
            has_handled_existing: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &b2_x,
            &out,
            &out_x2,
            true,
            plan_link_overwrite,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut created_links,
            &mut copied_links,
        )
        .expect("overwrite out/x2 via hard link");
        assert!(!copied_links.contains_key(&info_a2));

        let plan_y2 = CopyPlan {
            missing_hard_links: vec![(y2.clone(), out_y2.clone(), info_a2)],
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &y2,
            &out,
            &out_y2,
            false,
            plan_y2,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut created_links,
            &mut copied_links,
        )
        .expect("copy y2");
        assert_eq!(
            std::fs::read_to_string(&out_x2).expect("read out/x2"),
            "from-B2"
        );
        assert_eq!(
            std::fs::read_to_string(&out_y2).expect("read out/y2"),
            "from-A2"
        );
        assert!(!is_same_entry(&out_x2, &out_y2));

        // Case 3: case-aliased path invalidates on case-insensitive filesystems.
        let lower = out.join("casefile");
        let upper = out.join("CASEFILE");
        std::fs::write(&lower, "case").expect("write lower");
        if is_same_entry(&lower, &upper) {
            let info_case = FileInformation::from_path(&lower, false).expect("case info");
            copied_links.clear();
            copied_links.insert(info_case.clone(), lower);
            invalidate_copied_link(&mut copied_links, &upper);
            assert!(!copied_links.contains_key(&info_case));
        }
    }

    #[test]
    fn interactive_pass1_rechecks_created_links_before_each_approved_copy() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let outside = root.join("outside.txt");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).expect("create src");
        std::fs::create_dir_all(&dst_dir).expect("create dst");
        std::fs::write(&outside, "precious").expect("write outside");

        let src_link = src_dir.join("L");
        let src_file = src_dir.join("l_file");
        let dst_link = dst_dir.join("L");
        std::fs::write(&src_file, "CLOBBERED").expect("write src file");
        std::fs::write(&dst_link, "existing").expect("write existing dest");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &src_link).expect("symlink src_link");
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&outside, &src_link).is_err() {
            return;
        }

        let options = uu_cp::Options {
            recursive: true,
            dereference: false,
            ..interactive_copy_options()
        };
        let plan = CopyPlan {
            approved: vec![(src_link, dst_link.clone()), (src_file, dst_link.clone())],
            has_handled_existing: true,
            ..CopyPlan::default()
        };
        let err = execute_interactive_plan(
            &src_dir,
            &dst_dir,
            &dst_dir,
            true,
            plan,
            &options,
            &Signals::empty(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut HashMap::new(),
        )
        .expect_err("second approved copy onto just-created symlink must be refused");
        assert!(
            err.to_string().contains("just-created symlink"),
            "unexpected error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&outside).expect("read outside"),
            "precious"
        );
    }

    #[test]
    fn interactive_single_file_plan_skips_no_clobber_when_handled() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        let existing = dir.path().join("existing.txt");
        let missing = dir.path().join("missing.txt");
        std::fs::write(&src, "a").expect("write src");
        std::fs::write(&existing, "b").expect("write existing");

        let mut missing_plan = CopyPlan::default();
        plan_file_overwrite(
            &src,
            &missing,
            &interactive_copy_options(),
            &Signals::empty(),
            Span::test_data(),
            &mut missing_plan,
        )
        .expect("plan missing");
        assert!(missing_plan.needs_no_clobber);
        assert!(!missing_plan.has_handled_existing);

        let update_opts = uu_cp::Options {
            copy_mode: CopyMode::Update,
            update: UpdateMode::IfOlder,
            ..interactive_copy_options()
        };
        let mut older_plan = CopyPlan::default();
        // `existing` was written after `src`, so set `src` explicitly older.
        filetime::set_file_mtime(&src, filetime::FileTime::from_unix_time(100, 0))
            .expect("set src mtime");
        filetime::set_file_mtime(&existing, filetime::FileTime::from_unix_time(200, 0))
            .expect("set existing mtime");
        plan_file_overwrite(
            &src,
            &existing,
            &update_opts,
            &Signals::empty(),
            Span::test_data(),
            &mut older_plan,
        )
        .expect("plan older");
        assert!(!older_plan.needs_no_clobber);
        assert!(older_plan.has_handled_existing);
    }

    #[cfg(unix)]
    #[test]
    fn interactive_plan_does_not_skip_symlink_loop() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        let loop_link = dir.path().join("loop");
        std::fs::write(&src, "hello").expect("write src");
        std::os::unix::fs::symlink(&loop_link, &loop_link).expect("symlink loop");

        let mut plan = CopyPlan::default();
        let result = plan_file_overwrite(
            &src,
            &loop_link,
            &interactive_copy_options(),
            &interrupted_signals(),
            Span::test_data(),
            &mut plan,
        );
        assert!(
            matches!(result, Err(ShellError::Interrupted { .. })),
            "symlink loop must reach prompt instead of skipping: {result:?}"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn same_copy_target_handles_link_mode_and_hard_linked_symlinks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "hello").expect("write a");

        let link_opts = uu_cp::Options {
            copy_mode: CopyMode::Link,
            dereference: true,
            ..interactive_copy_options()
        };
        if std::fs::hard_link(&a, &b).is_ok() {
            assert!(!is_same_copy_target(&a, &b, &link_opts));
            assert!(!is_same_copy_target(&a, &a, &link_opts));
        }

        let sym = dir.path().join("sym");
        let sym_other = dir.path().join("sym_other");
        #[cfg(unix)]
        let sym_ok = std::os::unix::fs::symlink(&a, &sym).is_ok();
        #[cfg(windows)]
        let sym_ok = std::os::windows::fs::symlink_file(&a, &sym).is_ok();
        if !sym_ok {
            return;
        }

        assert!(is_same_copy_target(&sym, &a, &link_opts));
        let link_no_deref = uu_cp::Options {
            dereference: false,
            ..link_opts
        };
        assert!(is_same_copy_target(&sym, &sym, &link_no_deref));

        let no_deref = uu_cp::Options {
            dereference: false,
            ..interactive_copy_options()
        };
        assert!(is_same_copy_target(&sym, &sym, &no_deref));

        #[cfg(unix)]
        let other_ok = std::os::unix::fs::symlink(&a, &sym_other).is_ok();
        #[cfg(windows)]
        let other_ok = std::os::windows::fs::symlink_file(&a, &sym_other).is_ok();
        if other_ok {
            assert!(!is_same_copy_target(&sym, &sym_other, &no_deref));
        }

        #[cfg(unix)]
        {
            let sym2 = dir.path().join("sym2");
            if std::fs::hard_link(&sym, &sym2).is_ok()
                && sym2.is_symlink()
                && is_same_entry(&sym, &sym2)
            {
                assert!(!is_same_copy_target(&sym, &sym2, &no_deref));
            }
        }
    }

    #[test]
    fn deferred_hard_link_does_not_unlink_unexpected_existing_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        std::fs::create_dir_all(&src_dir).expect("create src dir");
        std::fs::create_dir_all(&dst_dir).expect("create dst dir");

        let src_a = src_dir.join("a.txt");
        let src_b = src_dir.join("b.txt");
        std::fs::write(&src_a, "from-source").expect("write src_a");
        if std::fs::hard_link(&src_a, &src_b).is_err() {
            return;
        }
        let info = FileInformation::from_path(&src_a, false).expect("source file info");

        let existing = dir.path().join("existing.txt");
        std::fs::write(&existing, "from-existing").expect("write existing");
        let unexpected = dst_dir.join("b.txt");
        std::fs::write(&unexpected, "unexpected").expect("write unexpected");

        let mut opts = interactive_copy_options();
        opts.recursive = true;
        opts.attributes.links = ATTR_SET;

        let mut copied_links = HashMap::new();
        copied_links.insert(info.clone(), existing.clone());

        // Direct call with `allow_overwrite = false` must fail closed without unlinking.
        let link_err = link_entry_to_existing(
            &existing,
            &unexpected,
            &src_b,
            &opts,
            false,
            false,
            false,
            Span::test_data(),
        );
        assert!(link_err.is_err(), "expected AlreadyExists error");
        assert_eq!(
            std::fs::read_to_string(&unexpected).expect("read unexpected"),
            "unexpected"
        );

        // Deferred hard-link pass must not unlink a file that already exists before Pass 2.
        let plan = CopyPlan {
            missing_hard_links: vec![(src_b, unexpected.clone(), info)],
            needs_no_clobber: true,
            ..CopyPlan::default()
        };
        execute_interactive_plan(
            &src_dir,
            &dst_dir,
            &dst_dir,
            true,
            plan,
            &opts,
            &Signals::empty(),
            Span::test_data(),
            &mut HashSet::new(),
            &mut copied_links,
        )
        .expect("execute interactive plan");

        assert_eq!(
            std::fs::read_to_string(&unexpected).expect("read unexpected after plan"),
            "unexpected"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn interactive_preserve_links_keeps_hard_links_through_target_symlink() {
        let dir = tempfile::tempdir().expect("temp dir");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let real_out = dir.path().join("real-out");
        let out_link = dir.path().join("out-link");

        std::fs::write(&a, "shared").expect("write a");
        if std::fs::hard_link(&a, &b).is_err() {
            return;
        }
        std::fs::create_dir_all(&real_out).expect("create real-out");

        #[cfg(unix)]
        let sym_ok = std::os::unix::fs::symlink(&real_out, &out_link).is_ok();
        #[cfg(windows)]
        let sym_ok = std::os::windows::fs::symlink_dir(&real_out, &out_link).is_ok();
        if !sym_ok {
            return;
        }

        let mut opts = interactive_copy_options();
        opts.recursive = true;
        opts.attributes.links = ATTR_SET;

        copy_sources(
            &[a, b],
            &out_link,
            &opts,
            &Signals::empty(),
            Span::test_data(),
        )
        .expect("cp -i -r --preserve [links] a b out-link");

        let dst_a = out_link.join("a");
        let dst_b = out_link.join("b");
        assert!(
            is_same_entry(&dst_a, &dst_b),
            "out-link/a and out-link/b must remain hard-linked"
        );
    }
}
