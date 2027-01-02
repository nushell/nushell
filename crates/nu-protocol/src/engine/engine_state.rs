use crate::{
    BlockId, Config, DeclId, DefaultPrompts, FileId, GetSpan, Handlers, HistoryConfig, JobId,
    Module, ModuleId, OverlayId, ShellError, SignalAction, Signals, Signature, Span, SpanId, Type,
    TypeAlias, TypeAliasId, Value, VarId, VirtualPathId,
    ast::{Block, Expr, Traverse},
    debugger::{Debugger, NoopDebugger},
    engine::{
        CachedFile, Command, CompletionState, DEFAULT_OVERLAY_NAME, EnvName, EnvVars,
        FileReadWatcher, JobOutput, JobOutputWriter, OverlayFrame, PromptState, RunningJob,
        ScopeFrame, Stack, StateDelta, StateWorkingSet, TempFiles, Variable, VisibilityStack,
        description::{Doccomments, build_desc},
        merge_env_vars,
        signature_cache::SignatureCache,
    },
    eval_const::{create_history_path_value, create_nu_constant},
    report_error::ReportLog,
    shell_error::{generic::GenericError, io::IoError},
};
use fancy_regex::Regex;
use itertools::Either;
use lru::LruCache;
use nu_config::NushellConfigDirs;
use nu_path::AbsolutePathBuf;
use nu_system::ForegroundState;
use nu_utils::time::Instant;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::{IsTerminal, Write},
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::Sender,
        mpsc::channel,
    },
    time::Duration,
};

type PoisonDebuggerError<'a> = PoisonError<MutexGuard<'a, Box<dyn Debugger>>>;

#[cfg(feature = "plugin")]
use crate::{PluginRegistryFile, PluginRegistryItem, RegisteredPlugin};

use super::{Closure, CurrentJob, Jobs, Mail, Mailbox, ThreadJob};

/// Configure whether the current working directory may be updated when [`EngineState::merge_env`]
/// is called.
///
/// During testing, this is causing issues, so this may disable it.
pub static UPDATE_CWD: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Debug)]
pub enum VirtualPath {
    File(FileId),
    Dir(Vec<VirtualPathId>),
}

#[derive(Debug, Default)]
pub struct ReplState {
    pub buffer: String,
    // A byte position, as `EditCommand::MoveToPosition` is also a byte position
    pub cursor_pos: usize,
    /// Immediately accept the buffer on the next loop.
    pub accept: bool,
    pub selection: Option<(usize, usize)>,
}

#[derive(Debug)]
pub struct IsDebugging(AtomicBool);

impl IsDebugging {
    pub fn new(val: bool) -> Self {
        IsDebugging(AtomicBool::new(val))
    }
}

impl Clone for IsDebugging {
    fn clone(&self) -> Self {
        IsDebugging(AtomicBool::new(self.0.load(Ordering::Relaxed)))
    }
}

/// A file index remembered across lookups (see [`FileHint::contents`]). An `EngineState` is shared
/// between threads, and a `StateWorkingSet` must be `Sync`, so this is an atomic; a clone starts
/// from the same index.
#[derive(Default)]
pub(super) struct FileHint(AtomicUsize);

impl Clone for FileHint {
    fn clone(&self) -> Self {
        Self(AtomicUsize::new(self.0.load(Ordering::Relaxed)))
    }
}

impl FileHint {
    /// The contents of `span` in the file of `files` that contains it, if any.
    ///
    /// The parser looks up span after span in the same file, so this checks the file the last
    /// lookup found before scanning `files`, and remembers the file a scan finds. Only an empty
    /// span on a boundary between files is in more than one file, and each gives the same empty
    /// slice, so the result is always what the scan alone returns.
    pub(super) fn contents<'a>(&self, files: &'a [CachedFile], span: Span) -> Option<&'a [u8]> {
        let file = match files.get(self.0.load(Ordering::Relaxed)) {
            Some(file) if file.covered_span.contains_span(span) => file,
            _ => {
                let (index, file) = files
                    .iter()
                    .enumerate()
                    .find(|(_, file)| file.covered_span.contains_span(span))?;
                self.0.store(index, Ordering::Relaxed);
                file
            }
        };
        let start = span.start - file.covered_span.start;
        let end = span.end - file.covered_span.start;
        Some(&file.content[start..end])
    }
}

/// The core global engine state. This includes all global definitions as well as any global state that
/// will persist for the whole session.
///
/// Declarations, variables, blocks, and other forms of data are held in the global state and referenced
/// elsewhere using their IDs. These IDs are simply their index into the global state. This allows us to
/// more easily handle creating blocks, binding variables and callsites, and more, because each of these
/// will refer to the corresponding IDs rather than their definitions directly. At runtime, this means
/// less copying and smaller structures.
///
/// Many of the larger objects in this structure are stored within `Arc` to decrease the cost of
/// cloning `EngineState`. While `Arc`s are generally immutable, they can be modified using
/// `Arc::make_mut`, which automatically clones to a new allocation if there are other copies of
/// the `Arc` already in use, but will let us modify the `Arc` directly if we have the only
/// reference to it.
///
/// Note that the runtime stack is not part of this global state. Runtime stacks are handled differently,
/// but they also rely on using IDs rather than full definitions.
#[derive(Clone, derive_more::Debug)]
pub struct EngineState {
    // `files`, `virtual_paths`, `vars`, `spans` and `scope` are in `Arc`s for the same reason as
    // `blocks` below: commands that run a closure (`each`, `where`, ...) clone the engine state
    // every time they are called, so a closure that calls one runs that clone once per value.
    files: Arc<Vec<CachedFile>>,
    /// The index in `files` of the file the last span lookup found (see
    /// [`Self::try_get_file_contents`]).
    #[debug(skip)]
    last_file_hit: FileHint,
    pub(super) virtual_paths: Arc<Vec<(String, VirtualPath)>>,
    vars: Arc<Vec<Variable>>,
    #[debug("{:?}", decls.iter().map(|c| c.name()).collect::<Vec<_>>())]
    decls: Arc<Vec<Box<dyn Command + 'static>>>,
    // The Vec is wrapped in Arc so that if we don't need to modify the list, we can just clone
    // the reference and not have to clone each individual Arc inside. These lists can be
    // especially long, so it helps
    #[debug("{:?}", blocks.iter().map(|b| &b.signature.name))]
    pub(super) blocks: Arc<Vec<Arc<Block>>>,
    #[debug("{:?}", modules.iter().map(|m| String::from_utf8_lossy(&m.name)))]
    pub(super) modules: Arc<Vec<Arc<Module>>>,
    #[debug("{:?}", type_aliases.iter().map(|alias| &alias.name))]
    pub(super) type_aliases: Arc<Vec<TypeAlias>>,
    /// What completion keeps for the session: its sources' rows, and what it derives from the
    /// declarations in scope.
    pub completion: CompletionState,
    /// Where the files this state's runs read are noted, while completion watches a provider
    /// run (see [`EngineState::record_file_read`]).
    #[debug(skip)]
    file_reads: Option<FileReadWatcher>,
    pub spans: Arc<Vec<Span>>,
    doccomments: Doccomments,
    /// Use [`Arc::make_mut`] to change it.
    pub scope: Arc<ScopeFrame>,
    signals: Signals,
    pub signal_handlers: Option<Handlers>,
    pub env_vars: Arc<EnvVars>,
    /// The overlays the last merged [`Stack`] had active, when they differ from [`Self::scope`]'s.
    ///
    /// An overlay command inside a block, such as `if $x { overlay use spam }`, stays in effect on
    /// the stack, but the parser drops it when the block ends. Variables are stored under the
    /// stack's overlays, so reading them through the parser's list would miss what they hold: `cd`
    /// writes `PWD` to `spam`, and `cwd(None)` would keep finding the old value below it.
    runtime_overlays: Option<Vec<String>>,
    pub previous_env_vars: Arc<HashMap<EnvName, Value>>,
    /// Live config. Replace it with [`Self::set_config`] so [`Self::config_epoch`] stays in sync.
    pub config: Arc<Config>,
    /// Incremented when [`Self::config`] is replaced (`set_config`, `merge_env`).
    config_epoch: u64,
    /// Incremented in [`Self::merge_delta`] whenever command resolution may change
    /// (declarations, modules, declaration visibility, or active overlay stack).
    /// Variables and type-alias-only changes are intentionally excluded because
    /// [`crate::Hooks::DEFAULT_DISPLAY_OUTPUT`] has no variable or type-alias tokens of its own,
    /// and any captures or type annotations inside custom `def`/`alias` definitions are fixed at
    /// definition time (and retained on the stack by [`Self::cleanup_stack_variables`]); a future
    /// generic string-hook cache would need a separate variable-scope epoch.
    decl_scope_epoch: u64,
    /// Cached compiled block for a clean parse of the default `display_output` string hook,
    /// tagged with the [`Self::decl_scope_epoch`] at which it was parsed.
    #[debug(skip)]
    display_output_cache: Option<(u64, Arc<Block>)>,
    pub pipeline_externals_state: Arc<ForegroundState>,
    pub repl_state: Arc<Mutex<ReplState>>,
    /// Shared source of truth for the interactive prompt's rendered content. The
    /// REPL fills it each cycle from `$env.config.prompt` and friends; a
    /// background job's `commandline set-prompt` overwrites individual segments
    /// and triggers an in-place repaint. Shared with every job that clones this
    /// engine state.
    pub prompt_state: Arc<PromptState>,
    /// Text background jobs write to the terminal while the REPL waits for input. Shared with every
    /// job that clones this engine state.
    pub job_output: Arc<JobOutput>,
    /// The temporary files of `to file`. Shared with every job that clones this engine state.
    pub temp_files: Arc<TempFiles>,
    /// The default prompt closures, once `nu-cli` has evaluated them at startup.
    pub default_prompts: DefaultPrompts,
    pub table_decl_id: Option<DeclId>,
    /// Signatures of [`Self::decls`], built on first use by the parser. Clones share it, so that
    /// cloning stays cheap; a clone that appends declarations while sharing it starts over with an
    /// empty cache of its own (see [`Self::merge_delta`]).
    #[debug(skip)]
    pub(super) signature_cache: Arc<SignatureCache>,
    #[cfg(feature = "plugin")]
    pub plugin_path: Option<PathBuf>,
    #[cfg(feature = "plugin")]
    #[debug("{:?}", plugins.iter().map(|rp| rp.identity().name()).collect::<Vec<_>>())]
    plugins: Vec<Arc<dyn RegisteredPlugin>>,
    /// Resolved configuration directories and file paths.
    ///
    /// Populated once at startup by `nu_config::resolve_paths()` in `main.rs`.
    /// All downstream code (config-file loading, `$nu` constant generation,
    /// history backend, etc.) reads from this struct.
    pub config_dirs: NushellConfigDirs,

    pub history_enabled: bool,
    pub history_session_id: i64,
    /// History item ID of the command currently executing in the REPL when
    /// backed by SQLite, so `history` excludes the in-flight command itself.
    pub current_history_item_id: Option<i64>,
    /// Whether the startup-only `$env.config.history.*` options are locked from further
    /// changes (currently `path`, `max_size`, `file_format`, `isolation`).
    ///
    /// Set to `true` once the REPL has finished initializing reedline's history backend.
    /// After that point, changing any of these options would have no effect on the live
    /// history, so attempts to mutate them are rejected with an error instead of being
    /// silently ignored.
    pub history_locked_after_startup: bool,
    // Path to the file Nushell is currently evaluating, or None if we're in an interactive session.
    pub file: Option<PathBuf>,
    pub regex_cache: Arc<Mutex<LruCache<String, Regex>>>,
    pub is_interactive: bool,
    /// Whether evaluation returns to a REPL prompt, unlike commands or scripts run with `-i`.
    pub is_repl: bool,
    /// When true with [`Self::is_interactive`], REPL user-line evaluation may store `$ans`.
    ///
    /// Set only around true REPL command evaluation (`do_run_cmd`), not config/env/banner
    /// startup, so startup scripts do not overwrite interactive last-result.
    pub capture_repl_last_result: bool,
    pub is_login: bool,
    pub is_lsp: bool,
    pub is_mcp: bool,
    /// Running as the Debug Adapter Protocol server (`nu --dap`). Like
    /// `is_lsp`/`is_mcp`, this means stdout is a protocol stream, so anything
    /// that would print to it must go to stderr instead.
    pub is_dap: bool,
    /// Running while the line editor owns the terminal (completion worker, non-interactive menu
    /// source, help menu styling, syntax highlighter, or hinter), so terminal output routes
    /// through [`Self::job_output`] while held.
    editor_owned_output: bool,
    /// When startup began: the top of `main` for the `nu` binary, otherwise when this engine
    /// was created. See [`EngineState::startup_time`].
    startup_start: Instant,
    /// How long startup took, once [`EngineState::finish_startup`] has been called.
    startup_time: Option<Duration>,
    is_debugging: IsDebugging,
    pub debugger: Arc<Mutex<Box<dyn Debugger>>>,
    pub report_log: Arc<Mutex<ReportLog>>,

    pub jobs: Arc<Mutex<Jobs>>,

    // The job being executed with this engine state, or None if main thread
    pub current_job: CurrentJob,

    pub root_job_sender: Sender<Mail>,

    // When there are background jobs that are not auto_kill, interactive `exit` checks this flag:
    // - if false, it warns about those jobs and sets this flag
    // - if true, it kills all jobs and exits
    // If all jobs have auto_kill, exit kills them and exits without warning.
    //
    // This ensures that running exit twice will terminate the program correctly
    pub exit_warning_given: Arc<AtomicBool>,
}

// The max number of compiled regexes to keep around in a LRU cache, arbitrarily chosen
const REGEX_CACHE_SIZE: usize = 100; // must be nonzero, otherwise will panic

pub const NU_VARIABLE_ID: VarId = VarId::new(0);
pub const IN_VARIABLE_ID: VarId = VarId::new(1);
pub const ENV_VARIABLE_ID: VarId = VarId::new(2);
/// Interactive last-result special variable.
///
/// The user-facing name is [`LAST_RESULT_VAR_NAME`] (e.g. `$ans`). Change that constant
/// if the public name should differ; keep this ID stable.
pub const LAST_VARIABLE_ID: VarId = VarId::new(3);
/// Identifier for the last-result special variable **without** the `$` sigil.
///
/// Change this single constant to rename the binding site-wide (e.g. `"ans"` → `$ans`).
/// The name is reserved (cannot be rebound with `let` / `mut` / `const`). Not user-configurable.
///
/// With a positive `max_last_result_size`, `$ans` is `{ last, exit_code, duration, command }`.
/// With size `0`, `$ans` is `{ exit_code, duration, command }` (`last` omitted). `command` is
/// the exact last REPL source (same buffer reedline stores in history). Resolved from
/// the stack's last-result slot, not from captured locals — keep capture-discovery
/// `>` checks in sync with this being the last special var id.
pub const LAST_RESULT_VAR_NAME: &str = "ans";
// NOTE: If you add more specials after LAST_VARIABLE_ID, update capture discovery
// (`var_id > LAST_VARIABLE_ID`) and any other special-id thresholds.

// The first span is unknown span
pub const UNKNOWN_SPAN_ID: SpanId = SpanId::new(0);

impl EngineState {
    pub fn new() -> Self {
        let (send, recv) = channel::<Mail>();

        Self {
            files: Arc::new(vec![]),
            last_file_hit: FileHint::default(),
            virtual_paths: Arc::new(vec![]),
            vars: Arc::new(vec![
                Variable::new(Span::new(0, 0), Type::Any, false),
                Variable::new(Span::new(0, 0), Type::Any, false),
                Variable::new(Span::new(0, 0), Type::Any, false),
                Variable::new(Span::new(0, 0), Type::Any, false),
                Variable::new(Span::new(0, 0), Type::Any, false),
            ]),
            decls: Arc::new(vec![]),
            blocks: Arc::new(vec![]),
            modules: Arc::new(vec![Arc::new(Module::new(
                DEFAULT_OVERLAY_NAME.as_bytes().to_vec(),
            ))]),
            type_aliases: Arc::new(vec![]),
            completion: CompletionState::default(),
            file_reads: None,
            spans: Arc::new(vec![Span::unknown()]),
            doccomments: Doccomments::new(),
            // make sure we have some default overlay:
            scope: Arc::new(ScopeFrame::with_empty_overlay(
                DEFAULT_OVERLAY_NAME.as_bytes().to_vec(),
                ModuleId::new(0),
                false,
            )),
            signal_handlers: None,
            signals: Signals::empty(),
            env_vars: Arc::new(
                [(DEFAULT_OVERLAY_NAME.to_string(), HashMap::new())]
                    .into_iter()
                    .collect(),
            ),
            runtime_overlays: None,
            previous_env_vars: Arc::new(HashMap::new()),
            config: Arc::new(Config::default()),
            config_epoch: 0,
            decl_scope_epoch: 0,
            display_output_cache: None,
            pipeline_externals_state: Arc::new(ForegroundState::new()),
            repl_state: Arc::new(Mutex::new(ReplState {
                buffer: "".to_string(),
                cursor_pos: 0,
                accept: false,
                selection: None,
            })),
            prompt_state: Arc::new(PromptState::new()),
            job_output: Arc::new(JobOutput::new()),
            temp_files: Default::default(),
            default_prompts: DefaultPrompts::default(),
            table_decl_id: None,
            signature_cache: Arc::default(),
            #[cfg(feature = "plugin")]
            plugin_path: None,
            #[cfg(feature = "plugin")]
            plugins: vec![],
            config_dirs: NushellConfigDirs::empty(),
            history_enabled: true,
            history_session_id: 0,
            current_history_item_id: None,
            history_locked_after_startup: false,
            file: None,
            regex_cache: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(REGEX_CACHE_SIZE).expect("tried to create cache of size zero"),
            ))),
            is_interactive: false,
            is_repl: false,
            capture_repl_last_result: false,
            is_login: false,
            is_lsp: false,
            is_mcp: false,
            is_dap: false,
            editor_owned_output: false,
            startup_start: Instant::now(),
            startup_time: None,
            is_debugging: IsDebugging::new(false),
            debugger: Arc::new(Mutex::new(Box::new(NoopDebugger))),
            report_log: Arc::default(),
            jobs: Arc::new(Mutex::new(Jobs::default())),
            current_job: CurrentJob {
                id: JobId::new(0),
                root: JobId::new(0),
                background_thread_job: None,
                mailbox: Arc::new(Mutex::new(Mailbox::new(recv))),
            },
            root_job_sender: send,
            exit_warning_given: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn signals(&self) -> &Signals {
        &self.signals
    }

    /// Return a compiled regex, reusing the process-wide LRU cache when possible.
    ///
    /// On lock contention (or a poisoned mutex), compiles without touching the cache.
    pub fn get_cached_regex(&self, pattern: &str) -> Result<Regex, fancy_regex::Error> {
        match self.regex_cache.try_lock() {
            Ok(mut cache) => cache
                .try_get_or_insert_ref(pattern, || Regex::new(pattern))
                .cloned(),
            Err(_) => Regex::new(pattern),
        }
    }

    /// Compile `pattern` via [`Self::get_cached_regex`], mapping failures to
    /// [`ShellError::InvalidValue`] at `span`.
    pub fn compile_regex(&self, pattern: &str, span: Span) -> Result<Regex, ShellError> {
        self.get_cached_regex(pattern)
            .map_err(|err| invalid_regex_value(pattern, err, span))
    }

    pub fn reset_signals(&mut self) {
        self.signals.reset();
        if let Some(ref handlers) = self.signal_handlers {
            handlers.run(SignalAction::Reset);
        }
    }

    pub fn set_signals(&mut self, signals: Signals) {
        self.signals = signals;
    }

    /// Tell `watcher` every file that runs on this state read, as [`Self::record_file_read`]
    /// is told.
    pub fn watch_file_reads(&mut self, watcher: FileReadWatcher) {
        self.file_reads = Some(watcher);
    }

    /// Note that `path` was read, by a command that reads files (`open`, `ls`, `glob`), for
    /// whoever watches what this state's runs read: completion stamps them, and offers a
    /// provider's rows again when one changes.
    pub fn record_file_read(&self, path: &std::path::Path) {
        if let Some(watcher) = &self.file_reads {
            watcher(path, false);
        }
    }

    /// Note that the whole tree below the directory `path` was read (`glob **/*`), as
    /// [`Self::record_file_read`] notes a file or a directory's entries.
    pub fn record_tree_read(&self, path: &std::path::Path) {
        if let Some(watcher) = &self.file_reads {
            watcher(path, true);
        }
    }

    /// Whether anyone watches what this state's runs read, so commands need not work out what
    /// they read when nobody does.
    pub fn is_watching_file_reads(&self) -> bool {
        self.file_reads.is_some()
    }

    /// Merges a `StateDelta` onto the current state. These deltas come from a system, like the parser, that
    /// creates a new set of definitions and visible symbols in the current scope. We make this transactional
    /// as there are times when we want to run the parser and immediately throw away the results (namely:
    /// syntax highlighting and completions).
    ///
    /// When we want to preserve what the parser has created, we can take its output (the `StateDelta`) and
    /// use this function to merge it into the global state.
    pub fn merge_delta(&mut self, mut delta: StateDelta) -> Result<(), ShellError> {
        // Take the mutable reference and extend the permanent state from the working set,
        // avoiding potentially cloning the Arcs if we aren't adding anything
        if !delta.files.is_empty() {
            Arc::make_mut(&mut self.files).extend(delta.files);
        }
        if !delta.virtual_paths.is_empty() {
            Arc::make_mut(&mut self.virtual_paths).extend(delta.virtual_paths);
        }
        if !delta.vars.is_empty() {
            Arc::make_mut(&mut self.vars).extend(delta.vars);
        }
        if !delta.spans.is_empty() {
            Arc::make_mut(&mut self.spans).extend(delta.spans);
        }
        self.doccomments.merge_with(delta.doccomments);

        let mut command_scope_changed = !delta.decls.is_empty() || !delta.modules.is_empty();

        if !delta.decls.is_empty() {
            // Clones that share the signature cache must agree on every declaration it holds, so
            // an engine that adds declarations the other clones don't have stops sharing it. It
            // starts over with an empty cache rather than a copy. Copying would clone every
            // signature and remembered output type, while later parses rebuild only the entries
            // they use.
            Arc::make_mut(&mut self.decls).extend(delta.decls);
            match Arc::get_mut(&mut self.signature_cache) {
                Some(cache) => cache.effective.resize_with(self.decls.len(), OnceLock::new),
                None => self.signature_cache = Arc::new(SignatureCache::new(self.decls.len())),
            }
        }
        if !delta.blocks.is_empty() {
            Arc::make_mut(&mut self.blocks).extend(delta.blocks);
        }
        if !delta.modules.is_empty() {
            Arc::make_mut(&mut self.modules).extend(delta.modules);
        }
        if !delta.type_aliases.is_empty() {
            Arc::make_mut(&mut self.type_aliases).extend(delta.type_aliases);
        }

        let first = delta.scope.remove(0);
        command_scope_changed |= !first.hidden_modules.is_empty();
        let scope = Arc::make_mut(&mut self.scope);

        for (delta_name, delta_overlay) in first.clone().overlays {
            command_scope_changed |= !delta_overlay.decls.is_empty()
                || !delta_overlay.modules.is_empty()
                || !delta_overlay.visibility.is_decl_empty();

            if let Some((_, existing_overlay)) = scope
                .overlays
                .iter_mut()
                .find(|(name, _)| name == &delta_name)
            {
                // Updating existing overlay
                for item in delta_overlay.decls.into_iter() {
                    existing_overlay.decls.insert(item.0, item.1);
                }
                existing_overlay.merge_extern_families(delta_overlay.extern_families);
                for item in delta_overlay.vars.into_iter() {
                    existing_overlay.insert_variable(item.0, item.1);
                }
                // The loop above only sees each name's last binding. A binding the same source
                // shadowed (the first `$x` in `let x = 1; let x = 2`) was recorded in the delta,
                // so carry it over, or `cleanup_stack_variables` never frees its value.
                existing_overlay
                    .shadowed_vars
                    .extend(delta_overlay.shadowed_vars);
                for item in delta_overlay.modules.into_iter() {
                    existing_overlay.modules.insert(item.0, item.1);
                }
                existing_overlay
                    .type_aliases
                    .extend(delta_overlay.type_aliases);

                existing_overlay
                    .visibility
                    .merge_with(delta_overlay.visibility);
            } else {
                // New overlay was added to the delta
                scope.overlays.push((delta_name, delta_overlay));
            }
        }

        // A variable that `unlet` hid at the top level is gone for later source too, from
        // whichever overlay binds it. This comes after the merge above, which records the
        // variables that the delta's own bindings shadow.
        for var_id in &first.hidden_vars {
            for (_, overlay) in &mut scope.overlays {
                overlay.vars.retain(|_, bound| *bound != *var_id);
            }
        }

        // The same goes for a module that a reload dropped.
        for module_id in &first.hidden_modules {
            for (_, overlay) in &mut scope.overlays {
                overlay.modules.retain(|_, bound| *bound != *module_id);
            }
        }

        // Overlays the delta added are in `scope` now, so their ids can be looked up
        let mut activated_ids = Self::translate_overlay_ids(scope, &first);

        let mut removed_ids = vec![];

        for name in &first.removed_overlays {
            if let Some(overlay_id) = scope.find_overlay(name) {
                removed_ids.push(overlay_id);
            }
        }

        // `scope.active_overlays` holds distinct OverlayIds. When nothing is removed and
        // `active_overlays` already ends with `activated_ids` (the common case for
        // `StateDelta::new`, which carries only the current top overlay), `retain` + `append`
        // leaves the active overlay order identical.
        command_scope_changed |=
            !removed_ids.is_empty() || !scope.active_overlays.ends_with(&activated_ids);

        // Remove overlays removed in delta
        scope.active_overlays.retain(|id| !removed_ids.contains(id));

        // Move overlays activated in the delta to be first
        scope
            .active_overlays
            .retain(|id| !activated_ids.contains(id));
        scope.active_overlays.append(&mut activated_ids);

        if command_scope_changed {
            self.decl_scope_epoch = self.decl_scope_epoch.wrapping_add(1);
            self.display_output_cache = None;
        }

        #[cfg(feature = "plugin")]
        if !delta.plugins.is_empty() {
            for plugin in std::mem::take(&mut delta.plugins) {
                // Connect plugins to the signal handlers
                if let Some(handlers) = &self.signal_handlers {
                    plugin.clone().configure_signal_handler(handlers)?;
                }

                // Replace plugins that overlap in identity.
                if let Some(existing) = self
                    .plugins
                    .iter_mut()
                    .find(|p| p.identity().name() == plugin.identity().name())
                {
                    // Stop the existing plugin, so that the new plugin definitely takes over
                    existing.stop()?;
                    *existing = plugin;
                } else {
                    self.plugins.push(plugin);
                }
            }
        }

        #[cfg(feature = "plugin")]
        if !delta.plugin_registry_items.is_empty() {
            // Update the plugin file with the new signatures.
            if self.plugin_path.is_some() {
                self.update_plugin_file(std::mem::take(&mut delta.plugin_registry_items))?;
            }
        }

        Ok(())
    }

    /// Remove the variables that `unlet` deleted at runtime (`stack.deletions`) from the active
    /// overlay, so later source no longer sees them, and clear the list. `unlet` on a constant
    /// already took effect while parsing, for the block it's in (see `parse_pipeline_element`), so
    /// a constant unlet in a nested block stays for later source.
    pub fn merge_deletions(&mut self, stack: &mut Stack) {
        for var_id in stack.deletions.drain(..) {
            if self.get_constant(var_id).is_some() {
                continue;
            }
            let scope = Arc::make_mut(&mut self.scope);
            if let Some(active_id) = scope.active_overlays.last()
                && let Some((_, overlay)) = scope.overlays.get_mut(active_id.get())
            {
                overlay.vars.retain(|_, v| *v != var_id);
            }
        }
    }

    /// Merge the environment from the runtime Stack into the engine state
    pub fn merge_env(&mut self, stack: &mut Stack) -> Result<(), ShellError> {
        for mut scope in stack.env_vars.drain(..) {
            for (overlay_name, mut env) in Arc::make_mut(&mut scope).drain() {
                if let Some(env_vars) = Arc::make_mut(&mut self.env_vars).get_mut(&overlay_name) {
                    // Updating existing overlay
                    env_vars.extend(env.drain());
                } else {
                    // Pushing a new overlay
                    Arc::make_mut(&mut self.env_vars).insert(overlay_name, env);
                }
            }
        }

        let same_overlays = stack
            .active_overlays
            .iter()
            .map(String::as_bytes)
            .eq(self.active_overlay_names(&[]));
        self.runtime_overlays = (!same_overlays).then(|| stack.active_overlays.clone());

        if UPDATE_CWD.load(Ordering::Relaxed) {
            let cwd = self.cwd(Some(stack))?;
            std::env::set_current_dir(cwd)
                .map_err(|err| IoError::new_internal(err, "Could not set current dir"))?;
        }

        if let Some(config) = stack.config.take() {
            // If config was updated in the stack, replace it.
            self.replace_config(config);

            // Make plugin GC config changes take effect immediately.
            #[cfg(feature = "plugin")]
            self.update_plugin_gc_configs(&self.config.plugin_gc);
        }

        Ok(())
    }

    /// Clean up unused variables from a Stack to prevent memory leaks.
    ///
    /// This removes the values of variables recorded as shadowed since the last cleanup, unless
    /// some overlay still binds the variable by name, or an alias or custom command still
    /// references it.
    pub fn cleanup_stack_variables(&mut self, stack: &mut Stack) {
        // Only take the scope for writing when there is something to drain.
        if self
            .scope
            .overlays
            .iter()
            .all(|(_, frame)| frame.shadowed_vars.is_empty())
        {
            return;
        }

        let mut shadowed_vars = HashSet::new();
        for (_, frame) in Arc::make_mut(&mut self.scope).overlays.iter_mut() {
            shadowed_vars.extend(frame.shadowed_vars.drain(..));
        }

        // A shadowed variable can be bound by name again, as when `source` of a file it already
        // read binds that file's names to the same variables. Check every overlay, since a hidden
        // one can be brought back.
        for (_, frame) in &self.scope.overlays {
            for var_id in frame.vars.values() {
                shadowed_vars.remove(var_id);
            }
        }

        // When none of the shadowed variables has a value on the stack, there is nothing to
        // remove, so skip the scan of every declaration below.
        if !stack
            .vars
            .iter()
            .any(|(var_id, _)| shadowed_vars.contains(var_id))
        {
            return;
        }

        // Collect VarIds still referenced by alias definitions and custom command bodies so we
        // don't remove them. Both read these variables from the caller's stack when invoked (a
        // `def` body through its captures), so removing one would cause a
        // VariableNotFoundAtRuntime error after the variable has been re-bound.
        let working_set = StateWorkingSet::new(self);
        let mut referenced_var_ids = Vec::new();
        for decl in self.decls.iter() {
            if let Some(alias) = decl.as_alias() {
                // Walks into subexpressions and blocks too, as in `alias foo = echo ($x + 1)`.
                // Shorthand values (`alias f = FOO=$x cmd`) are read when the alias runs.
                let env_values = alias.env_vars.iter().map(|(_, value)| value);
                for expr in std::iter::once(&alias.wrapped_call).chain(env_values) {
                    expr.flat_map(
                        &working_set,
                        &|expr| match expr.expr {
                            Expr::Var(var_id) => vec![var_id],
                            _ => vec![],
                        },
                        &mut referenced_var_ids,
                    );
                }
            } else if let Some(block_id) = decl.block_id() {
                let captures = &self.get_block(block_id).captures;
                referenced_var_ids.extend(captures.iter().map(|(var_id, _)| *var_id));
            }
        }
        for var_id in &referenced_var_ids {
            shadowed_vars.remove(var_id);
        }

        stack
            .vars
            .retain(|(var_id, _)| !shadowed_vars.contains(var_id));
    }

    pub fn active_overlay_ids<'a, 'b>(
        &'b self,
        removed_overlays: &'a [Vec<u8>],
    ) -> impl DoubleEndedIterator<Item = &'b OverlayId> + 'a
    where
        'b: 'a,
    {
        self.scope.active_overlays.iter().filter(|id| {
            !removed_overlays
                .iter()
                .any(|name| name == self.get_overlay_name(**id))
        })
    }

    pub fn active_overlays<'a, 'b>(
        &'b self,
        removed_overlays: &'a [Vec<u8>],
    ) -> impl DoubleEndedIterator<Item = &'b OverlayFrame> + 'a
    where
        'b: 'a,
    {
        self.active_overlay_ids(removed_overlays)
            .map(|id| self.get_overlay(*id))
    }

    pub fn active_overlay_names<'a, 'b>(
        &'b self,
        removed_overlays: &'a [Vec<u8>],
    ) -> impl DoubleEndedIterator<Item = &'b [u8]> + 'a
    where
        'b: 'a,
    {
        self.active_overlay_ids(removed_overlays)
            .map(|id| self.get_overlay_name(*id))
    }

    /// Translate overlay IDs from other to IDs in self
    /// The ids in `scope` of the overlays active in `other`, matched by name.
    fn translate_overlay_ids(scope: &ScopeFrame, other: &ScopeFrame) -> Vec<OverlayId> {
        let other_names = other.active_overlays.iter().map(|other_id| {
            &other
                .overlays
                .get(other_id.get())
                .expect("internal error: missing overlay")
                .0
        });

        other_names
            .map(|other_name| {
                scope
                    .find_overlay(other_name)
                    .expect("internal error: missing overlay")
            })
            .collect()
    }

    pub fn last_overlay_name(&self, removed_overlays: &[Vec<u8>]) -> &[u8] {
        self.active_overlay_names(removed_overlays)
            .last()
            .expect("internal error: no active overlays")
    }

    pub fn last_overlay(&self, removed_overlays: &[Vec<u8>]) -> &OverlayFrame {
        self.active_overlay_ids(removed_overlays)
            .last()
            .map(|id| self.get_overlay(*id))
            .expect("internal error: no active overlays")
    }

    pub fn get_overlay_name(&self, overlay_id: OverlayId) -> &[u8] {
        &self
            .scope
            .overlays
            .get(overlay_id.get())
            .expect("internal error: missing overlay")
            .0
    }

    pub fn get_overlay(&self, overlay_id: OverlayId) -> &OverlayFrame {
        &self
            .scope
            .overlays
            .get(overlay_id.get())
            .expect("internal error: missing overlay")
            .1
    }

    /// Flatten the env vars of the active overlays, with each variable in it once (see
    /// `merge_env_vars`)
    pub fn render_env_vars(&self) -> HashMap<&str, &Value> {
        let overlays = self
            .env_overlay_names()
            .filter_map(|overlay_name| self.env_vars.get(overlay_name.as_ref()));
        merge_env_vars(overlays.flatten()).collect()
    }

    /// The overlays to read environment variables through, lowest priority first.
    pub(crate) fn env_overlay_names(&self) -> impl DoubleEndedIterator<Item = Cow<'_, str>> {
        match &self.runtime_overlays {
            Some(overlays) => Either::Left(overlays.iter().map(|name| Cow::from(name.as_str()))),
            None => Either::Right(self.active_overlay_names(&[]).map(String::from_utf8_lossy)),
        }
    }

    /// Forget the overlays [`Self::merge_env`] recorded, going back to the parser's list.
    ///
    /// For hosts that run the startup files on one [`Stack`], then discard it and evaluate on new
    /// ones. A new stack only has the parser's overlays, and [`Self::add_env_var`] writes through
    /// them too, so reading through the discarded stack's list would miss both.
    pub fn clear_runtime_overlays(&mut self) {
        self.runtime_overlays = None;
    }

    pub fn add_env_var(&mut self, name: String, val: Value) {
        let overlay_name = String::from_utf8_lossy(self.last_overlay_name(&[])).to_string();

        if let Some(env_vars) = Arc::make_mut(&mut self.env_vars).get_mut(&overlay_name) {
            env_vars.insert(EnvName::from(name), val);
        } else {
            Arc::make_mut(&mut self.env_vars).insert(
                overlay_name,
                [(EnvName::from(name), val)].into_iter().collect(),
            );
        }
    }

    pub fn get_env_var(&self, name: &str) -> Option<&Value> {
        let name = EnvName::from(name);

        self.env_overlay_names()
            .rev()
            .find_map(|overlay_name| self.env_vars.get(overlay_name.as_ref())?.get(&name))
    }

    #[cfg(feature = "plugin")]
    pub fn plugins(&self) -> &[Arc<dyn RegisteredPlugin>] {
        &self.plugins
    }

    #[cfg(feature = "plugin")]
    fn update_plugin_file(&self, updated_items: Vec<PluginRegistryItem>) -> Result<(), ShellError> {
        // Updating the signatures plugin file with the added signatures
        use std::fs::File;

        let plugin_path = self.plugin_path.as_ref().ok_or_else(|| {
            ShellError::Generic(
                GenericError::new_internal("Plugin file path not set", "")
                    .with_help("you may be running nu with --no-config-file"),
            )
        })?;

        // Read the current contents of the plugin file if it exists
        let mut contents = match File::open(plugin_path.as_path()) {
            Ok(mut plugin_file) => PluginRegistryFile::read_from(&mut plugin_file, None),
            Err(err) => {
                if err.kind() == std::io::ErrorKind::NotFound {
                    Ok(PluginRegistryFile::default())
                } else {
                    Err(ShellError::Io(IoError::new_internal_with_path(
                        err,
                        "Failed to open plugin file",
                        PathBuf::from(plugin_path),
                    )))
                }
            }
        }?;

        // Update the given signatures
        for item in updated_items {
            contents.upsert_plugin(item);
        }

        // Write it to the same path
        let plugin_file = File::create(plugin_path.as_path()).map_err(|err| {
            IoError::new_internal_with_path(
                err,
                "Failed to write plugin file",
                PathBuf::from(plugin_path),
            )
        })?;

        contents.write_to(plugin_file, None)
    }

    /// Update plugins with new garbage collection config
    #[cfg(feature = "plugin")]
    fn update_plugin_gc_configs(&self, plugin_gc: &crate::PluginGcConfigs) {
        for plugin in &self.plugins {
            plugin.set_gc_config(plugin_gc.get(plugin.identity().name()));
        }
    }

    pub fn num_files(&self) -> usize {
        self.files.len()
    }

    pub fn num_virtual_paths(&self) -> usize {
        self.virtual_paths.len()
    }

    pub fn num_vars(&self) -> usize {
        self.vars.len()
    }

    pub fn num_decls(&self) -> usize {
        self.decls.len()
    }

    pub fn num_blocks(&self) -> usize {
        self.blocks.len()
    }

    pub fn num_modules(&self) -> usize {
        self.modules.len()
    }

    pub fn num_spans(&self) -> usize {
        self.spans.len()
    }
    pub fn print_vars(&self) {
        for var in self.vars.iter().enumerate() {
            println!("var{}: {:?}", var.0, var.1);
        }
    }

    pub fn print_decls(&self) {
        for decl in self.decls.iter().enumerate() {
            println!("decl{}: {:?}", decl.0, decl.1.signature());
        }
    }

    pub fn print_blocks(&self) {
        for block in self.blocks.iter().enumerate() {
            println!("block{}: {:?}", block.0, block.1);
        }
    }

    pub fn print_contents(&self) {
        for cached_file in self.files.iter() {
            let string = String::from_utf8_lossy(&cached_file.content);
            println!("{string}");
        }
    }

    /// Find the [`DeclId`](crate::DeclId) corresponding to a declaration with `name`.
    ///
    /// Searches within active overlays, and filtering out overlays in `removed_overlays`.
    pub fn find_decl(&self, name: &[u8], removed_overlays: &[Vec<u8>]) -> Option<DeclId> {
        let mut visibility = VisibilityStack::default();

        for overlay_frame in self.active_overlays(removed_overlays).rev() {
            visibility.push(&overlay_frame.visibility);

            if let Some(decl_id) = overlay_frame.get_decl(name)
                && visibility.is_decl_id_visible(&decl_id)
            {
                return Some(decl_id);
            }
        }

        None
    }

    /// Find the name of the declaration corresponding to `decl_id`.
    ///
    /// Searches within active overlays, and filtering out overlays in `removed_overlays`.
    pub fn find_decl_name(&self, decl_id: DeclId, removed_overlays: &[Vec<u8>]) -> Option<&[u8]> {
        let mut visibility = VisibilityStack::default();

        for overlay_frame in self.active_overlays(removed_overlays).rev() {
            visibility.push(&overlay_frame.visibility);

            if visibility.is_decl_id_visible(&decl_id) {
                for (name, id) in overlay_frame.decls.iter() {
                    if id == &decl_id {
                        return Some(name);
                    }
                }
            }
        }

        None
    }

    /// Find the [`OverlayId`](crate::OverlayId) corresponding to `name`.
    ///
    /// Searches all overlays, not just active overlays. To search only in active overlays, use [`find_active_overlay`](EngineState::find_active_overlay)
    pub fn find_overlay(&self, name: &[u8]) -> Option<OverlayId> {
        self.scope.find_overlay(name)
    }

    /// Find the [`OverlayId`](crate::OverlayId) of the active overlay corresponding to `name`.
    ///
    /// Searches only active overlays. To search in all overlays, use [`find_overlay`](EngineState::find_active_overlay)
    pub fn find_active_overlay(&self, name: &[u8]) -> Option<OverlayId> {
        self.scope.find_active_overlay(name)
    }

    /// Find the [`ModuleId`](crate::ModuleId) corresponding to `name`.
    ///
    /// Searches within active overlays, and filtering out overlays in `removed_overlays`.
    pub fn find_module(&self, name: &[u8], removed_overlays: &[Vec<u8>]) -> Option<ModuleId> {
        for overlay_frame in self.active_overlays(removed_overlays).rev() {
            if let Some(module_id) = overlay_frame.modules.get(name) {
                return Some(*module_id);
            }
        }

        None
    }

    /// Find the [`TypeAliasId`] corresponding to `name`.
    ///
    /// Searches within active overlays, and filtering out overlays in `removed_overlays`.
    pub fn find_type_alias(
        &self,
        name: &[u8],
        removed_overlays: &[Vec<u8>],
    ) -> Option<TypeAliasId> {
        let mut visibility = VisibilityStack::default();

        for overlay_frame in self.active_overlays(removed_overlays).rev() {
            visibility.push(&overlay_frame.visibility);

            if let Some(type_alias_id) = overlay_frame.type_aliases.get(name)
                && visibility.is_type_alias_id_visible(type_alias_id)
            {
                return Some(*type_alias_id);
            }
        }

        None
    }

    pub fn get_module_comments(&self, module_id: ModuleId) -> Option<&[Span]> {
        self.doccomments.get_module_comments(module_id)
    }

    #[cfg(feature = "plugin")]
    pub fn plugin_decls(&self) -> impl Iterator<Item = &Box<dyn Command + 'static>> {
        let mut unique_plugin_decls = HashMap::new();

        // Make sure there are no duplicate decls: Newer one overwrites the older one
        for decl in self.decls.iter().filter(|d| d.is_plugin()) {
            unique_plugin_decls.insert(decl.name(), decl);
        }

        let mut plugin_decls: Vec<(&str, &Box<dyn Command>)> =
            unique_plugin_decls.into_iter().collect();

        // Sort the plugins by name so we don't end up with a random plugin file each time
        plugin_decls.sort_by(|a, b| a.0.cmp(b.0));
        plugin_decls.into_iter().map(|(_, decl)| decl)
    }

    pub fn which_module_has_decl(
        &self,
        decl_name: &[u8],
        removed_overlays: &[Vec<u8>],
    ) -> Option<&[u8]> {
        for overlay_frame in self.active_overlays(removed_overlays).rev() {
            for (module_name, module_id) in overlay_frame.modules.iter() {
                let module = self.get_module(*module_id);
                if module.has_decl(decl_name) {
                    return Some(module_name);
                }
            }
        }

        None
    }

    /// Apply a function to all commands. The function accepts a command name and its DeclId
    pub fn traverse_commands(&self, mut f: impl FnMut(&[u8], DeclId)) {
        for overlay_frame in self.active_overlays(&[]).rev() {
            for (name, decl_id) in &overlay_frame.decls {
                if overlay_frame.visibility.is_decl_id_visible(decl_id) {
                    f(name, *decl_id);
                }
            }
        }
    }

    pub fn get_span_contents(&self, span: Span) -> &[u8] {
        self.try_get_file_contents(span).unwrap_or(&[0u8; 0])
    }

    pub fn try_get_file_contents(&self, span: Span) -> Option<&[u8]> {
        self.last_file_hit.contents(&self.files, span)
    }

    /// If the span's content starts with the given prefix, return two subspans
    /// corresponding to this prefix, and the rest of the content.
    pub fn span_match_prefix(&self, span: Span, prefix: &[u8]) -> Option<(Span, Span)> {
        let contents = self.get_span_contents(span);

        if contents.starts_with(prefix) {
            span.split_at(prefix.len())
        } else {
            None
        }
    }

    /// If the span's content ends with the given postfix, return two subspans
    /// corresponding to the rest of the content, and this postfix.
    pub fn span_match_postfix(&self, span: Span, prefix: &[u8]) -> Option<(Span, Span)> {
        let contents = self.get_span_contents(span);

        if contents.ends_with(prefix) {
            span.split_at(span.len() - prefix.len())
        } else {
            None
        }
    }

    /// Get the global config from the engine state.
    ///
    /// Use [`Stack::get_config()`] instead whenever the `Stack` is available, as it takes into
    /// account local changes to `$env.config`.
    pub fn get_config(&self) -> &Arc<Config> {
        &self.config
    }

    /// Identity of the current config object. Changes when `$env.config` is rewritten.
    pub fn config_epoch(&self) -> u64 {
        self.config_epoch
    }

    /// Monotonic epoch incremented in [`Self::merge_delta`] whenever command resolution
    /// (declarations, modules, declaration visibility, or active overlay stack) may change.
    pub fn decl_scope_epoch(&self) -> u64 {
        self.decl_scope_epoch
    }

    /// Cached compiled block for the default `display_output` hook, if a clean parse was cached
    /// at the current [`Self::decl_scope_epoch`].
    pub fn display_output_cache(&self) -> Option<&Arc<Block>> {
        self.display_output_cache
            .as_ref()
            .and_then(|(epoch, block)| (*epoch == self.decl_scope_epoch).then_some(block))
    }

    /// Stores a compiled default `display_output` hook block tagged with the
    /// current [`Self::decl_scope_epoch`].
    pub fn set_display_output_cache(&mut self, block: Arc<Block>) {
        self.display_output_cache = Some((self.decl_scope_epoch, block));
    }

    fn replace_config(&mut self, conf: Arc<Config>) {
        let history_path_changed = self.config.history.path != conf.history.path
            || self.config.history.file_format != conf.history.file_format;
        self.config_epoch = self.config_epoch.wrapping_add(1);
        self.config = conf;

        if history_path_changed {
            self.generate_nu_constant();
        }
    }

    pub fn set_config(&mut self, conf: impl Into<Arc<Config>>) {
        let conf = conf.into();

        #[cfg(feature = "plugin")]
        if conf.plugin_gc != self.config.plugin_gc {
            // Make plugin GC config changes take effect immediately.
            self.update_plugin_gc_configs(&conf.plugin_gc);
        }

        self.replace_config(conf);
    }

    /// Fetch the configuration for a plugin
    ///
    /// The `plugin` must match the registered name of a plugin.  For `plugin add
    /// nu_plugin_example` the plugin name to use will be `"example"`
    pub fn get_plugin_config(&self, plugin: &str) -> Option<&Value> {
        self.config.plugins.get(plugin)
    }

    /// Returns the configuration settings for command history or `None` if history is disabled
    pub fn history_config(&self) -> Option<HistoryConfig> {
        self.history_enabled.then(|| self.config.history.clone())
    }

    /// Resolve the history file path using the already-resolved config dirs.
    ///
    /// Returns `None` when history is disabled or the history path is set to
    /// [`HistoryPath::Disabled`](crate::HistoryPath::Disabled).
    pub fn history_path(&self) -> Option<std::path::PathBuf> {
        self.history_config()?
            .file_path(&self.config_dirs.history_dir)
    }

    pub fn get_var(&self, var_id: VarId) -> &Variable {
        self.vars
            .get(var_id.get())
            .expect("internal error: missing variable")
    }

    pub fn get_constant(&self, var_id: VarId) -> Option<&Value> {
        let var = self.get_var(var_id);
        var.const_val.as_ref()
    }

    /// Get `$nu`, reflecting any unmerged `$env.config.history` changes on `stack`.
    ///
    /// While a config file (such as `config.nu`) or block is still executing (before
    /// [`Self::merge_env`]), changes to `$env.config.history.file_format` or
    /// `$env.config.history.path` live in `stack.config` while `self.config` and the
    /// cached `$nu` constant still hold the previous values.
    pub fn get_nu_constant(&self, stack: &Stack) -> Option<Value> {
        let mut nu = self.get_constant(NU_VARIABLE_ID)?.clone();
        if let Some(stack_config) = &stack.config
            && (stack_config.history.path != self.config.history.path
                || stack_config.history.file_format != self.config.history.file_format)
            && let Value::Record { val, internal_span } = &mut nu
        {
            let history_path =
                create_history_path_value(self, Some(stack), &stack_config.history, *internal_span);
            val.to_mut().insert("history-path", history_path);
        }
        Some(nu)
    }

    pub fn generate_nu_constant(&mut self) {
        let nu_const = create_nu_constant(self, Span::unknown());
        Arc::make_mut(&mut self.vars)[NU_VARIABLE_ID.get()].const_val = Some(nu_const);
    }

    pub fn get_decl(&self, decl_id: DeclId) -> &dyn Command {
        self.decls
            .get(decl_id.get())
            .expect("internal error: missing declaration")
            .as_ref()
    }

    /// Get all commands within scope, sorted by the commands' names
    pub fn get_decls_sorted(&self, include_hidden: bool) -> Vec<(Vec<u8>, DeclId)> {
        let mut decls_map = HashMap::new();

        for overlay_frame in self.active_overlays(&[]) {
            let new_decls = if include_hidden {
                overlay_frame.decls.clone()
            } else {
                overlay_frame
                    .decls
                    .clone()
                    .into_iter()
                    .filter(|(_, id)| overlay_frame.visibility.is_decl_id_visible(id))
                    .collect()
            };

            decls_map.extend(new_decls);
        }

        let mut decls: Vec<(Vec<u8>, DeclId)> = decls_map.into_iter().collect();

        decls.sort_by(|a, b| a.0.cmp(&b.0));
        decls
    }

    pub fn get_signature(&self, decl: &dyn Command) -> Signature {
        if let Some(block_id) = decl.block_id() {
            *self.blocks[block_id.get()].signature.clone()
        } else {
            decl.signature()
        }
    }

    /// Shared version of [`EngineState::get_signature`] for the declaration `decl_id`.
    ///
    /// The signature is built the first time it is asked for and then shared from the signature
    /// cache (see `SignatureCache`), so a command called once per value doesn't rebuild its
    /// signature on every call.
    pub fn get_signature_shared(&self, decl_id: DeclId) -> Arc<Signature> {
        match self.cached_signature(decl_id) {
            Some(signature) => Arc::clone(signature),
            None => Arc::new(self.get_signature(self.get_decl(decl_id))),
        }
    }

    /// [`EngineState::get_signature`] for the declaration `decl_id`, borrowed from the signature
    /// cache like [`EngineState::get_signature_shared`] shares it. Borrowing doesn't touch the
    /// `Arc`'s reference count, which every thread calling the same command at once (`par-each`)
    /// would otherwise update.
    pub fn get_signature_cached(&self, decl_id: DeclId) -> Cow<'_, Signature> {
        match self.cached_signature(decl_id) {
            Some(signature) => Cow::Borrowed(signature),
            None => Cow::Owned(self.get_signature(self.get_decl(decl_id))),
        }
    }

    /// The signature cache's entry for `decl_id`, built the first time it's asked for. Every
    /// declaration has an entry (see [`EngineState::merge_delta`]); `None` would mean one is
    /// missing, and the callers build the signature instead.
    fn cached_signature(&self, decl_id: DeclId) -> Option<&Arc<Signature>> {
        let entry = self.signature_cache.effective.get(decl_id.get())?;
        Some(entry.get_or_init(|| Arc::new(self.get_signature(self.get_decl(decl_id)))))
    }

    /// Get the signature of a command as a call by `name` in the current scope sees it.
    ///
    /// The signature is named `name`, which can differ from the declared name: a module command
    /// declared as `foo bar` is `spam foo bar` after `use spam`, and an alias of an internal
    /// command carries a copy of the wrapped command's signature, so `alias st = str trim` would
    /// otherwise be named `str trim`.
    ///
    /// For an alias of an internal command, the positional parameters the alias already passes
    /// are dropped, because the parser matches a call's arguments to the parameters after them
    /// (see `parse_internal_call`): `alias home = cd ~` takes no `path`. Flags the alias passes
    /// stay listed.
    pub fn get_signature_in_scope(&self, name: String, decl_id: DeclId) -> Signature {
        let decl = self.get_decl(decl_id);
        let mut signature = self.get_signature(decl).update_from_command(decl);
        signature.name = name;

        if let Some(alias) = decl.as_alias()
            && let Expr::Call(call) = &alias.wrapped_call.expr
        {
            // Arguments fill the required parameters first, then the optional ones, and
            // `...rest` takes any number, the order `Signature::get_positional` uses.
            let passed = call.positional_iter().count();
            let required = passed.min(signature.required_positional.len());
            signature.required_positional.drain(..required);
            let optional = (passed - required).min(signature.optional_positional.len());
            signature.optional_positional.drain(..optional);
        }

        signature
    }

    /// Get signatures of all commands within scope with their decl ids, sorted by name.
    ///
    /// Each signature is the one [`get_signature_in_scope`](Self::get_signature_in_scope) gives
    /// for the name. A command in scope under several names is listed once per name.
    ///
    /// Unless `include_hidden` is set, each name is resolved with `find_decl`, the lookup the
    /// parser uses, so the list holds the names a call can use, each with the command it runs.
    /// `get_decls_sorted(false)` isn't enough on its own: it checks each overlay against its own
    /// visibility, but a `hide` of a command from an earlier overlay is recorded in the overlay
    /// active at the time.
    pub fn get_signatures_and_declids(&self, include_hidden: bool) -> Vec<(Signature, DeclId)> {
        self.get_decls_sorted(true)
            .into_iter()
            .filter_map(|(name, id)| {
                let id = if include_hidden {
                    id
                } else {
                    self.find_decl(&name, &[])?
                };
                Some((name, id))
            })
            .map(|(name, id)| {
                let name = String::from_utf8_lossy(&name).into_owned();
                (self.get_signature_in_scope(name, id), id)
            })
            .collect()
    }

    pub fn get_block(&self, block_id: BlockId) -> &Arc<Block> {
        self.blocks
            .get(block_id.get())
            .expect("internal error: missing block")
    }

    /// Optionally get a block by id, if it exists
    ///
    /// Use this instead of [`.get_block()`](Self::get_block) whenever the
    /// `BlockId` comes from a runtime value instead of the current parse,
    /// because such a block may legitimately be missing (see
    /// [`get_closure_block`](Self::get_closure_block)).
    pub fn try_get_block(&self, block_id: BlockId) -> Option<&Arc<Block>> {
        self.blocks.get(block_id.get())
    }

    /// Get the block a closure refers to, or an error when that block is not
    /// available in this engine state.
    ///
    /// Closures can be passed between jobs. A job may have been spawned before
    /// the closure was parsed, so its cloned engine state may not contain the
    /// referenced block. Unlike [`get_block`](Self::get_block), this reports
    /// that case as a regular shell error instead of panicking.
    pub fn get_closure_block(
        &self,
        closure: &Closure,
        span: Span,
    ) -> Result<&Arc<Block>, ShellError> {
        self.try_get_block(closure.block_id).ok_or_else(|| {
            ShellError::Generic(GenericError::new(
                "Closure cannot be evaluated",
                format!(
                    "the closure refers to a block that is not available in this engine state (block {})",
                    closure.block_id.get()
                ),
                span,
            )
            .with_help(super::MISSING_CLOSURE_BLOCK_HELP))
        })
    }

    pub fn get_module(&self, module_id: ModuleId) -> &Module {
        self.modules
            .get(module_id.get())
            .expect("internal error: missing module")
    }

    pub fn get_type_alias(&self, type_alias_id: TypeAliasId) -> &TypeAlias {
        self.type_aliases
            .get(type_alias_id.get())
            .expect("internal error: missing type alias")
    }

    pub fn num_type_aliases(&self) -> usize {
        self.type_aliases.len()
    }

    pub fn get_virtual_path(&self, virtual_path_id: VirtualPathId) -> &(String, VirtualPath) {
        self.virtual_paths
            .get(virtual_path_id.get())
            .expect("internal error: missing virtual path")
    }

    pub fn next_span_start(&self) -> usize {
        if let Some(cached_file) = self.files.last() {
            cached_file.covered_span.end
        } else {
            0
        }
    }

    pub fn files(
        &self,
    ) -> impl DoubleEndedIterator<Item = &CachedFile> + ExactSizeIterator<Item = &CachedFile> {
        self.files.iter()
    }

    pub fn add_file(&mut self, filename: Arc<str>, content: Arc<[u8]>) -> FileId {
        let next_span_start = self.next_span_start();
        let next_span_end = next_span_start + content.len();

        let covered_span = Span::new(next_span_start, next_span_end);

        Arc::make_mut(&mut self.files).push(CachedFile {
            name: filename,
            content,
            covered_span,
        });

        FileId::new(self.num_files() - 1)
    }

    pub fn build_desc(&self, spans: &[Span]) -> (String, String) {
        let comment_lines: Vec<&[u8]> = spans
            .iter()
            .map(|span| self.get_span_contents(*span))
            .collect();
        build_desc(&comment_lines)
    }

    pub fn build_module_desc(&self, module_id: ModuleId) -> Option<(String, String)> {
        self.get_module_comments(module_id)
            .map(|comment_spans| self.build_desc(comment_spans))
    }

    /// Returns the current working directory, which is guaranteed to be an
    /// absolute path without trailing slashes (unless it's the root path), but
    /// might contain symlink components.
    ///
    /// If `stack` is supplied, also considers modifications to the working
    /// directory on the stack that have yet to be merged into the engine state.
    pub fn cwd(&self, stack: Option<&Stack>) -> Result<AbsolutePathBuf, ShellError> {
        // Helper function to create a simple generic error.
        fn error(msg: &str, cwd: impl AsRef<nu_path::Path>) -> ShellError {
            ShellError::Generic(
                GenericError::new_internal(
                    msg.to_string(),
                    format!("$env.PWD = {}", cwd.as_ref().display()),
                )
                .with_help("Use `cd` to reset $env.PWD into a good state"),
            )
        }

        // Retrieve $env.PWD from the stack or the engine state.
        let pwd = if let Some(stack) = stack {
            stack.get_env_var(self, "PWD")
        } else {
            self.get_env_var("PWD")
        };

        let pwd = pwd.ok_or_else(|| error("$env.PWD not found", ""))?;

        if let Ok(pwd) = pwd.as_str() {
            let path = AbsolutePathBuf::try_from(pwd)
                .map_err(|_| error("$env.PWD is not an absolute path", pwd))?;

            // Technically, a root path counts as "having trailing slashes", but
            // for the purpose of PWD, a root path is acceptable.
            if path.parent().is_some() && nu_path::has_trailing_slash(path.as_ref()) {
                Err(error("$env.PWD contains trailing slashes", &path))
            } else if !path.exists() {
                Err(error("$env.PWD points to a non-existent directory", &path))
            } else if !path.is_dir() {
                Err(error("$env.PWD points to a non-directory", &path))
            } else {
                Ok(path)
            }
        } else {
            Err(error("$env.PWD is not a string", format!("{pwd:?}")))
        }
    }

    /// Like `EngineState::cwd()`, but returns a String instead of a PathBuf for convenience.
    pub fn cwd_as_string(&self, stack: Option<&Stack>) -> Result<String, ShellError> {
        let cwd = self.cwd(stack)?;
        cwd.into_os_string()
            .into_string()
            .map_err(|err| ShellError::NonUtf8Custom {
                msg: format!("The current working directory is not a valid utf-8 string: {err:?}"),
                span: Span::unknown(),
            })
    }

    // TODO: see if we can completely get rid of this
    pub fn get_file_contents(&self) -> &[CachedFile] {
        &self.files
    }

    /// How long startup took (`$nu.startup-time`), or how long it has taken so far while it is
    /// still running, for example while the config files are being evaluated.
    ///
    /// Like the timers in bash and zsh, startup is measured from inside the shell, not from
    /// process creation, so it leaves out the time the operating system spends starting the
    /// executable, and `exec nu` does not count the program it replaced.
    pub fn startup_time(&self) -> Duration {
        self.startup_time
            .unwrap_or_else(|| self.startup_start.elapsed())
    }

    /// Sets when startup began. `nu` calls this with the time it reads at the top of `main`.
    pub fn set_startup_start(&mut self, startup_start: Instant) {
        self.startup_start = startup_start;
    }

    /// Ends startup: from now on [`EngineState::startup_time`] stays at the time it took, and
    /// later calls keep the first value. Regenerates `$nu` so it shows that time, along with any
    /// other changes made during startup. Returns the startup time.
    pub fn finish_startup(&mut self) -> Duration {
        let startup_time = *self
            .startup_time
            .get_or_insert_with(|| self.startup_start.elapsed());
        self.generate_nu_constant();
        startup_time
    }

    /// Returns the debugger that `debugger` replaces.
    pub fn activate_debugger(
        &self,
        debugger: Box<dyn Debugger>,
    ) -> Result<Box<dyn Debugger>, PoisonDebuggerError<'_>> {
        let mut locked_debugger = self.debugger.lock()?;
        let previous = std::mem::replace(&mut *locked_debugger, debugger);
        locked_debugger.activate();
        self.is_debugging.0.store(true, Ordering::Relaxed);
        Ok(previous)
    }

    pub fn deactivate_debugger(&self) -> Result<Box<dyn Debugger>, PoisonDebuggerError<'_>> {
        let mut locked_debugger = self.debugger.lock()?;
        locked_debugger.deactivate();
        let ret = std::mem::replace(&mut *locked_debugger, Box::new(NoopDebugger));
        self.is_debugging.0.store(false, Ordering::Relaxed);
        Ok(ret)
    }

    pub fn is_debugging(&self) -> bool {
        self.is_debugging.0.load(Ordering::Relaxed)
    }

    pub fn recover_from_panic(&mut self) {
        if Mutex::is_poisoned(&self.repl_state) {
            self.repl_state = Arc::new(Mutex::new(ReplState {
                buffer: "".to_string(),
                cursor_pos: 0,
                accept: false,
                selection: None,
            }));
        }
        if Mutex::is_poisoned(&self.jobs) {
            self.jobs = Arc::new(Mutex::new(Jobs::default()));
        }
        if Mutex::is_poisoned(&self.regex_cache) {
            self.regex_cache = Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(REGEX_CACHE_SIZE).expect("tried to create cache of size zero"),
            )));
        }
    }

    /// Reset mutable per-session state after cloning a shared engine template.
    pub fn make_session_state_unique(&mut self) {
        let (send, recv) = channel();

        self.pipeline_externals_state = Arc::new(ForegroundState::new());
        self.repl_state = Default::default();
        self.report_log = Default::default();
        self.prompt_state = Arc::new(PromptState::new());
        self.job_output = Arc::new(JobOutput::new());
        self.temp_files = Default::default();
        self.editor_owned_output = false;
        self.jobs = Default::default();
        self.current_job = CurrentJob {
            id: JobId::new(0),
            root: JobId::new(0),
            background_thread_job: None,
            mailbox: Arc::new(Mutex::new(Mailbox::new(recv))),
        };
        self.root_job_sender = send;
        self.exit_warning_given = Default::default();
        self.regex_cache = Arc::new(Mutex::new(LruCache::new(
            NonZeroUsize::new(REGEX_CACHE_SIZE).expect("tried to create cache of size zero"),
        )));
        self.is_debugging = IsDebugging::new(false);
        self.debugger = Arc::new(Mutex::new(Box::new(NoopDebugger)));
        self.display_output_cache = None;
    }

    /// Add new span and return its ID
    pub fn add_span(&mut self, span: Span) -> SpanId {
        Arc::make_mut(&mut self.spans).push(span);
        SpanId::new(self.num_spans() - 1)
    }

    /// Block until the current foreground process group exits or freezes and hands the terminal back.
    pub fn wait_for_foreground(&self) {
        self.pipeline_externals_state.wait();
    }

    // Determines whether the current state is being held by a background job
    pub fn is_background_job(&self) -> bool {
        self.current_job.background_thread_job.is_some()
    }

    /// Mark this engine state clone as running while the line editor owns the terminal
    /// (completion worker, menu source, or hinter), so terminal output routes through
    /// [`Self::job_output`] while held.
    pub fn set_editor_owned_output(&mut self, value: bool) {
        self.editor_owned_output = value;
    }

    /// Whether this engine state clone is marked as running while the line editor owns the
    /// terminal (completion worker, menu source, or hinter).
    pub fn is_editor_owned_output(&self) -> bool {
        self.editor_owned_output
    }

    /// Whether terminal writes from this engine state should route through [`Self::job_output`]
    /// while the line editor holds the terminal.
    pub fn routes_output_to_job_output(&self) -> bool {
        self.is_background_job() || self.editor_owned_output
    }

    /// Acquire a [`RunningJob`] guard when this engine state routes terminal output through
    /// [`Self::job_output`], keeping the line editor polling and partial lines buffered until
    /// the spawned thread or task exits.
    #[must_use]
    pub fn routed_running_job(&self) -> Option<RunningJob> {
        self.routes_output_to_job_output()
            .then(|| self.job_output.job_running())
    }

    /// A writer for this thread's output to `stream`, the process's stdout or stderr.
    ///
    /// While the REPL holds the terminal, a background job's or editor-owned callback's output
    /// to it waits in [`JobOutput`], and the line editor prints it above the prompt. The line
    /// editor paints on stderr, so this only happens when both `stream` and stderr are terminals.
    pub fn job_output_writer<W: Write + IsTerminal>(&self, stream: W) -> JobOutputWriter<'_, W> {
        self.job_output_writer_with(stream, |stream| {
            stream.is_terminal() && std::io::stderr().is_terminal()
        })
    }

    /// [`Self::job_output_writer`] with the terminal check passed in.
    fn job_output_writer_with<W: Write>(
        &self,
        stream: W,
        is_terminal: fn(&W) -> bool,
    ) -> JobOutputWriter<'_, W> {
        let job_output = self
            .routes_output_to_job_output()
            .then_some(&*self.job_output);
        JobOutputWriter::new(job_output, stream, is_terminal).above_status_line(&self.job_output)
    }

    // Gets the thread job entry
    pub fn current_thread_job(&self) -> Option<&ThreadJob> {
        self.current_job.background_thread_job.as_ref()
    }
}

impl GetSpan for &EngineState {
    /// Get existing span
    fn get_span(&self, span_id: SpanId) -> Span {
        *self
            .spans
            .get(span_id.get())
            .expect("internal error: missing span")
    }
}

impl Default for EngineState {
    fn default() -> Self {
        Self::new()
    }
}

/// Map a fancy-regex compile failure to [`ShellError::InvalidValue`].
///
/// Shared by [`EngineState::compile_regex`] and call sites that compile with
/// options that bypass the LRU cache (for example a custom backtrack limit).
pub fn invalid_regex_value(pattern: &str, err: fancy_regex::Error, span: Span) -> ShellError {
    ShellError::InvalidValue {
        valid: "a valid regular expression".into(),
        actual: format!("'{pattern}' ({err})"),
        span,
    }
}

#[cfg(test)]
mod engine_state_tests {
    use crate::engine::StateWorkingSet;
    use std::str::{Utf8Error, from_utf8};

    use super::*;

    /// `Foo` and `FOO` are one variable on Windows and two elsewhere.
    #[test]
    fn render_env_vars_merges_spellings_as_the_platform_does() {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("Foo".into(), Value::test_int(1));
        Arc::make_mut(&mut engine_state.env_vars).insert(
            "other".into(),
            [(EnvName::from("FOO"), Value::test_int(2))].into(),
        );
        engine_state.runtime_overlays = Some(vec![DEFAULT_OVERLAY_NAME.into(), "other".into()]);

        let (one, two) = (Value::test_int(1), Value::test_int(2));
        let expected = if cfg!(windows) {
            HashMap::from([("Foo", &two)])
        } else {
            HashMap::from([("Foo", &one), ("FOO", &two)])
        };
        assert_eq!(engine_state.render_env_vars(), expected);
    }

    #[test]
    fn add_file_gives_id() {
        let engine_state = EngineState::new();
        let mut engine_state = StateWorkingSet::new(&engine_state);
        let id = engine_state.add_file("test.nu", &[]);

        assert_eq!(id, FileId::new(0));
    }

    fn background_job_state() -> EngineState {
        let mut engine_state = EngineState::new();
        let (sender, _receiver) = channel();
        engine_state.current_job.background_thread_job =
            Some(ThreadJob::new(Signals::empty(), None, false, sender));
        engine_state
    }

    /// Write `text` as `engine_state` would to a terminal, or to a file when `to_terminal` is
    /// false, and return what reached the stream instead of the queue.
    fn write_output(engine_state: &EngineState, to_terminal: bool, text: &str) -> String {
        let mut written = Vec::new();
        let is_terminal = if to_terminal {
            |_: &_| true
        } else {
            |_: &_| false
        };
        engine_state
            .job_output_writer_with(&mut written, is_terminal)
            .write_all(text.as_bytes())
            .expect("writing to a Vec");
        String::from_utf8(written).expect("UTF-8 output")
    }

    #[test]
    fn job_output_to_the_terminal_is_queued_while_held() {
        let engine_state = background_job_state();
        engine_state.job_output.hold();

        assert_eq!(write_output(&engine_state, true, "from a job\n"), "");

        assert_eq!(
            engine_state.job_output.drain().as_deref(),
            Some("from a job\n")
        );
    }

    #[test]
    fn main_thread_output_is_written_directly_while_held() {
        let engine_state = EngineState::new();
        engine_state.job_output.hold();

        assert_eq!(write_output(&engine_state, true, "main\n"), "main\n");
        assert_eq!(engine_state.job_output.drain(), None);
    }

    #[test]
    fn job_output_to_a_file_is_written_directly_while_held() {
        let engine_state = background_job_state();
        engine_state.job_output.hold();

        assert_eq!(
            write_output(&engine_state, false, "to a file\n"),
            "to a file\n"
        );
        assert_eq!(engine_state.job_output.drain(), None);
    }

    #[test]
    fn job_output_is_shared_with_clones() {
        let engine_state = EngineState::new();
        let mut job_side = engine_state.clone();
        let (sender, _receiver) = channel();
        job_side.current_job.background_thread_job =
            Some(ThreadJob::new(Signals::empty(), None, false, sender));
        engine_state.job_output.hold();

        write_output(&job_side, true, "from a clone\n");

        assert_eq!(
            engine_state.job_output.drain().as_deref(),
            Some("from a clone\n")
        );
    }

    #[test]
    fn editor_owned_output_queues_while_held_and_writes_directly_after_release() {
        let engine_state = EngineState::new();
        assert!(!engine_state.is_editor_owned_output());
        assert!(!engine_state.routes_output_to_job_output());
        assert!(engine_state.routed_running_job().is_none());

        let mut routed = engine_state.clone();
        routed.set_editor_owned_output(true);
        assert!(routed.is_editor_owned_output());
        assert!(routed.routes_output_to_job_output());

        let child_clone = routed.clone();
        assert!(child_clone.is_editor_owned_output());
        assert!(child_clone.routes_output_to_job_output());
        assert!(Arc::ptr_eq(
            &engine_state.job_output,
            &child_clone.job_output
        ));

        {
            let guard = child_clone.routed_running_job();
            assert!(guard.is_some());
            assert!(engine_state.job_output.needs_polling());
        }
        assert!(!engine_state.job_output.needs_polling());

        engine_state.job_output.hold();
        assert_eq!(write_output(&child_clone, true, "queued\n"), "");
        assert_eq!(engine_state.job_output.drain().as_deref(), Some("queued\n"));

        let mut leftover = Vec::new();
        engine_state
            .job_output
            .release(|bytes| leftover.extend_from_slice(bytes));
        assert!(leftover.is_empty());

        assert_eq!(write_output(&child_clone, true, "direct\n"), "direct\n");
        assert_eq!(engine_state.job_output.drain(), None);

        let mut unique = routed.clone();
        unique.make_session_state_unique();
        assert!(!unique.is_editor_owned_output());
        assert!(!unique.routes_output_to_job_output());
        assert!(unique.routed_running_job().is_none());
    }

    #[test]
    fn background_job_is_not_editor_owned_but_acquires_routed_running_job() {
        let bg = background_job_state();
        assert!(!bg.is_editor_owned_output());
        assert!(bg.routes_output_to_job_output());

        {
            let guard = bg.routed_running_job();
            assert!(guard.is_some());
            assert!(bg.job_output.needs_polling());
        }
        assert!(!bg.job_output.needs_polling());
    }

    /// An engine that appends declarations to a signature cache it shares with a clone starts
    /// over with its own empty cache; one that doesn't share it keeps it.
    #[test]
    fn merging_declarations_stops_sharing_the_signature_cache() {
        let merge_a_decl = |engine_state: &mut EngineState| {
            let mut working_set = StateWorkingSet::new(engine_state);
            working_set.add_decl(Signature::new("foo").predeclare());
            let delta = working_set.render();
            engine_state
                .merge_delta(delta)
                .expect("merging a declaration");
        };

        let mut engine_state = EngineState::new();
        let clone = engine_state.clone();
        assert!(Arc::ptr_eq(
            &engine_state.signature_cache,
            &clone.signature_cache
        ));
        merge_a_decl(&mut engine_state);
        assert!(!Arc::ptr_eq(
            &engine_state.signature_cache,
            &clone.signature_cache
        ));

        let cache = Arc::as_ptr(&engine_state.signature_cache);
        merge_a_decl(&mut engine_state);
        assert_eq!(Arc::as_ptr(&engine_state.signature_cache), cache);
    }

    #[test]
    fn merging_into_a_clone_leaves_the_original_unchanged() {
        let engine_state = EngineState::new();
        let mut clone = engine_state.clone();
        assert!(Arc::ptr_eq(&engine_state.scope, &clone.scope));
        assert!(Arc::ptr_eq(&engine_state.vars, &clone.vars));

        let mut working_set = StateWorkingSet::new(&clone);
        working_set.add_decl(Signature::new("foo").predeclare());
        working_set.add_variable(b"bar".to_vec(), Span::unknown(), Type::Int, false);
        let _ = working_set.add_file("baz", b"qux");
        let delta = working_set.render();
        clone.merge_delta(delta).expect("merging a delta");

        assert!(clone.find_decl(b"foo", &[]).is_some());
        assert!(engine_state.find_decl(b"foo", &[]).is_none());
        assert_eq!(clone.num_vars(), engine_state.num_vars() + 1);
        assert_eq!(clone.num_files(), engine_state.num_files() + 1);
    }

    #[test]
    fn shared_signature_is_built_once() {
        let mut engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let decl_id = working_set.add_decl(Signature::new("foo").predeclare());
        let delta = working_set.render();
        engine_state
            .merge_delta(delta)
            .expect("merging a declaration");

        let signature = engine_state.get_signature_shared(decl_id);
        assert_eq!(signature.name, "foo");
        assert!(Arc::ptr_eq(
            &signature,
            &engine_state.get_signature_shared(decl_id)
        ));
        assert!(matches!(
            engine_state.get_signature_cached(decl_id),
            Cow::Borrowed(cached) if std::ptr::eq(cached, &*signature)
        ));

        // A clone that adds a declaration gets a cache of its own, with an entry for each one.
        let mut clone = engine_state.clone();
        let mut working_set = StateWorkingSet::new(&clone);
        let bar_id = working_set.add_decl(Signature::new("bar").predeclare());
        let delta = working_set.render();
        clone.merge_delta(delta).expect("merging a declaration");
        for id in [decl_id, bar_id] {
            assert!(matches!(clone.get_signature_cached(id), Cow::Borrowed(_)));
        }
    }

    #[test]
    fn file_contents_lookup_finds_what_a_scan_finds() {
        let mut engine_state = EngineState::new();
        for (index, content) in ["", "abc", "", "", "de", "f", ""].iter().enumerate() {
            engine_state.add_file(format!("file{index}").into(), content.as_bytes().into());
        }
        let end = engine_state.next_span_start();
        let scan = |span: Span| {
            engine_state.files.iter().find_map(|file| {
                file.covered_span.contains_span(span).then(|| {
                    &file.content
                        [span.start - file.covered_span.start..span.end - file.covered_span.start]
                })
            })
        };
        let spans: Vec<Span> = (0..=end + 1)
            .flat_map(|start| (start..=end + 1).map(move |span_end| Span::new(start, span_end)))
            .collect();
        // Both orders, so that the remembered file is sometimes right and sometimes not.
        for span in spans.iter().chain(spans.iter().rev()) {
            assert_eq!(
                engine_state.try_get_file_contents(*span),
                scan(*span),
                "{span:?}"
            );
        }
    }

    #[test]
    fn get_cached_regex_reuses_compiled_patterns() {
        let engine_state = EngineState::new();
        let pattern = r"[^\w]+";

        let first = engine_state
            .get_cached_regex(pattern)
            .expect("pattern should compile");
        assert!(first.is_match("!!!").unwrap_or(false));

        {
            let cache = engine_state.regex_cache.lock().expect("cache lock");
            assert_eq!(cache.len(), 1);
            assert!(cache.peek(pattern).is_some());
        }

        let second = engine_state
            .get_cached_regex(pattern)
            .expect("pattern should compile from cache");
        assert!(second.is_match("!!!").unwrap_or(false));

        {
            let cache = engine_state.regex_cache.lock().expect("cache lock");
            assert_eq!(cache.len(), 1, "second lookup should not grow the cache");
        }
    }

    #[test]
    fn get_cached_regex_does_not_store_invalid_patterns() {
        let engine_state = EngineState::new();

        assert!(engine_state.get_cached_regex("(").is_err());

        let cache = engine_state.regex_cache.lock().expect("cache lock");
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn add_file_gives_id_including_parent() {
        let mut engine_state = EngineState::new();
        let parent_id = engine_state.add_file("test.nu".into(), Arc::new([]));

        let mut working_set = StateWorkingSet::new(&engine_state);
        let working_set_id = working_set.add_file("child.nu", &[]);

        assert_eq!(parent_id, FileId::new(0));
        assert_eq!(working_set_id, FileId::new(1));
    }

    #[test]
    fn merge_states() -> Result<(), ShellError> {
        let mut engine_state = EngineState::new();
        engine_state.add_file("test.nu".into(), Arc::new([]));

        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let _ = working_set.add_file("child.nu", &[]);
            working_set.render()
        };

        engine_state.merge_delta(delta)?;

        assert_eq!(engine_state.num_files(), 2);
        assert_eq!(&*engine_state.files[0].name, "test.nu");
        assert_eq!(&*engine_state.files[1].name, "child.nu");

        Ok(())
    }

    #[test]
    fn list_variables() -> Result<(), Utf8Error> {
        let varname = "something";
        let varname_with_sigil = "$".to_owned() + varname;
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_variable(
            varname.as_bytes().into(),
            Span { start: 0, end: 1 },
            Type::Int,
            false,
        );
        let variables = working_set
            .list_variables()
            .into_iter()
            .map(from_utf8)
            .collect::<Result<Vec<&str>, Utf8Error>>()?;
        assert_eq!(variables, vec![varname_with_sigil]);
        Ok(())
    }

    #[test]
    fn get_plugin_config() {
        let mut engine_state = EngineState::new();

        assert!(
            engine_state.get_plugin_config("example").is_none(),
            "Unexpected plugin configuration"
        );

        let mut plugins = HashMap::new();
        plugins.insert("example".into(), Value::string("value", Span::test_data()));

        let mut config = Config::clone(engine_state.get_config());
        config.plugins = plugins;

        engine_state.set_config(config);

        assert!(
            engine_state.get_plugin_config("example").is_some(),
            "Plugin configuration not found"
        );
    }

    #[test]
    fn decl_scope_epoch_ignores_non_command_deltas() -> Result<(), ShellError> {
        use crate::SyntaxShape;

        let mut engine_state = EngineState::new();
        let cached = Arc::new(Block::new());
        engine_state.set_display_output_cache(Arc::clone(&cached));
        let epoch0 = engine_state.decl_scope_epoch();
        let assert_preserved = |engine: &EngineState, step: &str| {
            assert_eq!(engine.decl_scope_epoch(), epoch0, "{step}: epoch changed");
            let entry = engine
                .display_output_cache()
                .unwrap_or_else(|| panic!("{step}: cache unexpectedly cleared"));
            assert!(Arc::ptr_eq(entry, &cached), "{step}: cached block replaced");
        };

        // Empty delta
        let delta = StateWorkingSet::new(&engine_state).render();
        engine_state.merge_delta(delta)?;
        assert_preserved(&engine_state, "empty delta");

        // File, block, and span-only delta
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let _ = working_set.add_file("scratch.nu", b"1 + 1");
            working_set.add_block(Arc::new(Block::new()));
            working_set.add_span(Span::new(0, 5));
            working_set.render()
        };
        engine_state.merge_delta(delta)?;
        assert_preserved(&engine_state, "file/block/span delta");

        // Variable addition
        let var_id = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let var_id = working_set.add_variable(b"x".to_vec(), Span::unknown(), Type::Int, false);
            let delta = working_set.render();
            engine_state.merge_delta(delta)?;
            var_id
        };
        assert_preserved(&engine_state, "add_variable");

        // Variable deletion via merge_deletions
        let mut stack = Stack::new();
        stack.deletions.push(var_id);
        engine_state.merge_deletions(&mut stack);
        assert_preserved(&engine_state, "merge_deletions");

        // Type-alias addition
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            working_set.add_type_alias(TypeAlias::new("MyInt", SyntaxShape::Int, Span::unknown()));
            working_set.render()
        };
        engine_state.merge_delta(delta)?;
        assert_preserved(&engine_state, "add_type_alias");

        // Type-alias hide (updates `Visibility::type_alias_ids` only)
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            assert!(working_set.hide_type_alias(b"MyInt").is_some());
            working_set.render()
        };
        engine_state.merge_delta(delta)?;
        assert_preserved(&engine_state, "hide_type_alias");

        Ok(())
    }

    #[test]
    fn decl_scope_epoch_bumps_and_clears_cache_on_command_changes() -> Result<(), ShellError> {
        use crate::ResolvedImportPattern;

        let mut engine_state = EngineState::new();
        let assert_invalidates = |engine: &mut EngineState,
                                  step: &str,
                                  mutate: &dyn Fn(&mut StateWorkingSet)|
         -> Result<(), ShellError> {
            engine.set_display_output_cache(Arc::new(Block::new()));
            assert!(engine.display_output_cache().is_some(), "{step}: warm");
            let before = engine.decl_scope_epoch();
            let delta = {
                let mut working_set = StateWorkingSet::new(engine);
                mutate(&mut working_set);
                working_set.render()
            };
            engine.merge_delta(delta)?;
            assert_eq!(
                engine.decl_scope_epoch(),
                before.wrapping_add(1),
                "{step}: epoch must increment"
            );
            assert!(
                engine.display_output_cache().is_none(),
                "{step}: cache must be cleared"
            );
            Ok(())
        };

        // 1. add_decl
        assert_invalidates(&mut engine_state, "add_decl", &|ws| {
            ws.add_decl(Signature::new("foo").predeclare());
        })?;

        // 2. add_module
        let module_id = {
            engine_state.set_display_output_cache(Arc::new(Block::new()));
            let before = engine_state.decl_scope_epoch();
            let (module_id, delta) = {
                let mut ws = StateWorkingSet::new(&engine_state);
                let module_id = ws.add_module("mod_a", Module::new(b"mod_a".to_vec()), vec![]);
                (module_id, ws.render())
            };
            engine_state.merge_delta(delta)?;
            assert_eq!(engine_state.decl_scope_epoch(), before.wrapping_add(1));
            assert!(engine_state.display_output_cache().is_none());
            module_id
        };

        // 3. hide_decl_id (declaration visibility)
        assert_invalidates(&mut engine_state, "hide_decl_id", &|ws| {
            assert!(ws.hide_decl(b"foo").is_some());
        })?;

        // 4. hidden_modules
        assert_invalidates(&mut engine_state, "hidden_modules", &|ws| {
            ws.hide_module(module_id);
        })?;

        // 5. overlay activate
        assert_invalidates(&mut engine_state, "overlay activate", &|ws| {
            ws.add_overlay(
                b"extra".to_vec(),
                ModuleId::new(0),
                ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]),
                false,
            );
        })?;

        // 6. overlay reorder (bring `zero` back above `extra`)
        assert_invalidates(&mut engine_state, "overlay reorder", &|ws| {
            ws.add_overlay(
                DEFAULT_OVERLAY_NAME.as_bytes().to_vec(),
                ModuleId::new(0),
                ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]),
                false,
            );
        })?;

        // 7. overlay remove
        assert_invalidates(&mut engine_state, "overlay remove", &|ws| {
            ws.remove_overlay(b"extra", false);
        })?;

        // 8. make_session_state_unique clears warmed cache
        engine_state.set_display_output_cache(Arc::new(Block::new()));
        assert!(engine_state.display_output_cache().is_some());
        engine_state.make_session_state_unique();
        assert!(engine_state.display_output_cache().is_none());

        Ok(())
    }
}

#[cfg(test)]
mod test_cwd {
    //! Here're the test cases we need to cover:
    //!
    //! `EngineState::cwd()` computes the result from `self.env_vars["PWD"]` and
    //! optionally `stack.env_vars["PWD"]`.
    //!
    //! PWD may be unset in either `env_vars`.
    //! PWD should NOT be an empty string.
    //! PWD should NOT be a non-string value.
    //! PWD should NOT be a relative path.
    //! PWD should NOT contain trailing slashes.
    //! PWD may point to a directory or a symlink to directory.
    //! PWD should NOT point to a file or a symlink to file.
    //! PWD should NOT point to non-existent entities in the filesystem.

    use crate::{
        Value,
        engine::{EngineState, Stack},
    };
    use nu_path::{AbsolutePath, Path, assert_path_eq};
    use tempfile::{NamedTempFile, TempDir};

    /// Creates a symlink. Works on both Unix and Windows.
    #[cfg(any(unix, windows))]
    fn symlink(
        original: impl AsRef<AbsolutePath>,
        link: impl AsRef<AbsolutePath>,
    ) -> std::io::Result<()> {
        let original = original.as_ref();
        let link = link.as_ref();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(original, link)
        }
        #[cfg(windows)]
        {
            if original.is_dir() {
                std::os::windows::fs::symlink_dir(original, link)
            } else {
                std::os::windows::fs::symlink_file(original, link)
            }
        }
    }

    /// Create an engine state initialized with the given PWD.
    fn engine_state_with_pwd(path: impl AsRef<Path>) -> EngineState {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var(
            "PWD".into(),
            Value::test_string(path.as_ref().to_str().unwrap()),
        );
        engine_state
    }

    /// Create a stack initialized with the given PWD.
    fn stack_with_pwd(path: impl AsRef<Path>) -> Stack {
        let mut stack = Stack::new();
        stack.add_env_var(
            "PWD".into(),
            Value::test_string(path.as_ref().to_str().unwrap()),
        );
        stack
    }

    #[test]
    fn pwd_not_set() {
        let engine_state = EngineState::new();
        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_is_empty_string() {
        let engine_state = engine_state_with_pwd("");
        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_is_non_string_value() {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("PWD".into(), Value::test_glob("*"));
        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_is_relative_path() {
        let engine_state = engine_state_with_pwd("./foo");

        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_has_trailing_slash() {
        let dir = TempDir::new().unwrap();
        let engine_state = engine_state_with_pwd(dir.path().join(""));

        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_points_to_root() {
        #[cfg(windows)]
        let root = Path::new(r"C:\");
        #[cfg(not(windows))]
        let root = Path::new("/");

        let engine_state = engine_state_with_pwd(root);
        let cwd = engine_state.cwd(None).unwrap();
        assert_path_eq!(cwd, root);
    }

    #[test]
    fn pwd_points_to_normal_file() {
        let file = NamedTempFile::new().unwrap();
        let engine_state = engine_state_with_pwd(file.path());

        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_points_to_normal_directory() {
        let dir = TempDir::new().unwrap();
        let engine_state = engine_state_with_pwd(dir.path());

        let cwd = engine_state.cwd(None).unwrap();
        assert_path_eq!(cwd, dir.path());
    }

    #[test]
    fn pwd_points_to_symlink_to_file() {
        let file = NamedTempFile::new().unwrap();
        let temp_file = AbsolutePath::try_new(file.path()).unwrap();
        let dir = TempDir::new().unwrap();
        let temp = AbsolutePath::try_new(dir.path()).unwrap();

        let link = temp.join("link");
        symlink(temp_file, &link).unwrap();
        let engine_state = engine_state_with_pwd(&link);

        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_points_to_symlink_to_directory() {
        let dir = TempDir::new().unwrap();
        let temp = AbsolutePath::try_new(dir.path()).unwrap();

        let link = temp.join("link");
        symlink(temp, &link).unwrap();
        let engine_state = engine_state_with_pwd(&link);

        let cwd = engine_state.cwd(None).unwrap();
        assert_path_eq!(cwd, link);
    }

    #[test]
    fn pwd_points_to_broken_symlink() {
        let dir = TempDir::new().unwrap();
        let temp = AbsolutePath::try_new(dir.path()).unwrap();
        let other_dir = TempDir::new().unwrap();
        let other_temp = AbsolutePath::try_new(other_dir.path()).unwrap();

        let link = temp.join("link");
        symlink(other_temp, &link).unwrap();
        let engine_state = engine_state_with_pwd(&link);

        drop(other_dir);
        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn pwd_points_to_nonexistent_entity() {
        let engine_state = engine_state_with_pwd(TempDir::new().unwrap().path());

        engine_state.cwd(None).unwrap_err();
    }

    #[test]
    fn stack_pwd_not_set() {
        let dir = TempDir::new().unwrap();
        let engine_state = engine_state_with_pwd(dir.path());
        let stack = Stack::new();

        let cwd = engine_state.cwd(Some(&stack)).unwrap();
        assert_eq!(cwd, dir.path());
    }

    #[test]
    fn stack_pwd_is_empty_string() {
        let dir = TempDir::new().unwrap();
        let engine_state = engine_state_with_pwd(dir.path());
        let stack = stack_with_pwd("");

        engine_state.cwd(Some(&stack)).unwrap_err();
    }

    #[test]
    fn stack_pwd_points_to_normal_directory() {
        let dir1 = TempDir::new().unwrap();
        let dir2 = TempDir::new().unwrap();
        let engine_state = engine_state_with_pwd(dir1.path());
        let stack = stack_with_pwd(dir2.path());

        let cwd = engine_state.cwd(Some(&stack)).unwrap();
        assert_path_eq!(cwd, dir2.path());
    }

    #[test]
    fn stack_pwd_points_to_normal_directory_with_symlink_components() {
        let dir = TempDir::new().unwrap();
        let temp = AbsolutePath::try_new(dir.path()).unwrap();

        // `/tmp/dir/link` points to `/tmp/dir`, then we set PWD to `/tmp/dir/link/foo`
        let link = temp.join("link");
        symlink(temp, &link).unwrap();
        let foo = link.join("foo");
        std::fs::create_dir(temp.join("foo")).unwrap();
        let engine_state = EngineState::new();
        let stack = stack_with_pwd(&foo);

        let cwd = engine_state.cwd(Some(&stack)).unwrap();
        assert_path_eq!(cwd, foo);
    }
}
