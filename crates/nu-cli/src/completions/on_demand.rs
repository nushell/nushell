//! Completion modules loaded on demand.
//!
//! A module of externs (`git.nu`, `git/git-completions.nu`) in one of the directories that
//! `completions.modules` names, or in `completions` in the data directory, is not parsed when
//! the shell starts. Its file is read for the commands it exports, and the module is parsed the
//! first time a line names one of them that is not a command already. While the line is edited
//! it is parsed on a thread of its own and merged into the engine states of the editor's parts:
//! the completer waits for it, and the highlighter and the status line are painted again once it
//! lands. Before the line runs it is merged into the shell's engine state, as `use <module> *`
//! would. A module whose commands would shadow commands that are something else, as one of
//! `find` would, is named only by the program (`^find`), and loaded as `use <module>` would.

use super::host::lock;
use nu_parser::parse;
use nu_protocol::{
    Config, DeclId,
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
    report_parse_error, report_shell_error,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

/// The largest file read for the commands it exports.
const MAX_MODULE: u64 = 4 * 1024 * 1024;
/// How long a request waits for the modules being parsed for it.
const PATIENCE: Duration = Duration::from_secs(5);
/// How many modules deep the commands one hands words to are loaded (`delta` → `git log`).
const HANDED_DEPTH: usize = 3;

/// Whether a caller waits for the modules its line names, or goes on with what has landed and
/// is painted again when the rest does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    Yes,
    No,
}

/// What paints the line again.
pub(crate) type Repaint = Box<dyn Fn() + Send + Sync>;

/// The completion modules of a session: where they are, and what was loaded of them for the
/// line being edited.
#[derive(Default)]
pub(crate) struct OnDemand {
    index: Mutex<Arc<Index>>,
    indexing: AtomicBool,
    prompt: Mutex<Prompt>,
    /// Told when a module lands, or fails to.
    landed: Condvar,
    repaint: Mutex<Option<Repaint>>,
    /// The modules that failed to parse when a line that named them ran: they were reported
    /// then, and are not tried again.
    failed: Mutex<HashSet<Module>>,
}

/// The modules found in the directories, by the commands they export.
#[derive(Default)]
struct Index {
    /// The directories read, and when each was last modified.
    read: Vec<(PathBuf, Option<SystemTime>)>,
    /// The modules of the commands that start with each word.
    modules: HashMap<String, Named>,
    /// The first words of the commands each module declares.
    commands: HashMap<Module, Vec<String>>,
}

/// The modules of the commands that start with one word: the module of the command itself, and
/// those that add subcommands to it, as a module of `cargo-nextest` adds `cargo nextest`.
#[derive(Default)]
struct Named {
    /// The module that declares the command, and with it whatever subcommands it declares.
    itself: Option<Module>,
    /// The modules of the subcommands that another module declares, by their first word.
    under: HashMap<String, Module>,
}

/// A file of completions: a module that exports its commands.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Module {
    path: PathBuf,
}

/// How a module is loaded: with its commands bound by their own names, or by the module's name
/// before them, where they would shadow commands that are something else already: a module of
/// `find` is `use`d without `*`, so `^find` completes from it and `find` stays Nushell's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Own,
    UnderModule,
}

impl Module {
    /// The line that loads it.
    fn loading(&self, binding: Binding) -> String {
        let path = self.path.display();
        match binding {
            Binding::Own => format!("use r#'{path}'# *"),
            Binding::UnderModule => format!("use r#'{path}'#"),
        }
    }

    /// The delta of loading it over `engine_state`, or the working set with the errors that
    /// loading it gave.
    fn parse(&self, engine_state: &EngineState, binding: Binding) -> Result<StateDelta, ()> {
        let mut working_set = StateWorkingSet::new(engine_state);
        parse_loading(&mut working_set, self, binding);
        if working_set.parse_errors.is_empty() {
            Ok(working_set.render())
        } else {
            Err(())
        }
    }
}

fn parse_loading(working_set: &mut StateWorkingSet, module: &Module, binding: Binding) {
    let loading = module.loading(binding);
    parse(
        working_set,
        Some("completion module"),
        loading.as_bytes(),
        false,
    );
}

/// What was loaded over one engine state: the delta of each module, parsed over the ones
/// before it, and that engine state, or a clone of it, with them merged.
#[derive(Default)]
struct Prompt {
    over: Option<Stamp>,
    loaded: Vec<(Module, StateDelta)>,
    /// The modules that failed to parse over it.
    broken: HashSet<Module>,
    loading: bool,
    /// Each engine state the deltas were merged into, how many were, and the result.
    merged: Vec<(Weak<EngineState>, usize, Arc<EngineState>)>,
}

/// What a delta parsed over an engine state can be merged into: one with as many
/// declarations, blocks, modules and spans.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    decls: usize,
    blocks: usize,
    modules: usize,
    span_start: usize,
}

impl Stamp {
    fn of(engine_state: &EngineState) -> Self {
        Self {
            decls: engine_state.num_decls(),
            blocks: engine_state.num_blocks(),
            modules: engine_state.num_modules(),
            span_start: engine_state.next_span_start(),
        }
    }
}

/// An engine state with the completion modules that a line names loaded over it. The engine that
/// completes a line is made of one, so whoever asks has the commands that the prompt would.
#[derive(Clone)]
pub struct Loaded {
    engine_state: Arc<EngineState>,
    /// The same for completions that leave the terminal to the line editor, which shows what they
    /// print above the prompt. It is made the first time one runs.
    routed: OnceLock<Arc<EngineState>>,
}

impl Loaded {
    fn new(engine_state: Arc<EngineState>) -> Self {
        Self {
            engine_state,
            routed: OnceLock::new(),
        }
    }

    /// `engine_state` with the modules that `line`, up to the cursor, names.
    pub fn for_line(engine_state: &EngineState, stack: &Stack, line: &str) -> Self {
        Self::over(&Arc::new(engine_state.clone()), stack, line)
    }

    /// `engine_state` with the modules named before `position` on its line of the file that says
    /// `contents`.
    pub fn for_file(
        engine_state: &EngineState,
        stack: &Stack,
        contents: &str,
        position: usize,
    ) -> Self {
        let above = contents.get(..position).unwrap_or(contents);
        let line = above.rsplit('\n').next().unwrap_or_default();
        Self::for_line(engine_state, stack, line)
    }

    /// As [`for_line`](Self::for_line), where the modules are merged into `base` once for all the
    /// lines that name them.
    pub(crate) fn over(base: &Arc<EngineState>, stack: &Stack, line: &str) -> Self {
        let on_demand = OnDemand::of_session(base);
        on_demand.read_now(base, &stack.get_config(base));
        Self::new(on_demand.beside(base).engine_for(base, line, Wait::Yes))
    }

    pub(crate) fn routed(&self) -> &EngineState {
        self.routed.get_or_init(|| {
            let mut engine_state = EngineState::clone(&self.engine_state);
            engine_state.set_editor_owned_output(true);
            Arc::new(engine_state)
        })
    }
}

impl Deref for Loaded {
    type Target = EngineState;

    fn deref(&self) -> &EngineState {
        &self.engine_state
    }
}

/// An engine state that is completed over a line at a time, with the modules of the last line.
#[derive(Clone)]
pub(crate) struct Loader {
    base: Arc<EngineState>,
    pub(crate) on_demand: Option<Arc<OnDemand>>,
    pub(crate) loaded: Loaded,
}

impl Loader {
    pub(crate) fn new(base: Arc<EngineState>, on_demand: Option<Arc<OnDemand>>) -> Self {
        Self {
            loaded: Loaded::new(Arc::clone(&base)),
            base,
            on_demand,
        }
    }

    /// The base with the modules that `line` names, waiting for them where `wait` says.
    pub(crate) fn load(&mut self, line: &str, wait: Wait) -> &Loaded {
        let loaded = with_modules(self.on_demand.as_ref(), &self.base, line, wait);
        if !Arc::ptr_eq(&loaded, &self.loaded.engine_state) {
            self.loaded = Loaded::new(loaded);
        }
        &self.loaded
    }
}

/// `base` with the modules that `line` names, where there is an `on_demand` to load them from.
pub(crate) fn with_modules(
    on_demand: Option<&Arc<OnDemand>>,
    base: &Arc<EngineState>,
    line: &str,
    wait: Wait,
) -> Arc<EngineState> {
    match on_demand {
        Some(on_demand) => on_demand.engine_for(base, line, wait),
        None => Arc::clone(base),
    }
}

impl OnDemand {
    pub(crate) fn of_session(engine_state: &EngineState) -> Arc<Self> {
        engine_state.completion.shared()
    }

    /// These modules for lines completed over `base`: as they are, or on their own where a prompt
    /// is under way over another engine state, as for a completer that asks what a line
    /// completes to. What was loaded for the prompt stays.
    fn beside(self: Arc<Self>, base: &EngineState) -> Arc<Self> {
        let over = lock(&self.prompt).over;
        let taken = over.is_some_and(|over| over != Stamp::of(base));
        if !taken || lock(&self.repaint).is_none() {
            return self;
        }
        Arc::new(Self {
            index: Mutex::new(Arc::clone(&lock(&self.index))),
            failed: Mutex::new(lock(&self.failed).clone()),
            ..Self::default()
        })
    }

    /// Start a prompt: read the directories again, on a thread of their own, when one of them
    /// changed, and paint the line again with `repaint` whenever a module lands. `repaint` is
    /// only made when there is a directory to load from.
    pub(crate) fn begin(
        self: &Arc<Self>,
        engine_state: &EngineState,
        config: &Config,
        repaint: impl FnOnce() -> Repaint,
    ) {
        let read = to_read(engine_state, config);
        *lock(&self.repaint) = (!read.is_empty()).then(repaint);
        if lock(&self.index).read == read || self.indexing.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("completion modules".into())
            .spawn(move || {
                this.reindex(read);
                this.indexing.store(false, Ordering::Release);
                this.repaint();
            });
        if spawned.is_err() {
            self.indexing.store(false, Ordering::Release);
        }
    }

    /// Read the directories again where one of them changed, before going on: for a caller
    /// with no prompt to have begun, as `commandline complete` in a script.
    pub(crate) fn read_now(&self, engine_state: &EngineState, config: &Config) {
        let read = to_read(engine_state, config);
        if lock(&self.index).read != read {
            self.reindex(read);
        }
    }

    fn reindex(&self, read: Vec<(PathBuf, Option<SystemTime>)>) {
        *lock(&self.index) = Arc::new(Index::read(read));
    }

    fn repaint(&self) {
        if let Some(repaint) = lock(&self.repaint).as_ref() {
            repaint();
        }
    }

    /// `base` with the modules that `line` names merged in: those loaded already, and with
    /// [`Wait::Yes`] those that aren't yet. With [`Wait::No`] the rest is parsed on a thread of
    /// its own, and the line painted again once it lands.
    pub(crate) fn engine_for(
        self: &Arc<Self>,
        base: &Arc<EngineState>,
        line: &str,
        wait: Wait,
    ) -> Arc<EngineState> {
        let index = Arc::clone(&lock(&self.index));
        if index.modules.is_empty() {
            return Arc::clone(base);
        }
        let failed = lock(&self.failed).clone();
        let mut prompt = lock(&self.prompt);
        prompt.start_over(base);
        // What the modules loaded for the line hand words to is wanted as the line is, a few
        // modules deep: `delta` hands its words to `git log`, which the git module declares.
        for _ in 0..HANDED_DEPTH {
            let named = prompt.named(base, line);
            let mut wanted = prompt.wanted(&index, &failed, base, &named);
            if wait == Wait::Yes {
                while prompt.loading {
                    let (waited, timeout) = self
                        .landed
                        .wait_timeout(prompt, PATIENCE)
                        .unwrap_or_else(PoisonError::into_inner);
                    prompt = waited;
                    if timeout.timed_out() {
                        return prompt.merged_into(base);
                    }
                }
                let named = prompt.named(base, line);
                wanted = prompt.wanted(&index, &failed, base, &named);
            }
            if wanted.is_empty() || prompt.loading {
                break;
            }
            prompt.loading = true;
            drop(prompt);
            let waits = wait == Wait::Yes;
            match wait {
                Wait::Yes => self.load(base, wanted),
                Wait::No => {
                    let (this, base) = (Arc::clone(self), Arc::clone(base));
                    let spawned = std::thread::Builder::new()
                        .name("completion module".into())
                        .stack_size(super::EVALUATION_STACK_SIZE)
                        .spawn(move || {
                            this.load(&base, wanted);
                            this.repaint();
                        });
                    if spawned.is_err() {
                        self.finish_loading(&mut lock(&self.prompt));
                    }
                }
            }
            prompt = lock(&self.prompt);
            if !waits {
                break;
            }
        }
        prompt.merged_into(base)
    }

    /// Parse `wanted` over `base`, one after the other, unless the prompt moves on.
    fn load(&self, base: &Arc<EngineState>, wanted: Vec<(Module, Binding)>) {
        let stamp = Some(Stamp::of(base));
        for (module, binding) in wanted {
            let over = {
                let mut prompt = lock(&self.prompt);
                if prompt.over != stamp {
                    break;
                }
                prompt.merged_into(base)
            };
            let parsed = module.parse(&over, binding);
            let mut prompt = lock(&self.prompt);
            if prompt.over != stamp {
                break;
            }
            match parsed {
                Ok(delta) => prompt.loaded.push((module, delta)),
                Err(()) => {
                    prompt.broken.insert(module);
                }
            }
        }
        self.finish_loading(&mut lock(&self.prompt));
    }

    fn finish_loading(&self, prompt: &mut Prompt) {
        prompt.loading = false;
        self.landed.notify_all();
    }

    /// Before `line` runs: merge into `engine_state` the modules loaded while it was edited,
    /// and parse those it names that were not, reporting the ones that fail.
    pub(crate) fn merge_into(&self, engine_state: &mut EngineState, line: &str) {
        *lock(&self.repaint) = None;
        let index = Arc::clone(&lock(&self.index));
        let loaded = {
            let mut prompt = lock(&self.prompt);
            while prompt.loading {
                let (waited, timeout) = self
                    .landed
                    .wait_timeout(prompt, PATIENCE)
                    .unwrap_or_else(PoisonError::into_inner);
                prompt = waited;
                if timeout.timed_out() {
                    break;
                }
            }
            let fits = prompt.over == Some(Stamp::of(engine_state));
            let Prompt { loaded, .. } = std::mem::take(&mut *prompt);
            if fits { loaded } else { Vec::new() }
        };
        for (_, delta) in loaded {
            if let Err(err) = engine_state.merge_delta(delta) {
                report_shell_error(None, engine_state, &err);
                break;
            }
        }
        if index.modules.is_empty() {
            return;
        }
        let mut failed = lock(&self.failed);
        for (module, binding) in Prompt::default().wanted(&index, &failed, engine_state, line) {
            let mut working_set = StateWorkingSet::new(engine_state);
            parse_loading(&mut working_set, &module, binding);
            if let Some(err) = working_set.parse_errors.first() {
                report_parse_error(None, &working_set, err);
                failed.insert(module);
                continue;
            }
            let delta = working_set.render();
            if let Err(err) = engine_state.merge_delta(delta) {
                report_shell_error(None, engine_state, &err);
            }
        }
    }
}

impl Prompt {
    /// Forget what was loaded over another engine state than `base`.
    fn start_over(&mut self, base: &EngineState) {
        let stamp = Some(Stamp::of(base));
        if self.over != stamp {
            let loading = self.loading;
            *self = Self {
                over: stamp,
                loading,
                ..Self::default()
            };
        }
    }

    /// The modules that `line` names and that aren't loaded, and how each is bound: those of
    /// its words that are commands of a module, and not commands of `engine_state`, or, written
    /// as a program (`^find`), not externs of it. A module that adds a subcommand is named by the
    /// subcommand's word after the command, or by the word being typed where a subcommand goes,
    /// after the command and its flags: `cargo nex` and `cargo ` name `cargo-nextest`'s, and
    /// `cargo build ` doesn't.
    fn wanted(
        &self,
        index: &Index,
        failed: &HashSet<Module>,
        engine_state: &EngineState,
        line: &str,
    ) -> Vec<(Module, Binding)> {
        // Whether `command` is a command of `engine_state` that isn't an extern.
        let other = |command: &str| {
            engine_state
                .find_decl(command.as_bytes(), &[])
                .is_some_and(|decl| !engine_state.get_decl(decl).is_known_external())
        };
        let mut wanted: Vec<(Module, Binding)> = Vec::new();
        let mut want = |module: &Module, command: &str, program: bool| {
            let named = engine_state.find_decl(command.as_bytes(), &[]).is_none()
                || program && other(command);
            let binding = match index.commands.get(module) {
                Some(commands) if commands.iter().any(|command| other(command)) => {
                    Binding::UnderModule
                }
                _ => Binding::Own,
            };
            if named
                && !wanted.iter().any(|(wanted, _)| wanted == module)
                && !failed.contains(module)
                && !self.broken.contains(module)
                && !self.loaded.iter().any(|(loaded, _)| loaded == module)
            {
                wanted.push((module.clone(), binding));
            }
        };
        for (words, typed) in elements(line) {
            for (at, written) in words.iter().enumerate() {
                let word = written.strip_prefix('^').unwrap_or(written);
                let Some(named) = index.modules.get(word) else {
                    continue;
                };
                if let Some(module) = &named.itself {
                    want(module, word, word != *written);
                }
                let after = &words[at + 1..];
                let opening = typed.filter(|&typed| {
                    typed > at
                        && words[at + 1..typed]
                            .iter()
                            .all(|word| word.starts_with(['-', '+']))
                });
                for (sub, module) in &named.under {
                    if after.contains(&sub.as_str())
                        || opening.is_some_and(|typed| sub.starts_with(words[typed]))
                    {
                        want(module, &format!("{word} {sub}"), false);
                    }
                }
            }
        }
        wanted
    }

    /// `line`, after the commands that the externs loaded over `base` hand words to
    /// (`@(argv-of "git log")`), as though it named them.
    fn named(&mut self, base: &Arc<EngineState>, line: &str) -> String {
        let merged = self.merged_into(base);
        let handed = (base.num_decls()..merged.num_decls())
            .filter_map(|id| merged.get_decl(DeclId::new(id)).as_extern())
            .flat_map(|ext| ext.handed_to());
        handed
            .map(|command| command + ";")
            .chain([line.to_owned()])
            .collect()
    }

    /// `base` with what was loaded merged in, made once for each module that lands.
    fn merged_into(&mut self, base: &Arc<EngineState>) -> Arc<EngineState> {
        if self.loaded.is_empty() {
            return Arc::clone(base);
        }
        self.merged.retain(|(of, ..)| of.strong_count() > 0);
        let kept = self
            .merged
            .iter()
            .position(|(of, ..)| std::ptr::eq(of.as_ptr(), Arc::as_ptr(base)));
        let (from, mut merged) = match kept.map(|at| self.merged.swap_remove(at)) {
            Some((_, count, merged)) if count == self.loaded.len() => {
                self.merged
                    .push((Arc::downgrade(base), count, Arc::clone(&merged)));
                return merged;
            }
            Some((_, count, merged)) => (count, Arc::unwrap_or_clone(merged)),
            None => (0, EngineState::clone(base)),
        };
        let mut count = from;
        for (_, delta) in &self.loaded[from..] {
            if merged.merge_delta(delta.clone()).is_err() {
                break;
            }
            count += 1;
        }
        let merged = Arc::new(merged);
        self.merged
            .push((Arc::downgrade(base), count, Arc::clone(&merged)));
        merged
    }
}

impl Index {
    /// Read the modules of the directories of `read`: the `.nu` files in each, and in each of
    /// its directories. Where two declare a command, or a subcommand's first word, the one in
    /// the earlier directory wins, and in one directory the one named after the subcommand
    /// (`cargo-nextest.nu` for `cargo nextest`) and then after the command
    /// (`git-completions.nu`, `git/…`).
    fn read(read: Vec<(PathBuf, Option<SystemTime>)>) -> Self {
        type Rank = (usize, bool, bool);
        let mut ranked: HashMap<(String, Option<String>), (Rank, Module)> = HashMap::new();
        let mut heads: HashMap<Module, Vec<String>> = HashMap::new();
        for (at, (dir, _)) in read.iter().enumerate() {
            for path in module_files(dir) {
                let Some(text) = read_module(&path) else {
                    continue;
                };
                let commands = commands(&text);
                let module = Module { path: path.clone() };
                let of_module = heads.entry(module.clone()).or_default();
                for (command, sub) in commands {
                    if !of_module.iter().any(|head| head == command) {
                        of_module.push(command.to_owned());
                    }
                    let rank = (
                        at,
                        !sub.is_some_and(|sub| named_after(&path, &format!("{command}-{sub}"))),
                        !named_after(&path, command),
                    );
                    let key = (command.to_owned(), sub.map(str::to_owned));
                    if ranked.get(&key).is_none_or(|(kept, _)| rank < *kept) {
                        ranked.insert(key, (rank, module.clone()));
                    }
                }
            }
        }
        let mut modules: HashMap<String, Named> = HashMap::new();
        for ((command, sub), (_, module)) in ranked {
            let named = modules.entry(command).or_default();
            match sub {
                Some(sub) => {
                    named.under.insert(sub, module);
                }
                None => named.itself = Some(module),
            }
        }
        // The subcommands of the command's own module come with it.
        for named in modules.values_mut() {
            if let Some(itself) = &named.itself {
                named.under.retain(|_, module| module != itself);
            }
        }
        Self {
            read,
            modules,
            commands: heads,
        }
    }
}

/// Where modules are looked for: `completions` in the data directory, then the directories of
/// `completions.modules`, those that start with `~` from the home directory.
fn directories(engine_state: &EngineState, config: &Config) -> Vec<PathBuf> {
    let data_home = &engine_state.config_dirs.data_home;
    (!data_home.as_os_str().is_empty())
        .then(|| data_home.join("completions"))
        .into_iter()
        .chain(config.completions.modules.iter().map(nu_path::expand_tilde))
        .filter(|dir| dir.is_absolute())
        .collect()
}

/// The directories modules are looked for in, and when each was last modified.
fn to_read(engine_state: &EngineState, config: &Config) -> Vec<(PathBuf, Option<SystemTime>)> {
    directories(engine_state, config)
        .into_iter()
        .filter_map(|dir| {
            let modified = fs::metadata(&dir).ok()?.modified().ok();
            Some((dir, modified))
        })
        .collect()
}

/// The `.nu` files of `dir` and of the directories in it, leaving out hidden ones.
fn module_files(dir: &Path) -> Vec<PathBuf> {
    let entries = |dir: &Path| -> Vec<PathBuf> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
            })
            .collect();
        entries.sort();
        entries
    };
    // A path is loaded as a raw string, which ends at `'#`.
    let is_module = |path: &PathBuf| {
        path.extension().is_some_and(|ext| ext == "nu")
            && path.to_str().is_some_and(|path| !path.contains("'#"))
    };
    entries(dir)
        .into_iter()
        .flat_map(|path| {
            if path.is_dir() {
                entries(&path).into_iter().filter(is_module).collect()
            } else if is_module(&path) && path.is_file() {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn read_module(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    (meta.len() <= MAX_MODULE)
        .then(|| fs::read_to_string(path).ok())
        .flatten()
}

/// Whether `path` is named after `command`: `command-completions.nu`, `command.nu`, or a file
/// in a directory named `command`.
fn named_after(path: &Path, command: &str) -> bool {
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    let dir = path.parent().and_then(|dir| dir.file_name()?.to_str());
    stem.is_some_and(|stem| stem.strip_suffix("-completions").unwrap_or(stem) == command)
        || dir == Some(command)
}

/// The first two words of the commands a module's text exports (`export extern`, `export def`,
/// `export alias`).
fn commands(text: &str) -> Vec<(&str, Option<&str>)> {
    text.lines().filter_map(declared).collect()
}

/// The first word of the command that `line` declares, and the second where it is a subcommand
/// (`git` and `lfs` of `export extern "git lfs pull"`), with `export extern`, `export def` or
/// `export alias`.
fn declared(line: &str) -> Option<(&str, Option<&str>)> {
    let rest = line.trim_start().strip_prefix("export")?.trim_start();
    let rest = ["extern", "def", "alias"]
        .iter()
        .find_map(|keyword| rest.strip_prefix(keyword))?;
    let mut rest = rest.strip_prefix(char::is_whitespace)?.trim_start();
    while let Some(flag) = rest.strip_prefix("--") {
        rest = flag.split_once(char::is_whitespace)?.1.trim_start();
    }
    let name = match rest.chars().next()? {
        quote @ ('"' | '\'' | '`') => rest[1..].split(quote).next()?,
        _ => rest
            .split(|c: char| c.is_whitespace() || c == '[' || c == '=')
            .next()?,
    };
    let mut words = name.split_whitespace();
    let command = words.next()?;
    let command = command.strip_prefix('^').unwrap_or(command);
    // A subcommand's word may carry its other names: `checkout` of `checkout(co)`.
    let sub = (words.next())
        .and_then(|sub| sub.split('(').next())
        .filter(|sub| is_command_word(sub));
    is_command_word(command).then_some((command, sub))
}

/// The words of each command of `line`, between brackets, `|`, `;` and new lines, and which of
/// them is being typed: the line's last word, or an empty one after it where the line ends in
/// whitespace.
fn elements(line: &str) -> Vec<(Vec<&str>, Option<usize>)> {
    let mut elements: Vec<(Vec<&str>, Option<usize>)> = line
        .split(|c: char| "|;(){}[]\n".contains(c))
        .map(|element| (element.split_whitespace().collect(), None))
        .collect();
    if let Some((words, typed)) = elements.last_mut() {
        if line.ends_with(char::is_whitespace) {
            words.push("");
        }
        *typed = words.len().checked_sub(1);
    }
    elements
}

fn is_command_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.+".contains(c))
}

#[cfg(test)]
impl OnDemand {
    /// Index `dirs` now, as [`OnDemand::begin`] would on a thread of its own.
    pub(crate) fn index_now(&self, dirs: &[&Path]) {
        self.reindex(dirs.iter().map(|dir| (dir.to_path_buf(), None)).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> Arc<EngineState> {
        let mut engine =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        engine
            .merge_delta(StateWorkingSet::new(&engine).render())
            .expect("merged");
        Arc::new(engine)
    }

    fn modules() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a directory");
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("made");
            fs::write(path, text).expect("written");
        };
        write(
            "tool-completions.nu",
            "export extern tool [--fast]\nexport extern \"tool extra\" []\n",
        );
        write("tool-extra.nu", "export extern \"tool extra\" [--more]\n");
        write(
            "gen.nu",
            "# Generated\nextern \"gen a\" [...args]\ndef helper [] {}\n",
        );
        write(
            "box/box-completions.nu",
            "def helper [] { [] }\nexport extern \"box shell\" [--root]\n  export def --wrapped boxed [...rest] {}\n",
        );
        write("broken.nu", "export extern broken [\n");
        write(
            "find/find-completions.nu",
            "export extern find [--name: string]\nexport extern ffind []\n",
        );
        write("shadow.nu", "export extern if []\n");
        write(".hidden/hidden.nu", "export extern hidden []\n");
        dir
    }

    #[test]
    fn modules_are_found_by_the_commands_they_export() {
        let dir = modules();
        let on_demand = OnDemand::default();
        on_demand.index_now(&[dir.path()]);
        let index = Arc::clone(&lock(&on_demand.index));
        let mut found: Vec<_> = index.modules.keys().map(String::as_str).collect();
        found.sort_unstable();
        assert_eq!(
            found,
            ["box", "boxed", "broken", "ffind", "find", "if", "tool"]
        );
        let box_shell = &index.modules["box"].under["shell"];
        assert!(box_shell.path.ends_with("box/box-completions.nu"));
        // `tool extra` is `tool-extra.nu`'s, named after it, and not `tool`'s own.
        let tool = &index.modules["tool"];
        assert!(
            tool.itself
                .as_ref()
                .is_some_and(|module| module.path.ends_with("tool-completions.nu"))
        );
        assert!(tool.under["extra"].path.ends_with("tool-extra.nu"));
        assert_eq!(
            elements("^tool --x | each { box shell } \"a b\" "),
            [
                (vec!["^tool", "--x"], None),
                (vec!["each"], None),
                (vec!["box", "shell"], None),
                (vec!["\"a", "b\"", ""], Some(2)),
            ]
        );
    }

    #[test]
    fn a_module_that_would_shadow_a_command_is_loaded_under_its_name_for_the_program() {
        let dir = modules();
        let base = engine();
        for line in ["^find . --name", "ffind"] {
            let on_demand = Arc::new(OnDemand::default());
            on_demand.index_now(&[dir.path()]);
            let loaded = on_demand.engine_for(&base, line, Wait::Yes);
            // `find` is still Nushell's, and the program's extern is found by its name.
            let find = loaded.find_decl(b"find", &[]).expect("find");
            assert!(!loaded.get_decl(find).is_known_external(), "{line}");
            assert!(loaded.find_decl(b"find-completions find", &[]).is_some());
            let working_set = StateWorkingSet::new(&loaded);
            assert!(!working_set.extern_family(b"find").is_empty(), "{line}");
            assert!(!working_set.extern_family(b"ffind").is_empty(), "{line}");
        }
    }

    #[test]
    fn a_module_of_subcommands_is_loaded_where_they_are_named_or_typed() {
        let dir = modules();
        let base = engine();
        let extra = |line: &str| {
            let on_demand = Arc::new(OnDemand::default());
            on_demand.index_now(&[dir.path()]);
            let loaded = on_demand.engine_for(&base, line, Wait::Yes);
            let decl = loaded.find_decl(b"tool extra", &[])?;
            Some(
                loaded
                    .get_decl(decl)
                    .signature()
                    .get_long_flag("more")
                    .is_some(),
            )
        };
        // Where `extra` is named, or is being typed where a subcommand goes, `tool-extra.nu` is
        // loaded after `tool`'s own module, and its `tool extra` is the one kept.
        for line in ["tool extra", "tool --fast ex", "tool ", "sudo tool +x e"] {
            assert_eq!(extra(line), Some(true), "{line}");
        }
        // Elsewhere only `tool`'s own module is.
        for line in ["tool", "tool build ", "tool x", "tool | ex"] {
            assert_eq!(extra(line), Some(false), "{line}");
        }
    }

    #[test]
    fn a_line_has_the_modules_it_names_loaded_and_merged_before_it_runs() {
        let dir = modules();
        let on_demand = Arc::new(OnDemand::default());
        on_demand.index_now(&[dir.path()]);
        let base = engine();

        // Nothing named, or only a command already, as `if` and `find` are: nothing to load.
        for line in ["ls", "if true {}", "[a] | find a"] {
            assert!(Arc::ptr_eq(
                &on_demand.engine_for(&base, line, Wait::Yes),
                &base
            ));
        }
        let loaded = on_demand.engine_for(&base, "tool --fast; box shell | gen a", Wait::Yes);
        for command in ["tool", "box shell", "boxed"] {
            assert!(
                loaded.find_decl(command.as_bytes(), &[]).is_some(),
                "{command}"
            );
        }
        // A script that exports nothing is not a module of completions.
        assert!(loaded.find_decl(b"gen a", &[]).is_none());
        assert!(base.find_decl(b"tool", &[]).is_none());
        // Kept for the next request, and a module that does not parse is left out.
        assert!(Arc::ptr_eq(
            &on_demand.engine_for(&base, "tool broken", Wait::Yes),
            &loaded
        ));

        let mut engine_state = EngineState::clone(&base);
        on_demand.merge_into(&mut engine_state, "tool");
        assert!(engine_state.find_decl(b"box shell", &[]).is_some());
        // What the line names and was not loaded yet is, before it runs.
        let mut engine_state = EngineState::clone(&base);
        on_demand.merge_into(&mut engine_state, "tool");
        assert!(engine_state.find_decl(b"tool", &[]).is_some());
        assert!(engine_state.find_decl(b"box shell", &[]).is_none());
        // A module that fails is reported once, and then left alone.
        on_demand.merge_into(&mut engine_state, "broken");
        assert!(
            lock(&on_demand.failed)
                .iter()
                .any(|module| module.path.ends_with("broken.nu"))
        );
    }
}
