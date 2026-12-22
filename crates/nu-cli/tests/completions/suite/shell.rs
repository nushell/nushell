//! A shell to ask for completions, and what it answered.
//!
//! ```ignore
//! let shell = Shell::new().with_source("def greet [--loud, name: string] {}");
//! shell.at("greet --l⌶").offers(&["--loud"]);
//! assert_eq!(shell.at("gre⌶ x").taking("greet"), "greet⌶ x");
//! ```
//!
//! A line is written with [`CURSOR`] where the cursor is; without one the cursor is at its end.

use nu_ansi_term::Style;
use nu_cli::{CompletionEngine, Loaded, NuCompleter, NuHighlighter, NuHinter, SemanticSuggestion};
use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    IntoValue, PipelineData, Span, Value,
    ast::Expr,
    debugger::WithoutDebug,
    engine::{CompletionState, EngineState, Stack, StateWorkingSet},
    eval_const::eval_constant,
};
use reedline::{Highlighter, History, Suggestion, menu_functions::taking};
use std::{
    env::consts::EXE_SUFFIX,
    fs,
    ops::Range,
    path::{MAIN_SEPARATOR, Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime},
};
use tempfile::TempDir;

/// Where the cursor is in a line written for [`Shell::at`].
pub const CURSOR: char = '⌶';

/// A line and the byte its cursor is at, read from a line marked with [`CURSOR`].
pub fn marked(line: &str) -> (String, usize) {
    match line.split_once(CURSOR) {
        Some((before, after)) => (format!("{before}{after}"), before.len()),
        None => (line.to_owned(), line.len()),
    }
}

/// The name a program has on this system: `git` is `git.exe` where programs are.
pub fn program(name: &str) -> String {
    format!("{name}{EXE_SUFFIX}")
}

/// The directory `name` as it is offered where nothing typed says which separator ends it:
/// `src/`, and `src\` on Windows.
pub fn dir(name: &str) -> String {
    format!("{name}{MAIN_SEPARATOR}")
}

/// Every command of the shell, read once: a [`Shell`] starts from a copy.
static COMMANDS: LazyLock<EngineState> = LazyLock::new(|| {
    let mut engine = nu_cli::add_cli_context(nu_command::add_shell_command_context(
        nu_cmd_lang::create_default_context(),
    ));
    engine.generate_nu_constant();
    engine
});

/// An engine with every command of the shell, in an empty directory of its own, with a `PATH`
/// that holds only the programs the test put there: nothing a completion runs reaches the
/// machine the tests run on.
pub struct Shell {
    engine: Arc<EngineState>,
    stack: Arc<Stack>,
    /// Holds `here` and, beside it, the one directory on the `PATH`.
    root: Arc<TempDir>,
    here: PathBuf,
}

impl Shell {
    pub fn new() -> Self {
        let root = TempDir::new().expect("a temporary directory");
        // Where `/tmp` is a link, the directory the shell reports is the one it points at; on
        // Windows it is written as the shell writes one, without the `\\?\` of a verbatim path.
        let top = nu_path::canonicalize_with(root.path(), root.path())
            .expect("the temporary directory exists");
        let (here, programs) = (top.join("here"), top.join("bin"));
        for dir in [&here, &programs] {
            fs::create_dir(dir).expect("a directory");
        }
        let mut engine = COMMANDS.clone();
        // A copy is of the session it was made from, and keeps what completion keeps for a
        // session with it: a shell that is a session of its own keeps none of another's.
        engine.completion = CompletionState::default();
        let mut stack = Stack::new();
        let text = |value: &Path| Value::test_string(value.to_string_lossy());
        stack.add_env_var("PWD".into(), text(&here));
        let path = if cfg!(windows) { "Path" } else { "PATH" };
        stack.add_env_var(path.into(), Value::test_list(vec![text(&programs)]));
        // A shell that was started has its settings in `$env.config`, to be read and set.
        let config = engine.get_config().as_ref().clone();
        stack.add_env_var("config".into(), config.into_value(Span::test_data()));
        engine
            .merge_env(&mut stack)
            .expect("the environment merges");
        Self {
            engine: Arc::new(engine),
            stack: Arc::new(stack),
            root: Arc::new(root),
            here,
        }
    }

    /// The same shell in `dir` of its directory, as after `cd`, keeping what its completion
    /// kept, as the next prompt does; `None` where there is no such directory.
    pub fn in_dir(&self, dir: &str) -> Option<Shell> {
        let here = nu_path::canonicalize_with(dir, &self.here).ok()?;
        let mut stack = (*self.stack).clone();
        stack.add_env_var("PWD".into(), Value::test_string(here.to_string_lossy()));
        Some(Shell {
            engine: Arc::clone(&self.engine),
            stack: Arc::new(stack),
            root: Arc::clone(&self.root),
            here,
        })
    }

    /// The same shell with nothing kept of what its completion read, as it is when it starts.
    pub fn forgetting(&self) -> Shell {
        let mut engine = (*self.engine).clone();
        engine.completion = CompletionState::default();
        Shell {
            engine: Arc::new(engine),
            stack: Arc::clone(&self.stack),
            root: Arc::clone(&self.root),
            here: self.here.clone(),
        }
    }

    /// The same shell with the standard library loaded, for code that says `use std/...`.
    pub fn with_std(mut self) -> Self {
        let engine = Arc::make_mut(&mut self.engine);
        nu_std::load_standard_library(engine).expect("the standard library loads");
        self
    }

    /// The same shell with these files in its directory. An entry that ends in `/` is a
    /// directory; the directories above an entry are made with it.
    pub fn with_files(self, entries: &[&str]) -> Self {
        for entry in entries {
            if entry.ends_with('/') {
                fs::create_dir_all(self.here.join(entry)).expect("a directory");
            } else {
                self.write(entry, "");
            }
        }
        self
    }

    /// Writes a file of the shell's directory, and the directories above it. A test does this
    /// between two questions to change what the second is answered from.
    pub fn write(&self, file: &str, contents: &str) -> PathBuf {
        let path = self.here.join(file);
        fs::create_dir_all(path.parent().expect("a file is in a directory")).expect("a directory");
        fs::write(&path, contents).expect("a file");
        path
    }

    /// The same shell with its files and directories, and the one on its `PATH`, last changed
    /// an hour ago. What is read of a file or a directory is kept only once it is old enough that
    /// a change to it shows: a test of what is kept asks of a shell whose files are.
    ///
    /// Where the system does not let a file be dated, it is as it was, and nothing that is read
    /// of it is kept.
    pub fn settled(self) -> Self {
        // `filetime` opens a directory as Windows lets one be dated.
        fn date(path: &Path, then: filetime::FileTime) -> std::io::Result<()> {
            if path.is_dir() {
                for entry in fs::read_dir(path)? {
                    date(&entry?.path(), then)?;
                }
            }
            filetime::set_file_mtime(path, then)
        }
        let then = SystemTime::now() - Duration::from_secs(3600);
        let _ = date(self.root.path(), filetime::FileTime::from_system_time(then));
        self
    }

    /// The same shell with these programs on its `PATH`. They are there to be found, and do
    /// nothing when run.
    pub fn with_programs(self, names: &[&str]) -> Self {
        for name in names {
            self.install(name, "");
        }
        self
    }

    /// The same shell with the program `name` on its `PATH`, which runs `script` with `sh`.
    ///
    /// The program is a link to one file that every shell with the same script shares, and the
    /// script reads where it was put from `$0`. A system that checks a file the first time it
    /// is run (macOS does, one file at a time) then checks one for all the tests there are:
    /// with a file for each, the tests that run together wait in line for the check, longer
    /// than a completion waits for a program.
    #[cfg(unix)]
    pub fn with_script(self, name: &str, script: &str) -> Self {
        let link = self.root.path().join("bin").join(name);
        std::os::unix::fs::symlink(shared_script(script), link).expect("a link to a program");
        self
    }

    /// Puts a program on the `PATH` of the shell.
    pub fn install(&self, name: &str, contents: &str) {
        let path = self.root.path().join("bin").join(program(name));
        fs::write(&path, contents).expect("a program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("a program can be run");
        }
    }

    /// The same shell offering only what begins with what was typed. Out of the box it matches
    /// loosely, which a test that lists everything offered does not want to list.
    pub fn by_prefix(self) -> Self {
        self.with_source("$env.config.completions.algorithm = 'prefix'")
    }

    /// The same shell with the wrappers of `sudo`, `env`, `timeout` and the like declared, as
    /// nu_scripts declares them: what follows their options is a command line of its own.
    pub fn with_wrappers(self) -> Self {
        self.with_source(include_str!("../../../../../tests/fixtures/wrappers.nu"))
    }

    /// The same shell with `closure` as the completer of the commands it has no other for.
    pub fn with_completer(self, closure: &str) -> Self {
        self.with_source(&format!(
            "$env.config.completions.external.enable = true\n\
             $env.config.completions.external.completer = {closure}"
        ))
    }

    /// The same shell after running `source`: its definitions, constants and environment stay.
    #[track_caller]
    pub fn with_source(mut self, source: &str) -> Self {
        let engine = Arc::make_mut(&mut self.engine);
        let stack = Arc::make_mut(&mut self.stack);
        run(engine, stack, source).unwrap_or_else(|why| panic!("{why}"));
        engine.merge_env(stack).expect("the environment merges");
        self
    }

    /// What `source` evaluates to, as text. Nothing it defines or sets stays.
    #[track_caller]
    pub fn eval(&self, source: &str) -> String {
        self.evaluated(source)
            .unwrap_or_else(|why| panic!("{why}"))
            .coerce_into_string()
            .unwrap_or_else(|error| panic!("`{source}` is text: {error:?}"))
    }

    /// What `source` evaluates to, or why it does not: for code a test did not write, which
    /// may be wrong. Nothing it defines or sets stays.
    pub fn evaluated(&self, source: &str) -> Result<Value, String> {
        run(
            &mut (*self.engine).clone(),
            &mut (*self.stack).clone(),
            source,
        )
    }

    /// What the first argument of the call `line` is read as, which nothing is run to tell: a
    /// word is what the parser makes of it for the parameter it is given to.
    pub fn reads(&self, line: &str) -> Result<Value, String> {
        let mut working_set = StateWorkingSet::new(&self.engine);
        let block = parse(&mut working_set, None, line.as_bytes(), false);
        if let Some(error) = working_set.parse_errors.first() {
            return Err(format!("`{line}` does not parse: {error:?}"));
        }
        let first = block.pipelines.first().and_then(|p| p.elements.first());
        let argument = match first.map(|element| &element.expr.expr) {
            Some(Expr::Call(call)) => call.positional_iter().next(),
            _ => None,
        };
        let argument = argument.ok_or_else(|| format!("`{line}` is not a call of an argument"))?;
        eval_constant(&working_set, argument).map_err(|error| format!("`{line}`: {error:?}"))
    }

    /// The directory the shell is in.
    pub fn here(&self) -> &Path {
        &self.here
    }

    pub fn engine(&self) -> &EngineState {
        &self.engine
    }

    /// A completer that is kept from one question to the next, as the one of a prompt is: what
    /// it read for one answer it has for the next.
    pub fn session(&self) -> Session {
        Session {
            completer: self.completer(),
            painter: None,
        }
    }

    /// A session whose completer reads the parse that the highlighter of its prompt made of
    /// the line, as a prompt's does: see [`Session::paint`].
    pub fn painting_session(&self) -> Session {
        let painter = NuHighlighter::new(Arc::clone(&self.engine), Arc::clone(&self.stack));
        Session {
            completer: self.completer().share_parse_of(&painter),
            painter: Some(painter),
        }
    }

    /// A hinter of the shell, which hints the lines that were run before.
    pub fn hinter(&self) -> NuHinter {
        NuHinter::new(Arc::clone(&self.engine), Style::new())
    }

    /// A hinter that asks the completer of an argument whether the argument is still one it
    /// gives, which it learns while the line is typed.
    pub fn checking_hinter(&self) -> NuHinter {
        let repaint = reedline::Reedline::create().repaint_signal();
        self.hinter()
            .with_completers(Arc::clone(&self.stack), repaint)
    }

    fn completer(&self) -> NuCompleter {
        NuCompleter::new(Arc::clone(&self.engine), Arc::clone(&self.stack))
    }

    /// What the shell offers for `line`, written with [`CURSOR`] where the cursor is.
    pub fn at(&self, line: &str) -> Asked {
        let (line, cursor) = marked(line);
        self.ask(&line, cursor)
    }

    /// What the shell offers for `line` with its cursor at byte `cursor`, which is read as the
    /// start of the character it is in, and as the end of the line where it is past it.
    pub fn ask(&self, line: &str, cursor: usize) -> Asked {
        Asked::of(&mut self.completer(), line, cursor)
    }

    /// What the shell offers in a file that says `source`, written with [`CURSOR`] where the
    /// cursor is, as an editor that has the file open asks: the file is read whole, with what
    /// follows the cursor.
    pub fn in_file(&self, source: &str) -> Asked {
        let (source, cursor) = marked(source);
        self.ask_in_file(&source, cursor)
    }

    /// What the shell offers in a file that says `source` with its cursor at byte `cursor`,
    /// which is read as [`ask`](Self::ask) reads one.
    pub fn ask_in_file(&self, source: &str, cursor: usize) -> Asked {
        let loaded = Loaded::for_file(&self.engine, &self.stack, source, cursor);
        let offers = CompletionEngine::new(&loaded, &self.stack)
            .fetch_completions_within_file("file.nu", cursor, source);
        let offers = offers.iter().map(|offer| &offer.suggestion);
        Asked::new(source, cursor, offers, None)
    }

    /// What the shell offers for `line` with all it knows of each offer, which a menu shows
    /// beside its list: the section an offer is of, and what is previewed for it.
    pub fn detailed(&self, line: &str) -> Vec<SemanticSuggestion> {
        let (line, cursor) = marked(line);
        let loaded = Loaded::for_line(&self.engine, &self.stack, &line[..cursor]);
        CompletionEngine::new(&loaded, &self.stack).fetch_completions_at(&line, cursor)
    }
}

/// The file that runs `script` with `sh`, which is the same file whenever the script is: it is
/// named for what it says, and kept from one run of the tests to the next.
#[cfg(unix)]
fn shared_script(script: &str) -> PathBuf {
    use std::{
        hash::{DefaultHasher, Hash, Hasher},
        os::unix::fs::PermissionsExt,
    };
    let mut hasher = DefaultHasher::new();
    script.hash(&mut hasher);
    let scripts = Path::new(env!("CARGO_TARGET_TMPDIR")).join("completion-scripts");
    let shared = scripts.join(format!("{:016x}", hasher.finish()));
    if !shared.exists() {
        fs::create_dir_all(&scripts).expect("a directory");
        // Written beside it and moved into place whole: tests that run together want the same
        // file, and none of them is to run half of it.
        let written = tempfile::NamedTempFile::new_in(&scripts).expect("a file");
        fs::write(written.path(), format!("#!/bin/sh\n{script}\n")).expect("a program");
        fs::set_permissions(written.path(), fs::Permissions::from_mode(0o755))
            .expect("a program can be run");
        written.persist(&shared).expect("a program in its place");
    }
    shared
}

/// Runs `source` in `engine`, which keeps what it defines, and gives what it evaluates to, or
/// why it does not parse or run.
fn run(engine: &mut EngineState, stack: &mut Stack, source: &str) -> Result<Value, String> {
    let mut working_set = StateWorkingSet::new(engine);
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    if !working_set.parse_errors.is_empty() {
        let errors = &working_set.parse_errors;
        return Err(format!("`{source}` does not parse: {errors:#?}"));
    }
    let delta = working_set.render();
    engine.merge_delta(delta).expect("the definitions merge");
    eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty())
        .and_then(|data| data.body.into_value(Span::test_data()))
        .map_err(|error| format!("`{source}` does not run: {error:?}"))
}

/// A completer kept between questions: see [`Shell::session`].
pub struct Session {
    completer: NuCompleter,
    /// What paints the line, whose parse the completer reads.
    painter: Option<NuHighlighter>,
}

impl Session {
    /// The same session as a menu that shows what cannot be taken asks: it is given the flags
    /// that what was typed rules out as well, which a menu that only lists is not.
    pub fn with_unavailable(self) -> Self {
        Self {
            completer: self.completer.with_blocked_items(true),
            ..self
        }
    }

    /// What the session offers for `line`, written with [`CURSOR`] where the cursor is.
    pub fn at(&mut self, line: &str) -> Asked {
        let (line, cursor) = marked(line);
        Asked::of(&mut self.completer, &line, cursor)
    }

    /// Paints `line`, written with [`CURSOR`] where the cursor is, as a prompt does as it is
    /// typed: a session that paints reads the parse of what it painted last.
    pub fn paint(&self, line: &str) {
        let (line, cursor) = marked(line);
        if let Some(painter) = &self.painter {
            painter.highlight(&line, cursor);
        }
    }

    /// Has the session read what was run before, which it ranks what it offers by.
    pub fn learn(&mut self, history: &dyn History) {
        self.completer.learn_usage(history);
    }

    /// The values a prompt would show for `line`: the first answer there is while `wanted`
    /// holds, without waiting for what is still being read.
    pub fn shows(&mut self, line: &str, wanted: impl Fn() -> bool) -> Vec<String> {
        let (line, cursor) = marked(line);
        let offers = self.completer.complete_for_editor(&line, cursor, wanted);
        offers.iter().map(|offer| offer.value.clone()).collect()
    }
}

/// One thing the shell offered: what it puts in the line and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub value: String,
    /// What a menu shows for it, which is the value unless that is spelled for the parser.
    pub shown: String,
    pub description: Option<String>,
    /// The bytes of the line the value replaces.
    pub span: Range<usize>,
    /// The line once the offer is taken as the editor takes it, with [`CURSOR`] where the
    /// cursor is left.
    pub taken: String,
}

impl Offer {
    /// What the offer is, which its description begins with: the type of a column, or how many
    /// rows have a value.
    pub fn kind(&self) -> &str {
        let description = self.description.as_deref().unwrap_or_default();
        description.split(" · ").next().unwrap_or_default()
    }
}

impl Offer {
    /// What `suggestion` offers for `line` with the cursor at `cursor`.
    fn of(suggestion: &Suggestion, line: &str, cursor: usize) -> Self {
        let (edit, cursor) = taking(suggestion, line, cursor, None);
        let mut taken = edit.on(line).expect("an offer replaces a part of the line");
        taken.insert(cursor, CURSOR);
        Self {
            value: suggestion.value.clone(),
            shown: suggestion.display_value().to_owned(),
            description: suggestion.description.clone(),
            span: suggestion.span.start..suggestion.span.end,
            taken,
        }
    }
}

/// A line that was asked about, and what was offered for it, best first.
#[derive(Debug, Clone)]
pub struct Asked {
    pub line: String,
    pub cursor: usize,
    pub offers: Vec<Offer>,
    /// What the shell says instead of offering, or beside it: why there is nothing.
    pub message: Option<String>,
}

impl Asked {
    fn of(completer: &mut NuCompleter, line: &str, cursor: usize) -> Self {
        let (offers, message) = completer.complete_blocking_with_message(line, cursor);
        Self::new(line, cursor, offers.iter(), message)
    }

    /// What was offered for `line` with the cursor at `cursor`, which whoever was asked was
    /// given as it is here: in a character or past the end, it is theirs to read.
    fn new<'a>(
        line: &str,
        cursor: usize,
        offers: impl IntoIterator<Item = &'a Suggestion>,
        message: Option<String>,
    ) -> Self {
        let cursor = line.floor_char_boundary(cursor.min(line.len()));
        let offers = offers.into_iter();
        Self {
            line: line.to_owned(),
            cursor,
            offers: offers.map(|offer| Offer::of(offer, line, cursor)).collect(),
            message,
        }
    }

    /// The values offered, best first.
    pub fn values(&self) -> Vec<&str> {
        self.offers
            .iter()
            .map(|offer| offer.value.as_str())
            .collect()
    }

    fn sorted(&self) -> Vec<&str> {
        let mut values = self.values();
        values.sort_unstable();
        values
    }

    /// The line as it was asked, with the cursor marked, for a failure to show.
    pub fn shown(&self) -> String {
        let (before, after) = self.line.split_at(self.cursor);
        format!("{before}{CURSOR}{after}")
    }

    /// Exactly these values are offered, in any order.
    #[track_caller]
    pub fn offers(&self, expected: &[&str]) -> &Self {
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(self.sorted(), expected, "offered for `{}`", self.shown());
        self
    }

    /// Nothing is offered.
    #[track_caller]
    pub fn offers_nothing(&self) -> &Self {
        self.offers(&[])
    }

    /// Exactly these values are offered, in this order.
    #[track_caller]
    pub fn lists(&self, expected: &[&str]) -> &Self {
        assert_eq!(self.values(), expected, "listed for `{}`", self.shown());
        self
    }

    /// Exactly these values are offered, in this order, each as this [kind](Offer::kind).
    #[track_caller]
    pub fn describes(&self, expected: &[(&str, &str)]) -> &Self {
        let described: Vec<_> = self.offers.iter().map(|o| (&*o.value, o.kind())).collect();
        assert_eq!(described, expected, "described for `{}`", self.shown());
        self
    }

    /// Each of these values is among those offered.
    #[track_caller]
    pub fn includes(&self, expected: &[&str]) -> &Self {
        let values = self.values();
        let missing: Vec<_> = expected.iter().filter(|v| !values.contains(v)).collect();
        assert!(
            missing.is_empty(),
            "`{}` does not offer {missing:?}; it offers {values:?}",
            self.shown()
        );
        self
    }

    /// None of these values is offered.
    #[track_caller]
    pub fn excludes(&self, unexpected: &[&str]) -> &Self {
        let values = self.values();
        let found: Vec<_> = unexpected.iter().filter(|v| values.contains(v)).collect();
        assert!(
            found.is_empty(),
            "`{}` offers {found:?}, which it should not",
            self.shown()
        );
        self
    }

    /// The best offer is this value.
    #[track_caller]
    pub fn first(&self, expected: &str) -> &Self {
        assert_eq!(
            self.values().first().copied(),
            Some(expected),
            "the first offer for `{}`",
            self.shown()
        );
        self
    }

    /// The offer of `value`.
    #[track_caller]
    pub fn offer(&self, value: &str) -> &Offer {
        self.offers
            .iter()
            .find(|offer| offer.value == value)
            .unwrap_or_else(|| {
                panic!(
                    "`{}` does not offer `{value}`; it offers {:?}",
                    self.shown(),
                    self.values()
                )
            })
    }

    /// Every offer replaces `text`, which is what was typed of it.
    #[track_caller]
    pub fn replaces(&self, text: &str) -> &Self {
        for offer in &self.offers {
            assert_eq!(
                self.line.get(offer.span.clone()),
                Some(text),
                "`{}` replaces, for `{}`",
                offer.value,
                self.shown()
            );
        }
        self
    }

    /// The line after `value` is taken, with [`CURSOR`] where the cursor is left.
    #[track_caller]
    pub fn taking(&self, value: &str) -> String {
        self.offer(value).taken.clone()
    }

    /// The best offers, as many as `expected`, are these values in this order.
    #[track_caller]
    pub fn ranks(&self, expected: &[&str]) -> &Self {
        let values = self.values();
        assert_eq!(
            &values[..expected.len().min(values.len())],
            expected,
            "the best offers for `{}`",
            self.shown()
        );
        self
    }
}
