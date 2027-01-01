use itertools::Either;
use notify_debouncer_full::{
    DebouncedEvent, Debouncer, new_debouncer,
    notify::{
        Event, EventKind, RecommendedWatcher, RecursiveMode,
        event::{DataChange, ModifyKind, RenameMode},
    },
};
use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::{
    Signals,
    engine::Closure,
    report_shell_error, report_shell_warning,
    shell_error::{generic::GenericError, io::IoError},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    time::Duration,
};

// durations chosen mostly arbitrarily
const CHECK_CTRL_C_FREQUENCY: Duration = Duration::from_millis(100);
const DEFAULT_WATCH_DEBOUNCE_DURATION: Duration = Duration::from_millis(100);

/// Unified glob pattern for watch --glob, routing between legacy and dc_glob backends.
enum WatchGlob {
    Legacy(nu_glob::Pattern),
    DcGlob(nu_glob::dc_glob::DcPattern),
}

impl WatchGlob {
    /// Compile `glob`, relative to the watched `folder`, whose name is taken literally.
    fn build(folder: &Path, glob: &str, span: Span, use_dc_glob: bool) -> Result<Self, ShellError> {
        let folder = folder.to_string_lossy();
        let folder = if use_dc_glob {
            nu_glob::dc_glob::escape(&folder)
        } else {
            nu_glob::Pattern::escape(&folder)
        };
        let path = Path::new(&folder).join(glob);
        let path_str = path.to_string_lossy();
        let pattern = super::util::collapse_repeated_separators(path_str.as_ref());
        if use_dc_glob {
            nu_glob::dc_glob::DcPattern::new(pattern.as_ref())
                .map(WatchGlob::DcGlob)
                .map_err(|_| ShellError::TypeMismatch {
                    err_message: "Glob pattern is invalid".to_string(),
                    span,
                })
        } else {
            nu_glob::Pattern::new(pattern.as_ref())
                .map(WatchGlob::Legacy)
                .map_err(|_| ShellError::TypeMismatch {
                    err_message: "Glob pattern is invalid".to_string(),
                    span,
                })
        }
    }

    fn matches_path(&self, path: &Path) -> bool {
        match self {
            WatchGlob::Legacy(p) => p.matches_path(path),
            WatchGlob::DcGlob(p) => p.matches_path(path),
        }
    }
}

#[derive(Clone)]
pub struct Watch;

impl Command for Watch {
    fn name(&self) -> &str {
        "watch"
    }

    fn description(&self) -> &str {
        "Watch for file changes and execute Nu code when they happen."
    }

    fn extra_description(&self) -> &str {
        "When run without a closure, `watch` returns a stream of events instead."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["watcher", "reload", "filesystem"]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("watch")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (
                    Type::Nothing,
                    Type::Table(
                        vec![
                            ("operation".into(), Type::String),
                            ("path".into(), Type::one_of([Type::String, Type::Nothing])),
                            (
                                "new_path".into(),
                                Type::one_of([Type::String, Type::Nothing]),
                            ),
                        ]
                        .into(),
                    ),
                ),
            ])
            .required(
                "path",
                SyntaxShape::Filepath,
                "The path to watch. Can be a file or directory.",
            )
            .optional(
                "closure",
                SyntaxShape::Closure(Some(vec![
                    SyntaxShape::String,
                    SyntaxShape::String,
                    SyntaxShape::String,
                ])),
                "Some Nu code to run whenever a file changes. \
                    The closure will be passed `operation`, `path`, \
                    and `new_path` (for renames only) arguments in that order (deprecated).",
            )
            .named(
                "debounce",
                SyntaxShape::Duration,
                "Debounce changes for this duration (default: 100ms). \
                    Adjust if you find that single writes are reported as multiple events.",
                Some('d'),
            )
            .named(
                "glob",
                // SyntaxShape::GlobPattern gets interpreted relative to cwd, so use String instead
                SyntaxShape::String,
                "Only report changes for files that match this glob pattern (default: all files)",
                Some('g'),
            )
            .named(
                "recursive",
                SyntaxShape::Boolean,
                "Watch all directories under `<path>` recursively. \
                    Will be ignored if `<path>` is a file (default: true).",
                Some('r'),
            )
            .switch(
                "quiet",
                "Hide the initial status message (default: false).",
                Some('q'),
            )
            .switch(
                "verbose",
                "Operate in verbose mode (default: false).",
                Some('v'),
            )
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let path = {
            let cwd = engine_state.cwd_as_string(Some(stack))?;
            let path_arg: Spanned<String> = call.req(engine_state, stack, 0)?;
            let path_no_whitespace = path_arg
                .item
                .trim_end_matches(|x| matches!(x, '\x09'..='\x0d'));

            nu_path::absolute_with(path_no_whitespace, cwd).map_err(|err| {
                ShellError::Io(IoError::new(
                    err,
                    path_arg.span,
                    PathBuf::from(path_no_whitespace),
                ))
            })?
        };
        let closure: Option<Spanned<Closure>> = call.opt(engine_state, stack, 1)?;
        let verbose = call.has_flag(engine_state, stack, "verbose")?;
        let quiet = call.has_flag(engine_state, stack, "quiet")?;
        let debounce_duration: Duration = call
            .get_flag(engine_state, stack, "debounce")?
            .unwrap_or(DEFAULT_WATCH_DEBOUNCE_DURATION);

        let glob_pattern = call
            .get_flag::<Spanned<String>>(engine_state, stack, "glob")?
            .map(|glob| {
                if verbose {
                    let absolute_path = path.join(&glob.item);
                    let _ = nu_protocol::write_all_and_flush(
                        format!("Absolute glob path: {absolute_path:?}\n"),
                        &mut engine_state.job_output_writer(std::io::stderr()),
                        "stderr",
                        Some(glob.span),
                        engine_state.signals(),
                    );
                }
                WatchGlob::build(&path, &glob.item, glob.span, nu_experimental::DC_GLOB.get())
            })
            .transpose()?;

        let recursive_mode = {
            let recursive_flag = call
                .get_flag::<bool>(engine_state, stack, "recursive")?
                .unwrap_or(true);
            match recursive_flag {
                true => RecursiveMode::Recursive,
                false => RecursiveMode::NonRecursive,
            }
        };

        let iter = {
            let (tx, rx) = channel();

            let mut debouncer = new_debouncer(debounce_duration, None, move |result| {
                let _ = tx.send(result);
            })
            .map_err(|err| {
                ShellError::Generic(GenericError::new(
                    "Failed to create watcher",
                    err.to_string(),
                    call.head,
                ))
            })?;

            debouncer.watch(&path, recursive_mode).map_err(|err| {
                ShellError::Generic(GenericError::new(
                    "Failed to create watcher",
                    err.to_string(),
                    call.head,
                ))
            })?;

            WatchIterator::new(debouncer, rx, engine_state.signals().clone())
        };

        if let Some(closure) = closure {
            report_shell_warning(
                Some(stack),
                engine_state,
                &ShellWarning::Deprecated {
                    dep_type: "Argument".into(),
                    label: "remove this".into(),
                    span: closure.span,
                    help: "Since 0.113.0, running a closure with `watch` is deprecated. \
                            Instead, use `watch` by piping its output to `each` \
                            or as the source of a `for` loop."
                        .to_string()
                        .into(),
                    report_mode: nu_protocol::ReportMode::FirstUse,
                },
            );

            #[allow(deprecated)]
            run_closure(
                engine_state,
                stack,
                head,
                quiet,
                verbose,
                &path,
                glob_pattern,
                iter,
                closure.item,
            )
        } else {
            let out = iter
                .flat_map(|e| match e {
                    Ok(events) => Either::Right(events.into_iter().map(Ok)),
                    Err(err) => Either::Left(std::iter::once(Err(err))),
                })
                .filter_map(move |e| match e {
                    Ok(ev) if glob_filter(glob_pattern.as_ref(), &ev) => Some(ev.into_value(head)),
                    Ok(_) => None,
                    Err(err) => Some(Value::error(err, head)),
                })
                .into_pipeline_data(head, engine_state.signals().clone());
            Ok(out)
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Run `cargo test` whenever a Rust file changes.",
                example: "for _ in (watch . --glob=**/*.rs) { cargo test }",
                result: None,
            },
            Example {
                description: "Watch all changes in the current directory.",
                example: "watch . | each { print }",
                result: None,
            },
            Example {
                description: "Filter, limit and modify `watch`'s output by using it as part of a pipeline.",
                example: r#"watch /foo/bar
    | where operation == Create
    | first 5
    | each {|e| $"New file!: ($e.path)" }
    | to text
    | save --append changes_in_bar.log"#,
                result: None,
            },
            Example {
                description: "Print file changes with a debounce time of 5 minutes.",
                example: r#"watch /foo/bar --debounce 5min | each {|e| $"Registered ($e.operation) on ($e.path)" | print }"#,
                result: None,
            },
            Example {
                description: "Note: to run a command every N units of time instead, use `watch time`.",
                example: "watch time --interval 5sec { command }",
                result: None,
            },
            Example {
                description: "Run `cargo test` whenever a Rust file changes (with the deprecated closure argument).",
                example: "watch . --glob=**/*.rs {|| cargo test }",
                result: None,
            },
        ]
    }
}

fn glob_filter(glob: Option<&WatchGlob>, ev: &WatchEvent) -> bool {
    let Some(glob) = glob else { return true };
    let matches = |path: &Path| glob.matches_path(path);
    // A rename carries both the old and the new path; either one matching the
    // glob should report the event.
    ev.path.as_deref().is_some_and(matches) || ev.new_path.as_deref().is_some_and(matches)
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[deprecated(since = "0.113.0")]
fn run_closure(
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
    quiet: bool,
    verbose: bool,
    path: &Path,
    glob_pattern: Option<WatchGlob>,
    iter: WatchIterator,
    closure: Closure,
) -> Result<PipelineData, ShellError> {
    if !quiet {
        eprintln!("Now watching files at {path:?}. Press ctrl+c to abort.");
    }

    let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;
    for events in iter {
        for event in events? {
            let matches_glob = glob_filter(glob_pattern.as_ref(), &event);

            if verbose && glob_pattern.is_some() {
                eprintln!("Matches glob: {matches_glob}");
            }

            if matches_glob {
                let result = closure
                    .add_arg(event.operation.into_value(head))?
                    .add_arg(event.path.into_value(head))?
                    .add_arg(event.new_path.into_value(head))?
                    .run_with_input(PipelineData::empty());

                match result {
                    Ok(val) => val.print_table(engine_state, stack, false, false)?,
                    Err(err) => report_shell_error(Some(stack), engine_state, &err),
                };
            }
        }
    }

    Ok(PipelineData::empty())
}

#[derive(IntoValue)]
struct WatchEvent {
    operation: WatchEventKind,
    path: Option<PathBuf>,
    new_path: Option<PathBuf>,
}

#[derive(IntoValue)]
#[nu_value(rename_all = "UpperCamelCase")]
enum WatchEventKind {
    Create,
    Write,
    Rename,
    Remove,
}

impl TryFrom<EventKind> for WatchEventKind {
    type Error = ();

    fn try_from(value: EventKind) -> Result<Self, Self::Error> {
        Ok(match value {
            EventKind::Create(_) => Self::Create,
            EventKind::Remove(_) => Self::Remove,
            EventKind::Modify(
                ModifyKind::Data(DataChange::Content | DataChange::Any) | ModifyKind::Any,
            ) => Self::Write,
            EventKind::Modify(ModifyKind::Name(
                RenameMode::Both | RenameMode::From | RenameMode::To,
            )) => Self::Rename,
            _ => return Err(()),
        })
    }
}

impl TryFrom<DebouncedEvent> for WatchEvent {
    type Error = ();

    fn try_from(ev: DebouncedEvent) -> Result<Self, Self::Error> {
        // TODO: Maybe we should handle all event kinds?
        let DebouncedEvent {
            event: Event {
                kind, mut paths, ..
            },
            ..
        } = ev;

        let (path, new_path) = match paths.as_mut_slice() {
            [path] => (std::mem::take(path), None),
            [path, new_path] => (std::mem::take(path), Some(std::mem::take(new_path))),
            _ => return Err(()),
        };

        if let EventKind::Modify(ModifyKind::Name(RenameMode::To)) = kind {
            Ok(WatchEvent {
                operation: WatchEventKind::Rename,
                path: None,
                new_path: Some(path),
            })
        } else {
            Ok(WatchEvent {
                operation: kind.try_into()?,
                path: Some(path),
                new_path,
            })
        }
    }
}

struct WatchIterator {
    /// Debouncer needs to be kept alive for `rx` to keep receiving events.
    _debouncer: Debouncer<RecommendedWatcher, notify_debouncer_full::RecommendedCache>,
    rx: Option<Receiver<notify_debouncer_full::DebounceEventResult>>,
    signals: Signals,
}

impl WatchIterator {
    fn new(
        debouncer: Debouncer<RecommendedWatcher, notify_debouncer_full::RecommendedCache>,
        rx: Receiver<notify_debouncer_full::DebounceEventResult>,
        signals: Signals,
    ) -> Self {
        Self {
            _debouncer: debouncer,
            rx: Some(rx),
            signals,
        }
    }
}

impl Iterator for WatchIterator {
    type Item = Result<Vec<WatchEvent>, ShellError>;

    fn next(&mut self) -> Option<Self::Item> {
        let rx = self.rx.as_ref()?;
        while !self.signals.interrupted() {
            let x = match rx.recv_timeout(CHECK_CTRL_C_FREQUENCY) {
                Ok(x) => x,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    self.rx = None;
                    return Some(Err(ShellError::Generic(GenericError::new_internal(
                        "Disconnected",
                        "Unexpected disconnect from file watcher",
                    ))));
                }
            };

            let Ok(events) = x else {
                self.rx = None;
                return Some(Err(ShellError::Generic(GenericError::new_internal(
                    "Receiving events failed",
                    "Unexpected errors when receiving events",
                ))));
            };

            let watch_events = events
                .into_iter()
                .filter_map(|ev| WatchEvent::try_from(ev).ok())
                .collect::<Vec<_>>();

            return Some(Ok(watch_events));
        }
        self.rx = None;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_filter_reports_rename_whose_new_path_matches() {
        let glob = WatchGlob::Legacy(nu_glob::Pattern::new("/tmp/watch/**/*.rs").unwrap());
        let ev = WatchEvent {
            operation: WatchEventKind::Rename,
            path: Some(PathBuf::from("/tmp/watch/foo.txt")),
            new_path: Some(PathBuf::from("/tmp/watch/foo.rs")),
        };
        assert!(
            glob_filter(Some(&glob), &ev),
            "--glob should report a rename whose new path matches"
        );
    }

    #[test]
    fn watch_glob_collapses_repeated_separators() {
        let folder = Path::new("/tmp/watch");
        let target = Path::new("/tmp/watch/sub/foo.rs");
        for use_dc_glob in [false, true] {
            let glob = WatchGlob::build(folder, "**//*.rs", Span::test_data(), use_dc_glob)
                .expect("repeated separators in watch --glob should compile");
            assert!(
                glob.matches_path(target),
                "expected watch --glob to match with dc_glob={use_dc_glob}"
            );
        }
    }

    #[test]
    fn watch_glob_takes_the_folder_name_literally() {
        for folder in ["/tmp/{a,b}", "/tmp/[xy]", "/tmp/what?", "/tmp/plain"] {
            for use_dc_glob in [false, true] {
                let folder = Path::new(folder);
                let glob = WatchGlob::build(folder, "**/*.rs", Span::test_data(), use_dc_glob)
                    .expect("watch --glob should compile in any folder");
                assert!(
                    glob.matches_path(&folder.join("sub/foo.rs")),
                    "no match in {folder:?} with dc_glob={use_dc_glob}"
                );
            }
        }
    }
}
