use nu_engine::command_prelude::*;
use nu_protocol::{ListStream, Signals, shell_error::generic::GenericError};
use wax::{
    Glob as WaxGlob, Program as _, any,
    walk::{
        DepthBehavior, DepthMax, Entry, EntryResidue, FileIterator, GlobEntry, LinkBehavior,
        WalkBehavior,
    },
};

/// Whether `glob` has the `--dbg-*` flags, which show how dc-glob reads a pattern. They are for
/// working on dc-glob, so a release build doesn't offer them.
const HAS_DEBUG_FLAGS: bool = cfg!(debug_assertions);

#[derive(Clone)]
pub struct Glob;

impl Command for Glob {
    fn name(&self) -> &str {
        "glob"
    }

    fn signature(&self) -> Signature {
        let signature = Signature::build("glob")
            .input_output_types(vec![(Type::Nothing, Type::List(Box::new(Type::String)))])
            .required(
                "glob",
                SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::GlobPattern]),
                "The glob expression.",
            )
            .named(
                "depth",
                SyntaxShape::Int,
                "Directory depth to search.",
                Some('d'),
            )
            .switch(
                "no-dir",
                "Whether to filter out directories, and symlinks to directories, from the returned paths.",
                Some('D'),
            )
            .switch(
                "no-file",
                "Whether to filter out files, and symlinks to files, from the returned paths.",
                Some('F'),
            )
            .switch(
                "no-symlink",
                "Whether to filter out symlinks from the returned paths.",
                Some('S'),
            )
            .switch(
                "follow-symlinks",
                "Whether to follow symbolic links to their targets.",
                Some('l'),
            )
            .switch(
                "relative-paths",
                "Whether to return relative paths for a relative pattern.",
                Some('r'),
            )
            .named(
                "exclude",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Patterns to exclude from the search. Absolute paths and patterns starting with ~/ match the full path. Excluded directory trees are skipped.",
                Some('e'),
            )
            .category(Category::FileSystem);

        if !nu_experimental::DC_GLOB.get() {
            return signature;
        }

        let signature = signature.switch(
            "ignore-case",
            "Whether to ignore case when matching the glob pattern.",
            Some('i'),
        );

        if !HAS_DEBUG_FLAGS {
            return signature;
        }

        signature
            .rest(
                "debug-args",
                SyntaxShape::String,
                "Additional positional args used by --dbg-matches/--dbg-glob.",
            )
            .switch(
                "dbg-parse",
                "Use dc-glob debug parser mode. Requires one positional pattern.",
                None,
            )
            .switch(
                "dbg-compile",
                "Use dc-glob debug compile mode. Requires one positional pattern.",
                None,
            )
            .switch(
                "dbg-matches",
                "Use dc-glob debug match mode. Requires pattern and optional path positional args.",
                None,
            )
            .switch(
                "dbg-glob",
                "Use dc-glob debug glob mode. Requires pattern and optional relative-to positional args.",
                None,
            )
    }

    fn description(&self) -> &str {
        "Creates a list of files and/or folders based on the glob pattern provided."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["pattern", "files", "folders", "list", "ls"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Search for *.rs files.",
                example: "glob *.rs",
                result: None,
            },
            Example {
                description: "Search for *.rs and *.toml files recursively up to 2 folders deep.",
                example: "glob **/*.{rs,toml} --depth 2",
                result: None,
            },
            Example {
                description: "Search for files and folders that begin with uppercase C or lowercase c.",
                example: r#"glob "[Cc]*""#,
                result: None,
            },
            Example {
                description: "Search for files and folders like abc or xyz substituting a character for ?.",
                example: r#"glob "{a?c,x?z}""#,
                result: None,
            },
            Example {
                description: "A case-insensitive search for files and folders that begin with c.",
                example: if nu_experimental::DC_GLOB.get() {
                    "glob c* --ignore-case"
                } else {
                    r#"glob "(?i)c*""#
                },
                result: None,
            },
            Example {
                description: "Search for files or folders that do not begin with c, C, b, M, or s.",
                example: r#"glob "[!cCbMs]*""#,
                result: None,
            },
            Example {
                description: "Search for files or folders with 3 a's in a row in the name.",
                example: if nu_experimental::DC_GLOB.get() {
                    "glob *aaa*"
                } else {
                    "glob <a*:3>"
                },
                result: None,
            },
            if nu_experimental::DC_GLOB.get() {
                Example {
                    description: "Search for .rs files anywhere below the src and tests folders.",
                    example: r#"glob "{src,tests}/**/*.rs""#,
                    result: None,
                }
            } else {
                Example {
                    description: "Search for files or folders with only a, b, c, or d in the file name between 1 and 10 times.",
                    example: "glob <[a-d]:1,10>",
                    result: None,
                }
            },
            Example {
                description: "Search for folders that begin with an uppercase ASCII letter, ignoring files and symlinks.",
                example: r#"glob "[A-Z]*" --no-file --no-symlink"#,
                result: None,
            },
            Example {
                description: "Search for .txt files in subdir, returning paths relative to the current directory.",
                example: "glob --relative-paths subdir/*.txt",
                result: None,
            },
            Example {
                description: "Search for files named tsconfig.json that are not in node_modules directories.",
                example: "glob **/tsconfig.json --exclude [**/node_modules/**]",
                result: None,
            },
            Example {
                description: "Search for all files that are not in the target nor .git directories.",
                example: "glob **/* --exclude [**/target/** **/.git/** */]",
                result: None,
            },
            Example {
                description: "Search for files following symbolic links to their targets.",
                example: r#"glob "**/*.txt" --follow-symlinks"#,
                result: None,
            },
        ]
    }

    fn extra_description(&self) -> &str {
        if nu_experimental::DC_GLOB.get() {
            "Patterns use the same syntax as `ls` and the other file commands: `*`, `?`, `[...]`, \
            `[!...]`, `**` and `{a,b}`. A trailing `**` lists the directories below its prefix; use \
            `**/*` to list everything below it. Before the first glob syntax, `...` means `../..`, \
            `....` means `../../..`, and so on. On Windows, `glob` always ignores case."
        } else {
            "For more glob pattern help, please refer to https://docs.rs/crate/wax/latest."
        }
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;
        let glob_pattern_input: Value = call.req(engine_state, stack, 0)?;

        if HAS_DEBUG_FLAGS && nu_experimental::DC_GLOB.get() {
            let has_dbg_flags = call.get_flag_span(stack, "dbg-parse").is_some()
                || call.get_flag_span(stack, "dbg-compile").is_some()
                || call.get_flag_span(stack, "dbg-matches").is_some()
                || call.get_flag_span(stack, "dbg-glob").is_some();

            if has_dbg_flags {
                let dbg_parse = call.has_flag(engine_state, stack, "dbg-parse")?;
                let dbg_compile = call.has_flag(engine_state, stack, "dbg-compile")?;
                let dbg_matches = call.has_flag(engine_state, stack, "dbg-matches")?;
                let dbg_glob = call.has_flag(engine_state, stack, "dbg-glob")?;

                let dbg_modes = [dbg_parse, dbg_compile, dbg_matches, dbg_glob]
                    .into_iter()
                    .filter(|set| *set)
                    .count();

                if dbg_modes > 1 {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg:
                            "use only one of --dbg-parse, --dbg-compile, --dbg-matches, --dbg-glob"
                                .to_string(),
                        span,
                    });
                }

                if dbg_modes == 1 {
                    let args = call.rest::<Spanned<String>>(engine_state, stack, 0)?;
                    let subcommand = if dbg_parse {
                        "dbg-parse"
                    } else if dbg_compile {
                        "dbg-compile"
                    } else if dbg_matches {
                        "dbg-matches"
                    } else {
                        "dbg-glob"
                    };

                    return run_debug_subcommand(
                        engine_state,
                        stack,
                        subcommand.to_string(),
                        args,
                        span,
                    );
                }
            }
        }

        let glob_span = glob_pattern_input.span();
        let depth = call.get_flag(engine_state, stack, "depth")?;
        let no_dirs = call.has_flag(engine_state, stack, "no-dir")?;
        let no_files = call.has_flag(engine_state, stack, "no-file")?;
        let no_symlinks = call.has_flag(engine_state, stack, "no-symlink")?;
        let follow_symlinks = call.has_flag(engine_state, stack, "follow-symlinks")?;
        let relative_paths = call.has_flag(engine_state, stack, "relative-paths")?;
        let paths_to_exclude: Option<Value> = call.get_flag(engine_state, stack, "exclude")?;

        let (not_patterns, not_pattern_span): (Vec<String>, Span) = match paths_to_exclude {
            None => (vec![], span),
            Some(f) => {
                let pat_span = f.span();
                match f {
                    Value::List { vals: pats, .. } => {
                        let p = convert_patterns(pats.as_slice())?;
                        (p, pat_span)
                    }
                    _ => (vec![], span),
                }
            }
        };

        let glob_pattern =
            match glob_pattern_input {
                Value::String { val, .. } | Value::Glob { val, .. } => val,
                _ => return Err(ShellError::IncorrectValue {
                    msg: "Incorrect glob pattern supplied to glob. Please use string or glob only."
                        .to_string(),
                    val_span: call.head,
                    call_span: glob_span,
                }),
            };

        let extra_args = call.rest::<Spanned<String>>(engine_state, stack, 1)?;
        if !extra_args.is_empty() {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: "extra positional argument".to_string(),
                span: extra_args[0].span,
            });
        }

        if glob_pattern.is_empty() {
            return Err(ShellError::Generic(
                GenericError::new(
                    "glob pattern must not be empty",
                    "glob pattern is empty",
                    glob_span,
                )
                .with_help("add characters to the glob pattern"),
            ));
        }

        match nu_experimental::DC_GLOB.get() {
            true => {
                let ignore_case = call.has_flag(engine_state, stack, "ignore-case")?;
                run_dc_glob(
                    engine_state,
                    stack,
                    &glob_pattern,
                    depth,
                    follow_symlinks,
                    not_patterns,
                    glob_span,
                    no_dirs,
                    no_files,
                    no_symlinks,
                    relative_paths,
                    ignore_case,
                    span,
                )
            }
            false => {
                // paths starting with drive letters must be escaped for wax on Windows
                #[cfg(windows)]
                let glob_pattern = patch_windows_glob_pattern(glob_pattern, glob_span)?;

                run_legacy_glob(
                    engine_state,
                    stack,
                    &glob_pattern,
                    depth,
                    follow_symlinks,
                    not_patterns,
                    glob_span,
                    not_pattern_span,
                    no_dirs,
                    no_files,
                    no_symlinks,
                    relative_paths,
                    span,
                )
            }
        }
    }
}

fn infer_folder_depth(glob_pattern: &str, depth: Option<usize>) -> usize {
    if let Some(depth) = depth {
        depth
    } else if glob_pattern.contains("**") {
        usize::MAX
    } else if glob_pattern.contains('/') {
        glob_pattern.split('/').count() + 1
    } else {
        1
    }
}

/// Expand n-dots such as `...` into `../..` in the literal components that start the pattern,
/// up to the first one with glob syntax. The legacy backend does the same to the literal prefix
/// it resolves with `absolute_with`, and `ls` does it in `glob_from`. Later components and every
/// separator stay as typed, so a trailing `/` still matches directories only.
///
/// dc-glob reads its patterns as typed, so every pattern `glob` hands it goes through here: the
/// main pattern, each `--exclude` and the `--dbg-glob` pattern.
fn expand_ndots_in_literal_prefix(pattern: &str) -> String {
    let mut expanded = String::with_capacity(pattern.len());
    let mut in_prefix = true;
    for piece in pattern.split_inclusive(std::path::is_separator) {
        let component = piece.trim_end_matches(std::path::is_separator);
        in_prefix &= !nu_glob::dc_glob::is_glob_component(component);
        // n dots name the directory n - 1 levels up.
        if in_prefix && nu_path::dots::is_ndots(std::ffi::OsStr::new(component)) {
            expanded.push_str(&vec![".."; component.len() - 1].join("/"));
            expanded.push_str(&piece[component.len()..]);
        } else {
            expanded.push_str(piece);
        }
    }
    expanded
}

/// Returns `true` if `path` is relative and safe for `--relative-paths` output.
///
/// Any `~`-prefixed path (`~/...`, `~user/...`) is treated as non-relative.
/// On Windows, drive-relative paths (e.g., `D:foo`) also return `false` since `$env.PWD`
/// can differ from the process cwd, which could resolve against the wrong directory
/// or produce `..\..\...` chains longer than the absolute path.
fn allows_relative_paths(path: &str) -> bool {
    if path.starts_with('~') {
        return false;
    }
    let path = std::path::Path::new(path);
    !path.has_root()
        && !(cfg!(windows)
            && matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
}

/// Resolve the `..` in a path that `glob` returns, as in `C:\a\b\..\c`. Windows reads `..` by the
/// text of the path too, so the result names the same file. Elsewhere `..` can lead out of a
/// symlink, so the path stays as it is.
fn fold_parents_on_windows(path: std::path::PathBuf) -> std::path::PathBuf {
    let is_parent = |component| component == std::path::Component::ParentDir;
    if cfg!(windows) && path.components().any(is_parent) {
        nu_path::dots::expand_dots(path)
    } else {
        path
    }
}

/// Expand only the leading home component. The home directory is literal,
/// even if its name contains glob syntax. The suffix stays a pattern.
fn home_exclude(pattern: &str, escape: impl FnOnce(&str) -> String) -> Option<String> {
    let suffix = pattern.strip_prefix('~')?;
    if !suffix.is_empty() && !suffix.starts_with(std::path::is_separator) {
        return None;
    }
    let home = nu_path::home_dir()?;
    let home = home.to_string_lossy();
    #[cfg(windows)]
    let home = home.replace('\\', "/");
    let mut expanded = escape(&home);
    if !suffix.is_empty() {
        if !expanded.ends_with('/') {
            expanded.push('/');
        }
        expanded.push_str(suffix.trim_start_matches(std::path::is_separator));
    }
    Some(expanded)
}

#[allow(clippy::too_many_arguments)]
fn run_dc_glob(
    engine_state: &EngineState,
    stack: &Stack,
    glob_pattern: &str,
    depth: Option<usize>,
    follow_symlinks: bool,
    not_patterns: Vec<String>,
    glob_span: Span,
    no_dirs: bool,
    no_files: bool,
    no_symlinks: bool,
    relative_paths: bool,
    ignore_case: bool,
    span: Span,
) -> Result<PipelineData, ShellError> {
    // Expanded before the depth is inferred, so `.../*` walks like `../../*`.
    let glob_pattern = expand_ndots_in_literal_prefix(glob_pattern);
    let folder_depth = infer_folder_depth(&glob_pattern, depth);
    let cwd = engine_state.cwd(Some(stack))?;
    let options = nu_glob::dc_glob::GlobWalkOptions {
        max_depth: (folder_depth != usize::MAX).then_some(folder_depth),
        follow_symlinks,
        excludes: not_patterns
            .iter()
            .map(|exclude| expand_ndots_in_literal_prefix(exclude))
            .map(|pattern| home_exclude(&pattern, nu_glob::dc_glob::escape).unwrap_or(pattern))
            .map(|pattern| super::util::collapse_repeated_separators(&pattern).into_owned())
            .collect(),
        interrupt: engine_state.signals().interrupt_flag(),
        // Windows itself ignores case, so wildcards do there too. Names without them are left to
        // the filesystem, unless `--ignore-case` asks to go by the stored names.
        ignore_case: ignore_case || cfg!(windows),
        names_as_typed: cfg!(windows) && !ignore_case,
        // `glob` lists hidden names, as it does with the legacy backend.
        require_literal_leading_dot: false,
        skip_hidden_in_recursion: false,
    };
    // Drop `.` components, so a cwd like `dir/.` gives `dir/name` matches rather than
    // `dir/./name`, as with wax.
    let cwd_for_matches: std::path::PathBuf = cwd.as_std_path().components().collect();
    let glob_pattern = nu_path::expand_tilde(&glob_pattern)
        .to_string_lossy()
        .to_string();

    // Only make output relative if the pattern itself was relative.
    let relative_paths = relative_paths && allows_relative_paths(&glob_pattern);

    #[cfg(windows)]
    let (cwd_for_matches, glob_pattern) = split_drive_relative_glob(glob_pattern, cwd_for_matches);

    let matches =
        nu_glob::dc_glob::glob_with(&cwd_for_matches, &glob_pattern, &options).map_err(|err| {
            ShellError::Generic(GenericError::new(
                "error with glob pattern",
                err.to_string(),
                glob_span,
            ))
        })?;

    let matches = matches.map(move |item| {
        item.map(|path| {
            let (path, relative_path) = if path.is_absolute() {
                (path, None)
            } else if path.as_os_str().is_empty() {
                // The globber emits an empty relative path when the pattern
                // names the base directory itself, as `glob .` does. Joining
                // it would append a trailing separator to the directory.
                (cwd_for_matches.clone(), relative_paths.then(|| ".".into()))
            } else {
                (cwd_for_matches.join(&path), relative_paths.then_some(path))
            };
            (fold_parents_on_windows(path), relative_path)
        })
        .map_err(|err| {
            ShellError::Generic(GenericError::new(
                "error with glob pattern",
                err.to_string(),
                glob_span,
            ))
        })
    });

    let values = glob_paths_to_value(
        engine_state.signals(),
        matches,
        no_dirs,
        no_files,
        no_symlinks,
        span,
    );

    Ok(values.into_pipeline_data(span, engine_state.signals().clone()))
}

#[allow(clippy::too_many_arguments)]
fn run_legacy_glob(
    engine_state: &EngineState,
    stack: &Stack,
    glob_pattern: &str,
    depth: Option<usize>,
    follow_symlinks: bool,
    not_patterns: Vec<String>,
    glob_span: Span,
    not_pattern_span: Span,
    no_dirs: bool,
    no_files: bool,
    no_symlinks: bool,
    relative_paths: bool,
    span: Span,
) -> Result<PipelineData, ShellError> {
    // below we have to check / instead of MAIN_SEPARATOR because glob uses / as separator
    // using a glob like **\\*.rs should fail because it's not a valid glob pattern
    let glob_pattern = super::util::collapse_repeated_slashes(glob_pattern);
    let folder_depth = infer_folder_depth(&glob_pattern, depth);

    let (prefix, glob) = match WaxGlob::new(&glob_pattern) {
        Ok(p) => p.partition_or_empty(),
        Err(e) => {
            return Err(ShellError::Generic(GenericError::new(
                "error with glob pattern",
                e.to_string(),
                glob_span,
            )));
        }
    };

    let cwd = engine_state.cwd_as_string(Some(stack))?;

    let path = nu_path::absolute_with(&prefix, &cwd).map_err(|e| {
        ShellError::Generic(GenericError::new("invalid path", e.to_string(), glob_span))
    })?;
    let path = match path.try_exists() {
        Ok(true) => path,
        Ok(false) => std::path::PathBuf::new(), // user should get empty list not an error
        Err(e) => {
            return Err(ShellError::Generic(GenericError::new(
                "error accessing path",
                e.to_string(),
                glob_span,
            )));
        }
    };

    // only make output relative if the pattern itself was relative
    let relative_to = if relative_paths
        && allows_relative_paths(&prefix.to_string_lossy())
        && let Some(diff) = pathdiff::diff_paths(&path, &cwd)
    {
        Some((diff, path.clone()))
    } else {
        None
    };

    let link_behavior = match follow_symlinks {
        true => LinkBehavior::ReadTarget,
        false => LinkBehavior::ReadFile,
    };

    let make_walk_behavior = |depth: usize| WalkBehavior {
        depth: DepthBehavior::Max(DepthMax(depth)),
        link: link_behavior,
    };

    let result = if !not_patterns.is_empty() {
        let exclude_error = |err: wax::BuildError| {
            ShellError::Generic(GenericError::new(
                "error with glob's not pattern",
                err.to_string(),
                not_pattern_span,
            ))
        };
        let mut relative = Vec::new();
        let mut absolute = Vec::new();
        for pattern in not_patterns {
            let home = home_exclude(&pattern, |s| wax::escape(s).into_owned());
            let rooted = home.is_some() || std::path::Path::new(&pattern).is_absolute();
            #[cfg(windows)]
            let pattern = patch_windows_glob_pattern(pattern, not_pattern_span)?;
            let exclude_pattern =
                super::util::collapse_repeated_slashes(home.as_deref().unwrap_or(&pattern));
            let exclude = WaxGlob::new(&exclude_pattern)
                .map_err(exclude_error)?
                .into_owned();
            if rooted {
                let residue = if exclude.is_exhaustive().is_always() {
                    EntryResidue::Tree
                } else {
                    EntryResidue::File
                };
                absolute.push((exclude, residue));
            } else {
                relative.push(exclude);
            }
        }

        // Wax's not() sees only the path relative to the walk root.
        // Match rooted patterns against the full path during the walk so
        // an exhaustive exclusion can prune the whole subtree.
        let fold_parents = !absolute.is_empty()
            && path
                .components()
                .any(|c| c == std::path::Component::ParentDir);
        let glob_results = glob
            .walk_with_behavior(path, make_walk_behavior(folder_depth))
            .not(any(relative).map_err(exclude_error)?)
            .map_err(exclude_error)?
            .filter_entry(move |entry| {
                // Keep the original walk path for relative matching and output.
                let normalized = fold_parents.then(|| nu_path::dots::expand_dots(entry.path()));
                let path = normalized.as_deref().unwrap_or(entry.path());
                absolute
                    .iter()
                    .find_map(|(pattern, residue)| pattern.is_match(path).then_some(*residue))
            })
            .flatten();

        glob_to_value(
            engine_state.signals(),
            glob_results,
            no_dirs,
            no_files,
            no_symlinks,
            relative_to,
            span,
        )
    } else {
        let glob_results = glob
            .walk_with_behavior(path, make_walk_behavior(folder_depth))
            .flatten();
        glob_to_value(
            engine_state.signals(),
            glob_results,
            no_dirs,
            no_files,
            no_symlinks,
            relative_to,
            span,
        )
    };

    Ok(result.into_pipeline_data(span, engine_state.signals().clone()))
}

#[cfg(windows)]
fn patch_windows_glob_pattern(glob_pattern: String, glob_span: Span) -> Result<String, ShellError> {
    let mut chars = glob_pattern.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(drive), Some(':'), Some('/' | '\\')) if drive.is_ascii_alphabetic() => {
            Ok(format!("{drive}\\:/{}", chars.as_str()))
        }
        (Some(drive), Some(':'), Some(_)) if drive.is_ascii_alphabetic() => {
            Err(ShellError::Generic(
                GenericError::new(
                    "invalid Windows path format",
                    "Windows paths with drive letters must include a path separator (/) after the colon",
                    glob_span,
                )
                .with_help("use format like 'C:/' instead of 'C:'"),
            ))
        }
        _ => Ok(glob_pattern),
    }
}

/// Split a drive-relative prefix like `C:` off `C:*.txt` and resolve it against `cwd` the way
/// `ls` does, so the walk doesn't start in the process's directory for that drive. The
/// directory is returned as the walk base rather than put into the pattern, where glob
/// characters in it such as `[` would need escaping and change where the walk starts.
#[cfg(windows)]
fn split_drive_relative_glob(
    glob_pattern: String,
    cwd: std::path::PathBuf,
) -> (std::path::PathBuf, String) {
    let mut chars = glob_pattern.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(drive), Some(':'), next)
            if drive.is_ascii_alphabetic() && !matches!(next, Some('/' | '\\')) =>
        {
            let (drive, rest) = glob_pattern.split_at(2);
            let base = nu_path::resolve_drive_relative(std::path::Path::new(drive), &cwd);
            // `C:` alone names the directory itself, as `.` does.
            let rest = if rest.is_empty() { "." } else { rest };
            (base.into_owned(), rest.to_string())
        }
        _ => (cwd, glob_pattern),
    }
}

fn convert_patterns(columns: &[Value]) -> Result<Vec<String>, ShellError> {
    let res = columns
        .iter()
        .map(|value| match &value {
            Value::String { val: s, .. } => Ok(s.clone()),
            _ => Err(ShellError::IncompatibleParametersSingle {
                msg: "Incorrect column format, Only string as column name".to_string(),
                span: value.span(),
            }),
        })
        .collect::<Result<Vec<String>, _>>()?;

    Ok(res)
}

/// The type that `--no-dir` and `--no-file` check. A symlink counts as what it points to,
/// so a link to a directory is a directory and a link to a file is a file; a broken link
/// keeps its own type.
fn target_file_type(file_type: std::fs::FileType, path: &std::path::Path) -> std::fs::FileType {
    if file_type.is_symlink() {
        std::fs::metadata(path).map_or(file_type, |meta| meta.file_type())
    } else {
        file_type
    }
}

/// Filters legacy glob entries by file type and converts them into a `ListStream` of paths.
///
/// When `relative_to` is `Some((prefix, walk_root))`, `walk_root` is stripped from each
/// match and `prefix` is prepended so the output is relative to `$env.PWD`.
fn glob_to_value(
    signals: &Signals,
    glob_results: impl Iterator<Item = GlobEntry> + Send + 'static,
    no_dirs: bool,
    no_files: bool,
    no_symlinks: bool,
    relative_to: Option<(std::path::PathBuf, std::path::PathBuf)>,
    span: Span,
) -> ListStream {
    let map_signals = signals.clone();
    let result = glob_results.filter_map(move |entry| {
        if let Err(err) = map_signals.check(&span) {
            return Some(Value::error(err, span));
        };
        let file_type = entry.file_type();

        // `--no-dir` and `--no-file` judge a symlink by its target; only stat when needed.
        let target_type = if no_dirs || no_files {
            target_file_type(file_type, entry.path())
        } else {
            file_type
        };

        if !(no_dirs && target_type.is_dir()
            || no_files && target_type.is_file()
            || no_symlinks && file_type.is_symlink())
        {
            let path = entry.path();
            let path = if let Some((prefix, walk_root)) = relative_to.as_ref() {
                let stripped = path.strip_prefix(walk_root).unwrap_or(path);
                match (prefix.is_empty(), stripped.is_empty()) {
                    // Bare patterns like '*', or '**' after the first match.
                    (true, false) => std::borrow::Cow::Borrowed(stripped),
                    // Patterns like '../*', 'files/*', or 'files/**' after the first match.
                    (false, false) => std::borrow::Cow::Owned(prefix.join(stripped)),
                    // Patterns that return the prefix as a match, like 'files/**' or bare file paths.
                    (false, true) => std::borrow::Cow::Borrowed(prefix.as_path()),
                    // Bare patterns that match cwd, like '.' or '**' on its first match.
                    (true, true) => std::borrow::Cow::Borrowed(std::path::Path::new(".")),
                }
                .to_string_lossy()
                .into_owned()
            } else {
                path.to_string_lossy().into_owned()
            };

            Some(Value::string(path, span))
        } else {
            None
        }
    });

    ListStream::new(result, span, signals.clone())
}

/// Filters `dc_glob` matches by file type and converts them into a `ListStream` of paths.
///
/// Each item in `glob_results` is `(absolute_path, relative_path)`, where `absolute_path`
/// is used for `symlink_metadata` checks (and fallback output) and `relative_path` is the
/// optional relative path to print instead.
fn glob_paths_to_value<I>(
    signals: &Signals,
    glob_results: I,
    no_dirs: bool,
    no_files: bool,
    no_symlinks: bool,
    span: Span,
) -> ListStream
where
    I: Iterator<Item = Result<(std::path::PathBuf, Option<std::path::PathBuf>), ShellError>>
        + Send
        + 'static,
{
    let map_signals = signals.clone();
    let needs_file_type = no_dirs || no_files || no_symlinks;
    let result = glob_results.filter_map(move |entry| {
        if let Err(err) = map_signals.check(&span) {
            return Some(Value::error(err, span));
        }

        let (abs_path, rel_path) = match entry {
            Ok(entry) => entry,
            Err(err) => return Some(Value::error(err, span)),
        };

        let make_value = || {
            Value::string(
                if let Some(rel_path) = rel_path.as_ref() {
                    rel_path
                } else {
                    &abs_path
                }
                .to_string_lossy()
                .into_owned(),
                span,
            )
        };

        if !needs_file_type {
            return Some(make_value());
        }

        let file_type = match std::fs::symlink_metadata(&abs_path) {
            Ok(meta) => meta.file_type(),
            Err(_) => {
                return Some(make_value());
            }
        };

        // `--no-dir` and `--no-file` judge a symlink by its target; only stat when needed.
        let target_type = if no_dirs || no_files {
            target_file_type(file_type, &abs_path)
        } else {
            file_type
        };

        if !(no_dirs && target_type.is_dir()
            || no_files && target_type.is_file()
            || no_symlinks && file_type.is_symlink())
        {
            Some(make_value())
        } else {
            None
        }
    });

    ListStream::new(result, span, signals.clone())
}

fn run_debug_subcommand(
    engine_state: &EngineState,
    stack: &Stack,
    subcommand: String,
    args: Vec<Spanned<String>>,
    span: Span,
) -> Result<PipelineData, ShellError> {
    let expected = match subcommand.as_str() {
        "dbg-parse" | "dbg-compile" => 1,
        "dbg-matches" | "dbg-glob" => 2,
        _ => 0,
    };

    if expected > 0 && args.len() > expected {
        return Err(ShellError::IncompatibleParametersSingle {
            msg: "extra positional argument".to_string(),
            span: args[expected].span,
        });
    }

    match (subcommand.as_str(), args.first()) {
        ("dbg-parse", Some(pattern)) => {
            let text = nu_glob::dc_glob::debug_parse(&pattern.item);

            Ok(Value::string(text, span).into_pipeline_data())
        }
        ("dbg-compile", Some(pattern)) => {
            let text = nu_glob::dc_glob::debug_compile(&pattern.item).map_err(|err| {
                ShellError::Generic(GenericError::new(
                    "failed to compile debug glob pattern",
                    err.to_string(),
                    pattern.span,
                ))
            })?;
            Ok(Value::string(text, span).into_pipeline_data())
        }
        ("dbg-matches", Some(pattern)) => {
            let path = args.get(1).map(|p| p.item.as_str()).unwrap_or(".");
            let matches = nu_glob::dc_glob::debug_matches(&pattern.item, path).map_err(|err| {
                ShellError::Generic(GenericError::new(
                    "failed to run debug match",
                    err.to_string(),
                    pattern.span,
                ))
            })?;
            Ok(Value::bool(matches, span).into_pipeline_data())
        }
        ("dbg-glob", Some(pattern)) => {
            let pattern_span = pattern.span;
            let relative_to = args.get(1).map(|p| p.item.as_str()).unwrap_or(".");
            let cwd = engine_state.cwd(Some(stack))?;
            let relative_to =
                nu_path::absolute_with(relative_to, cwd.as_std_path()).map_err(|err| {
                    ShellError::Generic(GenericError::new(
                        "invalid debug glob path",
                        err.to_string(),
                        span,
                    ))
                })?;
            // Expanded as `glob` expands its pattern, so both find the same paths.
            let expanded_pattern =
                nu_path::expand_tilde(expand_ndots_in_literal_prefix(&pattern.item))
                    .to_string_lossy()
                    .to_string();
            let out = nu_glob::dc_glob::glob_with(
                relative_to,
                &expanded_pattern,
                &nu_glob::dc_glob::GlobWalkOptions::default(),
            )
            .map_err(|err| {
                ShellError::Generic(GenericError::new(
                    "failed to run debug glob",
                    err.to_string(),
                    pattern.span,
                ))
            })?;

            let values = out.map(move |path| match path {
                Ok(path) => Value::string(path.to_string_lossy().into_owned(), span),
                Err(err) => Value::error(
                    ShellError::Generic(GenericError::new(
                        "failed to run debug glob",
                        err.to_string(),
                        pattern_span,
                    )),
                    span,
                ),
            });
            Ok(
                ListStream::new(values, span, engine_state.signals().clone())
                    .into_pipeline_data(span, engine_state.signals().clone()),
            )
        }
        ("dbg-parse" | "dbg-compile" | "dbg-matches" | "dbg-glob", None) => {
            Err(ShellError::MissingParameter {
                param_name: "pattern".to_string(),
                span,
            })
        }
        (unknown, _) => Err(ShellError::IncompatibleParametersSingle {
            msg: format!("unknown debug subcommand '{unknown}'"),
            span,
        }),
    }
}

#[cfg(windows)]
#[cfg(test)]
mod windows_tests {
    use super::*;

    #[test]
    fn glob_pattern_with_drive_letter() {
        let pattern = "D:/*.mp4".to_string();
        let result = patch_windows_glob_pattern(pattern, Span::test_data()).unwrap();
        assert!(WaxGlob::new(&result).is_ok());

        let pattern = "Z:/**/*.md".to_string();
        let result = patch_windows_glob_pattern(pattern, Span::test_data()).unwrap();
        assert!(WaxGlob::new(&result).is_ok());

        let pattern = "C:/nested/**/escaped/path/<[_a-zA-Z\\-]>.md".to_string();
        let result = patch_windows_glob_pattern(pattern, Span::test_data()).unwrap();
        assert!(dbg!(WaxGlob::new(&result)).is_ok());
    }

    #[test]
    fn glob_pattern_without_drive_letter() {
        let pattern = "/usr/bin/*.sh".to_string();
        let result = patch_windows_glob_pattern(pattern.clone(), Span::test_data()).unwrap();
        assert_eq!(result, pattern);
        assert!(WaxGlob::new(&result).is_ok());

        let pattern = "a".to_string();
        let result = patch_windows_glob_pattern(pattern.clone(), Span::test_data()).unwrap();
        assert_eq!(result, pattern);
        assert!(WaxGlob::new(&result).is_ok());
    }

    #[test]
    fn invalid_path_format() {
        let invalid = "C:lol".to_string();
        let result = patch_windows_glob_pattern(invalid, Span::test_data());
        assert!(result.is_err());
    }

    #[test]
    fn unpatched_patterns() {
        let unpatched = "C:/Users/*.txt".to_string();
        assert!(WaxGlob::new(&unpatched).is_err());

        let patched = patch_windows_glob_pattern(unpatched, Span::test_data()).unwrap();
        assert!(WaxGlob::new(&patched).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_mentions_dbg_subcommands_and_ignore_case() {
        let signature = Glob.signature();
        let rendered = format!("{signature:#?}");

        if nu_experimental::DC_GLOB.get() {
            for name in ["dbg-parse", "dbg-glob", "debug-args"] {
                assert_eq!(
                    rendered.contains(name),
                    HAS_DEBUG_FLAGS,
                    "only a debug build's glob signature should mention {name}"
                );
            }
            assert!(
                rendered.contains("ignore-case"),
                "glob signature should mention --ignore-case when dc-glob is enabled"
            );
        } else {
            assert!(
                !rendered.contains("dbg-parse") && !rendered.contains("dbg-glob"),
                "glob signature should hide dbg-* subcommands when dc-glob is disabled"
            );
            assert!(
                !rendered.contains("ignore-case"),
                "glob signature should hide --ignore-case when dc-glob is disabled"
            );
        }
    }

    #[rstest::rstest]
    #[case("...", "../..")]
    #[case("....", "../../..")]
    #[case(".../*.txt", "../../*.txt")]
    #[case(".../", "../../")]
    #[case("./.../*", "./../../*")]
    #[case("a/.../b*", "a/../../b*")]
    #[case("/a/b/.../**", "/a/b/../../**")]
    // Past the first component with glob syntax, `...` is a name, as with the legacy backend.
    #[case("*/.../x", "*/.../x")]
    #[case("{a,b}/...", "{a,b}/...")]
    // Not n-dots.
    #[case("..", "..")]
    #[case("a.../*", "a.../*")]
    #[case("...a/*", "...a/*")]
    fn expand_ndots_only_in_literal_prefix(#[case] pattern: &str, #[case] expected: &str) {
        assert_eq!(expand_ndots_in_literal_prefix(pattern), expected);
    }

    /// Windows also splits on `\`. The `..` pieces are joined with `/` and the typed separators
    /// are kept, so the output mixes the two.
    #[cfg(windows)]
    #[rstest::rstest]
    #[case(r"...\*.txt", r"../..\*.txt")]
    #[case(r"...\", r"../..\")]
    #[case(r"a\...\b*", r"a\../..\b*")]
    #[case(r"a/...\b*", r"a/../..\b*")]
    #[case(r"*\...\x", r"*\...\x")]
    fn expand_ndots_with_backslash_separators(#[case] pattern: &str, #[case] expected: &str) {
        assert_eq!(expand_ndots_in_literal_prefix(pattern), expected);
    }

    #[rstest::rstest]
    #[case("foo", true)]
    #[case("./foo", true)]
    #[case(".", true)]
    #[case("../foo", true)]
    #[case("..", true)]
    #[case("*", true)]
    #[case("dir0/*", true)]
    #[case("/", false)]
    #[case("/a/b/*", false)]
    #[case("~", false)]
    #[case("~/foo", false)]
    #[case("~user", false)]
    fn allows_relative_paths_cross_platform(#[case] path: &str, #[case] expected: bool) {
        assert_eq!(allows_relative_paths(path), expected);
    }

    #[cfg(windows)]
    #[rstest::rstest]
    #[case(r"foo\bar", true)]
    #[case(r".\foo", true)]
    #[case(r"..\foo", true)]
    #[case(r"\", false)]
    #[case(r"\foo", false)]
    #[case("C:", false)]
    #[case("C:foo", false)]
    #[case(r"D:bar\baz", false)]
    #[case(r"C:\foo", false)]
    #[case(r"\\server\share", false)]
    fn allows_relative_paths_windows(#[case] path: &str, #[case] expected: bool) {
        assert_eq!(allows_relative_paths(path), expected);
    }
}
