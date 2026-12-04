//! Conformance harness: the community completions in
//! [nu_scripts](https://github.com/nushell/nu_scripts) must load, and completing in them must
//! stay well-formed.
//!
//! # How CI runs it
//!
//! The test is `#[ignore]`d because it needs a checkout. A CI job, nightly or on changes to the
//! completion engine, does:
//!
//! ```text
//! git clone --depth 1 https://github.com/nushell/nu_scripts "$RUNNER_TEMP/nu_scripts"
//! NU_SCRIPTS_DIR="$RUNNER_TEMP/nu_scripts" \
//!     cargo test -p nu-cli --test tests -- completions::nu_scripts --nocapture -- --ignored
//! ```
//!
//! `--nocapture` shows the summary. A clone of the default branch can lag the language: a module
//! that does not load is reported as a *load failure*, never as a test failure.
//!
//! # What is checked
//!
//! Every `custom-completions/**/*.nu` (but `tests/` directories) is loaded into a fresh engine,
//! with `use <file> *` when the file exports anything and `source <file>` otherwise. The commands
//! it added are listed from the engine's declarations. For each command the harness completes
//! at the end of representative lines: `cmd `, `cmd -`, `cmd --`, every flag that takes a value
//! (long and short form) followed by a space, and each positional slot (earlier slots filled with
//! `x`). Each answer must be well-formed:
//!
//! * `panic`: completion does not panic;
//! * `timeout`: it returns within [`CALL_LIMIT`] (the engine's interrupt signal is raised after
//!   that, which stops closures, `sleep` and external commands);
//! * `bad-span`: every span lies in the line, on char boundaries, and contains the cursor;
//! * `empty-value`: every value is non-empty;
//! * `newline-in-value`: no value holds a raw newline unless it is quoted.
//!
//! Completers that run external programs are not run for real: `PATH` is made of directories that
//! do not exist, so the program is absent and the completer fails fast, as it would on a machine
//! without the tool. Nothing here touches the network from the engine's side, except a completer
//! that calls `http` itself; the interrupt limit bounds it.
//!
//! # The allowlist
//!
//! `nu_scripts_allowlist.txt` holds known failures, one `module::command reason` per line, where
//! `module` is the path under `custom-completions/` without `.nu`. A failure that is not listed
//! fails the test. A listed entry that now passes prints a notice suggesting its removal. The
//! test prints the lines to add for new failures.

use super::harness::*;
use nu_protocol::{Signals, Signature};
use nu_utils::time::Instant;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// Known failures, one `module::command reason` per line.
const ALLOWLIST: &str = include_str!("nu_scripts_allowlist.txt");

/// How long one completion (or loading one module) may take before it is interrupted.
const CALL_LIMIT: Duration = Duration::from_secs(5);

/// How long the harness waits for any module to finish before it gives up on the stuck ones.
const STUCK_LIMIT: Duration = Duration::from_secs(120);

/// Value-taking flags tried per command; a command with hundreds of flags is sampled.
const MAX_FLAG_LINES: usize = 30;

/// What loading a module came to.
enum Load {
    /// The module loaded and added commands.
    Loaded,
    /// The module loaded and added no command.
    Empty,
    /// The module does not parse with this nushell (the checkout may lag the language).
    ParseFailure(String),
    /// The module parsed but loading it failed.
    Broken(String),
}

/// One kind of failure of one command: the first example only.
struct Failure {
    command: String,
    reason: &'static str,
    line: String,
    detail: String,
}

/// Everything learnt from one module.
struct Report {
    module: String,
    load: Load,
    failures: Vec<Failure>,
    commands: usize,
    lines: usize,
    /// How many of the lines completed to at least one candidate.
    answered: usize,
}

/// What a worker is doing, for the watchdog.
struct Progress {
    /// Milliseconds since [`EPOCH`] at which the current step started, plus one; 0 when idle.
    started: AtomicU64,
    /// Raised by the watchdog; the engine's signals watch it.
    interrupt: Arc<AtomicBool>,
    /// The module being worked on.
    module: Mutex<String>,
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

impl Progress {
    fn begin_step(&self) {
        let now = u64::try_from(Instant::now().duration_since(*EPOCH).as_millis())
            .unwrap_or(u64::MAX - 1);
        self.started.store(now + 1, Ordering::Relaxed);
    }

    fn end_step(&self) {
        self.started.store(0, Ordering::Relaxed);
    }

    /// Whether the interrupt was raised for the current step; clears it.
    fn take_interrupt(&self) -> bool {
        self.interrupt.swap(false, Ordering::Relaxed)
    }
}

/// The directory holding the completions: `custom-completions/` of a nu_scripts checkout, or the
/// directory itself when it is a bare copy of that.
fn completions_dir(root: &Path) -> PathBuf {
    let dir = root.join("custom-completions");
    if dir.is_dir() {
        dir
    } else {
        root.to_path_buf()
    }
}

/// The `.nu` files under the completions directory, but the tests of the completions.
fn modules(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "tests") {
                    walk(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "nu") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&completions_dir(root), &mut out);
    out
}

/// The lines to complete at the end of for `command`.
fn lines_for(command: &str, signature: &Signature) -> Vec<String> {
    let mut lines = vec![
        format!("{command} "),
        format!("{command} -"),
        format!("{command} --"),
    ];
    let valued = signature
        .named
        .iter()
        .filter(|flag| flag.arg.is_some())
        .take(MAX_FLAG_LINES);
    for flag in valued {
        if !flag.long.is_empty() {
            lines.push(format!("{command} --{} ", flag.long));
        }
        if let Some(short) = flag.short {
            lines.push(format!("{command} -{short} "));
        }
    }
    let slots = signature.required_positional.len()
        + signature.optional_positional.len()
        + usize::from(signature.rest_positional.is_some());
    for filled in 1..slots {
        lines.push(format!("{command} {}", "x ".repeat(filled)));
    }
    let mut seen = BTreeSet::new();
    lines.retain(|line| seen.insert(line.clone()));
    lines
}

/// Whether `value` is wrapped in one kind of quote.
fn is_quoted(value: &str) -> bool {
    ['"', '\'', '`']
        .iter()
        .any(|q| value.len() >= 2 && value.starts_with(*q) && value.ends_with(*q))
}

/// What is wrong with `candidates` for `line`, as `(reason, detail)` pairs.
fn problems(line: &str, candidates: &[Candidate]) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if let Err(detail) = check_spans(line, line.len(), candidates) {
        found.push(("bad-span", detail));
    }
    if let Some(c) = candidates.iter().find(|c| c.value.is_empty()) {
        found.push(("empty-value", format!("{c:?}")));
    }
    let raw_newline = |c: &&Candidate| c.value.contains(['\n', '\r']) && !is_quoted(&c.value);
    if let Some(c) = candidates.iter().find(raw_newline) {
        found.push(("newline-in-value", format!("{c:?}")));
    }
    found
}

/// A string for a panic payload.
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(not a string)".to_owned())
}

/// Load one module into a fresh engine and complete in its commands.
fn check_module(path: &Path, id: &str, progress: &Progress) -> Report {
    let mut report = Report {
        module: id.to_owned(),
        load: Load::Empty,
        failures: Vec::new(),
        commands: 0,
        lines: 0,
        answered: 0,
    };
    let mut world = match World::new(&[]) {
        Ok(world) => world,
        Err(error) => {
            report.load = Load::Broken(error);
            return report;
        }
    };
    world
        .engine
        .set_signals(Signals::new(progress.interrupt.clone()));
    let Ok(text) = std::fs::read_to_string(path) else {
        report.load = Load::Broken("cannot read the file".into());
        return report;
    };
    let before: BTreeSet<_> = world.engine.get_decls_sorted(false).into_iter().collect();

    let exports = text.lines().any(|line| line.starts_with("export "));
    let verb = if exports { "use" } else { "source" };
    let load = format!(
        "{verb} `{}`{}",
        path.display(),
        if exports { " *" } else { "" }
    );
    progress.begin_step();
    let loaded = catch_unwind(AssertUnwindSafe(|| world.run(&load)));
    progress.end_step();
    match loaded {
        Err(payload) => {
            report.failures.push(Failure {
                command: "<load>".into(),
                reason: "panic",
                line: load,
                detail: panic_message(payload),
            });
            return report;
        }
        Ok(Err(error)) if error.starts_with("parse error") => {
            report.load = Load::ParseFailure(error);
            return report;
        }
        Ok(Err(error)) => {
            report.load = Load::Broken(error);
            return report;
        }
        Ok(Ok(_)) => {}
    }
    progress.take_interrupt();

    let added: Vec<_> = world
        .engine
        .get_decls_sorted(false)
        .into_iter()
        .filter(|decl| !before.contains(decl))
        .collect();
    report.load = if added.is_empty() {
        Load::Empty
    } else {
        Load::Loaded
    };
    for (name, decl_id) in added {
        let command = String::from_utf8_lossy(&name).into_owned();
        // A name that needs quoting is not a command line this harness can build.
        if !command
            .chars()
            .all(|c| c.is_alphanumeric() || " -_.:+".contains(c))
        {
            continue;
        }
        report.commands += 1;
        let signature = world.engine.get_decl(decl_id).signature();
        let mut reported: BTreeSet<&str> = BTreeSet::new();
        for line in lines_for(&command, &signature) {
            report.lines += 1;
            progress.begin_step();
            let answer = catch_unwind(AssertUnwindSafe(|| world.complete_at_end(&line)));
            progress.end_step();
            let timed_out = progress.take_interrupt();
            let found = match answer {
                _ if timed_out => vec![("timeout", format!("interrupted after {CALL_LIMIT:?}"))],
                Err(payload) => vec![("panic", panic_message(payload))],
                Ok(candidates) => {
                    report.answered += usize::from(!candidates.is_empty());
                    problems(&line, &candidates)
                }
            };
            for (reason, detail) in found {
                if reported.insert(reason) {
                    report.failures.push(Failure {
                        command: command.clone(),
                        reason,
                        line: line.clone(),
                        detail,
                    });
                }
            }
        }
    }
    report
}

/// Run every module on a few threads, a watchdog interrupting slow steps. Reports come back in
/// no particular order; modules that never finish are reported as hung.
fn run_all(root: &Path, paths: Vec<PathBuf>) -> Vec<Report> {
    let workers = thread::available_parallelism().map_or(2, |n| n.get().min(8));
    let paths = Arc::new(paths);
    let root = Arc::new(completions_dir(root));
    let next = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = mpsc::channel::<Report>();

    let progresses: Vec<Arc<Progress>> = (0..workers)
        .map(|_| {
            Arc::new(Progress {
                started: AtomicU64::new(0),
                interrupt: Arc::new(AtomicBool::new(false)),
                module: Mutex::new(String::new()),
            })
        })
        .collect();

    for progress in &progresses {
        let (paths, root, next, sender, progress) = (
            paths.clone(),
            root.clone(),
            next.clone(),
            sender.clone(),
            progress.clone(),
        );
        // Parsing a huge module takes a deep stack.
        let spawned = thread::Builder::new().stack_size(256 << 20).spawn(move || {
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(path) = paths.get(index) else {
                    return;
                };
                let id = path
                    .strip_prefix(&*root)
                    .unwrap_or(path)
                    .with_extension("")
                    .to_string_lossy()
                    .into_owned();
                if let Ok(mut current) = progress.module.lock() {
                    *current = id.clone();
                }
                let report = check_module(path, &id, &progress);
                if sender.send(report).is_err() {
                    return;
                }
            }
        });
        if let Err(error) = spawned {
            eprintln!("cannot start a worker: {error}");
        }
    }
    drop(sender);

    let watchdog = {
        let (progresses, done) = (progresses.clone(), done.clone());
        thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
                let now = u64::try_from(Instant::now().duration_since(*EPOCH).as_millis())
                    .unwrap_or(u64::MAX);
                for progress in &progresses {
                    let started = progress.started.load(Ordering::Relaxed);
                    let limit = u64::try_from(CALL_LIMIT.as_millis()).unwrap_or(u64::MAX);
                    if started != 0 && now.saturating_sub(started - 1) > limit {
                        progress.interrupt.store(true, Ordering::Relaxed);
                    }
                }
            }
        })
    };

    let mut reports = Vec::new();
    while reports.len() < paths.len() {
        match receiver.recv_timeout(STUCK_LIMIT) {
            Ok(report) => reports.push(report),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                for progress in &progresses {
                    let module = progress
                        .module
                        .lock()
                        .map(|m| m.clone())
                        .unwrap_or_default();
                    if progress.started.load(Ordering::Relaxed) != 0 {
                        reports.push(Report {
                            module,
                            load: Load::Empty,
                            failures: vec![Failure {
                                command: "<module>".into(),
                                reason: "hang",
                                line: String::new(),
                                detail: format!("no progress in {STUCK_LIMIT:?}"),
                            }],
                            commands: 0,
                            lines: 0,
                            answered: 0,
                        });
                    }
                }
                break;
            }
        }
    }
    done.store(true, Ordering::Relaxed);
    let _ = watchdog.join();
    reports
}

/// The allowlist as a set of `module::command reason`.
fn allowlist() -> BTreeSet<String> {
    ALLOWLIST
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn nu_scripts_completions_conform() {
    let root = std::env::var_os("NU_SCRIPTS_DIR")
        .map(PathBuf::from)
        .expect("NU_SCRIPTS_DIR points at a nu_scripts checkout");
    let paths = modules(&root);
    assert!(
        !paths.is_empty(),
        "no completions (custom-completions/**/*.nu) under {}",
        root.display()
    );
    let started = Instant::now();
    let reports = run_all(&root, paths);

    // Tallies.
    let (mut loaded, mut empty, mut parse, mut load) = (0, 0, 0, 0);
    let mut parse_errors: BTreeMap<String, usize> = BTreeMap::new();
    let (mut commands, mut lines, mut answered) = (0, 0, 0);
    let mut unloaded: Vec<String> = Vec::new();
    let mut by_reason: BTreeMap<&str, usize> = BTreeMap::new();
    let mut by_module: BTreeMap<&str, usize> = BTreeMap::new();
    let mut found: BTreeMap<String, &Failure> = BTreeMap::new();
    let mut loaded_modules = BTreeSet::new();
    for report in &reports {
        match &report.load {
            Load::Loaded => loaded += 1,
            Load::Empty => empty += 1,
            Load::ParseFailure(error) => {
                parse += 1;
                // The kind of the error, without its spans.
                let kind = error.split(['(', '{', '[']).next().unwrap_or(error).trim();
                *parse_errors.entry(kind.to_owned()).or_default() += 1;
            }
            Load::Broken(error) => {
                load += 1;
                unloaded.push(format!("{}: {error}", report.module));
            }
        }
        if matches!(report.load, Load::Loaded | Load::Empty) {
            loaded_modules.insert(report.module.as_str());
        }
        commands += report.commands;
        lines += report.lines;
        answered += report.answered;
        for failure in &report.failures {
            *by_reason.entry(failure.reason).or_default() += 1;
            *by_module.entry(report.module.as_str()).or_default() += 1;
            let key = format!("{}::{} {}", report.module, failure.command, failure.reason);
            found.entry(key).or_insert(failure);
        }
    }
    println!(
        "nu_scripts: {} modules in {:.1?}: {loaded} loaded with commands, {empty} loaded with none, \
         {parse} parse failures, {load} load failures; {commands} commands, {lines} lines completed, \
         {answered} with candidates",
        reports.len(),
        Instant::now().duration_since(started)
    );
    // A corpus that does not load, or an engine that answers nothing, is no conformance: the
    // tallies above would read the same as a passing run.
    assert!(
        loaded > 0,
        "no module under {} loaded with commands",
        root.display()
    );
    assert!(answered > 0, "no completion of the corpus answered");
    let top = |counts: Vec<(String, usize)>| {
        let mut counts = counts;
        counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        counts
            .into_iter()
            .take(8)
            .map(|(name, n)| format!("    {n:4}  {name}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for line in &unloaded {
        println!("load failure: {line}");
    }
    println!(
        "parse failures by kind:\n{}",
        top(parse_errors.into_iter().collect())
    );
    println!(
        "completer failures by reason:\n{}",
        top(by_reason
            .iter()
            .map(|(r, n)| ((*r).to_owned(), *n))
            .collect())
    );
    println!(
        "completer failures by module:\n{}",
        top(by_module
            .iter()
            .map(|(m, n)| ((*m).to_owned(), *n))
            .collect())
    );

    // Against the allowlist.
    let allowed = allowlist();
    let new: Vec<_> = found.keys().filter(|key| !allowed.contains(*key)).collect();
    for key in allowed.iter().filter(|key| {
        let module = key.split("::").next().unwrap_or_default();
        loaded_modules.contains(module) && !found.contains_key(*key)
    }) {
        println!("notice: allowlisted `{key}` now passes; remove it from nu_scripts_allowlist.txt");
    }
    if !new.is_empty() {
        let mut message = format!("{} failures are not in the allowlist:\n", new.len());
        for key in &new {
            let failure = found[*key];
            let _ = write!(
                message,
                "  {key}\n      at {:?}: {}\n",
                failure.line, failure.detail
            );
        }
        message.push_str("to accept them, add to nu_scripts_allowlist.txt:\n");
        for key in &new {
            let _ = writeln!(message, "{key}");
        }
        panic!("{message}");
    }
}
