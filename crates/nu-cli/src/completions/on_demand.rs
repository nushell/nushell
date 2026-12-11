//! Completion modules loaded on demand.
//!
//! A module of externs (`git.nu`, `git/git-completions.nu`) in one of the directories that
//! `completions.modules` names, or in `completions` in the data directory, is not parsed when
//! the shell starts. Its file is read for the commands it exports, and the module is parsed the
//! first time a line names one of them that is not a command already. While the line is edited
//! it is parsed on a thread of its own and merged into the engine states of the editor's parts:
//! the completer waits for it, and the highlighter and the status line are painted again once it
//! lands. Before the line runs it is merged into the shell's engine state, as `use <module> *`
//! would.

use super::host::lock;
use nu_parser::parse;
use nu_protocol::{
    Config,
    engine::{EngineState, StateDelta, StateWorkingSet},
    report_parse_error, report_shell_error,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

/// The largest file read for the commands it exports.
const MAX_MODULE: u64 = 4 * 1024 * 1024;
/// How long a request waits for the modules being parsed for it.
const PATIENCE: Duration = Duration::from_secs(5);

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
    /// The module of each command, by the command's first word.
    modules: HashMap<String, Module>,
}

/// A file of completions, and how it is loaded.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Module {
    path: PathBuf,
    /// A script of externs is sourced, as the completions `nu_scripts` generates are, and a
    /// module that exports its commands is used.
    sourced: bool,
}

impl Module {
    /// The line that loads it.
    fn loading(&self) -> String {
        let path = self.path.display();
        if self.sourced {
            format!("source r#'{path}'#")
        } else {
            format!("use r#'{path}'# *")
        }
    }

    /// The delta of loading it over `engine_state`, or the working set with the errors that
    /// loading it gave.
    fn parse(&self, engine_state: &EngineState) -> Result<StateDelta, ()> {
        let mut working_set = StateWorkingSet::new(engine_state);
        parse_loading(&mut working_set, self);
        if working_set.parse_errors.is_empty() {
            Ok(working_set.render())
        } else {
            Err(())
        }
    }
}

fn parse_loading(working_set: &mut StateWorkingSet, module: &Module) {
    let loading = module.loading();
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

    /// Start a prompt: read the directories again, on a thread of their own, when one of them
    /// changed, and paint the line again with `repaint` whenever a module lands. `repaint` is
    /// only made when there is a directory to load from.
    pub(crate) fn begin(
        self: &Arc<Self>,
        engine_state: &EngineState,
        config: &Config,
        repaint: impl FnOnce() -> Repaint,
    ) {
        let read: Vec<_> = directories(engine_state, config)
            .into_iter()
            .filter_map(|dir| {
                let modified = fs::metadata(&dir).ok()?.modified().ok();
                Some((dir, modified))
            })
            .collect();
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
        let mut wanted = prompt.wanted(&index, &failed, base, line);
        if wait == Wait::Yes {
            while prompt.loading {
                let (waited, timeout) = self
                    .landed
                    .wait_timeout(prompt, PATIENCE)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                prompt = waited;
                if timeout.timed_out() {
                    return prompt.merged_into(base);
                }
            }
            wanted = prompt.wanted(&index, &failed, base, line);
        }
        if !wanted.is_empty() && !prompt.loading {
            prompt.loading = true;
            drop(prompt);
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
        }
        prompt.merged_into(base)
    }

    /// Parse `wanted` over `base`, one after the other, unless the prompt moves on.
    fn load(&self, base: &Arc<EngineState>, wanted: Vec<Module>) {
        let stamp = Some(Stamp::of(base));
        for module in wanted {
            let over = {
                let mut prompt = lock(&self.prompt);
                if prompt.over != stamp {
                    break;
                }
                prompt.merged_into(base)
            };
            let parsed = module.parse(&over);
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
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        for module in Prompt::default().wanted(&index, &failed, engine_state, line) {
            let mut working_set = StateWorkingSet::new(engine_state);
            parse_loading(&mut working_set, &module);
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

    /// The modules that `line` names and that aren't loaded: those of its words that are
    /// commands of a module, and not commands of `engine_state`.
    fn wanted(
        &self,
        index: &Index,
        failed: &HashSet<Module>,
        engine_state: &EngineState,
        line: &str,
    ) -> Vec<Module> {
        let mut wanted: Vec<Module> = Vec::new();
        for word in words(line) {
            if let Some(module) = index.modules.get(word)
                && !wanted.contains(module)
                && !failed.contains(module)
                && !self.broken.contains(module)
                && !self.loaded.iter().any(|(loaded, _)| loaded == module)
                && engine_state.find_decl(word.as_bytes(), &[]).is_none()
            {
                wanted.push(module.clone());
            }
        }
        wanted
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
    /// its directories. Where two declare a command, the one in the earlier directory wins, and
    /// in one directory the one named after the command (`git-completions.nu`, `git/…`).
    fn read(read: Vec<(PathBuf, Option<SystemTime>)>) -> Self {
        let mut modules: HashMap<String, ((usize, bool), Module)> = HashMap::new();
        for (at, (dir, _)) in read.iter().enumerate() {
            for path in module_files(dir) {
                let Some(text) = read_module(&path) else {
                    continue;
                };
                let (sourced, commands) = commands(&text);
                for command in commands {
                    let rank = (at, !named_after(&path, command));
                    match modules.get(command) {
                        Some((kept, _)) if *kept <= rank => {}
                        _ => {
                            let module = Module {
                                path: path.clone(),
                                sourced,
                            };
                            modules.insert(command.to_owned(), (rank, module));
                        }
                    }
                }
            }
        }
        Self {
            read,
            modules: modules
                .into_iter()
                .map(|(command, (_, module))| (command, module))
                .collect(),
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

/// Whether a file's text is a script to source, and the first words of the commands it
/// declares: those it exports (`export extern`, `export def`, `export alias`), or, in a script
/// that exports nothing, its externs.
fn commands(text: &str) -> (bool, Vec<&str>) {
    let named = |exported| -> Vec<&str> {
        text.lines()
            .filter_map(|line| declared(line, exported))
            .collect()
    };
    let exported = named(true);
    if exported.is_empty() {
        (true, named(false))
    } else {
        (false, exported)
    }
}

/// The first word of the command that `line` declares, with `export extern`, `export def` or
/// `export alias` where `exported`, and with `extern` where not.
fn declared(line: &str, exported: bool) -> Option<&str> {
    let line = line.trim_start();
    let rest = if exported {
        let rest = line.strip_prefix("export")?.trim_start();
        ["extern", "def", "alias"]
            .iter()
            .find_map(|keyword| rest.strip_prefix(keyword))?
    } else {
        line.strip_prefix("extern")?
    };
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
    let command = name.split_whitespace().next()?;
    let command = command.strip_prefix('^').unwrap_or(command);
    is_command_word(command).then_some(command)
}

/// The words of `line` that could name a command: those of letters, digits and `-_.+`, outside
/// brackets and without a `^`, that aren't flags.
fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| c.is_whitespace() || "|;(){}[]".contains(c))
        .map(|word| word.strip_prefix('^').unwrap_or(word))
        .filter(|word| is_command_word(word))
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
        write("tool-completions.nu", "export extern tool [--fast]\n");
        write(
            "gen.nu",
            "# Generated\nextern \"gen a\" [...args]\ndef helper [] {}\n",
        );
        write(
            "box/box-completions.nu",
            "def helper [] { [] }\nexport extern \"box shell\" [--root]\n  export def --wrapped boxed [...rest] {}\n",
        );
        write("broken.nu", "export extern broken [\n");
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
        assert_eq!(found, ["box", "boxed", "broken", "gen", "if", "tool"]);
        assert!(
            index.modules["box"]
                .path
                .ends_with("box/box-completions.nu")
        );
        assert!(index.modules["gen"].sourced && !index.modules["box"].sourced);
        assert_eq!(
            words("^tool --x | each { box shell } \"a b\"").collect::<Vec<_>>(),
            ["tool", "each", "box", "shell"]
        );
    }

    #[test]
    fn a_line_has_the_modules_it_names_loaded_and_merged_before_it_runs() {
        let dir = modules();
        let on_demand = Arc::new(OnDemand::default());
        on_demand.index_now(&[dir.path()]);
        let base = engine();

        // Nothing named, or only a command already, as `if` is: nothing to load.
        for line in ["ls", "if true {}"] {
            assert!(Arc::ptr_eq(
                &on_demand.engine_for(&base, line, Wait::Yes),
                &base
            ));
        }
        let loaded = on_demand.engine_for(&base, "tool --fast; box shell | gen a", Wait::Yes);
        for command in ["tool", "box shell", "boxed", "gen a"] {
            assert!(
                loaded.find_decl(command.as_bytes(), &[]).is_some(),
                "{command}"
            );
        }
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
