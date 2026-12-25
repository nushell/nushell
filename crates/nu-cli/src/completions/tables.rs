//! Running completion's sources through the session's [`TableCache`]: the providers that
//! externs name, and the pipelines whose data value completions read.
//!
//! What a source gave is fresh, stale or missing. Fresh rows are offered at once. Stale rows are
//! offered at once while a run fetches them again in the background. Missing rows are fetched by
//! a run too: [`fetch`] never waits. Whoever answers the request does, once for all the sources
//! it asked and then answers again (see [`nu_completion::Request::settled`]). Past that wait the
//! runs go on in the background, and their rows stream into the open menu as they end. A run that
//! no request wants any more is cancelled.
//!
//! How long rows stay fresh is the source's [`Refresh`]: what a provider's `@refresh` says and
//! nothing else, or by default as long as the files it reads (`open`, `ls`, `glob`, which report
//! them) do not change, and `completions.cache.untraced` when it runs a program or a command that
//! does not say it reads nothing else ([`Command::reads`]), or reads more files than are traced.
//! The rest of `completions.cache` bounds what is kept, and names the commands whose sources are
//! run every time.

use super::{data, host};
use nu_completion::{
    Depth, FileRead, FileReads, Freshness, Kept, SourceKey, Stop, Table, TableCache, Ticket, Weigh,
    offered,
};
use nu_protocol::{
    DeclId, RefreshPolicy, Value, VarId,
    ast::{Block, Expr, Expression, Traverse},
    engine::{Closure, Command, EngineState, Reads, Stack, StateWorkingSet},
};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::Arc,
    time::Duration,
};

/// How long the line editor waits for sources with nothing kept before it is answered without
/// them.
pub(crate) const FOREGROUND: Duration = Duration::from_millis(100);
/// How long a run of a source may take in all, from when it is asked for, waiting for a worker
/// as well, before it is stopped.
pub(crate) const RUN_LIMIT: Duration = Duration::from_secs(10);
/// How deep the custom commands a source calls are looked through for what it runs.
const BODIES: usize = 32;
/// Environment variables that change at every prompt without changing what a source gives.
const VOLATILE: [&str; 4] = ["PWD", "OLDPWD", "CMD_DURATION_MS", "LAST_EXIT_CODE"];

/// What a completion source gave: its data, or why it failed.
pub(crate) type SourceRows = Result<Arc<Given>, String>;

/// A request of the session's table cache: the sources run for one answer, which it waits for.
pub(crate) type TableRequest = nu_completion::Request<SourceRows>;

/// What a source gave, as it is kept: its value within the bounds of [`data::bounded`], what
/// those bounds left out, and the table of words it is read as, made once on the worker that ran
/// the source and weighed with it.
pub(crate) struct Given {
    pub value: Arc<Value>,
    pub left_out: LeftOut,
    /// What it offers as a table of words.
    pub table: Option<Arc<Table>>,
    /// The cells it holds: those of the value, as [`data::bounded`] counts them, and of the table.
    cells: usize,
}

/// The rows of what a source gave that are not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeftOut {
    Nothing,
    /// This many rows past the bounds.
    Rows(usize),
    /// What a stream has past the bounds, which is not read.
    Unread,
}

impl Given {
    /// `value`, which holds `cells` cells, and the table of words it is read as.
    pub(crate) fn new(value: Value, left_out: LeftOut, cells: usize) -> Self {
        let table = Table::from_value(&value).map(Arc::new);
        let cells = cells + (table.as_ref()).map_or(0, |table| table.len() * table.columns().len());
        Self {
            value: Arc::new(value),
            left_out,
            table,
            cells,
        }
    }

    /// What is said of the rows `name` gave that are not offered.
    pub(crate) fn left_out_notice(&self, name: &str) -> Option<String> {
        let kept = data::rows(offered(&self.value)).len();
        match self.left_out {
            LeftOut::Nothing => None,
            LeftOut::Rows(more) => Some(format!(
                "{name}: the first {kept} of {} rows are offered",
                kept + more
            )),
            LeftOut::Unread => Some(format!("{name}: the first {kept} rows are offered")),
        }
    }
}

impl Weigh for Given {
    fn cells(&self) -> usize {
        self.cells
    }
}

/// The rows completion's sources gave in this session (the providers externs name, and the
/// pipelines whose data value completions read), shared by every clone of the engine state.
pub(crate) fn table_cache(engine_state: &EngineState) -> Arc<TableCache<SourceRows>> {
    engine_state.completion.shared()
}

/// When the rows of a source are fetched again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// As the `@refresh` of a provider says, and when a file its run read changes: a time-to-live
    /// or the files it names say how long rows are good at most, and changed files make them
    /// stale sooner. `once` and `live` say all there is.
    Said(RefreshPolicy),
    /// Nothing says. The rows are kept until a file the run read and reported changes, and no
    /// longer than `completions.cache.untraced` for a source that does what cannot be traced, or
    /// whose run read more files than are traced.
    Traced { untraced: bool },
}

impl Refresh {
    /// Nothing is kept from one request to the next.
    pub(crate) const LIVE: Self = Self::Said(RefreshPolicy::Live);

    /// The paths the policy names, as they look before a run, across their subtrees: a change
    /// while it runs is one its rows may not show.
    fn watched(&self) -> Vec<FileRead> {
        let paths = match self {
            Self::Said(policy) => policy.paths(),
            Self::Traced { .. } => &[],
        };
        (paths.iter())
            .map(|path| FileRead::now(path.clone(), Depth::Tree))
            .collect()
    }

    /// How `rows` are kept that a run gave after `reads`, which began when the policy's paths
    /// looked as `watched` says: until when, and the files whose change ends it sooner. Rows that
    /// are an error are asked for again after `untraced`, whatever was said of rows, and so are
    /// rows whose run read more than is traced, unless `once` said they are good whatever
    /// changes.
    fn keeping(
        self,
        rows: &SourceRows,
        mut watched: Vec<FileRead>,
        reads: &FileReads,
        untraced: Duration,
    ) -> (RefreshPolicy, Vec<FileRead>) {
        let again = RefreshPolicy::Ttl(untraced);
        match self {
            Self::LIVE => (RefreshPolicy::Live, Vec::new()),
            Self::Said(_) if rows.is_err() => (again, Vec::new()),
            Self::Said(RefreshPolicy::Once) => (RefreshPolicy::Once, Vec::new()),
            Self::Said(policy) => match reads.traced() {
                Some(mut reads) => {
                    reads.append(&mut watched);
                    (policy, reads)
                }
                None => (at_most(policy, untraced), watched),
            },
            Self::Traced { untraced } => match reads.traced() {
                Some(reads) if rows.is_ok() && !untraced => (RefreshPolicy::Once, reads),
                Some(reads) => (again, reads),
                None => (again, Vec::new()),
            },
        }
    }
}

/// `policy`, which says rows are good for no longer than `untraced`.
fn at_most(policy: RefreshPolicy, untraced: Duration) -> RefreshPolicy {
    match policy {
        RefreshPolicy::Ttl(ttl) => RefreshPolicy::Ttl(ttl.min(untraced)),
        RefreshPolicy::Watch { paths, ttl } => RefreshPolicy::Watch {
            paths,
            ttl: Some(ttl.map_or(untraced, |ttl| ttl.min(untraced))),
        },
        other => other,
    }
}

/// What a source gave, if anything yet, and how fresh it is.
pub(crate) struct Fetched {
    pub rows: Option<SourceRows>,
    pub freshness: Freshness,
    /// The rows were kept from an earlier run, not fetched for this request.
    pub kept: bool,
}

/// The rows kept of what is `told`, for `request`. Where there are none, or they are not good any
/// more, the run that `prepare` makes is started, and its rows are those of a later answer. With
/// `completions.cache.answers = 0` nothing is kept from one request to the next.
pub(crate) fn fetch<R>(
    engine_state: &EngineState,
    stack: &Stack,
    request: &TableRequest,
    told: Told,
    refresh: Refresh,
    prepare: impl FnOnce() -> R,
) -> Fetched
where
    R: FnOnce(Stop, FileReads) -> Option<SourceRows> + Send + 'static,
{
    let config = stack.get_config(engine_state);
    let limits = &config.completions.cache;
    let count = |n: i64| usize::try_from(n).unwrap_or(0);
    let sources = if limits.answers > 0 {
        limits.sources
    } else {
        0
    };
    table_cache(engine_state).set_limits(count(sources), count(limits.cells));

    let key = told.key(request, &refresh);
    let (rows, freshness, kept) = match request.kept(&key) {
        Kept::Own(rows) if refresh == Refresh::LIVE => (Some(rows), Freshness::Live, false),
        Kept::Own(rows) => (Some(rows), Freshness::Fresh, false),
        Kept::Fresh(rows) => (Some(rows), Freshness::Fresh, true),
        Kept::Stale(rows) | Kept::Invalidated(rows) => (Some(rows), Freshness::Refreshing, true),
        Kept::Missing => (None, Freshness::Refreshing, false),
    };
    if freshness == Freshness::Refreshing
        && let Some(ticket) = request.start(&key)
    {
        let untraced = Duration::from_nanos(u64::try_from(limits.untraced).unwrap_or(0));
        spawn(ticket, (refresh, untraced), prepare());
    }
    Fetched {
        rows,
        freshness,
        kept,
    }
}

/// Run `run` for `ticket` on the shared pool, stopped [`RUN_LIMIT`] after it is asked for (see
/// [`host::run_within`]). A run that is stopped while it waits for a worker never starts.
///
/// `run` is handed what stops it, and is to stop when it does: see [`host::stopped_by`] for a
/// run that evaluates. One that never reports, or is never run, ends with nothing kept, as its
/// ticket is dropped.
fn spawn(
    ticket: Ticket<SourceRows>,
    (refresh, untraced): (Refresh, Duration),
    run: impl FnOnce(Stop, FileReads) -> Option<SourceRows> + Send + 'static,
) {
    let (stop, expired) = (ticket.stop.clone(), ticket.expiry());
    let expire = move |stop: &Stop| {
        // What is said of it until it is run again.
        let said = format!("stopped after {} s", RUN_LIMIT.as_secs());
        let again = RefreshPolicy::Ttl(untraced);
        expired(stop, (Err(said), again, Vec::new()));
    };
    host::run_within(RUN_LIMIT, &stop, expire, move || {
        let stop = ticket.stop.clone();
        if stop.is_stopped() {
            return;
        }
        let (watched, reads) = (refresh.watched(), FileReads::default());
        let rows = super::catch_completion_panic(|| run(stop.clone(), reads.clone()))
            .ok()
            .flatten();
        if let Some(rows) = rows {
            let (policy, reads) = refresh.keeping(&rows, watched, &reads, untraced);
            ticket.finish(Some((rows, policy, reads)));
        }
    });
}

/// What a provider's `@refresh` says, its watched paths under `cwd`; without one, as what it runs
/// says: whether it does what cannot be traced (see [`Told::command`]).
pub(crate) fn provider_refresh(decl: &dyn Command, cwd: Option<&Path>, untraced: bool) -> Refresh {
    match decl.refresh_policy() {
        Some(RefreshPolicy::Watch { paths, ttl }) => {
            let expand = |p: &std::path::PathBuf| {
                cwd.map_or_else(|| p.clone(), |dir| nu_path::expand_path_with(p, dir, true))
            };
            Refresh::Said(RefreshPolicy::Watch {
                paths: paths.iter().map(expand).collect(),
                ttl: *ttl,
            })
        }
        Some(policy) => Refresh::Said(policy.clone()),
        None => Refresh::Traced { untraced },
    }
}

/// What a source is asked, told as one hash that [`fetch`] keeps its rows by: its definition,
/// through what it calls, what it is handed, and where it runs. A question that the hash does not
/// tell all of, as of a closure, is asked by its request [alone](nu_completion::Request::alone):
/// no other can be known to ask the same.
pub(crate) struct Told {
    /// The source and what it is handed, as `debug complete` names them.
    name: String,
    hasher: DefaultHasher,
    whole: bool,
    /// The custom commands told already, which are told once.
    commands: HashSet<DeclId>,
    /// How many custom commands deep the one being told is called.
    depth: usize,
}

impl Told {
    pub(crate) fn new(name: String) -> Self {
        Self {
            name,
            hasher: DefaultHasher::new(),
            whole: true,
            commands: HashSet::new(),
            depth: 0,
        }
    }

    /// Tell `part`, which its hash tells all of.
    pub(crate) fn hash(&mut self, part: impl Hash) {
        part.hash(&mut self.hasher);
    }

    /// Tell `value`, all that its hash can tell of it (see [`hash_value`]).
    pub(crate) fn value(&mut self, value: &Value) {
        self.whole &= hash_value(value, &mut self.hasher);
    }

    /// Tell the command `decl_id`: its name, and for a custom command its parameters and what it
    /// runs (see [`Self::block`]), unless it is called deeper than [`BODIES`]. Whether it does
    /// what cannot be traced: it runs a program, or a builtin that does not say it reads nothing
    /// that is not reported.
    pub(crate) fn command(&mut self, working_set: &StateWorkingSet, decl_id: DeclId) -> bool {
        let decl = working_set.get_decl(decl_id);
        self.hash(decl.name());
        let Some(body) = decl.block_id() else {
            return decl.reads() == Reads::Unknown;
        };
        if !self.commands.insert(decl_id) {
            return false;
        }
        if self.depth >= BODIES {
            self.whole = false;
            return true;
        }
        let signature = working_set.get_decl_signature_shared(decl_id);
        for (name, shape, default) in (signature.required_positional.iter())
            .chain(&signature.optional_positional)
            .chain(&signature.rest_positional)
            .map(|p| (&p.name, Some(&p.shape), p.default_value.as_ref()))
            .chain(
                (signature.named.iter())
                    .map(|f| (&f.long, f.arg.as_ref(), f.default_value.as_ref())),
            )
        {
            self.hash((name, shape.map(ToString::to_string)));
            default.into_iter().for_each(|default| self.value(default));
        }
        self.depth += 1;
        let untraced = self.block(working_set, working_set.get_block(body));
        self.depth -= 1;
        untraced
    }

    /// Tell what `block` runs: its text, the commands it calls (see [`Self::command`]) and the
    /// constants it reads. Whether anything it runs does what cannot be traced.
    pub(crate) fn block(&mut self, working_set: &StateWorkingSet, block: &Block) -> bool {
        enum Runs {
            Program,
            Command(DeclId),
            Constant(VarId),
        }
        if let Some(span) = block.span {
            self.hash(working_set.get_span_contents(span));
        }
        let mut runs = Vec::new();
        let found = |expression: &Expression| match &expression.expr {
            Expr::ExternalCall(..) => vec![Runs::Program],
            Expr::Call(call) => vec![Runs::Command(call.decl_id)],
            Expr::Var(var) => vec![Runs::Constant(*var)],
            _ => Vec::new(),
        };
        block.flat_map(working_set, &found, &mut runs);
        let mut untraced = false;
        for run in runs {
            untraced |= match run {
                Runs::Program => true,
                Runs::Command(decl_id) => self.command(working_set, decl_id),
                Runs::Constant(var) => {
                    if let Some(value) = &working_set.get_variable(var).const_val {
                        self.value(value);
                    }
                    false
                }
            };
        }
        untraced
    }

    /// The key of what was told, as `request` asks it: alone where the hash does not tell all of
    /// it, or where nothing is kept from one request to the next.
    pub(crate) fn key<V: Clone>(
        self,
        request: &nu_completion::Request<V>,
        refresh: &Refresh,
    ) -> SourceKey {
        let key = SourceKey::new(self.name, self.hasher.finish());
        if self.whole && *refresh != Refresh::LIVE {
            key
        } else {
            request.alone(key)
        }
    }
}

/// What a delegated source `closure` is asked of `args`: what its block runs, and what it
/// captured, which stands in for the environment of a source of a declaration.
pub(crate) fn closure_told(
    working_set: &StateWorkingSet,
    closure: &Closure,
    args: &[&str],
) -> Told {
    let mut told = Told::new("delegated source".to_owned());
    told.block(working_set, working_set.get_block(closure.block_id));
    closure
        .captures
        .iter()
        .for_each(|(_, value)| told.value(value));
    told.hash(args);
    told
}

/// A signature of the environment sources run in: the configuration and the environment
/// variables, `$env.config` as well, but for the volatile ones that each prompt sets, combined
/// order-independently.
///
/// Whether it tells all of them is not said. A database or a data frame in the environment, as
/// what `stor open` gives, has no hash, and is no reason to keep nothing of any source.
pub(crate) fn env_signature(engine_state: &EngineState, stack: &Stack) -> u64 {
    let mut hasher = DefaultHasher::new();
    engine_state.config_epoch().hash(&mut hasher);
    let mut vars = 0u64;
    for (name, value) in stack.get_env_vars(engine_state) {
        if !VOLATILE.contains(&name.as_str()) {
            let mut var = DefaultHasher::new();
            name.hash(&mut var);
            hash_value(&value, &mut var);
            vars = vars.wrapping_add(var.finish());
        }
    }
    vars.hash(&mut hasher);
    hasher.finish()
}

/// Hashes `value` by all it holds, and says whether that tells it: text, numbers, times, bytes,
/// ranges, cell paths, and the lists and records of them do. A closure, an error or a custom value
/// does not, though all beside it is hashed, and which block a closure runs, with what it captured.
fn hash_value(value: &Value, hasher: &mut DefaultHasher) -> bool {
    std::mem::discriminant(value).hash(hasher);
    match value {
        Value::String { val, .. } => val.hash(hasher),
        Value::Glob { val, no_expand, .. } => (val, no_expand).hash(hasher),
        Value::Int { val, .. } | Value::Duration { val, .. } => val.hash(hasher),
        Value::Filesize { val, .. } => val.get().hash(hasher),
        Value::Float { val, .. } => val.to_bits().hash(hasher),
        Value::Bool { val, .. } => val.hash(hasher),
        Value::Date { val, .. } => val.hash(hasher),
        Value::Binary { val, .. } => val.hash(hasher),
        Value::CellPath { val, .. } => val.hash(hasher),
        Value::Range { val, .. } => format!("{val:?}").hash(hasher),
        Value::Nothing { .. } => {}
        // Each item is hashed, after one that can't be too: what the environment holds after a
        // closure still tells one environment from another.
        Value::List { vals, .. } => {
            vals.len().hash(hasher);
            let mut whole = true;
            for v in vals.iter() {
                whole &= hash_value(v, hasher);
            }
            return whole;
        }
        Value::Record { val, .. } => {
            val.len().hash(hasher);
            let mut whole = true;
            for (key, v) in val.iter() {
                key.hash(hasher);
                whole &= hash_value(v, hasher);
            }
            return whole;
        }
        Value::Closure { val, .. } => {
            val.block_id.get().hash(hasher);
            for (_, captured) in &val.captures {
                hash_value(captured, hasher);
            }
            return false;
        }
        Value::Custom { val, .. } => {
            val.type_name().hash(hasher);
            return false;
        }
        Value::Error { .. } => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_completion::RequestKind;
    use nu_protocol::{BlockId, record};

    fn rows() -> SourceRows {
        Ok(Arc::new(Given::new(
            Value::test_list(vec![]),
            LeftOut::Nothing,
            0,
        )))
    }

    /// A time-to-live says how long rows are good at most, and a file the run read that changes
    /// ends them sooner; `once` keeps them whatever changes. Rows of a run that read more files
    /// than are traced are good for no longer than what cannot be traced.
    #[test]
    fn a_time_to_live_keeps_the_files_a_run_read() {
        let (read, overflowed) = (FileReads::default(), FileReads::default());
        read.record(Path::new(env!("CARGO_MANIFEST_PATH")), false);
        (0..=64).for_each(|i| overflowed.record(Path::new(&format!("/nowhere/{i}")), false));
        let untraced = Duration::from_secs(2);
        let kept = |policy: &RefreshPolicy, reads: &FileReads| {
            let refresh = Refresh::Said(policy.clone());
            let (policy, watched) = refresh.keeping(&rows(), Vec::new(), reads, untraced);
            (policy, watched.len())
        };
        let ttl = RefreshPolicy::Ttl(Duration::from_secs(30));
        assert_eq!(kept(&ttl, &read), (ttl.clone(), 1));
        assert_eq!(kept(&RefreshPolicy::Once, &read), (RefreshPolicy::Once, 0));
        assert_eq!(kept(&ttl, &overflowed), (RefreshPolicy::Ttl(untraced), 0));
    }

    /// A path a source names is looked at before the source runs: a change while it runs is one
    /// its rows may not show, and they are fetched again.
    #[test]
    fn a_named_path_is_looked_at_before_the_run() {
        let dir = tempfile::tempdir().expect("created");
        let marker = dir.path().join("marker");
        let write = |contents: &str| {
            std::fs::write(&marker, contents).expect("written");
            // Until a change of it is told from the one before.
            std::thread::sleep(Duration::from_millis(100));
        };
        write("1");
        let paths = vec![marker.clone()];
        let refresh = Refresh::Said(RefreshPolicy::Watch { paths, ttl: None });
        let watched = refresh.watched();
        write("22");
        let (policy, reads) =
            refresh.keeping(&rows(), watched, &FileReads::default(), Duration::ZERO);

        let (cache, key) = (TableCache::default(), SourceKey::new("s".into(), 0));
        let request = cache.begin_request(RequestKind::Script);
        let ticket = request.start(&key).expect("started");
        ticket.finish(Some((rows(), policy, reads)));
        drop(request);
        let found = cache.begin_request(RequestKind::Script).kept(&key);
        assert!(matches!(found, Kept::Invalidated(_)));
    }

    #[test]
    fn a_source_is_untraced_when_anything_it_runs_reads_what_is_not_watched() {
        let engine = nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        for (source, expected) in [
            ("[a b] | sort | str upcase", false),
            ("open a.txt | lines", false),
            ("ls | get name | path basename", false),
            ("glob '*.rs' | each { path parse }", false),
            ("ls | where { $in.name | path exists }", true),
            ("'link' | path expand", true),
            ("ps | get name", true),
            ("sys host | get name", true),
            ("[(date now)]", true),
            ("^git branch | lines", true),
        ] {
            let mut ws = StateWorkingSet::new(&engine);
            let block = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
            let untraced = Told::new(String::new()).block(&ws, &block);
            assert_eq!(untraced, expected, "{source}");
        }
    }

    /// What is kept weighs the cells of the table it is read as, which rows that each name
    /// columns of their own make larger than the value they are read from.
    #[test]
    fn what_is_kept_weighs_its_table() {
        let rows = (0..300)
            .map(|i| {
                Value::test_record([(i.to_string(), Value::test_int(i))].into_iter().collect())
            })
            .collect();
        let given = data::bounded(nu_protocol::PipelineData::value(
            Value::test_list(rows),
            None,
        ))
        .expect("rows");
        assert_eq!(given.table.as_ref().map(|table| table.len()), Some(300));
        assert!(given.cells() >= 300 * 300, "{}", given.cells());
    }

    /// Whether a request of a cache finds what is `asked` kept, once another request of it ran
    /// what is `ran`.
    fn found_after(ran: Told, asked: Told) -> bool {
        let (cache, traced) = (TableCache::default(), Refresh::Traced { untraced: false });
        let first = cache.begin_request(RequestKind::Script);
        let ticket = first.start(&ran.key(&first, &traced)).expect("started");
        ticket.finish(Some((rows(), RefreshPolicy::Once, Vec::new())));
        drop(first);
        let next = cache.begin_request(RequestKind::Script);
        matches!(next.kept(&asked.key(&next, &traced)), Kept::Fresh(_))
    }

    /// A closure made again on the next keystroke is the same source, though its block is
    /// another; one that runs or captured something else is not, nor one that captured what
    /// cannot be told by its hash, whose rows are the request's own.
    #[test]
    fn a_closure_is_the_source_of_what_it_runs_and_captures() {
        let mut engine = nu_cmd_lang::create_default_context();
        let mut told = |source: &str, captured: Value| {
            let mut ws = StateWorkingSet::new(&engine);
            let block = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
            let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
                panic!("{source} is a closure");
            };
            let captures = vec![(VarId::new(0), captured)];
            let told = closure_told(&ws, &Closure { block_id, captures }, &["."]);
            engine.merge_delta(ws.render()).expect("merged");
            told
        };
        let int = Value::test_int;
        let opaque = || {
            Value::test_closure(Closure {
                block_id: BlockId::new(0),
                captures: vec![],
            })
        };
        for (ran, asked, found) in [
            (
                told("{|d| [$d] }", int(1)),
                told("{|d| [$d] }", int(1)),
                true,
            ),
            (
                told("{|d| [$d] }", int(1)),
                told("{|d| [$d] }", int(2)),
                false,
            ),
            (
                told("{|d| [$d] }", int(1)),
                told("{|d| [$d $d] }", int(1)),
                false,
            ),
            (
                told("{|d| [$d] }", opaque()),
                told("{|d| [$d] }", opaque()),
                false,
            ),
        ] {
            assert_eq!(found_after(ran, asked), found);
        }
    }

    /// A provider is known by all it runs: one defined again over a helper defined again is
    /// another source, though its own text is the same. And it runs in an environment that is
    /// known by all its values, bytes too.
    #[test]
    fn a_provider_is_known_by_all_it_runs_and_its_environment() {
        let mut engine = nu_cmd_lang::create_default_context();
        let mut provider = |helper: &str| {
            let mut ws = StateWorkingSet::new(&engine);
            let source = format!("def helper [] {{ [{helper}] }}; def p [] {{ helper }}");
            nu_parser::parse(&mut ws, None, source.as_bytes(), false);
            let mut told = Told::new("p".into());
            told.command(&ws, ws.find_decl(b"p").expect("defined"));
            engine.merge_delta(ws.render()).expect("merged");
            told
        };
        assert!(found_after(provider("a"), provider("a")));
        assert!(!found_after(provider("a"), provider("b")));

        let env = |bytes: u8| {
            let mut stack = Stack::new();
            let blob = record! { "bytes" => Value::test_binary([bytes]) };
            stack.add_env_var("BLOB".into(), Value::test_record(blob));
            env_signature(&engine, &stack)
        };
        assert_ne!(env(1), env(2));
    }
}
