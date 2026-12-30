use super::util::{
    confirm_overwrite, ends_with_dot, entry_exists, is_directory, names_may_collide,
    run_interruptible,
};
use nu_engine::command_prelude::*;
use nu_glob::MatchOptions;
use nu_protocol::{
    NuGlob, Signals,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};
use uu_cp::{BackupMode, CopyMode, UpdateMode};
use uucore::{
    fs::{FileInformation, infos_refer_to_same_file},
    localized_help_template, translate,
};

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
                "no-reflink",
                "Skip automatic reflink attempts on Linux, Android, and macOS. Other platforms keep their native copy behavior.",
                None,
            )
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
            .param(
                PositionalArg::new(
                    "paths",
                    SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                )
                .desc("Copy SRC file/s to DEST.")
                .completion(Completion::path(PathArg::SourcesThenTarget))
                .rest(),
            )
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
                description: "Skip the automatic copy-on-write clone attempt on Linux, Android, or macOS.",
                example: "cp --no-reflink myfile backup",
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
            Example {
                description: "Copy a file only when the destination does not exist yet.",
                example: "cp --no-clobber myfile dir_b",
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
        let reflink_mode = if call.has_flag(engine_state, stack, "no-reflink")? {
            uu_cp::ReflinkMode::Never
        } else {
            uu_cp::ReflinkMode::Auto
        };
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

/// Copies `sources` one at a time, so that Ctrl+C stops between them and at an overwrite prompt.
///
/// `uu_cp` keeps some state per call: what it already copied, hard links and the progress bar.
/// Sources that need it go to `uu_cp` in one call, and `uu_cp` then asks its own questions.
fn copy_sources(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    let interactive = matches!(options.overwrite, uu_cp::OverwriteMode::Interactive(_));
    let multiple = sources.len() > 1;
    // macOS treats names like `straße` and `strasse` as equal, and Windows can find a long name by a
    // short one like `LONGFI~1`. `names_may_collide` can't tell. That only matters when links are
    // copied, because a later source could write through one.
    let may_have_aliases = |source: &PathBuf| {
        source.file_name().is_some_and(|name| {
            let name = name.as_encoded_bytes();
            !name.is_ascii() || (cfg!(windows) && name.contains(&b'~'))
        })
    };
    let links_may_collide = multiple
        && (options.recursive || !options.dereference)
        && sources.iter().any(may_have_aliases);
    let keeps_hard_links = (multiple || options.recursive)
        && matches!(options.attributes.links, uu_cp::Preserve::Yes { .. })
        && options.copy_mode != CopyMode::Link;
    let mut one_call = (multiple && !target.is_dir())
        || names_may_collide(sources)
        || links_may_collide
        || keeps_hard_links
        || (options.progress_bar && !interactive);
    if interactive && !one_call {
        // Find this out before the first question. `uu_cp` reads a whole line and nushell a single
        // key, so after a switch the Enter from the last answer would answer the next question.
        for source in sources {
            let dest = destination(source, target);
            one_call = one_call || shares_an_entry(source, &dest, options, signals, span)?;
        }
    }
    if one_call {
        return run_interruptible([sources], signals, span, |sources| {
            copy(sources, target, options, span)
        });
    }
    run_interruptible(sources, signals, span, |source| {
        if interactive {
            copy_interactive(source, target, options, signals, span)
        } else {
            copy(std::slice::from_ref(source), target, options, span)
        }
    })
}

/// Where `uu_cp` copies `source` to.
fn destination(source: &Path, target: &Path) -> PathBuf {
    if ends_with_dot(source) {
        // The separator makes Unix follow a symlink to a directory here, as `uu_cp` does.
        target.join("")
    } else if target.is_dir() {
        target.join(source.file_name().unwrap_or_default())
    } else {
        target.to_path_buf()
    }
}

/// Copies one source and asks before each overwrite. The files that don't exist yet are copied last,
/// in one call that can't overwrite anything.
fn copy_interactive(
    source: &PathBuf,
    target: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
) -> Result<(), ShellError> {
    let dest = destination(source, target);
    let is_dir = source_path_is_dir(source, options.dereference);
    let existed = entry_exists(&dest);

    // `uu_cp` refuses to copy a directory into itself, so there is nothing to ask.
    let into_itself = is_dir
        && matches!(
            (source.canonicalize(), dest.canonicalize()),
            (Ok(source), Ok(dest)) if dest.starts_with(&source)
        );
    let mut denied = Ok(());
    if !into_itself {
        overwrite_existing(source, target, &dest, options, signals, span, &mut denied)?;
    }
    if existed && !is_dir {
        return denied;
    }

    let missing_only = uu_cp::Options {
        overwrite: uu_cp::OverwriteMode::NoClobber,
        // `--update` would replace older files, including those the user just declined.
        update: UpdateMode::All,
        copy_mode: match &options.copy_mode {
            CopyMode::Update => CopyMode::Copy,
            mode => mode.clone(),
        },
        ..options.clone()
    };
    denied.and(copy(
        std::slice::from_ref(source),
        target,
        &missing_only,
        span,
    ))
}

/// Asks about each file under `source` that already exists at `dest`, and copies the confirmed ones
/// into `target`, which is `dest` or its parent directory.
///
/// Like `uu_cp`, this stops at the first error, except when permission is denied. Such an error goes
/// into `denied`.
fn overwrite_existing(
    source: &PathBuf,
    target: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
    denied: &mut Result<(), ShellError>,
) -> Result<(), ShellError> {
    if source_path_is_dir(source, options.dereference) {
        for (entry, entry_dest) in merged_entries(source, dest, options) {
            signals.check(&span)?;
            overwrite_existing(&entry, dest, &entry_dest, options, signals, span, denied)?;
        }
        return Ok(());
    }
    if !entry_exists(dest) || is_older(source, dest, options) {
        return Ok(());
    }
    if options.copy_mode == CopyMode::Link && is_linked(source, dest, options) {
        // There is nothing left to do, and `--force` could remove the file before linking to it.
        return Ok(());
    }
    // `uu_cp` reports an error for these two whatever the answer is.
    let is_error = source == dest || is_directory(dest);
    if !is_error && !confirm_overwrite("cp", dest, span)? {
        return Ok(());
    }
    let mode = match options.overwrite {
        uu_cp::OverwriteMode::Interactive(mode) | uu_cp::OverwriteMode::Clobber(mode) => mode,
        uu_cp::OverwriteMode::NoClobber => return Ok(()),
    };
    let confirmed = uu_cp::Options {
        overwrite: uu_cp::OverwriteMode::Clobber(mode),
        ..options.clone()
    };
    let result = copy(std::slice::from_ref(source), target, &confirmed, span);
    if result.is_err() && is_permission_denied(source, dest) {
        *denied = result;
        return Ok(());
    }
    result
}

/// The entries of `source` and where they go, if both `source` and `dest` are directories. `uu_cp`
/// reports anything else that is in the way of a directory.
fn merged_entries(source: &Path, dest: &Path, options: &uu_cp::Options) -> Vec<(PathBuf, PathBuf)> {
    if !source_path_is_dir(source, options.dereference) || !is_directory(dest) {
        return vec![];
    }
    std::fs::read_dir(source)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| (entry.path(), dest.join(entry.file_name())))
        .collect()
}

/// Whether `dest` already is the hard link that `--link` would create.
fn is_linked(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    infos_refer_to_same_file(
        FileInformation::from_path(source, options.dereference),
        FileInformation::from_path(dest, false),
    )
}

/// Whether `source` can't be read or `dest` can't be written for lack of permission. `uu_cp` prints
/// the reason for an error, but doesn't return it.
fn is_permission_denied(source: &Path, dest: &Path) -> bool {
    let denied = |path: &Path, options: &mut OpenOptions| {
        let opened = path.metadata().and_then(|meta| {
            // Opening a named pipe could wait forever.
            if meta.is_file() || meta.is_dir() {
                options.open(path)?;
            }
            Ok(())
        });
        opened.is_err_and(|err| err.kind() == std::io::ErrorKind::PermissionDenied)
    };
    denied(source, OpenOptions::new().read(true)) || denied(dest, OpenOptions::new().write(true))
}

/// Whether two entries of a directory in `source` meet the same existing entry at `dest`, because
/// its filesystem ignores case or treats two Unicode spellings as equal.
fn shares_an_entry(
    source: &Path,
    dest: &Path,
    options: &uu_cp::Options,
    signals: &Signals,
    span: Span,
) -> Result<bool, ShellError> {
    signals.check(&span)?;
    let mut seen = HashSet::new();
    for (entry, entry_dest) in merged_entries(source, dest, options) {
        let is_shared = FileInformation::from_path(&entry_dest, false)
            .is_ok_and(|existing| !seen.insert(existing));
        if is_shared || shares_an_entry(&entry, &entry_dest, options, signals, span)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `--update` skips `source`. Like `uu_cp`, this compares the times of `dest` itself, even
/// if it is a symlink.
fn is_older(source: &Path, dest: &Path, options: &uu_cp::Options) -> bool {
    let source = if options.dereference {
        source.metadata()
    } else {
        source.symlink_metadata()
    };
    let modified = |meta: std::io::Result<std::fs::Metadata>| meta.and_then(|m| m.modified());
    options.update == UpdateMode::IfOlder
        && matches!(
            (modified(source), modified(dest.symlink_metadata())),
            (Ok(source), Ok(dest)) if source <= dest
        )
}

/// Runs [`uu_cp::copy`], mapping errors to [`ShellError`].
fn copy(
    sources: &[PathBuf],
    target: &Path,
    options: &uu_cp::Options,
    span: Span,
) -> Result<(), ShellError> {
    uu_cp::copy(sources, target, options).map_err(|error| {
        ShellError::Generic(GenericError::new(
            error.to_string(),
            translate!(&error.to_string()),
            span,
        ))
    })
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

    #[test]
    fn interrupted_copy_copies_nothing() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (source, dest) = (dir.path().join("source"), dir.path().join("dest"));
        std::fs::write(&source, "hello")?;
        let signals = Signals::new(std::sync::Arc::new(true.into()));

        let options = uu_cp::Options::default();
        let result = copy_sources(&[source], &dest, &options, &signals, Span::test_data());

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert!(!dest.exists());
        Ok(())
    }

    #[test]
    fn finds_entries_that_meet_the_same_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = |name| dir.path().join(name);
        for sub in ["src/sub", "dst/sub"] {
            std::fs::create_dir_all(path(sub))?;
            std::fs::write(path(sub).join("a"), "")?;
            std::fs::write(path(sub).join("b"), "")?;
        }
        let options = uu_cp::Options {
            recursive: true,
            ..Default::default()
        };
        let shares = || {
            let span = Span::test_data();
            shares_an_entry(
                &path("src"),
                &path("dst"),
                &options,
                &Signals::empty(),
                span,
            )
        };
        assert!(matches!(shares(), Ok(false)));

        // A hard link stands in for a second spelling, which not every filesystem has.
        std::fs::write(path("src/sub/c"), "")?;
        std::fs::hard_link(path("dst/sub/a"), path("dst/sub/c"))?;
        assert!(matches!(shares(), Ok(true)));
        Ok(())
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UCp)
    }
}
