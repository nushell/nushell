use crate::{
    Config, ENV_VARIABLE_ID, IntoValue, LAST_VARIABLE_ID, NU_VARIABLE_ID, OutDest, PipelineData,
    PipelineMetadata, ShellError, Span, Value, VarId,
    ast::PathMember,
    engine::{
        ArgumentStack, DEFAULT_OVERLAY_NAME, EngineState, EnvName, ErrorHandlerStack, Redirection,
        ScopeBindings, StackCollectValueGuard, StackIoGuard, StackOutDest, StackWithInvocation,
        env_var_eq, merge_env_vars,
    },
    ir::ScopeRegion,
    record, report_shell_error, report_shell_warning,
    shell_error::generic::GenericError,
    truncate_value_to_budget,
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs::File,
    path::{Component, MAIN_SEPARATOR},
    sync::{Arc, Mutex},
};

/// Shared interactive last-result (`$ans`) storage.
///
/// Held in an [`Arc`] so REPL child stacks from [`Stack::with_parent`] see the same
/// payload and can clear `warn_pending` without mutating an immutable parent frame.
///
/// When [`Self::present`] is true, reading `$ans` yields a record with
/// `exit_code`, `duration`, and `command`. The `last` field is included only when a
/// payload is stored. When false (never snapshotted after a user command), `$ans`
/// is `nothing`.
#[derive(Debug, Default)]
struct LastResultSlot {
    /// Whether `$ans` should resolve to a record (vs `nothing`).
    present: bool,
    /// Pipeline payload for the `last` field (`None` when payload capture is off).
    last: Option<Value>,
    /// Pipeline metadata for replaying `last` (e.g. `ls` path_columns / colors).
    metadata: Option<PipelineMetadata>,
    /// Why `last` is less than the whole result (`None` when it is all there).
    truncation: Option<LastResultTruncation>,
    /// Exit code of the last REPL line (mirrors `$env.LAST_EXIT_CODE`).
    exit_code: i64,
    /// Duration of the last REPL line in nanoseconds (Nushell `Duration` value).
    duration_ns: i64,
    /// Exact REPL source of the last user line (same buffer reedline stores in history).
    command: String,
    /// Set when a store was truncated; moved to `warn_deferred` on first access.
    warn_pending: bool,
    /// Set when `$ans` was accessed after a truncated store; reported after output prints.
    warn_deferred: bool,
}

impl LastResultSlot {
    /// Run `f` on the locked slot, resetting it first if a panic poisoned the lock.
    fn with_locked<R>(slot: &Mutex<Self>, f: impl FnOnce(&mut Self) -> R) -> R {
        match slot.lock() {
            Ok(mut slot) => f(&mut slot),
            Err(poisoned) => {
                let mut slot = poisoned.into_inner();
                // Drop potentially inconsistent state after a panic while locked.
                *slot = Self::default();
                f(&mut slot)
            }
        }
    }

    /// Install an already-budgeted `$ans.last` value (caller handled truncation).
    ///
    /// Marks `$ans` present. Does not reset `exit_code` / `duration` / `command` (those are
    /// updated by [`Stack::snapshot_ans_repl_metadata`] at end of each REPL line).
    fn store(
        &mut self,
        value: Value,
        metadata: Option<PipelineMetadata>,
        truncation: Option<LastResultTruncation>,
    ) {
        self.last = Some(value);
        self.metadata = metadata;
        self.truncation = truncation;
        self.warn_pending = truncation.is_some();
        // Fresh store replaces any not-yet-shown deferred warning.
        self.warn_deferred = false;
        self.present = true;
    }

    /// Drop `$ans.last` and its metadata/truncation flags, freeing payload memory.
    ///
    /// Leaves `present`, `exit_code`, `duration`, and `command` unchanged.
    fn clear_payload(&mut self) {
        self.last = None;
        self.metadata = None;
        self.truncation = None;
        self.warn_pending = false;
        self.warn_deferred = false;
    }
}

/// Why `$ans.last` holds less than the whole result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastResultTruncation {
    /// The result went over `max_last_result_size`.
    OverBudget,
    /// The stream wasn't read to its end, so there may have been more of it.
    UnfinishedStream,
}

/// Stores `$ans.last` from code that can't hold on to the [`Stack`].
///
/// A stream on its way to display must be `'static`, so whatever captures it for `$ans.last`
/// keeps one of these, from [`Stack::last_result_sink`], to store the result when the stream ends.
#[derive(Debug)]
pub struct LastResultSink(Arc<Mutex<LastResultSlot>>);

impl LastResultSink {
    /// Install an already-budgeted `$ans.last` value (caller handled truncation).
    pub fn store(
        &self,
        value: Value,
        metadata: Option<PipelineMetadata>,
        truncation: Option<LastResultTruncation>,
    ) {
        LastResultSlot::with_locked(&self.0, |slot| slot.store(value, metadata, truncation));
    }

    /// Free the stored `$ans.last`, for a stream whose copy needs the room.
    pub fn clear_payload(&self) {
        LastResultSlot::with_locked(&self.0, LastResultSlot::clear_payload);
    }
}

/// Environment variables per overlay
pub type EnvVars = HashMap<String, HashMap<EnvName, Value>>;

/// A runtime value stack used during evaluation
///
/// A note on implementation:
///
/// We previously set up the stack in a traditional way, where stack frames had parents which would
/// represent other frames that you might return to when exiting a function.
///
/// While experimenting with blocks, we found that we needed to have closure captures of variables
/// seen outside of the blocks, so that they blocks could be run in a way that was both thread-safe
/// and followed the restrictions for closures applied to iterators. The end result left us with
/// closure-captured single stack frames that blocks could see.
///
/// Blocks make up the only scope and stack definition abstraction in Nushell. As a result, we were
/// creating closure captures at any point we wanted to have a Block value we could safely evaluate
/// in any context. This meant that the parents were going largely unused, with captured variables
/// taking their place. The end result is this, where we no longer have separate frames, but instead
/// use the Stack as a way of representing the local and closure-captured state.
#[derive(Debug, Clone)]
pub struct Stack {
    /// Variables
    pub vars: Vec<(VarId, Value)>,
    /// Pipeline metadata attached to variables (used for collected `$in`) so reads preserve
    /// `for_collect()` metadata without holding a second copy of the value.
    var_metadata: Vec<(VarId, PipelineMetadata)>,
    /// Environment variables arranged as a stack to be able to recover values from parent scopes
    pub env_vars: Vec<Arc<EnvVars>>,
    /// Tells which environment variables from engine state are hidden, per overlay.
    pub env_hidden: Arc<HashMap<String, HashSet<EnvName>>>,
    /// Tracks env vars hidden in this stack context to report repeated `hide-env` calls.
    ///
    /// This is separate from `env_hidden`: `env_hidden` controls runtime visibility for engine
    /// state values, while `env_hide_history` preserves command semantics for repeated hides.
    pub env_hide_history: Arc<HashMap<String, HashSet<EnvName>>>,
    /// List of active overlays
    pub active_overlays: Vec<String>,
    /// Argument stack for IR evaluation
    pub arguments: ArgumentStack,
    /// Error handler stack for IR evaluation
    pub error_handlers: ErrorHandlerStack,
    /// Number of nested custom command and closure calls that led to this stack.
    ///
    /// Block evaluation fails with `RecursionLimitReached` once this exceeds
    /// `$env.config.recursion_limit`, before deep recursion can overflow the Rust stack.
    pub recursion_count: u64,
    pub parent_stack: Option<Arc<Stack>>,
    /// Variables that have been deleted (this is used to hide values from parent stack lookups)
    pub parent_deletions: Vec<VarId>,
    /// Variables deleted in this stack
    pub deletions: Vec<VarId>,
    /// Locally updated config. Use [`.get_config()`](Self::get_config) to access correctly.
    pub config: Option<Arc<Config>>,
    pub(crate) out_dest: StackOutDest,
    /// When `true`, external processes spawned from this stack are detached from
    /// the controlling terminal, and empty stdin is `/dev/null` instead of inheriting
    /// the TTY. Used on completion threads so children cannot race reedline.
    pub suppress_stdin: bool,
    /// Whether `$env.LAST_EXIT_CODE` was set since this was last cleared: by an external, by a
    /// failure that `try` handled, or by an assignment. The REPL clears it before each line and
    /// sets the code to 0 after the line only when nothing set it. A callee stack starts without
    /// it and hands it back to its caller along with its environment.
    pub last_exit_code_written: bool,
    /// Whether the built-in table renderer ran on this stack during display.
    /// A custom renderer uses its own stack, even if it calls table itself.
    #[doc(hidden)]
    pub table_called: bool,
    /// Active block-local scope bindings (commands/modules), outer → inner.
    ///
    /// Pushed when evaluating a whole block via `eval_ir_block` (closures, custom commands).
    /// Used by `scope` together with [`Self::ir_scope_regions`].
    pub active_scope_bindings: Vec<Arc<ScopeBindings>>,
    /// Scope regions of the IR block currently being evaluated (inlined keyword bodies).
    pub ir_scope_regions: Vec<ScopeRegion>,
    /// Current program counter while evaluating IR (for matching [`Self::ir_scope_regions`]).
    pub ir_instruction_index: Option<usize>,
    /// Interactive last-result payload for [`LAST_VARIABLE_ID`] (e.g. `$ans`).
    ///
    /// Shared across parent/child stacks so REPL iterations (which use
    /// [`Stack::with_parent`]) can store and clear truncation warnings correctly.
    last_result: Arc<Mutex<LastResultSlot>>,
}

impl Default for Stack {
    fn default() -> Self {
        Self::new()
    }
}

impl Stack {
    /// Create a new stack.
    ///
    /// stdout and stderr will be set to [`OutDest::Inherit`]. So, if the last command is an external command,
    /// then its output will be forwarded to the terminal/stdio streams.
    ///
    /// Use [`Stack::collect_value`] afterwards if you need to evaluate an expression to a [`Value`]
    /// (as opposed to a [`PipelineData`](crate::PipelineData)).
    pub fn new() -> Self {
        Self {
            vars: Vec::new(),
            var_metadata: Vec::new(),
            env_vars: Vec::new(),
            env_hidden: Arc::new(HashMap::new()),
            env_hide_history: Arc::new(HashMap::new()),
            active_overlays: vec![DEFAULT_OVERLAY_NAME.to_string()],
            arguments: ArgumentStack::new(),
            error_handlers: ErrorHandlerStack::new(),
            recursion_count: 0,
            parent_stack: None,
            parent_deletions: vec![],
            deletions: vec![],
            config: None,
            out_dest: StackOutDest::new(),
            suppress_stdin: false,
            last_exit_code_written: false,
            table_called: false,
            active_scope_bindings: vec![],
            ir_scope_regions: vec![],
            ir_instruction_index: None,
            last_result: Arc::new(Mutex::new(LastResultSlot::default())),
        }
    }

    /// Create a new child stack from a parent.
    ///
    /// Changes from this child can be merged back into the parent with
    /// [`Stack::with_changes_from_child`]
    pub fn with_parent(parent: Arc<Stack>) -> Stack {
        Stack {
            // here we are still cloning environment variable-related information
            env_vars: parent.env_vars.clone(),
            env_hidden: parent.env_hidden.clone(),
            env_hide_history: parent.env_hide_history.clone(),
            active_overlays: parent.active_overlays.clone(),
            arguments: ArgumentStack::new(),
            error_handlers: ErrorHandlerStack::new(),
            recursion_count: parent.recursion_count,
            vars: vec![],
            var_metadata: vec![],
            parent_deletions: vec![],
            deletions: vec![],
            config: parent.config.clone(),
            out_dest: parent.out_dest.clone(),
            suppress_stdin: parent.suppress_stdin,
            last_exit_code_written: false,
            table_called: false,
            // Child inherits outer block bindings so nested `scope` still sees them.
            active_scope_bindings: parent.active_scope_bindings.clone(),
            // Nested IR evaluation installs its own regions/pc.
            ir_scope_regions: vec![],
            ir_instruction_index: None,
            // Share last-result with the parent (REPL uses with_parent every iteration).
            last_result: parent.last_result.clone(),
            parent_stack: Some(parent),
        }
    }

    /// Push block-local scope bindings for the duration of evaluating a whole block.
    pub fn push_scope_bindings(&mut self, bindings: Arc<ScopeBindings>) {
        self.active_scope_bindings.push(bindings);
    }

    /// Pop the most recently pushed whole-block scope bindings.
    pub fn pop_scope_bindings(&mut self) {
        let popped = self.active_scope_bindings.pop();
        debug_assert!(
            popped.is_some(),
            "pop_scope_bindings with empty active_scope_bindings (unbalanced push/pop)"
        );
    }

    /// Take an [`Arc`] parent, and a child, and apply all the changes from a child back to the parent.
    ///
    /// Here it is assumed that `child` was created by a call to [`Stack::with_parent`] with `parent`.
    ///
    /// For this to be performant and not clone `parent`, `child` should be the only other
    /// referencer of `parent`.
    pub fn with_changes_from_child(parent: Arc<Stack>, child: Stack) -> Stack {
        // we're going to drop the link to the parent stack on our new stack
        // so that we can unwrap the Arc as a unique reference
        drop(child.parent_stack);
        let mut unique_stack = Arc::unwrap_or_clone(parent);

        unique_stack
            .vars
            .retain(|(var, _)| !child.parent_deletions.contains(var));
        unique_stack
            .var_metadata
            .retain(|(var, _)| !child.parent_deletions.contains(var));
        for (var, value) in child.vars {
            unique_stack.add_var(var, value);
        }
        for (var, metadata) in child.var_metadata {
            unique_stack.remove_var_metadata(var);
            unique_stack.var_metadata.push((var, metadata));
        }
        unique_stack.env_vars = child.env_vars;
        unique_stack.env_hidden = child.env_hidden;
        unique_stack.env_hide_history = child.env_hide_history;
        unique_stack.active_overlays = child.active_overlays;
        unique_stack.config = child.config;
        // last_result is Arc-shared with the child; no merge needed.
        unique_stack
    }

    pub fn with_env(
        &mut self,
        env_vars: &[Arc<EnvVars>],
        env_hidden: &Arc<HashMap<String, HashSet<EnvName>>>,
    ) {
        // Do not clone the environment if it hasn't changed
        if self.env_vars.iter().any(|scope| !scope.is_empty()) {
            env_vars.clone_into(&mut self.env_vars);
        }

        if !self.env_hidden.is_empty() {
            self.env_hidden.clone_from(env_hidden);
        }
    }

    /// Lookup a variable, returning None if it is not present
    fn lookup_var(&self, var_id: VarId) -> Option<Value> {
        if var_id == LAST_VARIABLE_ID {
            return self.assemble_ans_record(Span::unknown());
        }

        for (id, val) in &self.vars {
            if var_id == *id {
                return Some(val.clone());
            }
        }

        if let Some(stack) = &self.parent_stack
            && !self.parent_deletions.contains(&var_id)
        {
            return stack.lookup_var(var_id);
        }
        None
    }

    fn with_last_result_slot<R>(&self, f: impl FnOnce(&LastResultSlot) -> R) -> R {
        match self.last_result.lock() {
            Ok(slot) => f(&slot),
            // Poison is rare; recover so `$ans` / capture do not hard-panic the REPL.
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    fn with_last_result_slot_mut<R>(&self, f: impl FnOnce(&mut LastResultSlot) -> R) -> R {
        LastResultSlot::with_locked(&self.last_result, f)
    }

    /// Handle for storing `$ans.last` later, without keeping this stack borrowed.
    pub fn last_result_sink(&self) -> LastResultSink {
        LastResultSink(self.last_result.clone())
    }

    /// Build the `$ans` record when the slot is present; otherwise `None` (→ `nothing`).
    ///
    /// Omits the `last` field entirely when no payload is stored (e.g. budget is `0`),
    /// so `$ans` is `{ exit_code, duration, command }` only. `command` is always included
    /// once the slot is present.
    fn assemble_ans_record(&self, span: Span) -> Option<Value> {
        self.with_last_result_slot(|slot| {
            if !slot.present {
                return None;
            }
            Some(match &slot.last {
                Some(last) => Value::record(
                    record! {
                        "last" => last.clone().with_span(span),
                        "exit_code" => Value::int(slot.exit_code, span),
                        "duration" => Value::duration(slot.duration_ns, span),
                        "command" => Value::string(slot.command.clone(), span),
                    },
                    span,
                ),
                None => Value::record(
                    record! {
                        "exit_code" => Value::int(slot.exit_code, span),
                        "duration" => Value::duration(slot.duration_ns, span),
                        "command" => Value::string(slot.command.clone(), span),
                    },
                    span,
                ),
            })
        })
    }

    /// Drop the entire `$ans` slot (full clear).
    pub fn clear_last_result(&mut self) {
        self.with_last_result_slot_mut(|slot| {
            if let Some(old) = slot.last.take() {
                drop(old);
            }
            *slot = LastResultSlot::default();
        });
    }

    /// Drop only `$ans.last` and its metadata/truncation flags, freeing payload memory.
    ///
    /// Leaves `present`, `exit_code`, `duration`, and `command` unchanged so a budget of
    /// `0` can still expose timing/exit status/source without retaining the pipeline value.
    pub fn clear_last_result_payload(&mut self) {
        self.with_last_result_slot_mut(LastResultSlot::clear_payload);
    }

    /// Store `value` as `$ans.last`, enforcing `budget` via truncation.
    ///
    /// When `budget == 0`, payload capture is disabled (clears `.last` only; exit code,
    /// duration, and `command` stay). Preserves pipeline `metadata` (e.g. `path_columns` used for
    /// `ls` coloring) so replaying `$ans.last` can match the original display.
    pub fn set_last_result(
        &mut self,
        value: Value,
        metadata: Option<PipelineMetadata>,
        budget: usize,
    ) {
        if budget == 0 {
            self.clear_last_result_payload();
            return;
        }

        let (stored, truncated) = truncate_value_to_budget(value, budget);
        let truncation = truncated.then_some(LastResultTruncation::OverBudget);
        self.with_last_result_slot_mut(|slot| slot.store(stored, metadata, truncation));
    }

    /// After a REPL user command finishes: refresh `$ans.exit_code`, `$ans.duration`,
    /// and `$ans.command`.
    ///
    /// `command` is the exact reedline buffer for this line (same text history stores).
    /// Always marks `$ans` present so every user-typed line gets exit code, duration,
    /// and source (empty Enter / auto-cd do not call this). When `budget == 0`, also
    /// drops `$ans.last` (and its memory) so the record is `{ exit_code, duration, command }`
    /// without a `last` field. When budget is positive, any `.last` already stored this
    /// line (or earlier) is kept.
    pub fn snapshot_ans_repl_metadata(
        &mut self,
        engine_state: &EngineState,
        duration: std::time::Duration,
        command: impl Into<String>,
    ) {
        let budget = self.get_config(engine_state).max_last_result_size_bytes();
        let exit_code = self
            .get_env_var(engine_state, "LAST_EXIT_CODE")
            .and_then(|v| v.as_int().ok())
            .unwrap_or(0);
        let duration_ns = i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX);
        let command = command.into();

        if budget == 0 {
            // Payload off: free `.last` memory before refreshing metadata.
            self.clear_last_result_payload();
        }

        self.with_last_result_slot_mut(|slot| {
            slot.exit_code = exit_code;
            slot.duration_ns = duration_ns;
            slot.command = command;
            slot.present = true;
        });
    }

    /// Pipeline metadata associated with the stored `$ans.last`, if any.
    pub fn last_result_metadata(&self) -> Option<PipelineMetadata> {
        self.with_last_result_slot(|slot| slot.metadata.clone())
    }

    /// Estimated memory size of the stored `$ans.last` payload (`0` if unset).
    pub fn last_result_memory_size(&self) -> usize {
        self.with_last_result_slot(|slot| slot.last.as_ref().map(|v| v.memory_size()).unwrap_or(0))
    }

    /// Marker key in [`PipelineMetadata::custom`] identifying pipeline data loaded from `$ans`.
    ///
    /// Used so IR cell-path follow only reattaches last-result metadata for `$ans.last`,
    /// not every unrelated record field named `last`.
    pub const ANS_LAST_RESULT_METADATA_KEY: &str = "ans_last_result";

    /// Build [`PipelineData`] for `$ans`, restoring stored pipeline metadata on the record
    /// so `$ans.last` cell-path access can reattach it (see IR `FollowCellPath`).
    pub fn last_result_pipeline_data(&self, span: Span) -> PipelineData {
        let mut metadata = self.last_result_metadata().unwrap_or_default();
        // Mark so FollowCellPath can reattach payload metadata only for `$ans.*`.
        metadata
            .custom
            .insert(Self::ANS_LAST_RESULT_METADATA_KEY, Value::bool(true, span));
        let value = self
            .assemble_ans_record(span)
            .unwrap_or_else(|| Value::nothing(span));
        PipelineData::value(value, Some(metadata))
    }

    /// Whether the currently stored `$ans.last` was truncated.
    pub fn last_result_was_truncated(&self) -> bool {
        self.with_last_result_slot(|slot| slot.truncation.is_some())
    }

    /// On `$ans` access after a truncated store: schedule a warning for after output prints.
    ///
    /// Does not print anything. Call [`Self::take_last_result_warn_deferred`] after display
    /// so the truncated value is shown first, then the warning.
    pub fn defer_last_result_truncation_warning(&self) {
        self.with_last_result_slot_mut(|slot| {
            if slot.warn_pending {
                slot.warn_pending = false;
                slot.warn_deferred = true;
            }
        });
    }

    /// Whether a truncation warning is waiting to be shown after print (does not clear).
    pub fn last_result_warn_pending(&self) -> bool {
        self.with_last_result_slot(|slot| slot.warn_pending)
    }

    /// Take the deferred truncation warning flag (clears it).
    ///
    /// Returns `true` once after a truncated `$ans` was accessed; intended to be called
    /// after the pipeline has been printed so the warning appears below the data.
    pub fn take_last_result_warn_deferred(&self) -> bool {
        self.with_last_result_slot_mut(|slot| std::mem::take(&mut slot.warn_deferred))
    }

    /// Report a deferred last-result truncation warning, if any.
    ///
    /// Prefer calling this after printing so output is not scrolled away by the warning.
    pub fn flush_last_result_truncation_warning(&self, engine_state: &EngineState, span: Span) {
        if self.take_last_result_warn_deferred()
            && let Some(warning) = self.last_result_truncation_warning(engine_state, span)
        {
            report_shell_warning(Some(self), engine_state, &warning);
        }
    }

    /// The warning that says why the stored `$ans.last` is short, if it is.
    pub fn last_result_truncation_warning(
        &self,
        engine_state: &EngineState,
        span: Span,
    ) -> Option<crate::ShellWarning> {
        let truncation = self.with_last_result_slot(|slot| slot.truncation)?;
        Some(match truncation {
            LastResultTruncation::OverBudget => crate::ShellWarning::LastResultTruncated {
                span,
                limit_bytes: self.get_config(engine_state).max_last_result_size_bytes(),
                help: Some(format!(
                    "Increase $env.config.max_last_result_size or use a smaller command result. Variable name is `${}`.",
                    crate::LAST_RESULT_VAR_NAME
                )),
                // EveryUse: once-per-access is handled by warn_pending/warn_deferred flags.
                report_mode: crate::ReportMode::EveryUse,
            },
            LastResultTruncation::UnfinishedStream => crate::ShellWarning::LastResultIncomplete,
        })
    }

    /// Lookup a variable, erroring if it is not found
    ///
    /// The passed-in span will be used to tag the value
    pub fn get_var(&self, var_id: VarId, span: Span) -> Result<Value, ShellError> {
        match self.lookup_var(var_id) {
            Some(v) => Ok(v.with_span(span)),
            // Unset last-result behaves like `nothing` rather than a missing variable.
            None if var_id == LAST_VARIABLE_ID => Ok(Value::nothing(span)),
            None => Err(ShellError::VariableNotFoundAtRuntime { span }),
        }
    }

    /// Lookup a variable, erroring if it is not found
    ///
    /// While the passed-in span will be used for errors, the returned value
    /// has the span from where it was originally defined
    pub fn get_var_with_origin(&self, var_id: VarId, span: Span) -> Result<Value, ShellError> {
        match self.lookup_var(var_id) {
            Some(v) => Ok(v),
            None => {
                if var_id == NU_VARIABLE_ID || var_id == ENV_VARIABLE_ID {
                    return Err(ShellError::Generic(GenericError::new(
                        "Built-in variables `$env` and `$nu` have no metadata",
                        "no metadata available",
                        span,
                    )));
                }
                Err(ShellError::VariableNotFoundAtRuntime { span })
            }
        }
    }

    /// Get the local config if set, otherwise the config from the engine state.
    ///
    /// This is the canonical way to get [`Config`] when [`Stack`] is available.
    pub fn get_config(&self, engine_state: &EngineState) -> Arc<Config> {
        self.config
            .clone()
            .unwrap_or_else(|| engine_state.config.clone())
    }

    /// Update the local config with the config stored in the `config` environment variable. Run
    /// this after assigning to `$env.config`.
    ///
    /// The config will be updated with successfully parsed values even if an error occurs.
    pub fn update_config(&mut self, engine_state: &EngineState) -> Result<(), ShellError> {
        if let Some(value) = self.get_env_var(engine_state, "config") {
            let old = self.get_config(engine_state);
            let mut config = (*old).clone();
            let result = config.update_from_value_with_options(
                &old,
                value,
                engine_state.history_locked_after_startup,
            );
            let hook_errors = self.misspelled_env_change_hooks(engine_state, &old, &config);
            // The config value is modified by the update, so we should add it again
            let name = self.get_env_var_name(engine_state, "config").into_owned();
            self.add_env_var(name, config.clone().into_value(value.span()));
            self.config = Some(config.into());
            for error in &hook_errors {
                report_shell_error(Some(self), engine_state, error);
            }
            if let Some(warning) = result? {
                report_shell_warning(Some(self), engine_state, &warning);
            }
        } else {
            self.config = None;
        }
        Ok(())
    }

    /// An error for each `env_change` hook that `new` adds to `old` under a name no environment
    /// variable has, while one has it in another case. Where names are case-sensitive such a hook
    /// never runs, which would otherwise go unnoticed. There are none where names ignore case.
    fn misspelled_env_change_hooks(
        &self,
        engine_state: &EngineState,
        old: &Config,
        new: &Config,
    ) -> Vec<ShellError> {
        let added = new.hooks.env_change.iter().filter(|(name, _)| {
            !old.hooks.env_change.contains_key(*name)
                && !self.has_env_var(engine_state, name.as_str())
        });
        added
            .filter_map(|(hook, hooks)| {
                let hook = hook.as_str();
                let names = self.get_env_var_names(engine_state);
                let existing = names.iter().find(|name| name.eq_ignore_ascii_case(hook))?;
                Some(ShellError::Generic(
                    GenericError::new(
                        format!("The `env_change` hook for `{hook}` will not run"),
                        format!("no environment variable is named `{hook}`"),
                        hooks.first()?.span(),
                    )
                    .with_help(format!(
                        "Environment variable names are case-sensitive on this platform, and the \
                         variable is `{existing}`. Use `$env.config.hooks.env_change.{existing}`."
                    )),
                ))
            })
            .collect()
    }

    pub fn add_var(&mut self, var_id: VarId, value: Value) {
        self.remove_var_metadata(var_id);
        //self.vars.insert(var_id, value);
        for (id, val) in &mut self.vars {
            if *id == var_id {
                *val = value;
                return;
            }
        }
        self.vars.push((var_id, value));
    }

    /// Store `value` for `var_id`, keeping optional `for_collect()` pipeline metadata alongside
    /// it without duplicating the value (used for collected `$in`).
    pub fn add_var_with_metadata(
        &mut self,
        var_id: VarId,
        value: Value,
        metadata: Option<PipelineMetadata>,
    ) {
        self.add_var(var_id, value);
        if let Some(metadata) = metadata {
            self.var_metadata.push((var_id, metadata));
        }
    }

    /// Return the pipeline metadata stored alongside `var_id`, if any.
    pub fn get_var_metadata(&self, var_id: VarId) -> Option<PipelineMetadata> {
        if let Some((_, metadata)) = self.var_metadata.iter().find(|(id, _)| *id == var_id) {
            return Some(metadata.clone());
        }
        if self.vars.iter().any(|(id, _)| *id == var_id) {
            return None;
        }
        if let Some(parent) = &self.parent_stack
            && !self.parent_deletions.contains(&var_id)
        {
            return parent.get_var_metadata(var_id);
        }
        None
    }

    fn remove_var_metadata(&mut self, var_id: VarId) {
        if let Some(idx) = self.var_metadata.iter().position(|(id, _)| *id == var_id) {
            self.var_metadata.remove(idx);
        }
    }

    /// Return a mutable reference to a variable's value for in-place mutation.
    ///
    /// Looks up the variable in the current stack frame first. If not found, pulls it
    /// from the parent chain into the current frame (cloning it once). This enables
    /// zero-clone mutation for local `mut` variables: use `get_var_mut` + mutate instead
    /// of `lookup_var` (clone) + mutate + `add_var` (move back).
    pub fn get_var_mut(&mut self, var_id: VarId) -> Option<&mut Value> {
        // Use index-based access to avoid conflicting mutable borrows
        if let Some(pos) = self.vars.iter().position(|(id, _)| var_id == *id) {
            return Some(&mut self.vars[pos].1);
        }
        // Check parent chain
        if let Some(parent) = &self.parent_stack
            && !self.parent_deletions.contains(&var_id)
        {
            let value = parent.lookup_var(var_id)?;
            self.vars.push((var_id, value));
            return self.vars.last_mut().map(|(_, val)| val);
        }
        None
    }

    /// Upsert a cell path on a variable in place (shared by AST and IR assignment paths).
    ///
    /// Errors with [`ShellError::VariableNotFoundAtRuntime`] if the variable is not on
    /// this stack or its parent chain.
    pub fn upsert_var_cell_path(
        &mut self,
        var_id: VarId,
        members: &[PathMember],
        new_value: Value,
        span: Span,
    ) -> Result<(), ShellError> {
        let value = self
            .get_var_mut(var_id)
            .ok_or(ShellError::VariableNotFoundAtRuntime { span })?;
        value.upsert_data_at_cell_path(members, new_value)
    }

    pub fn remove_var(&mut self, var_id: VarId) {
        self.remove_var_metadata(var_id);
        for (idx, (id, _)) in self.vars.iter().enumerate() {
            if *id == var_id {
                self.vars.remove(idx);
                break;
            }
        }
        // even if we did have it in the original layer, we need to make sure to remove it here
        // as well (since the previous update might have simply hid the parent value)
        if self.parent_stack.is_some() {
            self.parent_deletions.push(var_id);
        }
        self.deletions.push(var_id);
    }

    pub fn add_env_var(&mut self, var: String, value: Value) {
        if let Some(last_overlay) = self.active_overlays.last().cloned() {
            self.add_env_var_to_overlay(last_overlay, EnvName::from(var), value);
        } else {
            // TODO: Remove panic
            panic!("internal error: no active overlay");
        }
    }

    /// Sets `env_name` in `overlay` in the innermost scope.
    fn add_env_var_to_overlay(&mut self, overlay: String, env_name: EnvName, value: Value) {
        self.clear_env_var_marks_in_active_overlay(&overlay, &env_name);

        if let Some(scope) = self.env_vars.last_mut() {
            let scope = Arc::make_mut(scope);
            if let Some(env_vars) = scope.get_mut(&overlay) {
                env_vars.insert(env_name, value);
            } else {
                scope.insert(overlay, [(env_name, value)].into_iter().collect());
            }
        } else {
            self.env_vars.push(Arc::new(
                [(overlay, [(env_name, value)].into_iter().collect())]
                    .into_iter()
                    .collect(),
            ));
        }
    }

    /// Puts back a value of `name` saved while `overlay` was the topmost overlay, or removes
    /// `name` when `value` is `None`.
    ///
    /// The value goes into `overlay`, and `name` is removed from every active overlay above it.
    /// Overlays activated since the save (for example by `overlay use`) then don't hide the
    /// restored value, and hiding them later doesn't take it away. If `overlay` is no longer
    /// active, the topmost overlay is used instead, and `name` is also removed from `overlay`
    /// so that activating it again doesn't bring back the value it held.
    pub fn restore_env_var(
        &mut self,
        engine_state: &EngineState,
        overlay: &str,
        name: &str,
        value: Option<Value>,
    ) {
        let saved_position = self
            .active_overlays
            .iter()
            .position(|active| active == overlay);
        let Some(position) = saved_position.or_else(|| self.active_overlays.len().checked_sub(1))
        else {
            return;
        };
        let env_name = EnvName::from(name);

        // `overlay` and the overlays above it, plus `overlay` itself if it was hidden
        let hidden_overlay = saved_position.is_none().then_some(overlay);
        let overlays = self.active_overlays[position..]
            .iter()
            .map(String::as_str)
            .chain(hidden_overlay);
        for overlay in overlays {
            for scope in &mut self.env_vars {
                if let Some(env_vars) = Arc::make_mut(scope).get_mut(overlay) {
                    env_vars.remove(&env_name);
                }
            }
        }

        match value {
            Some(value) => {
                let overlay = self.active_overlays[position].clone();
                self.add_env_var_to_overlay(overlay, env_name, value);
            }
            // A copy that is still visible lives below `overlay` or in `engine_state`.
            None => {
                self.remove_env_var(engine_state, name);
            }
        }
    }

    fn clear_env_var_marks_in_active_overlay(&mut self, overlay: &str, env_name: &EnvName) {
        if let Some(env_hidden) = Arc::make_mut(&mut self.env_hidden).get_mut(overlay) {
            // Re-assigning re-activates a previously hidden env var in this overlay.
            env_hidden.remove(env_name);
        }

        if let Some(hide_history) = Arc::make_mut(&mut self.env_hide_history).get_mut(overlay) {
            hide_history.remove(env_name);
        }
    }

    pub fn set_last_exit_code(&mut self, code: i32, span: Span) {
        self.add_env_var("LAST_EXIT_CODE".into(), Value::int(code.into(), span));
        self.last_exit_code_written = true;
    }

    pub fn set_last_error(&mut self, error: &ShellError) {
        if let Some(code) = error.external_exit_code() {
            self.set_last_exit_code(code.item, code.span);
        } else if let Some(code) = error.exit_code() {
            self.set_last_exit_code(code, Span::unknown());
        }
    }

    pub fn last_overlay_name(&self) -> Result<String, ShellError> {
        self.active_overlays
            .last()
            .cloned()
            .ok_or_else(|| ShellError::NushellFailed {
                msg: "No active overlay".into(),
            })
    }

    /// Like [`captures_to_stack_preserve_out_dest`](Self::captures_to_stack_preserve_out_dest), but sets the new scope up to collect output into a Value.
    pub fn captures_to_stack(&self, captures: Vec<(VarId, Value)>) -> Stack {
        self.captures_to_stack_preserve_out_dest(captures)
            .collect_value()
    }

    /// Creates a derived stack for a new scope, with the given captures.
    ///
    /// The caller is retained as [`Self::parent_stack`] so outer variables remain visible to
    /// `scope variables` (and other stack lookups that walk parents). Captured values are still
    /// copied onto this stack for isolation of the closure’s own locals.
    ///
    /// Every closure call builds its stack here, so this is where a closure call adds one to
    /// [`Self::recursion_count`].
    pub fn captures_to_stack_preserve_out_dest(&self, captures: Vec<(VarId, Value)>) -> Stack {
        let var_metadata = captures
            .iter()
            .filter_map(|(id, _)| self.get_var_metadata(*id).map(|m| (*id, m)))
            .collect();
        let env_vars = self.env_vars_for_callee();

        Stack {
            vars: captures,
            var_metadata,
            env_vars,
            env_hidden: self.env_hidden.clone(),
            env_hide_history: self.env_hide_history.clone(),
            active_overlays: self.active_overlays.clone(),
            arguments: ArgumentStack::new(),
            error_handlers: ErrorHandlerStack::new(),
            // A closure body is a nested call like a custom command body, so it counts toward
            // the recursion limit. Stack overflows are not recoverable in Rust.
            recursion_count: self.recursion_count + 1,
            // Keep the caller as parent so global/outer locals stay nameable for `scope`
            // (values are still resolved via the parent chain when not captured).
            parent_stack: Some(self.parent_snapshot()),
            parent_deletions: vec![],
            deletions: vec![],
            config: self.config.clone(),
            out_dest: self.out_dest.clone(),
            suppress_stdin: self.suppress_stdin,
            last_exit_code_written: false,
            table_called: false,
            // Inherit caller block bindings so nested closures still see outer local defs.
            active_scope_bindings: self.active_scope_bindings.clone(),
            ir_scope_regions: vec![],
            ir_instruction_index: None,
            // Share last-result so closures can still read `$ans`.
            last_result: self.last_result.clone(),
        }
    }

    /// This stack's environment scopes plus a new, empty one for a callee to write into.
    fn env_vars_for_callee(&self) -> Vec<Arc<EnvVars>> {
        // Sized up front: cloning and then pushing would allocate twice on every call.
        let mut env_vars = Vec::with_capacity(self.env_vars.len() + 1);
        env_vars.extend_from_slice(&self.env_vars);
        env_vars.push(Arc::new(HashMap::new()));
        env_vars
    }

    /// A copy of this stack to keep as a callee's [`Self::parent_stack`].
    fn parent_snapshot(&self) -> Arc<Stack> {
        self.parent_with_vars(self.vars.clone(), self.var_metadata.clone())
    }

    /// This stack as a callee's [`Self::parent_stack`], holding `vars` as its variables.
    ///
    /// The parent chain is only read for variables: [`Self::lookup_var`] (including `$ans`),
    /// [`Self::get_var_mut`], and `scope variables`, which also checks the deletions. So the
    /// parent keeps the variables, the deletions, the chain above it and the shared `$ans` slot,
    /// and leaves out the environment, overlays, arguments and output destinations that a full
    /// clone would copy on every custom command and closure call.
    fn parent_with_vars(
        &self,
        vars: Vec<(VarId, Value)>,
        var_metadata: Vec<(VarId, PipelineMetadata)>,
    ) -> Arc<Stack> {
        Arc::new(Stack {
            vars,
            var_metadata,
            env_vars: Vec::new(),
            env_hidden: self.env_hidden.clone(),
            env_hide_history: self.env_hide_history.clone(),
            active_overlays: Vec::new(),
            arguments: ArgumentStack::new(),
            error_handlers: ErrorHandlerStack::new(),
            recursion_count: self.recursion_count,
            parent_stack: self.parent_stack.clone(),
            parent_deletions: self.parent_deletions.clone(),
            deletions: self.deletions.clone(),
            config: None,
            out_dest: StackOutDest::new(),
            suppress_stdin: self.suppress_stdin,
            last_exit_code_written: false,
            table_called: false,
            active_scope_bindings: Vec::new(),
            ir_scope_regions: Vec::new(),
            ir_instruction_index: None,
            last_result: self.last_result.clone(),
        })
    }

    pub fn gather_captures(&self, engine_state: &EngineState, captures: &[(VarId, Span)]) -> Stack {
        let mut callee = self.gather_captures_without_parent(engine_state, captures);
        callee.parent_stack = Some(self.parent_snapshot());
        callee
    }

    /// Like [`Self::gather_captures`], but the callee gets no [`Self::parent_stack`].
    ///
    /// For a call that finishes before this stack is used again: [`Self::lend_vars`] then makes
    /// this stack the parent without copying its variables.
    pub fn gather_captures_without_parent(
        &self,
        engine_state: &EngineState,
        captures: &[(VarId, Span)],
    ) -> Stack {
        let mut vars = Vec::with_capacity(captures.len());
        let mut var_metadata = Vec::new();

        let fake_span = Span::new(0, 0);

        for (capture, _) in captures {
            // Note: this assumes we have calculated captures correctly and that commands
            // that take in a var decl will manually set this into scope when running the blocks
            // Keep the span the value was defined with, so `metadata $x` in a closure inside the
            // block still points at the definition.
            if let Ok(value) = self.get_var_with_origin(*capture, fake_span) {
                vars.push((*capture, value));
                if let Some(metadata) = self.get_var_metadata(*capture) {
                    var_metadata.push((*capture, metadata));
                }
            } else if let Some(const_val) = &engine_state.get_var(*capture).const_val {
                vars.push((*capture, const_val.clone()));
            }
        }

        let env_vars = self.env_vars_for_callee();

        Stack {
            vars,
            var_metadata,
            env_vars,
            env_hidden: self.env_hidden.clone(),
            env_hide_history: self.env_hide_history.clone(),
            active_overlays: self.active_overlays.clone(),
            arguments: ArgumentStack::new(),
            error_handlers: ErrorHandlerStack::new(),
            recursion_count: self.recursion_count,
            parent_stack: None,
            parent_deletions: vec![],
            deletions: vec![],
            config: self.config.clone(),
            out_dest: self.out_dest.clone(),
            suppress_stdin: self.suppress_stdin,
            last_exit_code_written: false,
            table_called: false,
            // Inherit caller block bindings so nested closures still see outer local defs.
            active_scope_bindings: self.active_scope_bindings.clone(),
            ir_scope_regions: vec![],
            ir_instruction_index: None,
            // Share last-result so closures can still read `$ans`.
            last_result: self.last_result.clone(),
        }
    }

    /// Make this stack `callee`'s [`Self::parent_stack`] by moving its variables there instead of
    /// copying them.
    ///
    /// The callee only reads them (for `scope variables` and lookups that walk the parents), so
    /// while it runs, this stack has no variables of its own. Run the callee through
    /// [`LentVars::callee`]; dropping the guard gives the variables back, also when the callee
    /// panics and the panic is caught.
    pub fn lend_vars<'a>(&'a mut self, callee: &'a mut Stack) -> LentVars<'a> {
        let vars = std::mem::take(&mut self.vars);
        let var_metadata = std::mem::take(&mut self.var_metadata);
        callee.parent_stack = Some(self.parent_with_vars(vars, var_metadata));
        LentVars {
            caller: self,
            callee,
        }
    }

    /// Flatten the env var scope frames into one frame, with each variable in it once (see
    /// `merge_env_vars`)
    pub fn get_env_vars(&self, engine_state: &EngineState) -> HashMap<String, Value> {
        merge_env_vars(self.env_var_layers(engine_state))
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect()
    }

    /// Every visible env var, oldest layer first: the engine state's overlays, then the stack's
    /// scopes. A variable set in several layers comes up once for each.
    fn env_var_layers<'a>(
        &'a self,
        engine_state: &'a EngineState,
    ) -> impl Iterator<Item = (&'a EnvName, &'a Value)> {
        self.active_overlays
            .iter()
            .filter_map(|overlay| Some((overlay, engine_state.env_vars.get(overlay)?)))
            .flat_map(move |(overlay, env_vars)| {
                env_vars
                    .iter()
                    .filter(move |(name, _)| !self.is_env_hidden_in_overlay(overlay, name))
            })
            .chain(self.stack_env_var_layers())
    }

    /// The stack's part of [`Self::env_var_layers`]
    fn stack_env_var_layers(&self) -> impl Iterator<Item = (&EnvName, &Value)> {
        self.env_vars
            .iter()
            .flat_map(move |scope| {
                self.active_overlays
                    .iter()
                    .filter_map(move |overlay| scope.get(overlay))
            })
            .flatten()
    }

    /// Get flattened environment variables only from the stack
    pub fn get_stack_env_vars(&self) -> HashMap<String, Value> {
        merge_env_vars(self.stack_env_var_layers())
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect()
    }

    /// Flatten environment variables from the given stack scopes (outer to inner, bottom overlay
    /// to top overlay), deduplicating keys via [`EnvName`], which compares names as the platform
    /// does, so newer scopes and overlays deterministically overwrite earlier values and spellings.
    pub fn get_env_vars_from_scopes(&self, scopes: &[Arc<EnvVars>]) -> HashMap<EnvName, Value> {
        let mut result: HashMap<EnvName, Value> = HashMap::new();

        for scope in scopes {
            for active_overlay in self.active_overlays.iter() {
                if let Some(env_vars) = scope.get(active_overlay) {
                    for (k, v) in env_vars {
                        result.remove(k);
                        result.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        result
    }

    /// Get flattened environment variables only from the stack and one overlay
    pub fn get_stack_overlay_env_vars(&self, overlay_name: &str) -> HashMap<String, Value> {
        if !self.active_overlays.iter().any(|name| name == overlay_name) {
            return HashMap::new();
        }
        let layers = self
            .env_vars
            .iter()
            .filter_map(|scope| scope.get(overlay_name));
        merge_env_vars(layers.flatten())
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect()
    }

    /// Get hidden envs, but without envs defined previously in `excluded_overlay_name`.
    pub fn get_hidden_env_vars(
        &self,
        excluded_overlay_name: &str,
        engine_state: &EngineState,
    ) -> HashMap<String, Value> {
        let mut result = HashMap::new();

        for overlay_name in self.active_overlays.iter().rev() {
            if overlay_name == excluded_overlay_name {
                continue;
            }
            if let Some(env_names) = self.env_hidden.get(overlay_name) {
                for n in env_names {
                    if result.contains_key(n.as_str()) {
                        continue;
                    }
                    // get env value.
                    if let Some(Some(v)) = engine_state
                        .env_vars
                        .get(overlay_name)
                        .map(|env_vars| env_vars.get(n))
                    {
                        result.insert(n.as_str().to_string(), v.clone());
                    }
                }
            }
        }
        result
    }

    /// Same as get_env_vars, but returns only the names as a HashSet
    pub fn get_env_var_names(&self, engine_state: &EngineState) -> HashSet<String> {
        merge_env_vars(self.env_var_layers(engine_state))
            .map(|(name, _)| name.to_string())
            .collect()
    }

    /// Get an environment variable's existing spelling, if any.
    pub fn get_env_var_name<'a>(&self, engine_state: &EngineState, name: &'a str) -> Cow<'a, str> {
        self.env_vars
            .iter()
            .rev()
            .chain(std::iter::once(&engine_state.env_vars))
            .flat_map(|overlays| {
                self.active_overlays
                    .iter()
                    .rev()
                    .filter_map(|overlay| overlays.get(overlay))
            })
            .find_map(|map| {
                if map.contains_key(&EnvName::from(name)) {
                    map.keys()
                        .find(|key| env_var_eq(key.as_str(), name))
                        .map(|key| Cow::Owned(key.as_str().to_owned()))
                } else {
                    None
                }
            })
            .unwrap_or(Cow::Borrowed(name))
    }

    pub fn get_env_var<'a>(
        &'a self,
        engine_state: &'a EngineState,
        name: &str,
    ) -> Option<&'a Value> {
        let env_name = EnvName::from(name);

        for scope in self.env_vars.iter().rev() {
            for active_overlay in self.active_overlays.iter().rev() {
                if let Some(env_vars) = scope.get(active_overlay)
                    && let Some(v) = env_vars.get(&env_name)
                {
                    return Some(v);
                }
            }
        }

        for active_overlay in self.active_overlays.iter().rev() {
            if !self.is_env_hidden_in_overlay(active_overlay, &env_name)
                && let Some(env_vars) = engine_state.env_vars.get(active_overlay)
                && let Some(v) = env_vars.get(&env_name)
            {
                return Some(v);
            }
        }
        None
    }

    pub fn has_env_var(&self, engine_state: &EngineState, name: &str) -> bool {
        self.find_visible_env_var_overlay(engine_state, &EnvName::from(name))
            .is_some()
    }

    /// Removes `name` from the stack. If it was not on the stack and lives in `engine_state`,
    /// marks it hidden in `env_hidden`. Returns `true` if the variable was found and removed.
    ///
    /// Use this for temporary bookkeeping removals (e.g. `FILE_PWD`, canary variables) where
    /// the goal is to clean up a stack-level value without necessarily hiding the engine-state
    /// baseline. Use [`Self::hide_env_var`] when the intent is to make the variable invisible
    /// to subsequent lookups (e.g. `hide-env`).
    pub fn remove_env_var(&mut self, engine_state: &EngineState, name: &str) -> bool {
        let env_name = EnvName::from(name);

        self.remove_env_var_from_stack(&env_name)
            || self.hide_engine_state_env_var(engine_state, &env_name)
    }

    /// Removes the topmost stack-level entry for `env_name` and returns `true` if one was found.
    /// Does not affect `env_hidden`; use [`Self::hide_env_var`] for full hiding semantics.
    fn remove_env_var_from_stack(&mut self, env_name: &EnvName) -> bool {
        for scope in self.env_vars.iter_mut().rev() {
            for active_overlay in self.active_overlays.iter().rev() {
                if scope
                    .get(active_overlay)
                    .is_some_and(|env_vars| env_vars.contains_key(env_name))
                    && let Some(env_vars) = Arc::make_mut(scope).get_mut(active_overlay)
                    && env_vars.remove(env_name).is_some()
                {
                    return true;
                }
            }
        }
        false
    }

    /// Finds the active overlay that currently provides `env_name`, following the same
    /// lookup order as [`Self::get_env_var`]: innermost-to-outermost stack scopes first,
    /// then `engine_state`, checking active overlays from top to bottom at each level.
    fn find_visible_env_var_overlay(
        &self,
        engine_state: &EngineState,
        env_name: &EnvName,
    ) -> Option<String> {
        for scope in self.env_vars.iter().rev() {
            for active_overlay in self.active_overlays.iter().rev() {
                if scope
                    .get(active_overlay)
                    .is_some_and(|env_vars| env_vars.contains_key(env_name))
                {
                    return Some(active_overlay.clone());
                }
            }
        }

        for active_overlay in self.active_overlays.iter().rev() {
            if !self.is_env_hidden_in_overlay(active_overlay, env_name)
                && engine_state
                    .env_vars
                    .get(active_overlay)
                    .is_some_and(|env_vars| env_vars.contains_key(env_name))
            {
                return Some(active_overlay.clone());
            }
        }

        None
    }

    /// Removes `env_name` from every stack scope in `overlay` and returns `true` if at least one
    /// entry was removed.
    fn remove_env_var_from_overlay_scopes(&mut self, overlay: &str, env_name: &EnvName) -> bool {
        let mut removed = false;
        for scope in self.env_vars.iter_mut().rev() {
            if scope
                .get(overlay)
                .is_some_and(|env_vars| env_vars.contains_key(env_name))
                && let Some(env_vars) = Arc::make_mut(scope).get_mut(overlay)
                && env_vars.remove(env_name).is_some()
            {
                removed = true;
            }
        }
        removed
    }

    /// Marks `env_name` as hidden in `env_hidden` for the active overlay where it exists in
    /// `engine_state`.
    ///
    /// Returns `true` only when the baseline variable exists and was newly hidden.
    fn hide_engine_state_env_var(
        &mut self,
        engine_state: &EngineState,
        env_name: &EnvName,
    ) -> bool {
        let Some(overlay_containing_env_var) = self
            .active_overlays
            .iter()
            .rev()
            .find(|active_overlay| {
                engine_state
                    .env_vars
                    .get(active_overlay.as_str())
                    .is_some_and(|env_vars| env_vars.contains_key(env_name))
            })
            .cloned()
        else {
            return false;
        };

        self.hide_engine_state_env_var_in_overlay(
            engine_state,
            &overlay_containing_env_var,
            env_name,
        )
    }

    /// Marks `env_name` as hidden in `env_hidden` for `overlay` if it exists in
    /// `engine_state.env_vars[overlay]` and is not already hidden there.
    ///
    /// Returns `true` only when the baseline variable exists and was newly hidden.
    fn hide_engine_state_env_var_in_overlay(
        &mut self,
        engine_state: &EngineState,
        overlay: &str,
        env_name: &EnvName,
    ) -> bool {
        if !engine_state
            .env_vars
            .get(overlay)
            .is_some_and(|env_vars| env_vars.contains_key(env_name))
        {
            return false;
        }

        if self.is_env_hidden_in_overlay(overlay, env_name) {
            return false;
        }

        Arc::make_mut(&mut self.env_hidden)
            .entry(overlay.to_string())
            .or_default()
            .insert(env_name.clone());
        true
    }

    /// Records that `env_name` has been hidden in `overlay`.
    fn record_env_var_hide_in_overlay(&mut self, overlay: &str, env_name: &EnvName) {
        Arc::make_mut(&mut self.env_hide_history)
            .entry(overlay.to_string())
            .or_default()
            .insert(env_name.clone());
    }

    fn is_env_var_hide_recorded(&self, env_name: &EnvName) -> bool {
        self.active_overlays
            .iter()
            .rev()
            .filter_map(|overlay| self.env_hide_history.get(overlay))
            .any(|hidden_vars| hidden_vars.contains(env_name))
    }

    fn is_env_hidden_in_overlay(&self, overlay: &str, env_name: &EnvName) -> bool {
        self.env_hidden
            .get(overlay)
            .is_some_and(|hidden_vars| hidden_vars.contains(env_name))
    }

    /// Returns `true` if `env_name` is visible in `overlay` (either in any stack scope or
    /// unhidden in `engine_state`).
    pub fn has_env_var_in_overlay(
        &self,
        engine_state: &EngineState,
        overlay: &str,
        env_name: &EnvName,
    ) -> bool {
        if self.env_vars.iter().rev().any(|scope| {
            scope
                .get(overlay)
                .is_some_and(|env_vars| env_vars.contains_key(env_name))
        }) {
            return true;
        }

        !self.is_env_hidden_in_overlay(overlay, env_name)
            && engine_state
                .env_vars
                .get(overlay)
                .is_some_and(|env_vars| env_vars.contains_key(env_name))
    }

    /// Returns `true` if `name` was hidden in this stack context (e.g. by `hide-env`), either by
    /// masking an `engine_state` baseline value or by removing a stack-level value.
    ///
    /// A variable that was re-added after being hidden is still reported as hidden here, so only
    /// use this after a failed lookup to distinguish "hidden" from "never set".
    pub fn is_env_var_hidden(&self, name: &str) -> bool {
        let env_name = EnvName::from(name);

        self.active_overlays
            .iter()
            .rev()
            .any(|overlay| self.is_env_hidden_in_overlay(overlay, &env_name))
            || self.is_env_var_hide_recorded(&env_name)
    }

    /// Hides `env_name` across all stack scopes and `engine_state` for a specific `overlay`.
    /// Returns `true` if an entry was removed from the stack or newly masked in `engine_state`.
    pub fn hide_env_var_in_overlay(
        &mut self,
        engine_state: &EngineState,
        overlay: &str,
        env_name: &EnvName,
    ) -> bool {
        let removed_from_stack = self.remove_env_var_from_overlay_scopes(overlay, env_name);
        let hidden_in_engine_state =
            self.hide_engine_state_env_var_in_overlay(engine_state, overlay, env_name);

        if removed_from_stack || hidden_in_engine_state {
            self.record_env_var_hide_in_overlay(overlay, env_name);
            true
        } else {
            false
        }
    }

    /// Hides `name` in the topmost active overlay where it is currently visible so that it is
    /// removed from all stack scopes in that overlay and masked from `engine_state` if present
    /// there. Returns `true` if the variable was found and hidden.
    ///
    /// This is the correct method for `hide-env` and `redirect_env`; it ensures that hiding a
    /// variable after re-assigning it in a nested scope (e.g. `def --env`, `do`, `with-env`)
    /// or after a previous REPL merge does not reveal an older value from an outer stack frame
    /// or `engine_state` in the same overlay, while preserving shadowed values in lower overlays.
    pub fn hide_env_var(&mut self, engine_state: &EngineState, name: &str) -> bool {
        let env_name = EnvName::from(name);

        let Some(target_overlay) = self.find_visible_env_var_overlay(engine_state, &env_name)
        else {
            return false;
        };

        self.hide_env_var_in_overlay(engine_state, &target_overlay, &env_name)
    }

    pub fn has_env_overlay(&self, name: &str, engine_state: &EngineState) -> bool {
        for scope in self.env_vars.iter().rev() {
            if scope.contains_key(name) {
                return true;
            }
        }

        engine_state.env_vars.contains_key(name)
    }

    pub fn is_overlay_active(&self, name: &str) -> bool {
        self.active_overlays.iter().any(|n| n == name)
    }

    pub fn add_overlay(&mut self, name: String) {
        self.active_overlays.retain(|o| o != &name);
        self.active_overlays.push(name);
    }

    pub fn remove_overlay(&mut self, name: &str) {
        self.active_overlays.retain(|o| o != name);
    }

    /// Returns the [`OutDest`] to use for the current command's stdout.
    ///
    /// This will be the pipe redirection if one is set,
    /// otherwise it will be the current file redirection,
    /// otherwise it will be the process's stdout indicated by [`OutDest::Inherit`].
    pub fn stdout(&self) -> &OutDest {
        self.out_dest.stdout()
    }

    /// Returns the [`OutDest`] to use for the current command's stderr.
    ///
    /// This will be the pipe redirection if one is set,
    /// otherwise it will be the current file redirection,
    /// otherwise it will be the process's stderr indicated by [`OutDest::Inherit`].
    pub fn stderr(&self) -> &OutDest {
        self.out_dest.stderr()
    }

    /// Returns the [`OutDest`] of the pipe redirection applied to the current command's stdout.
    pub fn pipe_stdout(&self) -> Option<&OutDest> {
        self.out_dest.pipe_stdout.as_ref()
    }

    /// Returns the [`OutDest`] of the pipe redirection applied to the current command's stderr.
    pub fn pipe_stderr(&self) -> Option<&OutDest> {
        self.out_dest.pipe_stderr.as_ref()
    }

    /// Returns the stdout destination of the innermost active custom-command invocation, if any.
    ///
    /// This is the destination of that command's *return value*. It stays stable even when
    /// intermediate expressions temporarily set [`OutDest::Value`] (e.g. `if (…)`), so callers
    /// can answer "where does *this command* go?" from anywhere in the body.
    ///
    /// See also [`Self::is_stdout_redirected`] and [`StackWithInvocation`].
    pub fn invocation_stdout(&self) -> Option<&OutDest> {
        self.out_dest.invocation_stdout.last()
    }

    /// Whether the current custom command's return value is redirected away from display.
    ///
    /// Uses the active [`Self::invocation_stdout`] frame when inside a custom command so the
    /// answer is stable across nested `if` / `let` collection. Outside a custom command, falls
    /// back to [`Self::stdout`].
    ///
    /// Semantics match [`OutDest::is_redirected`] (only [`OutDest::Print`] is not redirected).
    /// This is the engine-side helper behind the `is-redirected` command.
    #[must_use]
    pub fn is_stdout_redirected(&self) -> bool {
        self.invocation_stdout()
            .unwrap_or_else(|| self.stdout())
            .is_redirected()
    }

    /// Wrap this stack with an invocation-stdout frame for a custom command about to run.
    ///
    /// Push the destination of the call's *return value* (typically
    /// `caller_stack.stdout().clone()` after redirections are applied). The frame is popped when
    /// the returned [`StackWithInvocation`] is dropped.
    ///
    /// # Why a separate frame?
    ///
    /// Intermediate evaluation sets [`OutDest::Value`] via [`Self::start_collect_value`]. Without
    /// an invocation frame, queries like `is-redirected` inside `if (…)` would always see
    /// `Value` and report redirected—even when the enclosing custom command's result is printed.
    pub fn with_invocation_stdout(self, dest: OutDest) -> StackWithInvocation {
        StackWithInvocation::new(self, dest)
    }

    /// Temporarily set the pipe stdout redirection to [`OutDest::Value`].
    ///
    /// This is used before evaluating an expression into a `Value`.
    pub fn start_collect_value(&mut self) -> StackCollectValueGuard<'_> {
        StackCollectValueGuard::new(self)
    }

    /// Temporarily apply redirections to stdout and/or stderr.
    pub fn push_redirection(
        &mut self,
        stdout: Option<Redirection>,
        stderr: Option<Redirection>,
    ) -> StackIoGuard<'_> {
        StackIoGuard::new(self, stdout, stderr)
    }

    /// Mark stdout for the last command as [`OutDest::Value`].
    ///
    /// This will irreversibly alter the output redirections, and so it only makes sense to use this on an owned `Stack`
    /// (which is why this function does not take `&mut self`).
    ///
    /// See [`Stack::start_collect_value`] which can temporarily set stdout as [`OutDest::Value`] for a mutable `Stack` reference.
    pub fn collect_value(mut self) -> Self {
        self.out_dest.pipe_stdout = Some(OutDest::Value);
        self.out_dest.pipe_stderr = None;
        self
    }

    /// Mark both stdout and stderr for the last command as [`OutDest::Value`].
    ///
    /// This captures all output (stdout and stderr) instead of letting it inherit
    /// to the process's terminal. Useful for programmatic contexts like MCP servers
    /// where all output must be captured and returned.
    ///
    /// This will irreversibly alter the output redirections, and so it only makes sense to use this on an owned `Stack`
    /// (which is why this function does not take `&mut self`).
    pub fn capture_all(mut self) -> Self {
        self.out_dest.pipe_stdout = Some(OutDest::Value);
        self.out_dest.pipe_stderr = Some(OutDest::Value);
        self
    }

    /// Clears any pipe and file redirections and resets stdout and stderr to [`OutDest::Inherit`].
    ///
    /// This will irreversibly reset the output redirections, and so it only makes sense to use this on an owned `Stack`
    /// (which is why this function does not take `&mut self`).
    pub fn reset_out_dest(mut self) -> Self {
        self.out_dest = StackOutDest::new();
        self
    }

    /// Redirects stdout and stderr to [`OutDest::Null`], discarding all output.
    ///
    /// Use this for background evaluation tasks (e.g., completion) that must
    /// never write to the terminal while reedline owns it.
    pub fn suppress_output(mut self) -> Self {
        self.out_dest.stdout = OutDest::Null;
        self.out_dest.stderr = OutDest::Null;
        self
    }

    /// Whether this stack's base stdout destination is suppressed ([`OutDest::Null`],
    /// as set by [`Self::suppress_output`]), ignoring per-pipeline pipe redirections
    /// such as `job spawn`'s return-value drain.
    pub fn is_stdout_suppressed(&self) -> bool {
        matches!(self.out_dest.stdout, OutDest::Null)
    }

    /// Whether this stack's base stderr destination is suppressed ([`OutDest::Null`],
    /// as set by [`Self::suppress_output`]), ignoring per-pipeline pipe redirections
    /// such as `job spawn`'s return-value drain.
    pub fn is_stderr_suppressed(&self) -> bool {
        matches!(self.out_dest.stderr, OutDest::Null)
    }

    /// Causes external processes spawned from this stack to detach from the
    /// controlling terminal. Empty input also receives `/dev/null` for stdin
    /// instead of inheriting the terminal.
    ///
    /// Use this together with [`suppress_output`](Self::suppress_output) for
    /// background tasks (e.g. completion threads).  Without it, subprocesses
    /// spawned by closure-based completers (carapace, fish_complete, etc.)
    /// inherit the live terminal fd and can race with reedline's reads,
    /// causing `Input/output error` (EIO). Piped stdin (candidate lists for
    /// `fzf`) is still detached so the child cannot open `/dev/tty`.
    pub fn suppress_stdin(mut self) -> Self {
        self.suppress_stdin = true;
        self
    }

    /// Error if this stack is detached from the controlling terminal (see
    /// [`suppress_stdin`](Self::suppress_stdin), set on completion threads, syntax highlighters,
    /// hint closures, and MCP). Commands that grab or control the terminal (`input`, `input list`,
    /// `input listen`, `term query`, `explore`, `keybindings listen`, `rm -i`, `cp -i`, `mv -i`,
    /// `exec`, `job unfreeze`) call this first so they decline instead of racing reedline for it;
    /// completers turn the error into a fallback. `span` points at the offending call.
    pub fn require_stdin(&self, span: Span) -> Result<(), ShellError> {
        if self.suppress_stdin {
            Err(ShellError::Generic(
                GenericError::new(
                    "Interactive input is unavailable in this context",
                    "this command reads from the terminal",
                    span,
                )
                .with_help(
                    "this stack is detached from the terminal (completion worker, hint closure, \
                     or MCP), so interactive commands like `input`, `input list`, `input listen`, \
                     `term query`, and `explore` cannot run here",
                ),
            ))
        } else {
            Ok(())
        }
    }

    /// Clears any pipe redirections, keeping the current stdout and stderr.
    ///
    /// This will irreversibly reset some of the output redirections, and so it only makes sense to use this on an owned `Stack`
    /// (which is why this function does not take `&mut self`).
    pub fn reset_pipes(mut self) -> Self {
        self.out_dest.pipe_stdout = None;
        self.out_dest.pipe_stderr = None;
        self
    }

    /// Replaces the default stdout of the stack with a given file.
    ///
    /// This method configures the default stdout to redirect to a specified file.
    /// It is primarily useful for applications using `nu` as a language, where the stdout of
    /// external commands that are not explicitly piped can be redirected to a file.
    ///
    /// # Using Pipes
    ///
    /// For use in third-party applications pipes might be very useful as they allow using the
    /// stdout of external commands for different uses.
    /// For example the [`os_pipe`](https://docs.rs/os_pipe) crate provides an elegant way to
    /// access the stdout.
    ///
    /// ```
    /// # use std::{fs::File, io::{self, Read}, thread, error};
    /// # use nu_protocol::engine::Stack;
    /// #
    /// let (mut reader, writer) = os_pipe::pipe().unwrap();
    /// // Use a thread to avoid blocking the execution of the called command.
    /// let reader = thread::spawn(move || {
    ///     let mut buf: Vec<u8> = Vec::new();
    ///     reader.read_to_end(&mut buf)?;
    ///     Ok::<_, io::Error>(buf)
    /// });
    ///
    /// #[cfg(windows)]
    /// let file = std::os::windows::io::OwnedHandle::from(writer).into();
    /// #[cfg(unix)]
    /// let file = std::os::unix::io::OwnedFd::from(writer).into();
    ///
    /// let stack = Stack::new().stdout_file(file);
    ///
    /// // Execute some nu code.
    ///
    /// drop(stack); // drop the stack so that the writer will be dropped too
    /// let buf = reader.join().unwrap().unwrap();
    /// // Do with your buffer whatever you want.
    /// ```
    pub fn stdout_file(mut self, file: File) -> Self {
        self.out_dest.stdout = OutDest::File(Arc::new(file));
        self
    }

    /// Replaces the default stderr of the stack with a given file.
    ///
    /// For more info, see [`stdout_file`](Self::stdout_file).
    pub fn stderr_file(mut self, file: File) -> Self {
        self.out_dest.stderr = OutDest::File(Arc::new(file));
        self
    }

    /// Sends the default stdout of the stack to the process's stderr, for a server whose stdout
    /// carries a protocol (`nu --lsp`, `--dap`, `--mcp`).
    ///
    /// An external that isn't piped anywhere then writes to stderr in every statement, not only
    /// in the last one, which is all [`collect_value`](Self::collect_value) reaches. When stderr
    /// can't be duplicated, that output is discarded instead.
    pub fn stdout_to_stderr(mut self) -> Self {
        self.out_dest.stdout = match duplicate_stderr() {
            Ok(file) => OutDest::File(Arc::new(file)),
            Err(_) => OutDest::Null,
        };
        self
    }

    /// Set the PWD environment variable to `path`.
    ///
    /// This method accepts `path` with trailing slashes, but they're removed
    /// before writing the value into PWD.
    pub fn set_cwd(&mut self, path: impl AsRef<std::path::Path>) -> Result<(), ShellError> {
        // Helper function to create a simple generic error.
        // Its messages are not especially helpful, but these errors don't occur often, so it's probably fine.
        fn error(msg: &str) -> Result<(), ShellError> {
            Err(ShellError::Generic(GenericError::new_internal(
                msg.to_string(),
                "",
            )))
        }

        let path = path.as_ref();

        if !path.is_absolute() {
            if let Some(Component::Prefix(_)) = path.components().next() {
                return Err(ShellError::Generic(
                    GenericError::new_internal("Cannot set $env.PWD to a prefix-only path", "")
                        .with_help(format!(
                            "Try to use {}{MAIN_SEPARATOR} instead",
                            path.display()
                        )),
                ));
            }

            error("Cannot set $env.PWD to a non-absolute path")
        } else if !path.exists() {
            error("Cannot set $env.PWD to a non-existent directory")
        } else if !path.is_dir() {
            error("Cannot set $env.PWD to a non-directory")
        } else {
            // Strip trailing slashes, if any.
            let path = nu_path::strip_trailing_slash(path);
            let value = Value::string(path.to_string_lossy(), Span::unknown());
            self.add_env_var("PWD".into(), value);
            Ok(())
        }
    }
}

/// A new handle to the process's stderr, for [`Stack::stdout_to_stderr`].
fn duplicate_stderr() -> std::io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        std::io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .map(File::from)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        std::io::stderr()
            .as_handle()
            .try_clone_to_owned()
            .map(File::from)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// A caller stack's variables, lent to a callee with [`Stack::lend_vars`].
///
/// Dropping it moves the variables back into the caller. Something from the call, such as a
/// stream, may still hold the callee's parent; then the variables are copied instead, and that
/// parent keeps the ones it saw.
#[must_use = "dropping the guard returns the variables before the callee runs"]
pub struct LentVars<'a> {
    caller: &'a mut Stack,
    callee: &'a mut Stack,
}

impl LentVars<'_> {
    /// The stack to run the callee on. Its parent holds the lent variables.
    pub fn callee(&mut self) -> &mut Stack {
        self.callee
    }
}

impl Drop for LentVars<'_> {
    fn drop(&mut self) {
        if let Some(parent) = self.callee.parent_stack.take() {
            match Arc::try_unwrap(parent) {
                Ok(parent) => {
                    self.caller.vars = parent.vars;
                    self.caller.var_metadata = parent.var_metadata;
                }
                Err(parent) => {
                    self.caller.vars = parent.vars.clone();
                    self.caller.var_metadata = parent.var_metadata.clone();
                }
            }
        }
    }
}

#[cfg(test)]
mod test {
    use std::{
        collections::{HashMap, HashSet},
        sync::Arc,
    };

    use crate::{
        Span, Value, VarId,
        engine::{DEFAULT_OVERLAY_NAME, EngineState},
    };

    use super::Stack;

    #[test]
    fn test_children_see_inner_values() {
        let mut original = Stack::new();
        original.add_var(VarId::new(0), Value::test_string("hello"));

        let cloned = Stack::with_parent(Arc::new(original));
        assert_eq!(
            cloned.get_var(VarId::new(0), Span::test_data()),
            Ok(Value::test_string("hello"))
        );
    }

    #[test]
    fn lent_vars_come_back_when_the_callee_panics() {
        let mut caller = Stack::new();
        caller.add_var(VarId::new(0), Value::test_string("hello"));
        let mut callee = Stack::new();

        let mut seen_by_callee = None;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut lent = caller.lend_vars(&mut callee);
            seen_by_callee = Some(lent.callee().get_var(VarId::new(0), Span::test_data()));
            panic!("callee panicked");
        }));

        assert!(panicked.is_err());
        assert_eq!(seen_by_callee, Some(Ok(Value::test_string("hello"))));
        assert_eq!(
            caller.get_var(VarId::new(0), Span::test_data()),
            Ok(Value::test_string("hello"))
        );
        assert!(callee.parent_stack.is_none());
    }

    #[test]
    fn test_children_dont_see_deleted_values() {
        let mut original = Stack::new();
        original.add_var(VarId::new(0), Value::test_string("hello"));

        let mut cloned = Stack::with_parent(Arc::new(original));
        cloned.remove_var(VarId::new(0));

        assert_eq!(
            cloned.get_var(VarId::new(0), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime {
                span: Span::test_data()
            })
        );
    }

    #[test]
    fn test_children_changes_override_parent() {
        let mut original = Stack::new();
        original.add_var(VarId::new(0), Value::test_string("hello"));

        let mut cloned = Stack::with_parent(Arc::new(original));
        cloned.add_var(VarId::new(0), Value::test_string("there"));
        assert_eq!(
            cloned.get_var(VarId::new(0), Span::test_data()),
            Ok(Value::test_string("there"))
        );

        cloned.remove_var(VarId::new(0));
        // the underlying value shouldn't magically re-appear
        assert_eq!(
            cloned.get_var(VarId::new(0), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime {
                span: Span::test_data()
            })
        );
    }
    #[test]
    fn test_children_changes_persist_in_offspring() {
        let mut original = Stack::new();
        original.add_var(VarId::new(0), Value::test_string("hello"));

        let mut cloned = Stack::with_parent(Arc::new(original));
        cloned.add_var(VarId::new(1), Value::test_string("there"));

        cloned.remove_var(VarId::new(0));
        let cloned = Stack::with_parent(Arc::new(cloned));

        assert_eq!(
            cloned.get_var(VarId::new(0), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime {
                span: Span::test_data()
            })
        );

        assert_eq!(
            cloned.get_var(VarId::new(1), Span::test_data()),
            Ok(Value::test_string("there"))
        );
    }

    #[test]
    fn test_merging_children_back_to_parent() {
        let mut original = Stack::new();
        let engine_state = EngineState::new();
        original.add_var(VarId::new(0), Value::test_string("hello"));

        let original_arc = Arc::new(original);
        let mut cloned = Stack::with_parent(original_arc.clone());
        cloned.add_var(VarId::new(1), Value::test_string("there"));

        cloned.remove_var(VarId::new(0));

        cloned.add_env_var(
            "ADDED_IN_CHILD".to_string(),
            Value::test_string("New Env Var"),
        );

        let original = Stack::with_changes_from_child(original_arc, cloned);

        assert_eq!(
            original.get_var(VarId::new(0), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime {
                span: Span::test_data()
            })
        );

        assert_eq!(
            original.get_var(VarId::new(1), Span::test_data()),
            Ok(Value::test_string("there"))
        );

        assert_eq!(
            original
                .get_env_var(&engine_state, "ADDED_IN_CHILD")
                .cloned(),
            Some(Value::test_string("New Env Var")),
        );
    }

    #[test]
    fn test_get_var_mut_local_in_place() {
        use crate::ast::PathMember;
        use crate::casing::Casing;
        use crate::record;

        let mut stack = Stack::new();
        let var_id = VarId::new(0);
        stack.add_var(
            var_id,
            Value::test_record(record! { "a" => Value::test_int(1) }),
        );

        let path = vec![PathMember::test_string("a", false, Casing::Sensitive)];
        stack
            .upsert_var_cell_path(var_id, &path, Value::test_int(2), Span::test_data())
            .expect("upsert should succeed");

        assert_eq!(
            stack.get_var(var_id, Span::test_data()),
            Ok(Value::test_record(record! { "a" => Value::test_int(2) }))
        );
        // Still a single local binding (no extra shadow entries).
        assert_eq!(stack.vars.len(), 1);
    }

    #[test]
    fn test_get_var_mut_pulls_from_parent() {
        use crate::ast::PathMember;
        use crate::casing::Casing;
        use crate::record;

        let mut parent = Stack::new();
        let var_id = VarId::new(0);
        parent.add_var(
            var_id,
            Value::test_record(record! { "a" => Value::test_int(1) }),
        );

        let mut child = Stack::with_parent(Arc::new(parent));
        assert!(child.vars.is_empty());

        let path = vec![PathMember::test_string("a", false, Casing::Sensitive)];
        child
            .upsert_var_cell_path(var_id, &path, Value::test_int(9), Span::test_data())
            .expect("upsert should succeed");

        // Value was pulled into the child frame, then mutated.
        assert_eq!(child.vars.len(), 1);
        assert_eq!(
            child.get_var(var_id, Span::test_data()),
            Ok(Value::test_record(record! { "a" => Value::test_int(9) }))
        );

        // Second mutation hits the local copy.
        child
            .upsert_var_cell_path(var_id, &path, Value::test_int(10), Span::test_data())
            .expect("second upsert should succeed");
        assert_eq!(child.vars.len(), 1);
        assert_eq!(
            child.get_var(var_id, Span::test_data()),
            Ok(Value::test_record(record! { "a" => Value::test_int(10) }))
        );
    }

    #[test]
    fn test_upsert_var_cell_path_missing_and_deleted() {
        use crate::ast::PathMember;
        use crate::casing::Casing;

        let mut stack = Stack::new();
        let var_id = VarId::new(0);
        let path = vec![PathMember::test_string("a", false, Casing::Sensitive)];

        assert!(matches!(
            stack.upsert_var_cell_path(var_id, &path, Value::test_int(1), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime { .. })
        ));

        let mut parent = Stack::new();
        parent.add_var(var_id, Value::test_int(1));
        let mut child = Stack::with_parent(Arc::new(parent));
        child.remove_var(var_id);

        assert!(matches!(
            child.upsert_var_cell_path(var_id, &path, Value::test_int(2), Span::test_data()),
            Err(crate::ShellError::VariableNotFoundAtRuntime { .. })
        ));
        assert!(child.get_var_mut(var_id).is_none());
    }

    #[test]
    fn hide_env_var_removes_all_stack_scopes_and_engine_state() {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("PATH".to_string(), Value::test_string("base"));

        let mut outer = Stack::new();
        outer.add_env_var("PATH".to_string(), Value::test_string("outer"));

        let mut mid = outer.captures_to_stack(vec![]);
        mid.add_env_var("PATH".to_string(), Value::test_string("mid"));

        let mut inner = mid.captures_to_stack(vec![]);
        inner.add_env_var("path".to_string(), Value::test_string("inner"));

        assert!(inner.hide_env_var(&engine_state, "PaTh"));
        assert!(!inner.has_env_var(&engine_state, "PATH"));
        assert_eq!(inner.get_env_var(&engine_state, "PATH"), None);
        assert!(!inner.hide_env_var(&engine_state, "PATH"));
    }

    #[test]
    fn hide_env_var_isolates_callee_from_caller_stack() {
        let engine_state = EngineState::new();
        let mut caller = Stack::new();
        caller.add_env_var("VARNAME".to_string(), Value::test_int(123));

        let mut callee = caller.captures_to_stack(vec![]);
        callee.add_env_var("VARNAME".to_string(), Value::test_int(0));

        assert!(callee.hide_env_var(&engine_state, "VARNAME"));
        assert!(!callee.has_env_var(&engine_state, "VARNAME"));
        assert_eq!(
            caller.get_env_var(&engine_state, "VARNAME"),
            Some(&Value::test_int(123))
        );
    }

    #[test]
    fn hide_env_var_respects_overlay_layering() {
        use crate::engine::EnvName;
        use std::collections::HashMap;

        let mut engine_state = EngineState::new();
        {
            let env_vars = Arc::make_mut(&mut engine_state.env_vars);
            env_vars.insert(
                "spam".to_string(),
                HashMap::from([(EnvName::from("FOO"), Value::test_string("spam_base"))]),
            );
            env_vars.insert(
                "eggs".to_string(),
                HashMap::from([(EnvName::from("FOO"), Value::test_string("eggs_base"))]),
            );
        }

        let mut caller = Stack::new();
        caller.add_overlay("spam".to_string());
        caller.add_overlay("eggs".to_string());
        caller.add_env_var("FOO".to_string(), Value::test_string("eggs_outer"));

        let mut callee = caller.captures_to_stack(vec![]);
        callee.add_env_var("FOO".to_string(), Value::test_string("eggs_inner"));

        // First hide removes all frames and engine_state for top overlay "eggs",
        // exposing "spam".
        assert!(callee.hide_env_var(&engine_state, "FOO"));
        assert_eq!(
            callee.get_env_var(&engine_state, "FOO"),
            Some(&Value::test_string("spam_base"))
        );

        // Second hide hides "spam" as well.
        assert!(callee.hide_env_var(&engine_state, "FOO"));
        assert!(!callee.has_env_var(&engine_state, "FOO"));

        // Third hide reports not found.
        assert!(!callee.hide_env_var(&engine_state, "FOO"));
    }

    #[test]
    fn remove_env_var_preserves_outer_stack_scope() {
        let engine_state = EngineState::new();
        let mut outer = Stack::new();
        outer.add_env_var("FILE_PWD".to_string(), Value::test_string("/outer"));

        let mut inner = outer.captures_to_stack(vec![]);
        inner.add_env_var("FILE_PWD".to_string(), Value::test_string("/inner"));

        assert!(inner.remove_env_var(&engine_state, "FILE_PWD"));
        assert_eq!(
            inner.get_env_var(&engine_state, "FILE_PWD"),
            Some(&Value::test_string("/outer"))
        );
    }

    /// The engine state has the environment nushell started with. A variable keeps the spelling it
    /// has there when a newer scope or overlay spells it another way.
    #[test]
    fn get_env_vars_merges_spellings_of_a_variable() {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("PATH".to_string(), Value::test_string("/old"));

        let mut outer = Stack::new();
        outer.add_env_var("path".to_string(), Value::test_string("/outer"));
        let mut inner = outer.captures_to_stack(vec![]);
        inner.add_env_var("Path".to_string(), Value::test_string("/inner"));
        inner.add_overlay("other".to_string());
        inner.add_env_var("PaTh".to_string(), Value::test_string("/new"));

        assert_eq!(
            inner.get_env_vars(&engine_state),
            HashMap::from([("PATH".to_string(), Value::test_string("/new"))])
        );
        assert_eq!(
            inner.get_env_var_names(&engine_state),
            HashSet::from(["PATH".to_string()])
        );
    }

    /// Programs on Unix only know `PATH`, even if nushell started with `path`.
    #[cfg(not(windows))]
    #[test]
    fn get_env_vars_always_has_path_in_uppercase_on_unix() {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("path".to_string(), Value::test_string("/bin"));

        assert_eq!(
            Stack::new().get_env_vars(&engine_state),
            HashMap::from([("PATH".to_string(), Value::test_string("/bin"))])
        );
    }

    /// `Foo` and `FOO` are one variable on Windows and two elsewhere.
    #[test]
    fn get_stack_env_vars_merges_spellings_as_the_platform_does() {
        let mut outer = Stack::new();
        outer.add_env_var("Foo".to_string(), Value::test_int(1));
        let mut inner = outer.captures_to_stack(vec![]);
        inner.add_env_var("FOO".to_string(), Value::test_int(2));

        let expected = if cfg!(windows) {
            HashMap::from([("Foo".to_string(), Value::test_int(2))])
        } else {
            HashMap::from([
                ("Foo".to_string(), Value::test_int(1)),
                ("FOO".to_string(), Value::test_int(2)),
            ])
        };
        assert_eq!(inner.get_stack_env_vars(), expected);
        assert_eq!(
            inner.get_stack_overlay_env_vars(DEFAULT_OVERLAY_NAME),
            expected
        );
    }

    #[test]
    fn get_env_vars_from_scopes_deduplicates_spellings_of_a_variable() {
        use crate::engine::EnvName;

        let mut outer = Stack::new();
        outer.add_env_var("Path".to_string(), Value::test_int(1));

        let mut inner = outer.captures_to_stack(vec![]);
        inner.add_env_var("PATH".to_string(), Value::test_int(2));

        let flattened = inner.get_env_vars_from_scopes(&inner.env_vars);
        assert_eq!(flattened.len(), 1);
        let (key, value) = flattened
            .into_iter()
            .next()
            .expect("should contain one entry");
        assert_eq!(key, EnvName::from("PATH"));
        assert_eq!(key.as_str(), "PATH");
        assert_eq!(value, Value::test_int(2));
    }

    #[test]
    fn test_output_suppression_ignores_pipe_null_redirection() {
        use crate::{OutDest, engine::Redirection};

        let stack = Stack::new();
        assert!(!stack.is_stdout_suppressed());
        assert!(!stack.is_stderr_suppressed());

        let suppressed = stack.clone().suppress_output();
        assert!(suppressed.is_stdout_suppressed());
        assert!(suppressed.is_stderr_suppressed());

        let reset = suppressed.reset_out_dest();
        assert!(!reset.is_stdout_suppressed());
        assert!(!reset.is_stderr_suppressed());

        let mut drained = Stack::new();
        let guard = drained.push_redirection(
            Some(Redirection::Pipe(OutDest::Null)),
            Some(Redirection::Pipe(OutDest::Null)),
        );
        assert!(matches!(guard.stdout(), OutDest::Null));
        assert!(matches!(guard.stderr(), OutDest::Null));
        assert!(!guard.is_stdout_suppressed());
        assert!(!guard.is_stderr_suppressed());
    }
}
