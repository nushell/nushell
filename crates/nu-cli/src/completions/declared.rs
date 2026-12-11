//! Bridge between `nu-completion` (`extern`s written in the completion language, the shipped
//! wrappers, the worlds destinations were admitted as, and the Nu commands that provide values)
//! and Nushell's completion engine + `completion` CLI commands.

use super::{
    Candidates, Context, Detail, HelpAt, HelpFor, Order, Origin, Request, SemanticSuggestion, Slot,
    Source, System, ask, ask_open,
    cache::{CacheView, is_live},
    command_completions::is_executable_command,
    completer::Notice,
    custom_completions::{DeclaredInputs, UserCompletion, asked_inputs},
    data, delegation, host, tables, to_reedline_span,
};
use nu_completion::{
    Answer, Asked, At, Atom, CallHelp, Catalog, Declarations, Deferred, FileReads, Files,
    Freshness, Offer, Part, Provided, RequestKind, Router, Section, Site, SourceKey, Stop,
    SyntaxOnlyCatalog, Table, TypeDef, Verdict, World,
};
use nu_engine::eval_ir_call;
use nu_parser::cursor::{self, Wants};
pub(crate) use nu_parser::{WorkingSetCatalog as HighlightCatalog, head_stem};
use nu_protocol::{
    BuiltinTable, Category, DeclId, ExternDecl, Hooks, PipelineData, PositionalArg, Signature,
    Span, SuggestionKind, SyntaxShape, Type, TypeAliasId, Value,
    engine::{CommandType, EngineState, Stack, StateWorkingSet},
    ir,
};
use reedline::Suggestion;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{Arc, OnceLock},
};

/// The providers run at once, at most.
static PROVIDERS_RUNNING: host::Slots = host::Slots::new(32);

/// What `read` makes of the declared extern call that `atoms` are the words of, by its
/// declarations alone: no provider is run.
fn read_atoms<T>(
    ws: &StateWorkingSet,
    atoms: &[Atom<'_>],
    read: impl FnOnce(Router<'_>) -> Option<T>,
) -> Option<T> {
    let head = atoms.first().and_then(|a| a.text)?;
    let catalog = HighlightCatalog(ws);
    if !catalog.has_family(head) {
        return None;
    }
    read(Router {
        catalog: &SyntaxOnlyCatalog(&catalog),
        world: &World::Local,
    })
}

/// Syntax-only signature help for a declared extern call at `atoms[hole]` (never runs providers).
pub(crate) fn describe_atoms(
    ws: &StateWorkingSet,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<CallHelp> {
    read_atoms(ws, atoms, |router| {
        router.describe_at(atoms, hole, typed_in_hole)
    })
}

/// The place of `atoms[hole]` in a declared extern call, and what the words before it give.
pub(crate) fn site_of_atoms(
    ws: &StateWorkingSet,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<Site> {
    read_atoms(ws, atoms, |router| {
        router.site_at(atoms, hole, typed_in_hole)
    })
}

fn call_atoms<'a>(
    wants: &Wants<'a>,
    ws: &'a StateWorkingSet,
    cursor: usize,
    base: usize,
    extern_only: bool,
) -> Option<(Vec<Atom<'a>>, usize, usize)> {
    match *wants {
        Wants::External { head, args } => {
            Some(cursor::external_atoms(ws, head, args, cursor, base))
        }
        Wants::Call { call, .. } => {
            if extern_only {
                ws.get_decl(call.decl_id).as_extern()?;
            }
            Some(cursor::native_atoms(ws, call, cursor, base))
        }
        _ => None,
    }
}

/// Syntax-only signature help at `wants` when it targets a declared extern call.
pub(crate) fn extern_help_of(
    wants: &Wants<'_>,
    ws: &StateWorkingSet,
    cursor: usize,
    base: usize,
) -> Option<CallHelp> {
    let (atoms, hole, typed) = call_atoms(wants, ws, cursor, base, true)?;
    describe_atoms(ws, &atoms, hole, typed).filter(|h| !h.readings.is_empty())
}

fn parse_call_atoms<'a>(
    ws: &'a StateWorkingSet<'a>,
    block: &'a nu_protocol::ast::Block,
    line: &'a str,
    base: usize,
    cursor_pos: usize,
) -> Option<(Vec<Atom<'a>>, usize, usize)> {
    let site = cursor::analyze(
        ws,
        block,
        Span::new(base, base + line.len()),
        base + cursor_pos,
    );
    call_atoms(&site.wants, ws, base + cursor_pos, base, false)
}

/// [`Catalog`] backed by [`EngineState`], [`HighlightCatalog`], [`Admissions`], and Nu providers.
pub(crate) struct NuCatalog<'a> {
    engine_state: &'a EngineState,
    syntax: HighlightCatalog<'a>,
    stack: &'a Stack,
    buffer: &'a str,
    cache: Option<&'a CacheView>,
    env: OnceLock<u64>,
    notice: Option<&'a Notice>,
    /// The type of what is piped into the call that is answered.
    piped: Option<&'a Type>,
    /// The request providers are run for.
    asking: Option<&'a tables::TableRequest>,
}

impl<'a> NuCatalog<'a> {
    pub(crate) fn new(
        engine_state: &'a EngineState,
        working_set: &'a StateWorkingSet<'a>,
        stack: &'a Stack,
    ) -> Self {
        Self {
            engine_state,
            syntax: HighlightCatalog(working_set),
            stack,
            buffer: "",
            cache: None,
            env: OnceLock::new(),
            notice: None,
            piped: None,
            asking: None,
        }
    }

    fn working_set(&self) -> &'a StateWorkingSet<'a> {
        self.syntax.0
    }

    pub(crate) fn with_cache(mut self, cache: &'a CacheView) -> Self {
        self.cache = Some(cache);
        self
    }

    pub(crate) fn with_buffer(mut self, buffer: &'a str) -> Self {
        self.buffer = buffer;
        self
    }

    pub(crate) fn with_notice(mut self, notice: &'a Notice) -> Self {
        self.notice = Some(notice);
        self
    }

    pub(crate) fn with_piped(mut self, piped: Option<&'a Type>) -> Self {
        self.piped = piped;
        self
    }

    pub(crate) fn asked_by(mut self, asking: Option<&'a tables::TableRequest>) -> Self {
        self.asking = asking;
        self
    }

    pub(crate) fn has_command(&self, head: &str) -> bool {
        self.syntax.has_family(head)
    }

    pub(crate) fn is_user_command(&self, head: &str) -> bool {
        let has_user = |name: &str| !self.working_set().extern_family(name.as_bytes()).is_empty();
        let bare = head.trim_start_matches('^');
        let stem = head_stem(bare);
        has_user(bare) || (stem != bare && has_user(stem))
    }

    /// The directory a provider is run in: the one the call names, where it names one that
    /// there is, and else the one the shell is in.
    fn cwd_for(&self, named: Option<&str>) -> Option<PathBuf> {
        let cwd = self
            .engine_state
            .cwd(Some(self.stack))
            .ok()?
            .into_std_path_buf();
        let named = named
            .map(|d| {
                nu_path::expand_path_with(d, &cwd, true)
                    .components()
                    .collect::<PathBuf>()
            })
            .filter(|d| d.is_dir());
        Some(named.unwrap_or(cwd))
    }

    fn source_key(
        &self,
        decl_id: DeclId,
        params: Vec<(String, Vec<String>)>,
        cwd: Option<PathBuf>,
    ) -> SourceKey {
        let name = self.working_set().get_decl(decl_id).name();
        let source = tables::source_name(self.working_set(), decl_id, name);
        let env = *self
            .env
            .get_or_init(|| tables::env_signature(self.engine_state, self.stack));
        SourceKey {
            source,
            params,
            cwd,
            env,
        }
    }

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
        let config = self.stack.get_config(self.engine_state);
        let refresh = if is_live(&config.completions.cache.live, self.buffer) {
            tables::Refresh::LIVE
        } else {
            tables::provider_refresh(self.working_set(), decl_id, cwd.as_deref())
        };
        tables::fetch(
            self.engine_state,
            self.stack,
            self.asking,
            source_key,
            refresh,
            || self.provider_run(decl_id, cwd, params, asked, legacy_buf),
        )
    }

    fn provider_run(
        &self,
        decl_id: DeclId,
        cwd: Option<PathBuf>,
        params: Vec<(String, Vec<String>)>,
        asked: Vec<(&'static str, Value)>,
        legacy_buf: Option<String>,
    ) -> impl FnOnce(Stop, FileReads) -> Option<tables::SourceRows> + Send + 'static {
        let signature = self.working_set().get_decl(decl_id).signature();
        let parent_watcher = self
            .engine_state
            .is_watching_file_reads()
            .then(|| self.engine_state.clone());
        let mut engine = self.engine_state.clone();
        engine.signal_handlers = None;
        let _ = engine.merge_delta(self.working_set().delta.clone());
        engine.is_interactive = false;
        let mut engine_config = (*engine.config).clone();
        engine_config.hooks = Hooks::default();
        engine.set_config(engine_config);
        let isolated =
            super::completer::isolated_stack(&engine, Arc::new(self.stack.clone()), true);
        let mut stack = (*isolated).clone();
        if let Some(dir) = cwd {
            stack.add_env_var(
                "PWD".into(),
                Value::string(dir.to_string_lossy(), Span::unknown()),
            );
        }
        move |stop: Stop, reads: FileReads| {
            let _slot = PROVIDERS_RUNNING.take()?;
            host::stopped_by(&mut engine, &stop);
            engine.watch_file_reads(Arc::new(move |path, deep| {
                reads.record(path, deep);
                if let Some(parent) = &parent_watcher {
                    if deep {
                        parent.record_tree_read(path)
                    } else {
                        parent.record_file_read(path)
                    }
                }
            }));
            let span = Span::unknown();
            let mut call = ir::Call::build(decl_id, span);
            let legacy = legacy_buf.as_deref();
            bind_params(
                &mut call, &mut stack, &signature, &params, &asked, legacy, span,
            );
            let given = eval_ir_call(&engine, &mut stack, call, PipelineData::empty())
                .and_then(data::bounded);
            (!stop.is_stopped()).then(|| given.map(Arc::new).map_err(|err| err.to_string()))
        }
    }

    fn provider_key(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> (Vec<(String, Vec<String>)>, bool, DeclaredInputs) {
        let sig = self.working_set().get_decl_signature_shared(decl_id);
        let legacy = is_legacy_completer(&sig, params);
        let wanted = DeclaredInputs::from_signature(&sig);
        let span_str = || format!("{}..{}", asked.span.start, asked.span.end);
        let mut asked_vals = Vec::new();
        if wanted.token {
            asked_vals.extend([asked.typed.to_owned(), span_str()]);
        }
        if wanted.place {
            asked_vals.extend(asked.words.iter().map(|w| (*w).to_owned()));
            asked_vals.extend([self.buffer.len().to_string(), span_str()]);
            // The words up to the cursor say the rest of the place, but for the word at the
            // cursor, which is read whole, and for what is piped in.
            asked_vals.push(match &asked.site.at {
                Some(At::FlagName) => "flag-name".to_owned(),
                Some(At::FlagValue { flag }) => format!("--{flag}"),
                Some(At::Positional { index, .. }) => index.to_string(),
                None => String::new(),
            });
            asked_vals.extend(self.piped.map(Type::to_string));
        }
        if wanted.buffer || legacy {
            asked_vals.push(self.buffer.to_owned());
        }
        let mut key = params.to_vec();
        if !asked_vals.is_empty() {
            key.push(("(asked)".to_owned(), asked_vals));
        }
        (key, legacy, wanted)
    }
}

fn is_legacy_completer(sig: &Signature, params: &[(String, Vec<String>)]) -> bool {
    if sig.named.iter().any(|f| f.long != "help") {
        return false;
    }
    let Some(p0) = sig.required_positional.first().or_else(|| {
        sig.optional_positional
            .first()
            .filter(|p| matches!(p.name.as_str(), "context" | "spans"))
    }) else {
        return false;
    };
    !matches!(p0.name.as_str(), "token" | "place" | "buffer")
        && !params.iter().any(|(k, v)| k == &p0.name && !v.is_empty())
        && matches!(p0.shape, SyntaxShape::String | SyntaxShape::Any)
        && sig.required_positional.len() <= 2
}

impl Declarations for NuCatalog<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.syntax.family(head)
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        Some(self.syntax.type_def(id))
    }
    fn type_sections(&self, id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        self.syntax.type_sections(id)
    }
    fn aliases(&self, head: &str) -> Vec<(Vec<String>, Vec<String>)> {
        self.syntax.aliases(head)
    }
}

impl Catalog for NuCatalog<'_> {
    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        Some(self.working_set().get_decl_signature_shared(decl_id))
    }

    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> Option<Provided> {
        let (key, legacy, wanted) = self.provider_key(decl_id, params, asked);
        let inputs = asked_inputs(asked, self.buffer, self.piped, wanted);
        let legacy_buf = legacy.then(|| self.buffer.to_owned());
        let cwd = self.cwd_for(asked.cwd);
        let fetched = self.fetch_provider(decl_id, key, params.to_vec(), inputs, legacy_buf, cwd);
        let (table, envelope) = match fetched.rows {
            Some(Ok(given)) => {
                if let Some(notice) = self.notice {
                    let name = self.working_set().get_decl(decl_id).name();
                    for said in [envelope_message(&given.value), given.left_out_notice(name)] {
                        said.into_iter().for_each(|said| notice.say(said));
                    }
                }
                // A record says for itself how what it lists is offered, and `null` declines.
                let envelope = matches!(*given.value, Value::Record { .. } | Value::Nothing { .. });
                let table = given.table();
                if table.is_none() && !envelope {
                    return None;
                }
                (
                    table.unwrap_or_default(),
                    envelope.then(|| Arc::clone(&given.value)),
                )
            }
            Some(Err(failure)) => {
                if let Some(notice) = self.notice {
                    let name = self.working_set().get_decl(decl_id).name();
                    notice.fail(format!("{name} failed: {failure}"));
                }
                return None;
            }
            None => (Arc::default(), None),
        };
        Some(Provided {
            table,
            freshness: fetched.freshness,
            envelope,
        })
    }

    fn expand(&self, provider: DeclId, word: &str) -> Option<Vec<String>> {
        let params = vec![("word".to_owned(), vec![word.to_owned()])];
        let cwd = self.cwd_for(None);
        let fetched = self.fetch_provider(provider, params.clone(), params, Vec::new(), None, cwd);
        expansion_of(&fetched.rows?.ok()?.value, word)
    }

    fn expand_names(&self, provider: DeclId) -> Vec<(String, Option<String>)> {
        let sig = self.working_set().get_decl_signature_shared(provider);
        if !sig.required_positional.is_empty()
            || sig.named.iter().any(|f| f.required && f.long != "help")
        {
            return Vec::new();
        }
        let cwd = self.cwd_for(None);
        let fetched = self.fetch_provider(provider, Vec::new(), Vec::new(), Vec::new(), None, cwd);
        match fetched.rows {
            Some(Ok(given)) => expand_names_of(&given.value),
            _ => Vec::new(),
        }
    }

    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        let dir = self.cwd_for(cwd);
        let key = self.source_key(decl_id, Vec::new(), dir);
        tables::table_cache(self.engine_state)
            .peek(&key)?
            .ok()?
            .table()
    }

    fn system(&self, table: BuiltinTable, world: &World) -> Option<Vec<(String, Option<String>)>> {
        (*world == World::Local)
            .then(|| crate::completions::system::list(table, self.engine_state, self.stack))
            .flatten()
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
        let (mut seen, mut out) = (HashSet::new(), Vec::new());
        self.working_set().traverse_commands(|name_bytes, decl_id| {
            let decl = self.working_set().get_decl(decl_id);
            if !decl.is_known_external() || decl.signature().category == Category::Removed {
                return;
            }
            if let Ok(name) = std::str::from_utf8(name_bytes)
                && !name.contains(' ')
                && fits(typed, name)
                && seen.insert(name.to_owned())
            {
                let desc = (!decl.description().is_empty()).then(|| decl.description().to_owned());
                out.push((name.to_owned(), desc));
            }
        });

        // A limit below none is none.
        let max_results = self
            .stack
            .get_config(self.engine_state)
            .completions
            .external
            .max_results;
        let max_results = usize::try_from(max_results).unwrap_or(0);
        let files = super::command_completions::scan_path_executables(
            self.engine_state,
            self.stack,
            self.cache,
            None,
        );
        let mut path_count = 0usize;
        for (file_name, file_path) in files.iter() {
            if path_count < max_results
                && !seen.contains(file_name)
                && fits(typed, file_name)
                && is_executable_command(&file_path)
            {
                seen.insert(file_name.to_owned());
                path_count += 1;
                out.push((file_name.to_owned(), None));
            }
        }
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Some(out)
    }
}

fn bind_params(
    call: &mut ir::CallBuilder,
    stack: &mut Stack,
    signature: &Signature,
    params: &[(String, Vec<String>)],
    asked: &[(&'static str, Value)],
    legacy_buffer: Option<&str>,
    span: Span,
) {
    let value_of = |shape: &SyntaxShape, values: &[String]| match shape {
        SyntaxShape::List(_) => Value::list(
            values.iter().map(|v| Value::string(v, span)).collect(),
            span,
        ),
        SyntaxShape::Boolean => Value::bool(values.last().is_some_and(|v| v == "true"), span),
        SyntaxShape::Int => values
            .last()
            .and_then(|v| v.parse().ok())
            .map_or_else(|| Value::nothing(span), |v| Value::int(v, span)),
        _ => values
            .last()
            .map_or_else(|| Value::nothing(span), |v| Value::string(v, span)),
    };
    let given = |name: &str| {
        params
            .iter()
            .find(|(k, v)| k == name && !v.is_empty())
            .map(|(_, v)| v.as_slice())
    };
    let positionals: Vec<&PositionalArg> = signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .collect();
    let value_for = |idx: usize, pos: &PositionalArg| match given(&pos.name) {
        Some(values) => Some(value_of(&pos.shape, values)),
        None => asked
            .iter()
            .find(|(k, _)| *k == pos.name)
            .map(|(_, v)| v.clone())
            .or_else(|| {
                let buf = legacy_buffer?;
                match idx {
                    0 => Some(Value::string(buf, span)),
                    1 if matches!(pos.shape, SyntaxShape::Int | SyntaxShape::Any) => {
                        Some(Value::int(buf.len() as i64, span))
                    }
                    _ => None,
                }
            }),
    };
    let count = positionals
        .iter()
        .enumerate()
        .rposition(|(i, p)| value_for(i, p).is_some())
        .map_or(0, |last| last + 1);
    for (i, pos) in positionals.iter().enumerate().take(count) {
        call.add_positional(
            stack,
            span,
            value_for(i, pos).unwrap_or_else(|| Value::nothing(span)),
        );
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
        let Some(values) = given(if flag.long.is_empty() {
            &short
        } else {
            &flag.long
        }) else {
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

fn envelope_message(value: &Value) -> Option<String> {
    let Value::Record { val, .. } = value else {
        return None;
    };
    Some(val.get("message")?.coerce_str().ok()?.into_owned())
}

fn expand_columns(table: &Table) -> (&str, Option<&str>) {
    match table.columns() {
        [first, second, ..] if table.column("name").is_none() => {
            (first.as_str(), Some(second.as_str()))
        }
        _ => ("name", table.column("expansion").map(|_| "expansion")),
    }
}

fn expansion_of(value: &Value, word: &str) -> Option<Vec<String>> {
    let words = |text: &str| text.split_whitespace().map(str::to_owned).collect();
    match value {
        Value::String { val, .. } => Some(words(val)),
        Value::Record { val, .. } => Some(words(&val.get(word)?.coerce_str().ok()?)),
        Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => Some(
            vals.iter()
                .filter_map(|v| v.coerce_str().ok().map(Cow::into_owned))
                .collect(),
        ),
        value => {
            let table = Table::from_value(value)?;
            let (name, exp) = expand_columns(&table);
            let row = table
                .rows()
                .iter()
                .find(|r| table.cell(r, name) == Some(word))?;
            Some(words(table.cell(row, exp?)?))
        }
    }
}

fn expand_names_of(value: &Value) -> Vec<(String, Option<String>)> {
    match value {
        Value::Record { val, .. } => val
            .iter()
            .map(|(k, v)| (k.clone(), v.coerce_str().ok().map(Cow::into_owned)))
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
                            let exp = exp_col.and_then(|c| table.cell(row, c))?;
                            (!exp.is_empty()).then(|| format!("alias for `{exp}`"))
                        });
                    Some((name.to_owned(), desc))
                })
                .collect()
        }
    }
}

/// Parse `line` at `cursor` and route it through `nu-completion` if a declared spec owns the call.
pub(crate) fn answer_line(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor_pos: usize,
) -> Option<Answer> {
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
    let mut ws = StateWorkingSet::new(engine_state);
    ws.skip_module_load = true;
    let base = ws.next_span_start();
    let block = nu_parser::parse(&mut ws, None, line.as_bytes(), false);
    let (atoms, hole, typed_in_hole) = parse_call_atoms(&ws, &block, line, base, cursor_pos)?;
    let catalog = NuCatalog::new(engine_state, &ws, stack).with_buffer(&line[..cursor_pos]);
    if !catalog.has_command(atoms.first().and_then(|a| a.text)?) {
        return None;
    }
    let fits = |t: &str, c: &str| {
        t.is_empty() || c.to_ascii_lowercase().starts_with(&t.to_ascii_lowercase())
    };
    let router = Router {
        catalog: &catalog,
        world: &World::Local,
    };
    Some(router.answer(&atoms, hole, typed_in_hole, &fits))
}

/// Answer an already-parsed external or wrapper call in `world`, returning `(answer, is_user)`.
pub(crate) fn answer_atoms_in_world(
    engine_state: &EngineState,
    context: &Context,
    world: &World,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<(Answer, bool)> {
    let head_name = atoms.first().and_then(|a| a.text)?;
    let catalog = NuCatalog::new(engine_state, context.working_set, context.stack)
        .with_buffer(context.buffer)
        .with_cache(context.cache)
        .with_notice(context.notice)
        .with_piped(context.piped())
        .asked_by(context.tables);
    if !catalog.has_command(head_name) {
        return None;
    }
    let is_user = catalog.is_user_command(head_name);
    let fits = |typed: &str, cand: &str| {
        typed.is_empty()
            || crate::completions::completion_options::NuMatcher::<()>::new(
                typed,
                context.options,
                Order::Given,
            )
            .check_match(cand)
            .is_some()
    };
    Some((
        Router {
            catalog: &catalog,
            world,
        }
        .answer(atoms, hole, typed_in_hole, &fits),
        is_user,
    ))
}

pub(crate) fn has_delegation(answer: &Answer) -> bool {
    answer.sections.iter().any(|sec| {
        sec.delegated || matches!(sec.verdict, Verdict::Deferred(Deferred::CommandLine { .. }))
    })
}

/// Whether the answer leaves a part to what completes the command otherwise (its `@complete`), as
/// a word the declaration gives no values for does beside the subcommands offered at it.
pub(crate) fn leaves_fallback(answer: &Answer) -> bool {
    (answer.sections.iter()).any(|sec| matches!(sec.verdict, Verdict::Deferred(Deferred::Fallback)))
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn offer_suggestion(
    sec: &Section,
    offer: &Offer,
    provider: &Option<String>,
    token_span: reedline::Span,
    program: &str,
) -> (String, SemanticSuggestion) {
    let offer_span = reedline::Span::new(offer.replace.start, offer.replace.end);
    let (value, display_override, span, match_text) = if offer.raw_custom {
        let span = if offer.replace.start <= token_span.start + 1 {
            token_span
        } else {
            offer_span
        };
        (offer.value.clone(), None, span, offer.value.clone())
    } else {
        let match_text = if offer_span == token_span && offer.value != offer.insert {
            offer.insert.clone()
        } else {
            offer.value.clone()
        };
        let display = (offer.value != offer.insert).then(|| offer.value.clone());
        (offer.insert.clone(), display, offer_span, match_text)
    };
    let kind = Some(match offer.kind {
        Part::OptionName => SuggestionKind::Flag,
        Part::Dispatch => SuggestionKind::Command(CommandType::External, None),
        _ => SuggestionKind::Value(Type::String),
    });
    let append_whitespace = !matches!(offer.kind, Part::Capture(_)) && !value.ends_with('=');
    let help_at = (!sec.delegated).then(|| {
        Arc::new(HelpAt {
            command: HelpFor::External(program.to_owned()),
            slot: Slot::FlagName,
        })
    });
    let suggestion = Suggestion {
        value,
        display_override,
        description: offer.description.clone(),
        span,
        append_whitespace,
        ..Suggestion::default()
    };
    let section = provider.clone().or_else(|| match offer.kind {
        Part::OptionName => Some("options".to_owned()),
        Part::Dispatch => Some("subcommands".to_owned()),
        _ => None,
    });
    let group_title = offer
        .group_title
        .clone()
        .or_else(|| sec.group_title.clone());
    let item = SemanticSuggestion {
        suggestion,
        detail: Detail {
            kind,
            source: Some(Cow::Borrowed("declared")),
            section,
            group_title,
            blocked_by: offer.blocked_by.clone(),
            help_at,
            ..Detail::default()
        },
        ..Default::default()
    };
    (match_text, item)
}

/// Convert a [`nu_completion::Answer`] into [`SemanticSuggestion`]s, returning `None` when the
/// answer defers to fallback/legacy completion.
pub(crate) fn suggestions_from_answer(
    answer: &Answer,
    context: &Context,
    program: &str,
    hole: usize,
) -> Option<Vec<SemanticSuggestion>> {
    let all_fallback = answer
        .sections
        .iter()
        .all(|s| matches!(s.verdict, Verdict::Deferred(Deferred::Fallback)));
    if answer.sections.is_empty() || all_fallback {
        return None;
    }

    let token_span = to_reedline_span(context.span, context.offset);
    let raw_typed = context.prefix_str();
    let cursor_rel = token_span.start + context.prefix.len();
    let short_typed =
        raw_typed.len() > 1 && raw_typed.starts_with('-') && !raw_typed.starts_with("--");

    let (mut deferred_cmds, mut deferred_paths, mut deferred_custom) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut pre_filtered = Vec::new();
    type RankedGroup = (bool, Vec<(String, SemanticSuggestion)>);
    let mut grouped_ranked: BTreeMap<(usize, usize), RankedGroup> = BTreeMap::new();
    let mut seen_keys = HashSet::new();

    for sec in &answer.sections {
        match &sec.verdict {
            Verdict::Deferred(Deferred::CommandLine { byte_start, .. }) => {
                push_unique(&mut deferred_cmds, *byte_start);
            }
            Verdict::Deferred(Deferred::Paths(files)) => push_unique(&mut deferred_paths, files),
            Verdict::Deferred(Deferred::Custom {
                provider,
                answer,
                freshness,
                otherwise,
            }) => {
                let origin = match freshness {
                    Freshness::Stale | Freshness::Refreshing => Origin::Cached,
                    Freshness::Fresh | Freshness::Live => Origin::Live,
                };
                push_unique(&mut deferred_custom, (*provider, answer, origin, otherwise));
            }
            Verdict::Deferred(Deferred::Fallback) => {}
            _ => {
                let provider = sec.witness.as_ref().map(|w| w.relation.clone());
                for offer in &sec.offers {
                    if offer.short_of_long && !short_typed {
                        continue;
                    }
                    let (match_text, item) =
                        offer_suggestion(sec, offer, &provider, token_span, program);
                    let span = item.suggestion.span;
                    if !seen_keys.insert((item.suggestion.value.clone(), span.start, span.end)) {
                        continue;
                    }
                    let keep_raw = offer.pre_filtered
                        || (raw_typed.is_empty() && sec.owner.part == Part::Terminator);
                    if keep_raw {
                        pre_filtered.push(item);
                    } else {
                        let group = grouped_ranked.entry((span.start, span.end)).or_default();
                        group.0 |= sec.ordered;
                        group.1.push((match_text, item));
                    }
                }
            }
        }
    }

    for sec in &answer.sections {
        let Some(witness) = &sec.witness else {
            continue;
        };
        let rows = witness.relation.replace(['-', '_'], " ");
        if sec.loading {
            context.notice.fail(format!("{rows}: still being read"));
        } else if let Verdict::Empty(why) = &sec.verdict {
            context.notice.fail(match *why {
                "empty" => format!("no {rows}"),
                "refreshing" => format!("{rows}: still being read"),
                "join-empty" => format!("no {rows} go with what is written"),
                _ => format!("no {rows} match"),
            });
        }
    }

    let mut out = Vec::new();
    if !pre_filtered.is_empty() {
        out.extend(Candidates::kept(pre_filtered).suggestions(context));
    }
    for ((start, end), (ordered, items)) in grouped_ranked {
        let mut candidates = Candidates {
            order: if ordered {
                Order::RankedThenGiven
            } else {
                Order::Ranked
            },
            ..Candidates::default()
        };
        if (start, end) != (token_span.start, token_span.end) {
            let sub_end = cursor_rel.clamp(start, end);
            candidates.needle = Some(context.buffer.get(start..sub_end).unwrap_or("").to_owned());
        }
        for (match_text, item) in items {
            candidates.push_as(match_text, item);
        }
        out.extend(candidates.suggestions(context));
    }
    let needs_env_assign = answer.sections.iter().any(|sec| {
        let on_hole = matches!(
            sec.verdict,
            Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) if from_atom == hole
        );
        sec.owner.key.first().map(String::as_str) == Some("env") && (sec.delegated || on_hole)
    });
    if needs_env_assign {
        out.extend(ask([Source::System(System::EnvAssignments)], context));
    }
    for byte_start in deferred_cmds {
        if let Some(delegated) =
            delegation::complete(context, byte_start, delegation::Sources::default())
        {
            out.extend(delegated);
        }
    }
    for (provider, answer, origin, otherwise) in deferred_custom {
        if let Some(user) = UserCompletion::parameter(context.working_set, provider) {
            let user = user.answered(Value::clone(answer), origin);
            let (mut found, open) = ask_open([Source::Custom(user)], context);
            if found.iter().any(|item| item.delegated) {
                return Some(found);
            }
            // What a command lists is a section of its own, however it answers.
            let name = context.working_set.get_decl(provider).name();
            for item in &mut found {
                item.detail.section.get_or_insert_with(|| name.to_owned());
            }
            out.extend(found);
            if let Some(files) = otherwise.as_ref().filter(|_| open) {
                push_unique(&mut deferred_paths, files);
            }
        }
    }
    for files in deferred_paths {
        out.extend(files_of(files, context));
    }
    Some(out)
}

/// The files that `files` names of a call, for the part of the line it says they replace and
/// in the directory it says the call runs in.
fn files_of(files: &Files, context: &Context) -> Vec<SemanticSuggestion> {
    let start = context.offset + files.replace.start;
    let target_span = Span::new(start, (context.offset + files.replace.end).max(start));
    let target = if target_span != context.span {
        context.token(target_span)
    } else {
        *context
    };
    let paths = [Source::Paths {
        directories: files.dirs,
    }];
    let Some(dir) = &files.cwd else {
        return ask(paths, &target);
    };
    let Ok(base) = target.working_set.permanent_state.cwd(Some(target.stack)) else {
        return ask(paths, &target);
    };
    let mut stack = target.stack.clone();
    // As `cd bin/` would, without the separator Tab leaves after a directory's name.
    let pwd: PathBuf = nu_path::expand_path_with(dir, base, true)
        .components()
        .collect();
    stack.add_env_var(
        "PWD".into(),
        Value::string(pwd.to_string_lossy(), Span::unknown()),
    );
    let request = Request {
        stack: &stack,
        ..*target.request
    };
    ask(
        paths,
        &Context {
            request: &request,
            ..target
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::ActiveSlot;

    /// An engine with the wrappers of `sudo`, `env`, `timeout` and the like declared, as
    /// nu_scripts declares them.
    fn engine_with_wrappers() -> EngineState {
        let mut engine_state = nu_cmd_lang::create_default_context();
        parse_into(
            &mut engine_state,
            include_str!("../../../../tests/fixtures/wrappers.nu"),
        );
        engine_state
    }

    fn parse_into(engine_state: &mut EngineState, source: &str) -> Arc<nu_protocol::ast::Block> {
        let mut ws = StateWorkingSet::new(engine_state);
        let block = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        engine_state.merge_delta(ws.render()).expect("merge_delta");
        block
    }

    fn bare_atoms<'a>(head: &'a str, words: &[&'a str]) -> Vec<Atom<'a>> {
        let (mut atoms, mut offset) = (Vec::with_capacity(words.len() + 1), 0usize);
        for word in std::iter::once(&head).chain(words) {
            atoms.push(Atom::bare(word, offset..offset + word.len()));
            offset += word.len() + 1;
        }
        atoms
    }

    /// Where each wrapper's own options end and the command line it runs begins.
    #[test]
    fn a_wrapper_hands_over_to_the_command_it_runs() {
        let engine_state = engine_with_wrappers();
        let ws = StateWorkingSet::new(&engine_state);
        let catalog = HighlightCatalog(&ws);
        // Non-delegating wrapper positions and distinct grammar shapes (full forwarding chains
        // live in `crates/nu-cli/tests/completions/delegation.rs`).
        #[rustfmt::skip]
        const CASES: &[(&str, &[&str], Option<usize>)] = &[
            ("sudo", &["gi"], Some(0)), ("sudo", &[""], Some(0)),
            ("sudo", &["-u", "ro"], None), ("sudo", &["-Eu", "ro"], None),
            ("sudo", &["-uroot", "gi"], Some(1)), ("sudo", &["-hhost", "gi"], Some(1)),
            ("sudo", &["--back"], None), ("sudo", &["-"], None),
            ("sudo", &["-e", "file"], None), ("sudo", &["-e", ""], None),
            ("sudo", &["-K", ""], None), ("sudo", &["-u", "root", "-e", "fi"], None),
            ("doas", &["FOO=1"], Some(0)), ("env", &["A=1", "B"], Some(1)), ("env", &["A="], None),
            ("nice", &["-10", "git"], Some(1)), ("nice", &["-n", "5"], None),
            ("timeout", &["5"], None), ("timeout", &[""], None),
            ("timeout", &["--kill-after", "1", "5", "git"], Some(3)),
            ("watch", &["-n2", "-t", "git"], Some(2)), ("xargs", &["-i", "echo"], Some(1)),
            ("exec", &["git"], Some(0)),
        ];
        let router = Router {
            catalog: &SyntaxOnlyCatalog(&catalog),
            world: &World::Local,
        };
        let fits = |typed: &str, cand: &str| cand.starts_with(typed);
        for (name, words, expected) in CASES {
            let atoms = bare_atoms(name, words);
            let typed = words.last().map_or(0, |w| w.len());
            let ans = router.answer(&atoms, atoms.len() - 1, typed, &fits);
            let got = ans.sections.iter().find_map(|s| match s.verdict {
                Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => {
                    Some(from_atom.saturating_sub(1))
                }
                _ => None,
            });
            assert_eq!(got, *expected, "{name} {}", words.join(" "));
        }

        let verdicts = |line: &str| -> Vec<String> {
            let parts: Vec<&str> = line.split(' ').collect();
            let atoms = bare_atoms(parts[0], &parts[1..]);
            let typed = atoms.last().and_then(|a| a.text).map_or(0, str::len);
            router
                .answer(&atoms, atoms.len() - 1, typed, &fits)
                .sections
                .into_iter()
                .filter(|s| {
                    !s.offers.is_empty() || !matches!(s.verdict, Verdict::Empty(_) | Verdict::Text)
                })
                .map(|s| format!("{:?}", s.verdict))
                .collect()
        };
        let (edit, remove, cmd) = (
            verdicts("sudo -e "),
            verdicts("sudo -K "),
            verdicts("sudo gi"),
        );
        assert!(!edit.is_empty() && edit.iter().all(|v| v.contains("Paths")));
        assert!(remove.iter().all(|v| !v.contains("CommandLine")));
        assert!(!cmd.is_empty() && cmd.iter().all(|v| v.contains("CommandLine")));
    }

    #[test]
    fn extern_help_in_find_exec_body_and_terminators() {
        let mut desc_eng = nu_cmd_lang::create_default_context();
        parse_into(
            &mut desc_eng,
            r#"
            type find-expr = [find-term (("-o" | "-a")? find-term)*]
            type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob]
                           | [
                               -exec: string@(command --until [";" "+"])
                               # Run a command on the path
                           ]
            extern find [...start: path, ...expr: find-expr]
            extern myrm [-f, ...files: path]
            extern gb [(revision: string@[main dev])? -- file: path -b --root]
            "#,
        );
        let describe_line = |line: &str| -> CallHelp {
            let mut ws = StateWorkingSet::new(&desc_eng);
            ws.skip_module_load = true;
            let base = ws.next_span_start();
            let block = nu_parser::parse(&mut ws, None, line.as_bytes(), false);
            let span = Span::new(base, base + line.len());
            let site = cursor::analyze(&ws, &block, span, base + line.len());
            extern_help_of(&site.wants, &ws, base + line.len(), base).expect("CallHelp")
        };

        let active = |line: &str| describe_line(line).readings[0].active.clone();
        assert!(matches!(
            active("find . -exec "),
            ActiveSlot::Sequence { ref slot_name, ref expected, .. }
                if slot_name == "-exec" && expected == &["<command>"]
        ));
        assert!(matches!(
            active("find . -exec rm "),
            ActiveSlot::Body { ref slot_name, ref expected, ref description }
                if slot_name == "-exec"
                    && expected == &["{}", ";", "+"]
                    && description.as_deref() == Some("Run a command on the path")
        ));
        for (line, want) in [
            ("find . -exec rm '{}' ", &[";", "+", "{}"][..]),
            ("find . -exec rm -", &["{}", ";", "+"]),
        ] {
            assert!(matches!(
                active(line),
                ActiveSlot::Body { ref slot_name, ref expected, .. }
                    if slot_name == "-exec" && expected == want
            ));
        }
        let inner = describe_line("find . -exec myrm ");
        assert_eq!(inner.route, ["myrm"]);
        assert!(matches!(
            &inner.readings[0].active,
            ActiveSlot::Positional(s) if s.name == "files" && s.rest
        ));
        assert!(inner.readings.iter().any(|r| matches!(
            &r.active,
            ActiveSlot::Body { slot_name, expected, .. }
                if slot_name == "-exec" && expected == &["{}", ";", "+"]
        )));
        let gb = describe_line("gb ");
        assert!(matches!(
            &gb.readings[0].active,
            ActiveSlot::Positional(s) if s.name == "revision" && s.optional
        ));
        let rem: Vec<_> = gb.readings[0].remaining.iter().map(|s| &*s.name).collect();
        assert_eq!(rem, ["file"]);
    }
}
