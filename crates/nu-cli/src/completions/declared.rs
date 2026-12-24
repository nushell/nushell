//! Bridge between `nu-completion` (`extern`s written in the completion language, the shipped
//! wrappers, the worlds destinations were admitted as, and the Nu commands that provide values)
//! and Nushell's completion engine + `completion` CLI commands.

use super::{
    Candidates, Context, Detail, HelpAt, Order, Origin, SemanticSuggestion, Slot, Source, System,
    ask, ask_as,
    cache::is_live,
    command_completions::{executable_files, is_executable_command, run_name},
    completer::CompletionEngine,
    completion_options::NuMatcher,
    custom_completions::{UserCompletion, asked_input},
    data, delegation, host, quote,
    tables::{self, Refresh, Told},
    taking, to_reedline_span,
    trace::Role,
    usage::Used,
};
use nu_completion::{
    Answer, Asked, Atom, CallHelp, Catalog, Declarations, Deferred, FileReads, Files, Freshness,
    Kept, Offer, Part, Provided, Router, Section, Site, Stop, SyntaxOnlyCatalog, Table, TypeDef,
    Verdict, World,
    script::{Dialect, InScript},
};
use nu_engine::eval_ir_call;
pub(crate) use nu_parser::WorkingSetCatalog as HighlightCatalog;
use nu_parser::cursor::{self, Wants};
use nu_protocol::{
    BuiltinTable, DeclId, ExternDecl, Hooks, PipelineData, PositionalArg, RouteAlias, Signature,
    Span, SuggestionKind, SyntaxShape, Type, TypeAliasId, Value,
    engine::{CommandType, Stack, StateWorkingSet},
    ir,
};
use reedline::Suggestion;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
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
    read_atoms(ws, &atoms, |router| router.describe_at(&atoms, hole, typed))
        .filter(|help| !help.readings.is_empty())
}

/// The declarations of the parse a line is read in, and the values its commands give: what a
/// [`Router`] answers a call of the line from.
struct NuCatalog<'a> {
    context: &'a Context<'a>,
    env: OnceLock<u64>,
    /// Whether `completions.cache.live` names the command of the call: its sources run each time.
    live: bool,
}

impl<'a> std::ops::Deref for NuCatalog<'a> {
    type Target = Context<'a>;

    fn deref(&self) -> &Context<'a> {
        self.context
    }
}

impl<'a> NuCatalog<'a> {
    /// The catalog that answers the call whose words are `atoms`.
    fn new(context: &'a Context<'a>, atoms: &[Atom<'_>]) -> Self {
        let words: Vec<&str> = atoms.iter().map(|atom| atom.text.unwrap_or("")).collect();
        Self {
            context,
            env: OnceLock::new(),
            live: is_live(&context.config().completions.cache.live, &words),
        }
    }

    /// The directory a provider is run in: the one the call names, where it names one that
    /// there is, and else the one the shell is in.
    fn cwd_for(&self, named: Option<&str>) -> Option<PathBuf> {
        let cwd = self
            .engine_state
            .cwd(Some(&self.stack))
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

    /// The call of `decl_id` with what the line gives its parameters, `params`, and, where it is
    /// `asked`, what it asks of the place, in the directory `cwd` names.
    fn invocation(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: Option<&Asked<'_>>,
        cwd: Option<&str>,
    ) -> Invocation {
        let signature = self.working_set.get_decl_signature_shared(decl_id);
        let input = |name: &str| asked_input(name, asked?, self.buffer, self.piped());
        // A provider of the positional interface is handed the line and the cursor.
        let legacy =
            (asked.is_some() && is_legacy_completer(&signature, params)).then_some(self.buffer);
        let given = params
            .iter()
            .map(|(param, values)| format!("{param}={}", values.join(",")));
        let name = std::iter::once(self.working_set.get_decl(decl_id).name().to_owned())
            .chain(given)
            .collect::<Vec<_>>()
            .join(" ");
        Invocation {
            decl_id,
            name,
            cwd: self.cwd_for(cwd.or(asked.and_then(|asked| asked.cwd))),
            arguments: Arguments::bind(&signature, params, input, legacy),
        }
    }

    /// What the cache keeps the rows of `invocation` by, and how long they stay fresh.
    fn told(&self, invocation: &Invocation) -> (Told, Refresh) {
        let mut told = Told::new(invocation.name.clone());
        let untraced = told.command(self.working_set, invocation.decl_id);
        told.hash(&invocation.cwd);
        told.hash(
            self.env
                .get_or_init(|| tables::env_signature(self.engine_state, &self.stack)),
        );
        invocation.arguments.tell(&mut told);
        let refresh = if self.live {
            Refresh::LIVE
        } else {
            let decl = self.working_set.get_decl(invocation.decl_id);
            tables::provider_refresh(decl, invocation.cwd.as_deref(), untraced)
        };
        (told, refresh)
    }

    fn fetch_provider(&self, invocation: Invocation) -> tables::Fetched {
        let (told, refresh) = self.told(&invocation);
        tables::fetch(
            self.engine_state,
            &self.stack,
            &self.asking,
            told,
            refresh,
            || self.provider_run(invocation),
        )
    }

    fn provider_run(
        &self,
        invocation: Invocation,
    ) -> impl FnOnce(Stop, FileReads) -> Option<tables::SourceRows> + Send + 'static {
        let parent_watcher = self
            .engine_state
            .is_watching_file_reads()
            .then(|| self.engine_state.clone());
        let mut engine = self.engine_state.clone();
        engine.signal_handlers = None;
        let _ = engine.merge_delta(self.working_set.delta.clone());
        engine.is_interactive = false;
        let mut engine_config = (*engine.config).clone();
        engine_config.hooks = Hooks::default();
        engine.set_config(engine_config);
        let isolated = super::completer::isolated_stack(&engine, Arc::clone(&self.stack), true);
        let mut stack = (*isolated).clone();
        if let Some(dir) = &invocation.cwd {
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
            let call = invocation.arguments.call(invocation.decl_id, &mut stack);
            let given = eval_ir_call(&engine, &mut stack, call, PipelineData::empty())
                .and_then(data::bounded);
            (!stop.is_stopped()).then(|| given.map(Arc::new).map_err(|err| err.to_string()))
        }
    }
}

/// A provider as it is called: bound once, both what its run is handed and what its rows are
/// kept by.
struct Invocation {
    decl_id: DeclId,
    /// The provider and what the line gives its parameters, as `debug complete` names them.
    name: String,
    /// The directory it is run in.
    cwd: Option<PathBuf>,
    arguments: Arguments,
}

/// The values a call hands the parameters of a command.
struct Arguments {
    positional: Vec<Value>,
    rest: Vec<Value>,
    /// Each flag given, by its long and short names, with its value, or none for a switch.
    named: Vec<(String, String, Option<Value>)>,
}

impl Arguments {
    /// What `params` give the parameters of `signature`, as the shape of each reads them, and
    /// what `input` gives those it names (`token`, `place`, `buffer`). Of a completer of the
    /// positional interface, the first is the `legacy` line and the second its length.
    fn bind(
        signature: &Signature,
        params: &[(String, Vec<String>)],
        input: impl Fn(&str) -> Option<Value>,
        legacy: Option<&str>,
    ) -> Self {
        let span = Span::unknown();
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
        let value_for = |idx: usize, pos: &PositionalArg| match given(&pos.name) {
            Some(values) => Some(value_of(&pos.shape, values)),
            None => input(&pos.name).or_else(|| match (idx, legacy?) {
                (0, buffer) => Some(Value::string(buffer, span)),
                (1, buffer) if matches!(pos.shape, SyntaxShape::Int | SyntaxShape::Any) => {
                    Some(Value::int(buffer.len() as i64, span))
                }
                _ => None,
            }),
        };
        let mut positional: Vec<Option<Value>> = (signature.required_positional.iter())
            .chain(&signature.optional_positional)
            .enumerate()
            .map(|(i, pos)| value_for(i, pos))
            .collect();
        let count = positional
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        positional.truncate(count);
        let rest = (signature.rest_positional.as_ref())
            .and_then(|rest| given(&rest.name))
            .map_or_else(Vec::new, |values| {
                values
                    .iter()
                    .map(|value| Value::string(value, span))
                    .collect()
            });
        let named = (signature.named.iter())
            .filter_map(|flag| {
                let short = flag.short.map(String::from).unwrap_or_default();
                let values = given(if flag.long.is_empty() {
                    &short
                } else {
                    &flag.long
                })?;
                let value = match &flag.arg {
                    None if values.last().is_some_and(|v| v == "true") => None,
                    None => return None,
                    Some(shape) => Some(value_of(shape, values)),
                };
                Some((flag.long.clone(), short, value))
            })
            .collect();
        Self {
            positional: positional
                .into_iter()
                .map(|value| value.unwrap_or_else(|| Value::nothing(span)))
                .collect(),
            rest,
            named,
        }
    }

    /// Tell all of the arguments.
    fn tell(&self, told: &mut Told) {
        for value in self.positional.iter().chain(&self.rest) {
            told.value(value);
        }
        for (long, short, value) in &self.named {
            told.hash((long, short));
            value.iter().for_each(|value| told.value(value));
        }
    }

    /// The call of `decl_id` with the arguments, which are put on `stack`.
    fn call(self, decl_id: DeclId, stack: &mut Stack) -> ir::CallBuilder {
        let span = Span::unknown();
        let mut call = ir::Call::build(decl_id, span);
        for value in self.positional.into_iter().chain(self.rest) {
            call.add_positional(stack, span, value);
        }
        for (long, short, value) in self.named {
            match value {
                None => call.add_flag(stack, &long, &short, span),
                Some(value) => call.add_named(stack, &long, &short, span, value),
            };
        }
        call
    }
}

/// Whether `sig` is a completer of the positional interface, which is handed the line and its
/// length, rather than parameters the line gives.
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
        HighlightCatalog(self.working_set).family(head)
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        Some(HighlightCatalog(self.working_set).type_def(id))
    }
    fn aliases(&self, head: &str) -> Vec<RouteAlias> {
        HighlightCatalog(self.working_set).aliases(head)
    }
}

impl Catalog for NuCatalog<'_> {
    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        Some(self.working_set.get_decl_signature_shared(decl_id))
    }

    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        asked: &Asked<'_>,
    ) -> Option<Provided> {
        let fetched = self.fetch_provider(self.invocation(decl_id, params, Some(asked), None));
        let (table, envelope) = match fetched.rows {
            Some(Ok(given)) => {
                let name = self.working_set.get_decl(decl_id).name();
                for said in [envelope_message(&given.value), given.left_out_notice(name)] {
                    said.into_iter().for_each(|said| self.notice.say(said));
                }
                // A record says for itself how what it lists is offered, and `null` declines.
                let envelope = matches!(*given.value, Value::Record { .. } | Value::Nothing { .. });
                if given.table.is_none() && !envelope {
                    return None;
                }
                (
                    given.table.clone().unwrap_or_default(),
                    envelope.then(|| Arc::clone(&given.value)),
                )
            }
            Some(Err(failure)) => {
                let name = self.working_set.get_decl(decl_id).name();
                self.notice.fail(format!("{name} failed: {failure}"));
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
        let params = [("word".to_owned(), vec![word.to_owned()])];
        let fetched = self.fetch_provider(self.invocation(provider, &params, None, None));
        expansion_of(&*fetched.rows?.ok()?, word)
    }

    fn expand_names(&self, provider: DeclId) -> Vec<(String, Option<String>)> {
        let sig = self.working_set.get_decl_signature_shared(provider);
        if !sig.required_positional.is_empty()
            || sig.named.iter().any(|f| f.required && f.long != "help")
        {
            return Vec::new();
        }
        let fetched = self.fetch_provider(self.invocation(provider, &[], None, None));
        match fetched.rows {
            Some(Ok(given)) => expand_names_of(&given),
            _ => Vec::new(),
        }
    }

    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        let (told, refresh) = self.told(&self.invocation(decl_id, &[], None, cwd));
        match self.asking.kept(&told.key(&self.asking, &refresh)) {
            Kept::Own(rows) | Kept::Fresh(rows) => rows.ok()?.table.clone(),
            Kept::Stale(_) | Kept::Invalidated(_) | Kept::Missing => None,
        }
    }

    fn system(&self, table: BuiltinTable, world: &World) -> Option<Vec<(String, Option<String>)>> {
        (*world == World::Local)
            .then(|| crate::completions::system::list(table, self.engine_state, &self.stack))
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
        let mut described = HashMap::new();
        self.working_set.traverse_commands(|name, decl_id| {
            let decl = self.working_set.get_decl(decl_id);
            if decl.is_known_external() && !decl.description().is_empty() {
                (described.entry(name.to_owned())).or_insert_with(|| decl.description().to_owned());
            }
        });

        // A limit below none is none.
        let max_results = self.config().completions.external.max_results;
        let max_results = usize::try_from(max_results).unwrap_or(0);
        let files = executable_files(self.context);
        let mut seen = HashSet::new();
        let mut out: Vec<_> = (files.iter())
            .filter(|(file, path)| {
                !seen.contains(file)
                    && fits(typed, file)
                    && is_executable_command(path)
                    && seen.insert(*file)
            })
            .map(|(file, _)| {
                let description = described.get(run_name(file).as_bytes());
                (file.to_owned(), description.cloned())
            })
            .take(max_results)
            .collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Some(out)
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

fn expansion_of(given: &tables::Given, word: &str) -> Option<Vec<String>> {
    let words = |text: &str| text.split_whitespace().map(str::to_owned).collect();
    match &*given.value {
        Value::String { val, .. } => Some(words(val)),
        Value::Record { val, .. } => Some(words(&val.get(word)?.coerce_str().ok()?)),
        Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => Some(
            vals.iter()
                .filter_map(|v| v.coerce_str().ok().map(Cow::into_owned))
                .collect(),
        ),
        _ => {
            let table = given.table.as_deref()?;
            let (name, exp) = expand_columns(table);
            let row = table.rows().find(|r| table.cell(r, name) == Some(word))?;
            Some(words(table.cell(row, exp?)?))
        }
    }
}

fn expand_names_of(given: &tables::Given) -> Vec<(String, Option<String>)> {
    if let Value::Record { val, .. } = &*given.value {
        return (val.iter())
            .map(|(k, v)| (k.clone(), v.coerce_str().ok().map(Cow::into_owned)))
            .collect();
    }
    let Some(table) = given.table.as_deref() else {
        return Vec::new();
    };
    let (name_col, exp_col) = expand_columns(table);
    if table.column(name_col).is_none() {
        return Vec::new();
    }
    table
        .rows()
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

/// How the declarations read `line` at `cursor_pos`, if they read the call there: what `engine`
/// completes it from, with the sources run for the same request.
pub(crate) fn answer_line(
    engine: &CompletionEngine,
    line: &str,
    cursor_pos: usize,
) -> Option<Answer> {
    let cursor_pos = line.floor_char_boundary(cursor_pos.min(line.len()));
    let mut ws = StateWorkingSet::for_editing(engine.engine_state);
    ws.skip_module_load = true;
    let base = ws.next_span_start();
    let block = nu_parser::parse(&mut ws, None, line.as_bytes(), false);
    let (written, cursor) = (Span::new(base, base + line.len()), base + cursor_pos);
    let site = cursor::analyze(&ws, &block, written, cursor);
    let (atoms, hole, typed_in_hole) = call_atoms(&site.wants, &ws, cursor, base, false)?;
    let request = engine.request(&ws, &line[..cursor_pos], base);
    let context = request.context();
    let answer = || answer_atoms_in_world(&context, &World::Local, &atoms, hole, typed_in_hole);
    engine.settled(answer).1
}

/// Answer an already-parsed external or wrapper call in `world`, where its command is declared.
pub(crate) fn answer_atoms_in_world(
    context: &Context,
    world: &World,
    atoms: &[Atom<'_>],
    hole: usize,
    typed_in_hole: usize,
) -> Option<Answer> {
    let head_name = atoms.first().and_then(|a| a.text)?;
    if !HighlightCatalog(context.working_set).has_family(head_name) {
        return None;
    }
    // One text is typed in the hole, and every value is read for it: what reads one is kept.
    let matcher = RefCell::new(None);
    let fits = |typed: &str, cand: &str| {
        let mut kept = matcher.borrow_mut();
        if !matches!(&*kept, Some((of, _)) if of == typed) {
            *kept = Some((typed.to_owned(), NuMatcher::new(typed, context.options)));
        }
        typed.is_empty()
            || kept
                .as_mut()
                .is_some_and(|(_, matcher)| matcher.matches(cand))
    };
    let router = Router {
        catalog: &NuCatalog::new(context, atoms),
        world,
    };
    Some(router.answer(atoms, hole, typed_in_hole, &fits))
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

/// The part of the line in which what `offer` completes is typed. The offer replaces more than
/// that where the quotes around it cannot hold it.
fn typed_range(sec: &Section, offer: &Offer) -> Range<usize> {
    (sec.replace.clone())
        .filter(|typed| offer.replace.start < typed.start)
        .unwrap_or_else(|| offer.replace.clone())
}

/// Put what has the same heading together, after what has none, so that a list says each heading
/// once. A list ranked by the name being typed has the best match first, whatever it is headed.
fn under_headings(found: &mut [SemanticSuggestion], names_one: bool) {
    if names_one {
        for item in found {
            item.detail.group_title = None;
        }
        return;
    }
    let mut titles = vec![None];
    for item in found.iter() {
        if !titles.contains(&item.detail.group_title) {
            titles.push(item.detail.group_title.clone());
        }
    }
    found.sort_by_key(|item| titles.iter().position(|t| *t == item.detail.group_title));
}

fn offer_suggestion(
    sec: &Section,
    offer: &Offer,
    provider: &Option<String>,
    context: &Context,
    program: &str,
) -> (String, SemanticSuggestion) {
    let token_span = to_reedline_span(context.span, context.offset);
    let typed_end = context.buffer.len();
    // What a module that was only read for this line declares is not there to be shown.
    let declared = |name: &str| {
        (context.working_set.find_decl(name.as_bytes()))
            .filter(|id| id.get() < context.working_set.permanent_state.num_decls())
    };
    let offer_span = reedline::Span::new(offer.replace.start, offer.replace.end);
    let (mut value, display_override, span, match_text) = if offer.raw_custom {
        let span = if offer.replace.start <= token_span.start + 1 {
            token_span
        } else {
            offer_span
        };
        (offer.value.clone(), None, span, offer.value.clone())
    } else {
        let whole = offer_span == token_span && typed_range(sec, offer) == offer.replace;
        let match_text = if whole && offer.value != offer.insert {
            offer.insert.clone()
        } else {
            offer.value.clone()
        };
        let display = (offer.value != offer.insert).then(|| offer.value.clone());
        (offer.insert.clone(), display, offer_span, match_text)
    };
    let kind = Some(match offer.kind {
        Part::OptionName => SuggestionKind::Flag,
        Part::Dispatch => SuggestionKind::Command(
            CommandType::External,
            declared(&format!("{program} {}", offer.insert)),
        ),
        _ => SuggestionKind::Value(Type::String),
    });
    let is_whole = taking::ends_an_argument(&offer.value, kind.as_ref());
    // The quote that closes a value is written once it is over.
    if !is_whole && value != offer.value && !offer.raw_custom && offer.replace.end >= typed_end {
        value.truncate(value.trim_end_matches(['"', '\'', '`']).len());
    }
    let help_at = (declared(program).filter(|_| !sec.delegated)).map(|command| {
        Arc::new(HelpAt {
            command,
            slot: Slot::FlagName,
        })
    });
    let suggestion = Suggestion {
        value,
        display_override,
        description: offer.description.clone(),
        span,
        append_whitespace: is_whole && !matches!(offer.kind, Part::Capture(_)),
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
    let (mut pre_filtered, mut operators) = (Vec::new(), Vec::new());
    type RankedGroup = (bool, Vec<(String, SemanticSuggestion)>);
    let mut grouped_ranked: BTreeMap<(usize, usize), RankedGroup> = BTreeMap::new();
    let mut seen_keys = HashSet::new();

    for sec in &answer.sections {
        match &sec.verdict {
            Verdict::Deferred(Deferred::CommandLine {
                byte_start, script, ..
            }) => push_unique(&mut deferred_cmds, (*byte_start, script)),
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
                        offer_suggestion(sec, offer, &provider, context, program);
                    let span = item.suggestion.span;
                    if !seen_keys.insert((item.suggestion.value.clone(), span.start, span.end)) {
                        continue;
                    }
                    if offer.pre_filtered {
                        pre_filtered.push(item);
                    } else if raw_typed.is_empty() && !offer.value.contains(char::is_alphanumeric) {
                        operators.push(item);
                    } else {
                        let typed = if offer.raw_custom {
                            span.start..span.end
                        } else {
                            typed_range(sec, offer)
                        };
                        let group = grouped_ranked.entry((typed.start, typed.end)).or_default();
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
            used: Some(Used::Argument),
            ..Candidates::default()
        };
        if (start, end) != (token_span.start, token_span.end) {
            let sub_end = cursor_rel.clamp(start, end);
            candidates.needle = Some(context.buffer.get(start..sub_end).unwrap_or("").to_owned());
        }
        for (match_text, item) in items {
            candidates.push_as(match_text, item);
        }
        let mut found = candidates.suggestions(context);
        let names_one = !raw_typed.trim_start_matches('-').is_empty();
        under_headings(&mut found, names_one);
        out.extend(found);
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
    for (byte_start, script) in deferred_cmds {
        // What follows a word that says a script, as the quote that ends it, is not of the script.
        let line = script.as_ref().map_or(*context, |(_, word)| {
            let end = (context.offset + word.end).min(context.span.end);
            context.token(Span::new(context.span.start.min(end), end))
        });
        let reader = script
            .as_ref()
            .map_or(Dialect::Shell, |(script, _)| script.reader());
        let sources = delegation::Sources::default();
        if let Some(delegated) = delegation::complete(&line, byte_start, reader, sources) {
            out.extend(in_script(delegated, script.as_ref(), |item| {
                let (_, word) = script.as_ref()?;
                let start = item.suggestion.span.start.checked_sub(word.start)?;
                Some(start..item.suggestion.span.end.min(word.end) - word.start)
            }));
        }
    }
    for (provider, answer, origin, otherwise) in deferred_custom {
        if let Some(user) = UserCompletion::parameter(context.working_set, provider) {
            let user = user.answered(Value::clone(answer), origin);
            let (mut found, open) = ask_as(Role::Primary, [Source::Custom(user)], context);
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
    // `^` may come before a revision and `..` between two, but a revision is what is wanted.
    out.extend(Candidates::kept(operators).suggestions(context));
    Some(out)
}

/// The files that `files` names of a call, for the part of the line it says they replace and
/// in the directory it says the call runs in.
fn files_of(files: &Files, context: &Context) -> Vec<SemanticSuggestion> {
    in_script(list_files(files, context), files.script.as_ref(), |_| {
        files.script.as_ref().map(|(_, part)| part.clone())
    })
}

/// `items` as a script says them, where they are for the word of one: each is written over the
/// `part` of what the word says, in the quotes of the script and of the line.
fn in_script(
    items: Vec<SemanticSuggestion>,
    script: Option<&(InScript, Range<usize>)>,
    part: impl Fn(&SemanticSuggestion) -> Option<Range<usize>>,
) -> Vec<SemanticSuggestion> {
    let Some((script, _)) = script else {
        return items;
    };
    (items.into_iter())
        .filter_map(|mut item| {
            let shown = item.suggestion.display_value().to_owned();
            let value = &item.suggestion.value;
            let said = match script.reader() {
                Dialect::Nushell => Cow::Borrowed(value.as_str()),
                Dialect::Shell => quote::unquote(value),
            };
            let (replace, value) = script.edit(&part(&item)?, &said)?;
            item.suggestion.span = reedline::Span::new(replace.start, replace.end);
            item.suggestion.value = value;
            Some(item.shown_as(shown))
        })
        .collect()
}

/// `range` of `line`, with the quote it directly follows, which a name is written with, and the one
/// that closes it.
fn with_quotes(line: &str, range: &Range<usize>) -> Range<usize> {
    let before = line.get(..range.start).unwrap_or("");
    let Some(mark) = before
        .chars()
        .next_back()
        .filter(|c| quote::QUOTES.contains(c))
    else {
        return range.clone();
    };
    let word = before.rsplit(char::is_whitespace).next().unwrap_or("");
    if word.matches(mark).count() != 1 {
        return range.clone();
    }
    let closed = line
        .get(range.end..)
        .is_some_and(|rest| rest.starts_with(mark));
    range.start - 1..range.end + usize::from(closed)
}

fn list_files(files: &Files, context: &Context) -> Vec<SemanticSuggestion> {
    let line = Span::new(context.offset, context.span.end.max(context.offset));
    let line = String::from_utf8_lossy(context.working_set.get_span_contents(line));
    let Range { start, end } = with_quotes(&line, &files.replace);
    let target_span = Span::new(context.offset + start, context.offset + end.max(start));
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
    let Ok(base) = target.working_set.permanent_state.cwd(Some(&target.stack)) else {
        return ask(paths, &target);
    };
    let mut stack = Stack::clone(&target.stack);
    // As `cd bin/` would, without the separator Tab leaves after a directory's name.
    let pwd: PathBuf = nu_path::expand_path_with(dir, base, true)
        .components()
        .collect();
    stack.add_env_var(
        "PWD".into(),
        Value::string(pwd.to_string_lossy(), Span::unknown()),
    );
    let mut engine = target.engine.clone();
    engine.stack = Arc::new(stack);
    ask(
        paths,
        &Context {
            request: &engine.asked(target.request),
            ..target
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::ActiveSlot;
    use nu_protocol::engine::EngineState;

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
            type find-expr = (term: find-term (("-o" | "-a")? term: find-term)*)
            type find-term = ("!" term: find-term | "(" expr: find-expr ")" | -name: glob
                           | (
                               -exec: string@(command --until [";" "+"])
                               # Run a command on the path
                           ))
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
