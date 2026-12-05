//! Bridge between `nu-completion` (`extern`s written in the completion language, the shipped
//! wrappers, the worlds destinations were admitted as, and the Nu commands that provide values) and Nushell's
//! completion engine + `completion` CLI commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, PoisonError, RwLock, atomic::AtomicBool};

use nu_completion::{
    Admission, Answer, Asked, Atom, CallHelp, Catalog, FileReads, Provided, RequestKind, Router,
    SourceKey, Table, World,
};
use nu_engine::eval_ir_call;
use nu_parser::cursor::{self, Wants};
pub(crate) use nu_parser::{WorkingSetCatalog as HighlightCatalog, head_stem};
use nu_protocol::{
    BuiltinTable, DeclId, ExternDecl, PipelineData, Signals, Signature, Span, SyntaxShape,
    TypeAliasId, Value,
    engine::{EngineState, Stack, StateWorkingSet},
    ir,
};

use super::{
    cache::{CacheView, PathEntries},
    command_completions::is_executable_command,
    data, tables,
};

/// The commands that run another command (`sudo`, `env`, `timeout`, …), as externs written in
/// the completion language.
const WRAPPERS: &str = include_str!("wrappers.nu");

/// Parse the shipped wrappers (`wrappers.nu`) and install them in `engine_state`'s hidden
/// fallback overlay, where any user `extern` of the same command shadows them.
pub fn register_shipped_wrappers(engine_state: &mut EngineState) {
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.skip_module_load = true;
    let _ = nu_parser::parse(
        &mut working_set,
        Some("wrappers.nu"),
        WRAPPERS.as_bytes(),
        false,
    );
    debug_assert!(
        working_set.parse_errors.is_empty(),
        "the shipped wrappers parse: {:?}",
        working_set.parse_errors
    );
    let delta = working_set.render();
    engine_state.merge_fallback_externs(delta);
}

/// True if a shipped wrapper extern matches `program` (ignoring leading `^`, directory, extension).
pub(crate) fn has_shipped_spec(working_set: &StateWorkingSet, program: &str) -> bool {
    if program.is_empty() || program.ends_with('/') || program.ends_with('\\') {
        return false;
    }
    let Some(fallback) = working_set.permanent_state.fallback_externs() else {
        return false;
    };
    let stem = head_stem(program);
    fallback.extern_families.contains_key(stem.as_bytes())
}

/// Cap concurrent dynamic provider evaluations so non-cooperative providers cannot stack threads.
const PROVIDER_LIMIT: usize = 32;
static PROVIDER_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct ProviderSlot;
impl Drop for ProviderSlot {
    fn drop(&mut self) {
        PROVIDER_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A [`Catalog`] implementation backed by the live [`EngineState`], [`StateWorkingSet`],
/// [`Admissions`], the hidden fallback wrapper overlay, `extern`s written in the completion
/// language, and the Nu commands that provide their values.
pub(crate) struct NuCatalog<'a> {
    engine_state: &'a EngineState,
    working_set: &'a StateWorkingSet<'a>,
    stack: &'a Stack,
    /// The commandline up to the cursor, which a provider that declares `buffer` is handed.
    buffer: &'a str,
    /// Optional completion cache for `PATH` directory scans.
    cache: Option<&'a CacheView>,
    /// The signature of the environment providers run in, worked out once it is needed.
    env: OnceLock<u64>,
}

/// Syntax-only signature help for a declared extern call at `atoms[hole]`, never running
/// providers or shell hooks (used by the status line).
pub(crate) fn describe_atoms(
    working_set: &StateWorkingSet,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<CallHelp> {
    let head = atoms.first().and_then(|a| a.text)?;
    let catalog = HighlightCatalog(working_set);
    if !catalog.has_family(head) {
        return None;
    }
    Router {
        catalog: &catalog,
        world: &World::Local,
    }
    .describe_at(atoms, hole, typed_in_hole)
}

impl<'a> NuCatalog<'a> {
    pub(crate) fn new(
        engine_state: &'a EngineState,
        working_set: &'a StateWorkingSet<'a>,
        stack: &'a Stack,
    ) -> Self {
        Self {
            engine_state,
            working_set,
            stack,
            buffer: "",
            cache: None,
            env: OnceLock::new(),
        }
    }

    pub(crate) fn with_cache(mut self, cache: &'a CacheView) -> Self {
        self.cache = Some(cache);
        self
    }

    /// The directory a provider asked with `asked` runs in: the one the call names (`git -C
    /// sub add`), if it is one, else the working directory.
    fn cwd_for(&self, asked: &Asked<'_>) -> Option<PathBuf> {
        let cwd = self
            .engine_state
            .cwd(Some(self.stack))
            .ok()?
            .into_std_path_buf();
        let named = (asked.cwd)
            .map(|dir| nu_path::expand_path_with(dir, &cwd, true))
            .filter(|dir| dir.is_dir());
        Some(named.unwrap_or(cwd))
    }

    fn source_key(
        &self,
        decl_id: DeclId,
        params: Vec<(String, Vec<String>)>,
        cwd: Option<PathBuf>,
    ) -> SourceKey {
        let name = self.working_set.get_decl(decl_id).name();
        SourceKey {
            source: tables::source_name(self.working_set, decl_id, name),
            params,
            cwd,
            env: *(self.env).get_or_init(|| tables::env_signature(self.engine_state, self.stack)),
        }
    }

    /// Run or fetch cached rows for provider `decl_id`, binding `params` (plus optional `asked`
    /// inputs and legacy `(buffer, pos)` positional args).
    fn fetch_provider(
        &self,
        decl_id: DeclId,
        key: Vec<(String, Vec<String>)>,
        params: Vec<(String, Vec<String>)>,
        asked: Vec<(&'static str, Value)>,
        legacy_buf: Option<String>,
        cwd: Option<PathBuf>,
    ) -> tables::Fetched {
        let source_key = self.source_key(decl_id, key, cwd.clone());
        let refresh = tables::provider_refresh(self.working_set, decl_id, cwd.as_deref());
        tables::fetch(self.engine_state, self.stack, source_key, refresh, || {
            self.provider_run(decl_id, cwd, params, asked, legacy_buf)
        })
    }

    /// A run of the provider `decl_id` in `cwd`: what its pipeline ends in, or why it failed;
    /// nothing if it is stopped.
    fn provider_run(
        &self,
        decl_id: DeclId,
        cwd: Option<PathBuf>,
        params: Vec<(String, Vec<String>)>,
        asked: Vec<(&'static str, Value)>,
        legacy_buf: Option<String>,
    ) -> impl FnOnce(Arc<AtomicBool>, FileReads) -> Option<tables::SourceRows> + Send + 'static
    {
        let signature = self.working_set.get_decl(decl_id).signature();
        let mut engine = self.engine_state.clone();
        let _ = engine.merge_delta(self.working_set.delta.clone());
        // Providers are non-interactive data queries: disable shell hooks and interactive
        // behavior, detach stdin/tty, and capture only the returned value (discarding stray
        // stdout/stderr so a provider can never prompt or write to the terminal).
        engine.is_interactive = false;
        Arc::make_mut(&mut engine.config).hooks = nu_protocol::Hooks::default();
        let mut stack = self
            .stack
            .clone()
            .reset_out_dest()
            .suppress_output()
            .suppress_stdin()
            .collect_value();
        let mut config = (*stack.get_config(&engine)).clone();
        config.hooks = nu_protocol::Hooks::default();
        stack.config = Some(Arc::new(config));
        if let Some(dir) = cwd {
            stack.add_env_var(
                "PWD".into(),
                Value::string(dir.to_string_lossy(), Span::unknown()),
            );
        }
        move |cancel: Arc<AtomicBool>, reads: FileReads| {
            use std::sync::atomic::Ordering;
            if PROVIDER_RUNNING.fetch_add(1, Ordering::Relaxed) >= PROVIDER_LIMIT {
                PROVIDER_RUNNING.fetch_sub(1, Ordering::Relaxed);
                return None;
            }
            let _slot = ProviderSlot;
            engine.set_signals(Signals::new(Arc::clone(&cancel)));
            engine.watch_file_reads(Arc::new(move |path, deep| reads.record(path, deep)));
            let span = Span::unknown();
            let mut call = ir::Call::build(decl_id, span);
            bind_params(
                &mut call,
                &mut stack,
                &signature,
                &params,
                &asked,
                legacy_buf.as_deref(),
                span,
            );
            let value = eval_ir_call(&engine, &mut stack, call, PipelineData::empty())
                .and_then(|out| out.into_value(span));
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            Some(
                value
                    .map(|value| Arc::new(data::clipped(value)))
                    .map_err(|error| error.to_string()),
            )
        }
    }

    /// Cache key parameters for `decl_id` given `params` and `asked`, plus whether `decl_id` is
    /// a legacy positional completer (`[context: string, position?: int]`).
    fn provider_key(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> (Vec<(String, Vec<String>)>, bool) {
        let sig = self.working_set.get_decl_signature_shared(decl_id);
        let legacy = is_legacy_completer(&sig, params);
        let declares = |name: &str| {
            (sig.required_positional.iter())
                .chain(&sig.optional_positional)
                .any(|p| p.name == name)
                || sig.named.iter().any(|f| f.long == name)
        };
        let mut asked_vals = Vec::new();
        let push_span = |vals: &mut Vec<String>| {
            vals.push(format!("{}..{}", asked.span.start, asked.span.end));
        };
        if declares("token") {
            asked_vals.push(asked.typed.to_owned());
            push_span(&mut asked_vals);
        }
        if declares("place") {
            asked_vals.extend(asked.words.iter().map(|w| (*w).to_owned()));
            asked_vals.push(self.buffer.len().to_string());
            push_span(&mut asked_vals);
        }
        if declares("buffer") || legacy {
            asked_vals.push(self.buffer.to_owned());
        }
        let mut key = params.to_vec();
        if !asked_vals.is_empty() {
            key.push(("(asked)".to_owned(), asked_vals));
        }
        (key, legacy)
    }

    /// The catalog, handing providers that declare `buffer` the commandline up to the cursor.
    pub(crate) fn with_buffer(mut self, buffer: &'a str) -> Self {
        self.buffer = buffer;
        self
    }

    /// True if any extern (user-declared or shipped wrapper) starts with `head`.
    pub(crate) fn has_command(&self, head: &str) -> bool {
        HighlightCatalog(self.working_set).has_family(head)
    }

    /// True if a user-declared `extern` owns `head`.
    pub(crate) fn is_user_command(&self, head: &str) -> bool {
        let has_user = |name: &str| {
            !self
                .working_set
                .user_extern_family(name.as_bytes())
                .is_empty()
        };
        let bare = head.trim_start_matches('^');
        let stem = head_stem(bare);
        has_user(bare) || (stem != bare && has_user(stem))
    }
}

/// True when `sig` is a legacy positional completer (`[context: string, pos?: int]`) with no
/// provider-style flags and whose first positional is not bound by `params` or `token`/`place`/`buffer`.
fn is_legacy_completer(sig: &Signature, params: &[(String, Vec<String>)]) -> bool {
    if sig.named.iter().any(|f| f.long != "help") {
        return false;
    }
    let first = sig.required_positional.first().or_else(|| {
        sig.optional_positional
            .first()
            .filter(|p| matches!(p.name.as_str(), "context" | "spans"))
    });
    let Some(p0) = first else { return false };
    !matches!(p0.name.as_str(), "token" | "place" | "buffer")
        && !params.iter().any(|(k, v)| k == &p0.name && !v.is_empty())
        && matches!(p0.shape, SyntaxShape::String | SyntaxShape::Any)
        && sig.required_positional.len() <= 2
}

impl Catalog for NuCatalog<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        HighlightCatalog(self.working_set).family(head)
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        HighlightCatalog(self.working_set).resolve_type(id)
    }

    fn type_sections(&self, id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        HighlightCatalog(self.working_set).type_sections(id)
    }

    fn world(&self, destination: &str) -> Admission {
        self.engine_state
            .completion
            .shared::<Admissions>()
            .get(destination)
    }

    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        Some(self.working_set.get_decl_signature_shared(decl_id))
    }

    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> Option<Provided> {
        let (key, legacy) = self.provider_key(decl_id, params, asked);
        let fetched = self.fetch_provider(
            decl_id,
            key,
            params.to_vec(),
            asked_inputs(asked, self.buffer),
            legacy.then(|| self.buffer.to_owned()),
            self.cwd_for(asked),
        );
        let table = match fetched.rows {
            Some(Ok(value)) => table_of_answer(&value)?,
            Some(Err(_)) => return None,
            // Still running: its rows come with the answer given once it ends.
            None => Table::default(),
        };
        Some(Provided {
            table: Arc::new(table),
            freshness: fetched.freshness,
        })
    }

    fn is_custom_envelope(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> bool {
        let (key, _) = self.provider_key(decl_id, params, asked);
        let source_key = self.source_key(decl_id, key, self.cwd_for(asked));
        matches!(
            tables::table_cache(self.engine_state).peek(&source_key),
            Some(Ok(val)) if matches!(val.as_ref(), Value::Record { .. } | Value::Nothing { .. })
        )
    }

    /// `@expand PROVIDER`: the provider is handed the word as its parameter `word` if it
    /// declares one, and answers the words it stands for, or a table of `name` and `expansion`
    /// (or a record by name) from which the word's row is taken.
    fn expand(&self, provider: DeclId, word: &str) -> Option<Vec<String>> {
        let params = vec![("word".to_owned(), vec![word.to_owned()])];
        let fetched = self.fetch_provider(
            provider,
            params.clone(),
            params,
            Vec::new(),
            None,
            self.cwd_for(&Asked::default()),
        );
        let value = fetched.rows?.ok()?;
        expansion_of(&value, word)
    }

    /// `@expand`: list all expandable alias names and descriptions for dispatch completion (Gap 8).
    fn expand_names(&self, provider: DeclId) -> Vec<(String, Option<String>)> {
        let sig = self.working_set.get_decl_signature_shared(provider);
        // Only enumerate when the provider can run with no required parameters.
        if !sig.required_positional.is_empty()
            || sig.named.iter().any(|f| f.required && f.long != "help")
        {
            return Vec::new();
        }
        let fetched = self.fetch_provider(
            provider,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            self.cwd_for(&Asked::default()),
        );
        match fetched.rows {
            Some(Ok(value)) => expand_names_of(&value),
            _ => Vec::new(),
        }
    }

    /// The rows kept fresh for `decl_id` asked with no parameters in `cwd` (the call's `-C`
    /// directory, else the working directory), as [`Self::provide_table`] keeps them: a peek
    /// that neither runs the provider nor counts as a use.
    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        let asked = Asked {
            cwd,
            ..Asked::default()
        };
        let key = self.source_key(decl_id, Vec::new(), self.cwd_for(&asked));
        match tables::table_cache(self.engine_state).peek(&key)? {
            Ok(value) => table_of_answer(&value).map(Arc::new),
            Err(_) => None,
        }
    }

    fn system(&self, table: BuiltinTable, world: &World) -> Option<Vec<(String, Option<String>)>> {
        if *world != World::Local {
            return None;
        }
        crate::completions::system::list(table, self.engine_state, self.stack)
    }

    fn commands(
        &self,
        world: &World,
        typed: &str,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Option<Vec<(String, Option<String>)>> {
        if *world != World::Local {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        // Visible single-word known externs first so matching commands carry their descriptions.
        self.working_set.traverse_commands(|name_bytes, decl_id| {
            let decl = self.working_set.get_decl(decl_id);
            if !decl.is_known_external()
                || decl.signature().category == nu_protocol::Category::Removed
            {
                return;
            }
            let Ok(name) = std::str::from_utf8(name_bytes) else {
                return;
            };
            if name.contains(' ') || !fits(typed, name) || !seen.insert(name.to_owned()) {
                return;
            }
            let desc = (!decl.description().is_empty()).then(|| decl.description().to_owned());
            out.push((name.to_owned(), desc));
        });

        let max_results = self
            .stack
            .get_config(self.engine_state)
            .completions
            .external
            .max_results as usize;
        let dirs: Vec<PathBuf> =
            nu_engine::env::path_str(self.engine_state, self.stack, Span::unknown())
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default();
        let files = match self.cache {
            Some(cache) => cache.path_entries(&dirs, None),
            None => Arc::new(PathEntries::scan(&dirs)),
        };
        let mut path_count = 0usize;
        for (file_name, file_path) in files.iter() {
            if path_count >= max_results
                || seen.contains(file_name)
                || !fits(typed, file_name)
                || !is_executable_command(&file_path)
            {
                continue;
            }
            seen.insert(file_name.to_owned());
            path_count += 1;
            out.push((file_name.to_owned(), None));
        }
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Some(out)
    }
}

/// What a provider is asked, as a custom completer is handed it, for the parameters `token`,
/// `place` and `buffer`: the text typed, the words of the call up to the cursor, and the line.
fn asked_inputs(asked: &Asked<'_>, buffer: &str) -> Vec<(&'static str, Value)> {
    let span = Span::unknown();
    let target = Value::record(
        nu_protocol::record! {
            "start" => Value::int(asked.span.start as i64, span),
            "end" => Value::int(asked.span.end as i64, span),
        },
        span,
    );
    let kind = if asked.typed.starts_with('-') {
        "flag"
    } else {
        "value"
    };
    let words = (asked.words.iter())
        .map(|word| Value::string(*word, span))
        .collect();
    vec![
        (
            "token",
            Value::record(
                nu_protocol::record! {
                    "text" => Value::string(asked.typed, span),
                    "kind" => Value::string(kind, span),
                    "span" => target.clone(),
                },
                span,
            ),
        ),
        (
            "place",
            Value::record(
                nu_protocol::record! {
                    "command" => Value::list(words, span),
                    "cursor" => Value::int(buffer.len() as i64, span),
                    "target" => target,
                },
                span,
            ),
        ),
        ("buffer", Value::string(buffer, span)),
    ]
}

/// Hand a provider the values the line gives its parameters, by name: a list parameter takes
/// every value, any other the last; a switch is set by `true`. What it is `asked` goes to the
/// parameters `token`, `place` and `buffer` it declares. Legacy positional completers
/// (`[context: string, position?: int]`) receive `(buffer, buffer.len())`.
fn bind_params(
    call: &mut ir::CallBuilder,
    stack: &mut Stack,
    signature: &nu_protocol::Signature,
    params: &[(String, Vec<String>)],
    asked: &[(&'static str, Value)],
    legacy_buffer: Option<&str>,
    span: Span,
) {
    use nu_protocol::SyntaxShape;
    let value_of = |shape: &SyntaxShape, values: &[String]| match shape {
        SyntaxShape::List(_) => Value::list(
            values.iter().map(|v| Value::string(v, span)).collect(),
            span,
        ),
        SyntaxShape::Boolean => Value::bool(values.last().is_some_and(|v| v == "true"), span),
        SyntaxShape::Int => (values.last())
            .and_then(|v| v.parse().ok())
            .map_or_else(|| Value::nothing(span), |v| Value::int(v, span)),
        _ => values
            .last()
            .map_or_else(|| Value::nothing(span), |v| Value::string(v, span)),
    };
    let given = |name: &str| {
        (params.iter())
            .find(|(key, values)| key == name && !values.is_empty())
            .map(|(_, values)| values.as_slice())
    };
    let positionals: Vec<&nu_protocol::PositionalArg> = (signature.required_positional.iter())
        .chain(&signature.optional_positional)
        .collect();
    let value_for =
        |idx: usize, positional: &nu_protocol::PositionalArg| match given(&positional.name) {
            Some(values) => Some(value_of(&positional.shape, values)),
            None => (asked.iter())
                .find(|(key, _)| *key == positional.name)
                .map(|(_, val)| val.clone())
                .or_else(|| {
                    let buf = legacy_buffer?;
                    match idx {
                        0 => Some(Value::string(buf, span)),
                        1 if matches!(positional.shape, SyntaxShape::Int | SyntaxShape::Any) => {
                            Some(Value::int(buf.len() as i64, span))
                        }
                        _ => None,
                    }
                }),
        };
    // A missing value before a given one is `null`; none is passed after the last given one.
    let last = positionals
        .iter()
        .enumerate()
        .rposition(|(i, p)| value_for(i, p).is_some());
    for (i, positional) in positionals
        .iter()
        .enumerate()
        .take(last.map_or(0, |last| last + 1))
    {
        let val = value_for(i, positional).unwrap_or_else(|| Value::nothing(span));
        call.add_positional(stack, span, val);
    }
    if let Some(rest) = &signature.rest_positional
        && let Some(values) = given(&rest.name)
    {
        for value in values {
            call.add_positional(stack, span, Value::string(value, span));
        }
    }
    for flag in &signature.named {
        let short = flag.short.map(String::from).unwrap_or_default();
        let name = if flag.long.is_empty() {
            &short
        } else {
            &flag.long
        };
        let Some(values) = given(name) else {
            continue;
        };
        match &flag.arg {
            None if values.last().is_some_and(|v| v == "true") => {
                call.add_flag(stack, &flag.long, &short, span);
            }
            None => {}
            Some(shape) => {
                call.add_named(stack, &flag.long, &short, span, value_of(shape, values));
            }
        }
    }
}

/// The table a provider answered: its rows, or a custom completer's `completions`.
fn table_of_answer(value: &Value) -> Option<Table> {
    match value {
        Value::Record { val, .. } if val.contains("completions") => {
            table_of_answer(val.get("completions")?)
        }
        value => Table::from_value(value),
    }
}

fn expand_columns(table: &Table) -> (&str, Option<&str>) {
    match table.columns() {
        [first, second, ..] if table.column("name").is_none() => {
            (first.as_str(), Some(second.as_str()))
        }
        _ => ("name", table.column("expansion").map(|_| "expansion")),
    }
}

/// The words `word` stands for, by what an expanding provider answered.
fn expansion_of(value: &Value, word: &str) -> Option<Vec<String>> {
    let words = |text: &str| text.split_whitespace().map(str::to_owned).collect();
    match value {
        Value::String { val, .. } => Some(words(val)),
        Value::Record { val, .. } => Some(words(&val.get(word)?.coerce_str().ok()?)),
        Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => Some(
            vals.iter()
                .filter_map(|v| v.coerce_str().ok().map(|s| s.into_owned()))
                .collect(),
        ),
        value => {
            let table = Table::from_value(value)?;
            let (name, exp) = expand_columns(&table);
            let row = table
                .rows()
                .iter()
                .find(|row| table.cell(row, name) == Some(word))?;
            Some(words(table.cell(row, exp?)?))
        }
    }
}

/// All expandable alias names and descriptions from an `@expand` provider's table or record.
fn expand_names_of(value: &Value) -> Vec<(String, Option<String>)> {
    match value {
        Value::Record { val, .. } => val
            .iter()
            .map(|(k, v)| (k.clone(), v.coerce_str().ok().map(|s| s.into_owned())))
            .collect(),
        other => {
            let Some(table) = Table::from_value(other) else {
                return Vec::new();
            };
            let (name_col, exp_col) = expand_columns(&table);
            if table.column(name_col).is_none() {
                return Vec::new();
            }
            table
                .rows()
                .iter()
                .filter_map(|row| {
                    let name = table.cell(row, name_col).filter(|s| !s.is_empty())?;
                    let desc = table
                        .cell(row, "description")
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .or_else(|| {
                            exp_col
                                .and_then(|c| table.cell(row, c))
                                .filter(|s| !s.is_empty())
                                .map(|e| format!("alias for `{e}`"))
                        });
                    Some((name.to_owned(), desc))
                })
                .collect()
        }
    }
}

/// Parse `line` at `cursor` and route it through `nu-completion` if a declared spec owns the
/// call.
pub(crate) fn answer_line(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor_pos: usize,
) -> Option<Answer> {
    // A script asked: it waits for the providers it needs, whatever the line editor would, and
    // its request is its own, so live sources run again and the line editor's runs go on.
    let _request = tables::table_cache(engine_state).begin_request(RequestKind::Script);
    crate::completions::host::patiently(|| answer_line_now(engine_state, stack, line, cursor_pos))
}

fn answer_line_now(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor_pos: usize,
) -> Option<Answer> {
    let cursor_pos = line.floor_char_boundary(cursor_pos.min(line.len()));
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.skip_module_load = true;
    let base = working_set.next_span_start();
    let block = nu_parser::parse(&mut working_set, None, line.as_bytes(), false);
    let file_span = Span::new(base, base + line.len());
    let site = cursor::analyze(&working_set, &block, file_span, base + cursor_pos);

    let catalog =
        NuCatalog::new(engine_state, &working_set, stack).with_buffer(&line[..cursor_pos]);
    let fits = |typed: &str, cand: &str| {
        typed.is_empty()
            || cand
                .to_ascii_lowercase()
                .starts_with(&typed.to_ascii_lowercase())
    };

    let (atoms, hole, typed_in_hole) = match site.wants {
        Wants::External { head, args } => {
            cursor::external_atoms(&working_set, head, args, base + cursor_pos, base)
        }
        Wants::Arg { call, .. } | Wants::Flag { call, .. } | Wants::FlagValue { call, .. } => {
            cursor::native_atoms(&working_set, call, base + cursor_pos, base)
        }
        _ => return None,
    };
    let head_name = atoms.first().and_then(|a| a.text)?;
    if !catalog.has_command(head_name) {
        return None;
    }
    Some(
        Router {
            catalog: &catalog,
            world: &World::Local,
        }
        .answer(&atoms, hole, typed_in_hole, &fits),
    )
}

/// Answer an already-parsed external or wrapper call in `world`, returning `(answer, is_user_spec)`.
pub(crate) fn answer_atoms_in_world(
    engine_state: &EngineState,
    context: &crate::completions::Context,
    world: &World,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<(Answer, bool)> {
    let head_name = atoms.first().and_then(|a| a.text)?;
    let catalog = NuCatalog::new(engine_state, context.working_set, context.stack)
        .with_buffer(context.buffer)
        .with_cache(context.cache);
    if !catalog.has_command(head_name) {
        return None;
    }
    let is_user = catalog.is_user_command(head_name);
    let fits = |typed: &str, cand: &str| {
        typed.is_empty()
            || crate::completions::completion_options::NuMatcher::<()>::new(
                typed,
                context.options,
                false,
            )
            .check_match(cand)
            .is_some()
    };
    let answer = Router {
        catalog: &catalog,
        world,
    }
    .answer(atoms, hole, typed_in_hole, &fits);
    Some((answer, is_user))
}

/// True if `answer` delegates a command tail (either deferred or resolved at its head word).
pub(crate) fn has_delegation(answer: &Answer) -> bool {
    answer.sections.iter().any(|sec| {
        sec.delegated
            || matches!(
                sec.verdict,
                nu_completion::Verdict::Deferred(nu_completion::Deferred::CommandLine { .. })
            )
    })
}

/// The worlds remote destinations were admitted as in this session (`completion admit`).
#[derive(Default)]
pub(crate) struct Admissions(RwLock<HashMap<String, Admission>>);

impl Admissions {
    pub(crate) fn admit(&self, destination: String, admission: Admission) {
        let mut admissions = self.0.write().unwrap_or_else(PoisonError::into_inner);
        admissions.insert(destination, admission);
    }

    fn get(&self, destination: &str) -> Admission {
        let admissions = self.0.read().unwrap_or_else(PoisonError::into_inner);
        admissions
            .get(destination)
            .cloned()
            .unwrap_or(Admission::Unresolved)
    }
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// Convert a [`nu_completion::Answer`] into [`crate::completions::SemanticSuggestion`]s,
/// returning `None` when the answer defers to fallback/legacy completion.
pub(crate) fn suggestions_from_answer(
    answer: &Answer,
    context: &crate::completions::Context,
    program: &str,
    hole: usize,
) -> Option<Vec<crate::completions::SemanticSuggestion>> {
    use crate::completions::{
        Candidates, Context, HelpAt, HelpFor, SemanticSuggestion, Slot, Source, System, ask,
        custom_completions::UserCompletion, delegation, to_reedline_span,
    };
    use nu_completion::{Deferred, Part, Verdict};
    use nu_protocol::{SuggestionKind, Type, engine::CommandType};
    use reedline::Suggestion;
    use std::{borrow::Cow, collections::BTreeMap};

    if answer.sections.is_empty()
        || answer
            .sections
            .iter()
            .all(|s| matches!(s.verdict, Verdict::Deferred(Deferred::Fallback)))
    {
        return None;
    }

    let token_span = to_reedline_span(context.span, context.offset);
    let raw_typed = context.prefix_str();
    let cursor_rel = token_span.start + context.prefix.len();
    let short_typed =
        raw_typed.len() > 1 && raw_typed.starts_with('-') && !raw_typed.starts_with("--");

    let mut out = Vec::new();
    let mut deferred_command_lines = Vec::new();
    let mut deferred_paths = Vec::new();
    let mut deferred_custom = Vec::new();
    let mut pre_filtered_items = Vec::new();
    let mut grouped_ranked: BTreeMap<(usize, usize), Vec<(String, SemanticSuggestion)>> =
        BTreeMap::new();
    let mut seen_keys = std::collections::HashSet::new();

    for sec in &answer.sections {
        match &sec.verdict {
            Verdict::Deferred(Deferred::CommandLine { byte_start, .. }) => {
                push_unique(&mut deferred_command_lines, *byte_start);
            }
            Verdict::Deferred(Deferred::Paths { dirs, replace, cwd }) => {
                push_unique(&mut deferred_paths, (*dirs, replace.clone(), cwd.clone()));
            }
            Verdict::Deferred(Deferred::Custom(decl_id)) => {
                push_unique(&mut deferred_custom, *decl_id);
            }
            Verdict::Deferred(Deferred::Fallback) => {}
            _ => {
                for offer in &sec.offers {
                    if offer.short_of_long && !short_typed {
                        continue;
                    }
                    let offer_span = reedline::Span::new(offer.replace.start, offer.replace.end);
                    let (value, display_override, span, match_text) = if offer.raw_custom {
                        let span = if offer.replace.start <= token_span.start + 1 {
                            token_span
                        } else {
                            offer_span
                        };
                        (offer.value.clone(), None, span, offer.value.clone())
                    } else {
                        let match_text = if offer_span == token_span && offer.value != offer.insert
                        {
                            offer.insert.clone()
                        } else {
                            offer.value.clone()
                        };
                        (
                            offer.insert.clone(),
                            (offer.value != offer.insert).then(|| offer.value.clone()),
                            offer_span,
                            match_text,
                        )
                    };
                    if !seen_keys.insert((value.clone(), span.start, span.end)) {
                        continue;
                    }
                    let kind = match offer.kind {
                        Part::OptionName => Some(SuggestionKind::Flag),
                        Part::Dispatch => {
                            Some(SuggestionKind::Command(CommandType::External, None))
                        }
                        _ => Some(SuggestionKind::Value(Type::String)),
                    };
                    let append_whitespace =
                        !matches!(offer.kind, Part::Capture(_)) && !value.ends_with('=');
                    let item = SemanticSuggestion {
                        suggestion: Suggestion {
                            value,
                            display_override,
                            description: offer.description.clone(),
                            span,
                            append_whitespace,
                            ..Suggestion::default()
                        },
                        kind,
                        source: Some(Cow::Borrowed("declared")),
                        help_at: (!sec.delegated).then(|| {
                            Arc::new(HelpAt {
                                command: HelpFor::External(program.to_owned()),
                                slot: if matches!(offer.kind, Part::OptionName) {
                                    Slot::Flag
                                } else {
                                    Slot::Argument
                                },
                            })
                        }),
                        ..Default::default()
                    };
                    if offer.pre_filtered
                        || (raw_typed.is_empty() && sec.owner.part == Part::Terminator)
                    {
                        pre_filtered_items.push(item);
                    } else {
                        grouped_ranked
                            .entry((span.start, span.end))
                            .or_default()
                            .push((match_text, item));
                    }
                }
            }
        }
    }

    if !pre_filtered_items.is_empty() {
        out.extend(Candidates::kept(pre_filtered_items).suggestions(context));
    }
    for ((start, end), items) in grouped_ranked {
        let mut candidates = Candidates::default();
        if start != token_span.start || end != token_span.end {
            let sub_end = cursor_rel.clamp(start, end);
            candidates.needle = Some(context.buffer.get(start..sub_end).unwrap_or("").to_owned());
        }
        for (match_text, item) in items {
            candidates.push_as(match_text, item);
        }
        out.extend(candidates.suggestions(context));
    }
    // `env` takes `NAME=value` assignments right where the wrapped command may start.
    if answer.sections.iter().any(|sec| {
        sec.owner.key.first().map(String::as_str) == Some("env")
            && (sec.delegated
                || matches!(
                    sec.verdict,
                    Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) if from_atom == hole
                ))
    }) {
        out.extend(ask([Source::System(System::EnvAssignments)], context));
    }
    for byte_start in deferred_command_lines {
        if let Some(delegated) =
            delegation::complete(context, byte_start, delegation::Sources::default())
        {
            out.extend(delegated);
        }
    }
    for decl_id in deferred_custom {
        if let Some(user) = UserCompletion::parameter(context.working_set, decl_id) {
            let found = ask([Source::Custom(user)], context);
            // If a rest completer delegated a command line (`wrap prog --q`), the delegated
            // command owns the site instead of the wrapper's own flags.
            if found.iter().any(|item| {
                item.source
                    .as_deref()
                    .is_some_and(|source| source.starts_with("delegated"))
            }) {
                return Some(found);
            }
            out.extend(found);
        }
    }
    for (directories, replace, cwd_override) in deferred_paths {
        // Narrow token span when completing an attached or mid-word path (`--file=pa`,
        // `container:pa`, `./pa:/dest` -> replace the path hole's range only).
        let target_span = Span::new(
            context.offset + replace.start,
            (context.offset + replace.end).max(context.offset + replace.start),
        );
        let mut target = if target_span != context.span {
            context.token(target_span)
        } else {
            *context
        };
        let mut rebased_stack;
        if let Some(dir) = cwd_override
            && let Ok(base) = target.working_set.permanent_state.cwd(Some(target.stack))
        {
            let expanded = nu_path::expand_path_with(dir, base, true);
            rebased_stack = target.stack.clone();
            rebased_stack.add_env_var(
                "PWD".to_owned(),
                Value::string(expanded.to_string_lossy().into_owned(), Span::unknown()),
            );
            target = Context {
                stack: &rebased_stack,
                ..target
            };
        }
        out.extend(ask([Source::Paths { directories }], &target));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::{Deferred, Verdict};

    fn engine_with_wrappers() -> EngineState {
        let mut engine_state = nu_cmd_lang::create_default_context();
        register_shipped_wrappers(&mut engine_state);
        engine_state
    }

    #[test]
    fn every_shipped_wrapper_is_lowered() {
        let engine_state = engine_with_wrappers();
        let fallback = engine_state
            .fallback_externs()
            .expect("shipped wrappers registered");
        let mut heads: Vec<String> = fallback
            .extern_families
            .keys()
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .collect();
        heads.sort_unstable();
        let wrappers = [
            "doas", "env", "exec", "nice", "nohup", "strace", "sudo", "time", "timeout",
            "valgrind", "watch", "xargs",
        ];
        assert_eq!(heads, wrappers);
        let working_set = StateWorkingSet::new(&engine_state);
        let catalog = HighlightCatalog(&working_set);
        for head in wrappers {
            assert!(catalog.has_family(head), "{head} should lower");
        }
    }

    #[test]
    fn shipped_wrappers_match_every_delegation_case() {
        /// `(wrapper, args, expected_arg_index_where_command_starts)`
        const CASES: &[(&str, &[&str], Option<usize>)] = &[
            ("sudo", &["gi"], Some(0)),
            ("sudo", &[""], Some(0)),
            ("sudo", &["-u", "root", "gi"], Some(2)),
            ("sudo", &["-u", "ro"], None),
            ("sudo", &["--user=root", "gi"], Some(1)),
            ("sudo", &["--user", "root", "gi"], Some(2)),
            ("sudo", &["-Eu", "root", "gi"], Some(2)),
            ("sudo", &["-Eu", "ro"], None),
            ("sudo", &["-uroot", "gi"], Some(1)),
            ("sudo", &["-hhost", "gi"], Some(1)),
            ("sudo", &["-E", "gi"], Some(1)),
            ("sudo", &["-E", "FOO=1", "gi"], Some(2)),
            ("sudo", &["--", "gi"], Some(1)),
            ("sudo", &["--back"], None),
            ("sudo", &["-"], None),
            ("sudo", &["-e", "file"], None),
            ("sudo", &["-e", ""], None),
            ("sudo", &["-K", ""], None),
            ("sudo", &["-u", "root", "-e", "fi"], None),
            ("doas", &["-u", "root", "gi"], Some(2)),
            ("doas", &["-C", "conf", "-s", "gi"], Some(3)),
            ("doas", &["FOO=1"], Some(0)),
            ("env", &["A=1", "B=2", "gi"], Some(2)),
            ("env", &["A=1", "B"], Some(1)),
            ("env", &["A="], None),
            ("env", &["-u", "A", "gi"], Some(2)),
            ("env", &["-i", "A=1", "gi"], Some(2)),
            ("env", &["-S", "a b", "gi"], Some(2)),
            ("nice", &["-n", "5", "git"], Some(2)),
            ("nice", &["-n5", "git"], Some(1)),
            ("nice", &["-10", "git"], Some(1)),
            ("nice", &["--adjustment=5", "git"], Some(1)),
            ("nice", &["-n", "5"], None),
            ("nohup", &["git"], Some(0)),
            ("time", &["-p", "git"], Some(1)),
            ("time", &["-o", "out", "git"], Some(2)),
            ("timeout", &["5", "git"], Some(1)),
            ("timeout", &["5"], None),
            ("timeout", &[""], None),
            ("timeout", &["-s", "KILL", "5", "git"], Some(3)),
            ("timeout", &["--kill-after", "1", "5", "git"], Some(3)),
            ("timeout", &["--kill-after=1", "5", "sudo"], Some(2)),
            ("watch", &["-n", "2", "git"], Some(2)),
            ("watch", &["-d", "git"], Some(1)),
            ("watch", &["-n2", "-t", "git"], Some(2)),
            ("xargs", &["-n", "1", "-I", "{}", "echo"], Some(4)),
            ("xargs", &["-0", "-P", "4", "rm"], Some(3)),
            ("xargs", &["-i", "echo"], Some(1)),
            ("xargs", &["--max-args", "1", "echo"], Some(2)),
            ("exec", &["-a", "name", "git"], Some(2)),
            ("exec", &["git"], Some(0)),
        ];
        let engine_state = engine_with_wrappers();
        let working_set = StateWorkingSet::new(&engine_state);
        let catalog = HighlightCatalog(&working_set);
        let router = Router {
            catalog: &catalog,
            world: &World::Local,
        };
        let fits = |typed: &str, cand: &str| cand.starts_with(typed);
        for (name, words, expected) in CASES {
            let mut atoms = Vec::with_capacity(words.len() + 1);
            let mut off = 0usize;
            atoms.push(Atom::bare(name, off..off + name.len()));
            off += name.len() + 1;
            for w in *words {
                atoms.push(Atom::bare(w, off..off + w.len()));
                off += w.len() + 1;
            }
            let hole = atoms.len() - 1;
            let typed = words.last().map_or(0, |w| w.len());
            let ans = router.answer(&atoms, hole, typed, &fits);
            let got = ans.sections.iter().find_map(|s| match s.verdict {
                Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => {
                    Some(from_atom.saturating_sub(1))
                }
                _ => None,
            });
            assert_eq!(got, *expected, "{name} {}", words.join(" "));
        }
    }

    #[test]
    fn sudo_edits_files_instead_of_running_a_command() {
        let engine_state = engine_with_wrappers();
        let working_set = StateWorkingSet::new(&engine_state);
        let catalog = HighlightCatalog(&working_set);
        let router = Router {
            catalog: &catalog,
            world: &World::Local,
        };
        let fits = |typed: &str, cand: &str| cand.starts_with(typed);
        let answer = |line: &str| {
            let mut atoms = Vec::new();
            let mut off = 0;
            for word in line.split(' ') {
                atoms.push(Atom::bare(word, off..off + word.len()));
                off += word.len() + 1;
            }
            let typed = atoms.last().and_then(|a| a.text).map_or(0, str::len);
            router.answer(&atoms, atoms.len() - 1, typed, &fits)
        };
        let verdicts = |line: &str| -> Vec<String> {
            (answer(line).sections.iter())
                .filter(|s| {
                    !s.offers.is_empty() || !matches!(s.verdict, Verdict::Empty(_) | Verdict::Text)
                })
                .map(|s| format!("{:?}", s.verdict))
                .collect()
        };

        // Editing: the words after -e are files, never a command.
        let edit = verdicts("sudo -e ");
        assert!(
            edit.iter().all(|v| v.contains("Paths")) && !edit.is_empty(),
            "{edit:?}"
        );
        // The credential options take nothing after them.
        let remove = verdicts("sudo -K ");
        assert!(
            remove.iter().all(|v| !v.contains("CommandLine")),
            "{remove:?}"
        );
        // A command still completes alone.
        let command = verdicts("sudo gi");
        assert!(
            !command.is_empty() && command.iter().all(|v| v.contains("CommandLine")),
            "{command:?}"
        );
    }

    #[test]
    fn shipped_wrappers_take_nothing_from_a_session() {
        let mut engine_state = engine_with_wrappers();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let source = b"extern \"sudo frob\" [-x*]\nextern sudo [--frob(-F)*]";
        let _ = nu_parser::parse(&mut working_set, None, source, false);
        assert!(working_set.parse_errors.is_empty());
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("merged");
        let working_set = StateWorkingSet::new(&engine_state);
        let stack = Stack::new();
        let catalog = NuCatalog::new(&engine_state, &working_set, &stack);
        assert!(catalog.is_user_command("sudo"));
        // The fallback overlay's own sudo extern stays untouched by user declarations.
        let fallback = engine_state
            .fallback_externs()
            .expect("shipped wrappers registered");
        let fallback_sudo = fallback
            .extern_families
            .get(b"sudo".as_slice())
            .expect("shipped sudo");
        for (_, id) in fallback_sudo {
            let ext = working_set.get_decl(*id).as_extern().expect("extern");
            assert!(ext.flag("--frob").is_none());
        }
    }

    #[test]
    fn shipped_wrapper_lookup_ignores_directory_and_extension() {
        let engine_state = engine_with_wrappers();
        let working_set = StateWorkingSet::new(&engine_state);
        for name in ["sudo", "/usr/bin/sudo", "sudo.exe", "^watch"] {
            assert!(has_shipped_spec(&working_set, name), "{name}");
        }
        for name in ["", "sudoedit", "git", "/"] {
            assert!(!has_shipped_spec(&working_set, name), "{name}");
        }
    }

    #[test]
    fn provider_never_triggers_command_not_found_hook_or_prompts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sentinel = dir.path().join("hook-ran");
        let sentinel_str = sentinel.to_string_lossy().replace('\\', "/");

        let mut engine_state = crate::add_cli_context(nu_command::add_shell_command_context(
            nu_cmd_lang::create_default_context(),
        ));
        engine_state.is_interactive = true;
        let mut stack = Stack::new();
        stack.add_env_var(
            "PWD".into(),
            Value::string(dir.path().to_string_lossy(), Span::unknown()),
        );

        let setup = format!(
            r#"
            $env.config.hooks.command_not_found = {{|cmd|
                "triggered" | save --force "{sentinel_str}"
                print "Bring $cmd into scope? [y/N]:"
                null
            }}
            def missing-tmux-sessions []: nothing -> table<session: string> {{
                ^definitely_missing_tmux_binary_for_test list-sessions | lines | wrap session
            }}
            def prompting-provider []: nothing -> table<value: string> {{
                print "should not reach stdout"
                let _ = input "Proceed? [y/N]: "
                [[value]; [should-not-happen]]
            }}
            extern fake-tmux []
            extern "fake-tmux attach-session" [
                -t: string@missing-tmux-sessions.session
                -p: string@prompting-provider.value
            ]
            "#
        );

        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = nu_parser::parse(&mut working_set, None, setup.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("merged");
        nu_engine::eval_block::<nu_protocol::debugger::WithoutDebug>(
            &engine_state,
            &mut stack,
            &block,
            PipelineData::empty(),
        )
        .expect("eval setup");

        let line = "fake-tmux attach-session -t ";
        let answer = answer_line(&engine_state, &stack, line, line.len()).expect("routed");
        assert!(
            !sentinel.exists(),
            "command_not_found hook must never run during completion"
        );
        assert!(
            answer.sections.iter().all(|s| s.offers.is_empty()),
            "missing external provider should yield empty offers, got {:?}",
            answer.sections
        );

        // A provider attempting interactive `input` must fail cleanly without hanging.
        let prompt_line = "fake-tmux attach-session -p ";
        let prompt_answer =
            answer_line(&engine_state, &stack, prompt_line, prompt_line.len()).expect("routed");
        assert!(
            prompt_answer.sections.iter().all(|s| s.offers.is_empty()),
            "prompting provider should yield empty offers, got {:?}",
            prompt_answer.sections
        );
    }

    #[test]
    fn describe_atoms_in_find_exec_body() {
        use nu_completion::ActiveSlot;

        let mut engine_state = nu_cmd_lang::create_default_context();
        let setup = r#"
            type find-expr = [find-term (("-o" | "-a")? find-term)*]
            type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob]
                           | [
                               -exec: string@(command --until [";" "+"])  # Run a command on the path
                           ]
            extern find [...start: path, ...expr: find-expr]
            extern myrm [-f, ...files: path]
            extern runner [-exec: string@(command --until [";" "+"])]  # Top-level exec body
            extern gb [(revision: string@[main dev])? -- file: path -b --root]
        "#;
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = nu_parser::parse(&mut working_set, None, setup.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        engine_state
            .merge_delta(working_set.render())
            .expect("merge");

        let describe_line = |line: &str| -> CallHelp {
            let mut ws = StateWorkingSet::new(&engine_state);
            let base = ws.next_span_start();
            let block = nu_parser::parse(&mut ws, None, line.as_bytes(), false);
            let site = cursor::analyze(
                &ws,
                &block,
                Span::new(base, base + line.len()),
                base + line.len(),
            );
            let (atoms, hole, typed) = match site.wants {
                Wants::External { head, args } => {
                    cursor::external_atoms(&ws, head, args, base + line.len(), base)
                }
                Wants::Arg { call, .. }
                | Wants::Flag { call, .. }
                | Wants::FlagValue { call, .. } => {
                    cursor::native_atoms(&ws, call, base + line.len(), base)
                }
                other => panic!("unexpected site for `{line}`: {other:?}"),
            };
            describe_atoms(&ws, &atoms, hole, typed).expect("expected CallHelp")
        };

        // At command head of `-exec`, describe `-exec` expecting `<command>`, never `start`.
        let head = describe_line("find . -exec ");
        assert_eq!(head.readings.len(), 1);
        assert!(
            matches!(
                &head.readings[0].active,
                ActiveSlot::Sequence { slot_name, expected, .. }
                    if slot_name == "-exec" && expected == &["<command>"]
            ),
            "unexpected head help: {head:?}"
        );

        // Inside `find . -exec rm ` (undeclared `rm`), describe `-exec`'s own `{}` | `;` | `+`.
        let rm_body = describe_line("find . -exec rm ");
        assert_eq!(rm_body.readings.len(), 1);
        assert!(
            matches!(
                &rm_body.readings[0].active,
                ActiveSlot::Sequence { slot_name, expected, description }
                    if slot_name == "-exec"
                        && expected == &["{}", ";", "+"]
                        && description.as_deref() == Some("Run a command on the path")
            ),
            "unexpected rm body help: {rm_body:?}"
        );

        // After `{}` is written, terminators lead before `{}`.
        let after_ph = describe_line("find . -exec rm '{}' ");
        assert!(
            matches!(
                &after_ph.readings[0].active,
                ActiveSlot::Sequence { slot_name, expected, .. }
                    if slot_name == "-exec" && expected == &[";", "+", "{}"]
            ),
            "unexpected after-placeholder help: {after_ph:?}"
        );

        // Typing `-` inside `-exec rm -` stays in the `-exec` body instead of falling back to `start`.
        let dash = describe_line("find . -exec rm -");
        assert!(
            matches!(
                &dash.readings[0].active,
                ActiveSlot::Sequence { slot_name, expected, .. }
                    if slot_name == "-exec" && expected == &["{}", ";", "+"]
            ),
            "unexpected dash help: {dash:?}"
        );

        // When the inner command IS a declared extern (`myrm`), its readings lead and `-exec`
        // body expectations follow as a secondary reading.
        let declared_inner = describe_line("find . -exec myrm ");
        assert_eq!(declared_inner.route, ["myrm"]);
        assert!(
            matches!(
                &declared_inner.readings[0].active,
                ActiveSlot::Positional(slot) if slot.name == "files" && slot.rest
            ),
            "expected myrm's rest positional first: {declared_inner:?}"
        );
        assert!(
            declared_inner.readings.iter().any(|r| matches!(
                &r.active,
                ActiveSlot::Sequence { slot_name, expected, .. }
                    if slot_name == "-exec" && expected == &["{}", ";", "+"]
            )),
            "expected -exec expectations alongside inner readings: {declared_inner:?}"
        );

        // Top-level `Kind::Body` `-exec` behaves the same way.
        let top_body = describe_line("runner -exec rm ");
        assert!(
            matches!(
                &top_body.readings[0].active,
                ActiveSlot::Sequence { slot_name, expected, .. }
                    if slot_name == "-exec" && expected == &["{}", ";", "+"]
            ),
            "unexpected top-level body help: {top_body:?}"
        );

        // Post-terminator positional `file` remains visible in `gb `'s remaining slots.
        let gb_help = describe_line("gb ");
        assert!(
            matches!(
                &gb_help.readings[0].active,
                ActiveSlot::Positional(slot) if slot.name == "revision" && slot.optional
            ),
            "unexpected gb active slot: {gb_help:?}"
        );
        assert_eq!(
            gb_help.readings[0]
                .remaining
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["file"]
        );
    }
}
