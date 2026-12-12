//! Running completion's sources through the session's [`TableCache`]: the providers that
//! externs name, and the pipelines whose data value completions read.
//!
//! What a source gave is fresh, stale or missing. Fresh rows are offered at once. Stale rows are
//! offered at once while a run fetches them again in the background. Missing rows are fetched by
//! a run that the request waits [`FOREGROUND`] for (as a single shared barrier when discovered
//! inside [`host::kickoff`]); past that, the run goes on in the background, and whoever answers
//! the request answers it again once the run ends (see [`TableCache::wait_for_runs`]), so its
//! rows stream into the open menu. A run that no request wants any more is cancelled.
//!
//! How long rows stay fresh is the source's [`Refresh`]: what a provider's `@refresh` says and
//! nothing else, or by default as long as the files it reads (`open`, `ls`, `glob`) do not
//! change, and `completions.cache.untraced` when it runs an external command, reads what cannot
//! be traced, or reads more files than are. The rest of `completions.cache` bounds what is kept,
//! and names the commands whose sources are run every time.

use super::host;
use nu_completion::{
    FileRead, FileReads, Freshness, Kept, RequestKind, SourceKey, Stop, Table, TableCache, Ticket,
    Weigh,
};
use nu_protocol::{
    Category, DeclId, RefreshPolicy, Value,
    ast::{Block, Expr, Traverse},
    engine::{Closure, Command, EngineState, Stack, StateWorkingSet},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::ControlFlow,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// How long a request waits for a source with nothing kept before it is answered without it.
pub(crate) const FOREGROUND: Duration = Duration::from_millis(100);
/// How long a source may run in all, once a worker runs it, before it is stopped.
pub(crate) const RUN_LIMIT: Duration = Duration::from_secs(10);
/// How deep custom commands are looked through for what a source runs.
const BODIES: usize = 4;
/// The builtins whose reads are traced ([`EngineState::record_file_read`]).
const TRACED: [&str; 3] = ["open", "ls", "glob"];
/// Environment variables that change at every prompt without changing what a source gives.
const VOLATILE: [&str; 4] = ["PWD", "OLDPWD", "CMD_DURATION_MS", "LAST_EXIT_CODE"];

/// What a completion source gave: its data, or why it failed.
pub(crate) type SourceRows = Result<Arc<Given>, String>;

/// A request of the session's table cache: the sources run for one answer, which it waits for.
pub(crate) type TableRequest = nu_completion::Request<SourceRows>;

/// What a source gave, as it is kept: its value within the bounds of [`data::bounded`], what
/// those bounds left out, and the table of words it is read as, made once for every ask.
pub(crate) struct Given {
    pub value: Arc<Value>,
    pub left_out: LeftOut,
    /// The cells of the value, as [`data::bounded`] counts them.
    cells: usize,
    table: OnceLock<Option<Arc<Table>>>,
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
    pub(crate) fn new(value: Value, left_out: LeftOut, cells: usize) -> Self {
        Self {
            value: Arc::new(value),
            left_out,
            cells,
            table: OnceLock::new(),
        }
    }

    /// The value as a table of words: a list, or the `completions` of an answer that says how
    /// they are offered.
    pub(crate) fn table(&self) -> Option<Arc<Table>> {
        fn table_of(value: &Value) -> Option<Table> {
            match value {
                Value::Record { val, .. } if val.contains("completions") => {
                    table_of(val.get("completions")?)
                }
                value => Table::from_value(value),
            }
        }
        self.table
            .get_or_init(|| table_of(&self.value).map(Arc::new))
            .clone()
    }

    /// What is said of the rows `name` gave that are not offered.
    pub(crate) fn left_out_notice(&self, name: &str) -> Option<String> {
        let kept = super::data::rows(&self.value).len();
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

/// What is kept weighs its cells twice: once as the value, once more as its table of words.
impl Weigh for Given {
    fn cells(&self) -> usize {
        2 * self.cells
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
    /// Nothing says. The rows are kept until a file the run read with one of [`TRACED`]
    /// changes, and no longer than `completions.cache.untraced` for a source that does what
    /// cannot be traced, or whose run read more files than are traced.
    Traced { untraced: bool },
}

impl Refresh {
    /// Nothing is kept from one request to the next.
    pub(crate) const LIVE: Self = Self::Said(RefreshPolicy::Live);

    /// How `rows` are kept that a run gave after `reads`: until when, and the files whose
    /// change ends it sooner, beside those the policy names. What cannot be traced stays fresh
    /// for `untraced`, and rows that are an error are asked for again after it, whatever was
    /// said of rows.
    fn keeping(
        self,
        rows: &SourceRows,
        reads: &FileReads,
        untraced: Duration,
    ) -> (RefreshPolicy, Vec<FileRead>) {
        let again = RefreshPolicy::Ttl(untraced);
        match self {
            Self::LIVE => (RefreshPolicy::Live, Vec::new()),
            Self::Said(policy @ (RefreshPolicy::Ttl(_) | RefreshPolicy::Watch { .. }))
                if rows.is_ok() =>
            {
                (policy, reads.traced().unwrap_or_default())
            }
            Self::Said(policy) if rows.is_ok() => (policy, Vec::new()),
            Self::Said(_) => (again, Vec::new()),
            Self::Traced { untraced } => match reads.traced() {
                Some(reads) if rows.is_ok() && !untraced => (RefreshPolicy::Once, reads),
                Some(reads) => (again, reads),
                None => (again, Vec::new()),
            },
        }
    }
}

/// What a source gave, if anything yet, and how fresh it is.
pub(crate) struct Fetched {
    pub rows: Option<SourceRows>,
    pub freshness: Freshness,
    /// The rows were kept from an earlier run, not fetched for this request.
    pub kept: bool,
}

/// The rows of `key`: kept ones, or those of a run that `prepare` makes, waited for as
/// [`FOREGROUND`] says (longer for a script that asks; see [`host::budget`]). Inside
/// [`host::kickoff`], cold and invalidated runs start immediately without blocking inline so all
/// sources share one foreground barrier. With `completions.cache.answers = 0` nothing is kept
/// from one request to the next, whatever `refresh` says.
pub(crate) fn fetch<R>(
    engine_state: &EngineState,
    stack: &Stack,
    asking: Option<&TableRequest>,
    key: SourceKey,
    refresh: Refresh,
    prepare: impl FnOnce() -> R,
) -> Fetched
where
    R: FnOnce(Stop, FileReads) -> Option<SourceRows> + Send + 'static,
{
    let cache = &*table_cache(engine_state);
    // A lookup outside any completion request (the status line's previews) is a request of its
    // own, as a script's: the line editor's keystrokes do not cancel its run, and live rows
    // serve it.
    let own;
    let request = match asking {
        Some(request) => request,
        None => {
            own = cache.begin_request(RequestKind::Script);
            &own
        }
    };
    let config = stack.get_config(engine_state);
    let kept_at_most = &config.completions.cache;
    // The rows a request waits for are read from the cache, so one source is always kept.
    let count = |n: i64| usize::try_from(n).unwrap_or(0).max(1);
    cache.set_limits(count(kept_at_most.sources), count(kept_at_most.cells));
    let untraced = Duration::from_nanos(u64::try_from(kept_at_most.untraced).unwrap_or(0));
    let keeps = kept_at_most.answers > 0;
    let refresh = if keeps { refresh } else { Refresh::LIVE };
    let fresh = if refresh == Refresh::LIVE {
        Freshness::Live
    } else {
        Freshness::Fresh
    };
    let kept = |k: &SourceKey| {
        if keeps {
            request.kept(k)
        } else {
            request.kept_live(k)
        }
    };
    let mut prepare = Some(prepare);
    let mut start_run = || {
        if let (Some(ticket), Some(prep)) = (request.start(&key), prepare.take()) {
            spawn(cache, ticket, (refresh.clone(), untraced), prep());
        }
    };

    let (fallback, wait) = match kept(&key) {
        Kept::Fresh(rows) => {
            return Fetched {
                rows: Some(rows),
                freshness: fresh,
                kept: true,
            };
        }
        Kept::Stale(rows) => {
            start_run();
            return Fetched {
                rows: Some(rows),
                freshness: Freshness::Refreshing,
                kept: true,
            };
        }
        // A watched or traced file changed on disk: wait the foreground budget so fast providers
        // return fresh rows immediately instead of flashing stale data, and a script as long as
        // it waits for any source.
        Kept::Invalidated(stale_rows) => (Some(stale_rows), host::budget(FOREGROUND)),
        Kept::Missing => (None, host::budget(FOREGROUND)),
    };

    start_run();
    let kept_fallback = fallback.is_some();
    if host::record_kickoff(&key) {
        return Fetched {
            rows: fallback,
            freshness: Freshness::Refreshing,
            kept: kept_fallback,
        };
    }
    request.wait_for(&key, wait);
    match kept(&key) {
        Kept::Fresh(rows) => Fetched {
            rows: Some(rows),
            freshness: fresh,
            kept: false,
        },
        _ => Fetched {
            rows: fallback,
            freshness: Freshness::Refreshing,
            kept: kept_fallback,
        },
    }
}

/// A run in flight, which ends with nothing kept if it never reports.
struct Running {
    cache: TableCache<SourceRows>,
    ticket: Option<Ticket>,
}

impl Running {
    fn finish(mut self, fetched: Option<(SourceRows, RefreshPolicy, Vec<FileRead>)>) {
        if let Some(ticket) = self.ticket.take() {
            self.cache.finish(ticket, fetched);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            self.cache.finish(ticket, None);
        }
    }
}

/// Run `run` for `ticket` on the shared [`host::spawn_eval`] pool, stopped [`RUN_LIMIT`] after
/// it starts (see [`deadlines`]). A run that is stopped while it waits for a worker never starts.
///
/// `run` is handed what stops it, and is to stop when it does: see [`host::stopped_by`] for a
/// run that evaluates.
fn spawn(
    cache: &TableCache<SourceRows>,
    ticket: Ticket,
    (refresh, untraced): (Refresh, Duration),
    run: impl FnOnce(Stop, FileReads) -> Option<SourceRows> + Send + 'static,
) {
    let stop = ticket.stop.clone();
    let (key, expired) = (ticket.key().clone(), cache.clone());
    let running = Running {
        cache: cache.clone(),
        ticket: Some(ticket),
    };
    host::spawn_eval(move || {
        if stop.is_stopped() {
            return;
        }
        deadlines::stop_after(RUN_LIMIT, &stop, move |stop| {
            // What is said of it until it is run again.
            let said = format!("stopped after {} s", RUN_LIMIT.as_secs());
            let again = RefreshPolicy::Ttl(untraced);
            expired.abandon(&key, stop, Some((Err(said), again)));
        });
        let reads = FileReads::default();
        let rows = super::catch_completion_panic(|| run(stop.clone(), reads.clone()))
            .ok()
            .flatten();
        if rows.is_none() {
            stop.stop();
        }
        running.finish(rows.map(|rows| {
            let (policy, reads) = refresh.keeping(&rows, &reads, untraced);
            (rows, policy, reads)
        }));
    });
}

/// What a provider's `@refresh` says, its watched paths under `cwd`; without one, as what its
/// body runs says (see [`refresh_of_block`]).
pub(crate) fn provider_refresh(
    working_set: &StateWorkingSet,
    decl_id: DeclId,
    cwd: Option<&Path>,
) -> Refresh {
    let decl = working_set.get_decl(decl_id);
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
        None => decl
            .block_id()
            .map_or(Refresh::Traced { untraced: true }, |id| {
                refresh_of_block(working_set, working_set.get_block(id))
            }),
    }
}

/// How long what `block` gives stays fresh when nothing says: until a file it reads changes,
/// and no longer than `completions.cache.untraced` unless every command it runs computes or
/// reads traced files only.
pub(crate) fn refresh_of_block(working_set: &StateWorkingSet, block: &Block) -> Refresh {
    Refresh::Traced {
        untraced: untraced(working_set, block, 0),
    }
}

fn untraced(working_set: &StateWorkingSet, block: &Block, depth: usize) -> bool {
    block
        .find_map(working_set, &|expression| {
            let found = match &expression.expr {
                Expr::ExternalCall(..) => true,
                Expr::Call(call) => {
                    let decl = working_set.get_decl(call.decl_id);
                    match decl.block_id() {
                        Some(_) if depth >= BODIES => true,
                        Some(body) => untraced(working_set, working_set.get_block(body), depth + 1),
                        None => reads_untraced(decl),
                    }
                }
                _ => false,
            };
            if found {
                ControlFlow::Break(Some(()))
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

/// Whether the builtin `decl` may give what nothing here watches for a change: it reads the
/// system, the network or the clock rather than computing from what it is handed. Its category
/// says which; a const command only computes, and the files that `open`, `ls` and `glob` read
/// are traced.
fn reads_untraced(decl: &dyn Command) -> bool {
    !decl.is_const()
        && !TRACED.contains(&decl.name())
        && !matches!(
            decl.signature().category,
            Category::Bits
                | Category::Bytes
                | Category::Conversions
                | Category::Core
                | Category::Default
                | Category::Filters
                | Category::Formats
                | Category::Generators
                | Category::Hash
                | Category::Math
                | Category::Path
                | Category::Strings
        )
}

/// What a source called `name` is known by: its name and, for a custom command, a fingerprint
/// of its definition (its body and the names and shapes of its parameters).
pub(crate) fn source_name(working_set: &StateWorkingSet, decl_id: DeclId, name: &str) -> String {
    let Some(block_id) = working_set.get_decl(decl_id).block_id() else {
        return name.to_owned();
    };
    let mut hasher = DefaultHasher::new();
    if let Some(span) = working_set.get_block(block_id).span {
        working_set.get_span_contents(span).hash(&mut hasher);
    }
    let sig = working_set.get_decl_signature_shared(decl_id);
    for pos in sig
        .required_positional
        .iter()
        .chain(&sig.optional_positional)
        .chain(&sig.rest_positional)
    {
        (&pos.name, pos.shape.to_string()).hash(&mut hasher);
    }
    for flag in &sig.named {
        (
            &flag.long,
            flag.short,
            flag.arg.as_ref().map(ToString::to_string),
        )
            .hash(&mut hasher);
    }
    format!("{name}#{:x}", hasher.finish())
}

/// The source `closure` is, asked of `args`: the closure by its block and what it captured, which
/// stands in for the environment of a source of a declaration.
pub(crate) fn closure_key(closure: &Closure, args: &[&str]) -> SourceKey {
    let mut captured = DefaultHasher::new();
    for (var, value) in &closure.captures {
        var.hash(&mut captured);
        hash_value(value, &mut captured);
    }
    SourceKey {
        source: format!("delegated source {}", closure.block_id.get()),
        params: vec![(
            "args".to_owned(),
            args.iter().map(|&arg| arg.to_owned()).collect(),
        )],
        cwd: None,
        env: captured.finish(),
    }
}

/// A signature of the environment sources run in: the configuration and the environment
/// variables, excluding volatile per-prompt variables, combined order-independently.
pub(crate) fn env_signature(engine_state: &EngineState, stack: &Stack) -> u64 {
    let mut hasher = DefaultHasher::new();
    engine_state.config_epoch().hash(&mut hasher);
    let mut vars = 0u64;
    for (name, value) in stack.get_env_vars(engine_state) {
        if !VOLATILE.contains(&name.as_str()) {
            let mut var = DefaultHasher::new();
            name.hash(&mut var);
            if hash_value(&value, &mut var) {
                vars = vars.wrapping_add(var.finish());
            }
        }
    }
    vars.hash(&mut hasher);
    hasher.finish()
}

/// Hashes `value` by what it holds, and says whether it can be told by that: text, numbers,
/// times, and the lists and records of them can. A closure or a custom value cannot, and the
/// variable that holds one is left out of the signature.
fn hash_value(value: &Value, hasher: &mut DefaultHasher) -> bool {
    std::mem::discriminant(value).hash(hasher);
    match value {
        Value::String { val, .. } | Value::Glob { val, .. } => val.hash(hasher),
        Value::Int { val, .. } | Value::Duration { val, .. } => val.hash(hasher),
        Value::Filesize { val, .. } => val.get().hash(hasher),
        Value::Float { val, .. } => val.to_bits().hash(hasher),
        Value::Bool { val, .. } => val.hash(hasher),
        Value::Date { val, .. } => val.hash(hasher),
        Value::Nothing { .. } => {}
        Value::List { vals, .. } => {
            vals.len().hash(hasher);
            return vals.iter().all(|v| hash_value(v, hasher));
        }
        Value::Record { val, .. } => {
            val.len().hash(hasher);
            return val.iter().all(|(key, v)| {
                key.hash(hasher);
                hash_value(v, hasher)
            });
        }
        _ => return false,
    }
    true
}

/// The one thread that stops the runs of sources that outlast their time, rather than a
/// thread waiting beside each run.
mod deadlines {
    use super::host::lock;
    use nu_completion::{Stop, WeakStop};
    use nu_utils::time::Instant;
    use std::{
        sync::{Condvar, Mutex, OnceLock, PoisonError},
        time::Duration,
    };

    type ExpireFn = Box<dyn FnOnce(&Stop) + Send>;

    struct Deadline {
        at: Instant,
        /// The run, for as long as it has not ended.
        run: WeakStop,
        expire: ExpireFn,
    }

    struct Deadlines {
        pending: Mutex<Vec<Deadline>>,
        added: Condvar,
    }

    /// Have `expire` called with `run` once `after` has passed, unless the run ended first.
    pub(super) fn stop_after(
        after: Duration,
        run: &Stop,
        expire: impl FnOnce(&Stop) + Send + 'static,
    ) {
        let deadlines = deadlines();
        let entry = Deadline {
            at: Instant::now() + after,
            run: run.downgrade(),
            expire: Box::new(expire),
        };
        lock(&deadlines.pending).push(entry);
        deadlines.added.notify_one();
    }

    fn deadlines() -> &'static Deadlines {
        static DEADLINES: OnceLock<Deadlines> = OnceLock::new();
        DEADLINES.get_or_init(|| {
            if let Err(err) = std::thread::Builder::new()
                .name("completion deadlines".into())
                .spawn(|| watch(deadlines()))
            {
                log::warn!("no thread to stop sources that outlast their time: {err}");
            }
            Deadlines {
                pending: Mutex::new(Vec::new()),
                added: Condvar::new(),
            }
        })
    }

    fn watch(deadlines: &Deadlines) {
        let mut pending = lock(&deadlines.pending);
        loop {
            let now = Instant::now();
            let (mut expired, mut kept) = (Vec::new(), Vec::new());
            for deadline in pending.drain(..) {
                match deadline.run.upgrade() {
                    Some(run) if deadline.at <= now => expired.push((run, deadline.expire)),
                    Some(_) => kept.push(deadline),
                    None => {}
                }
            }
            *pending = kept;
            if !expired.is_empty() {
                drop(pending);
                for (run, expire) in expired {
                    expire(&run);
                }
                pending = lock(&deadlines.pending);
                continue;
            }
            pending = match pending.iter().map(|d| d.at).min() {
                Some(next) => {
                    deadlines
                        .added
                        .wait_timeout(pending, next.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => deadlines
                    .added
                    .wait(pending)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_utils::time::Instant;

    /// A time-to-live says how long rows are good at most, and a file the run read that changes
    /// ends them sooner; `once` keeps them whatever changes.
    #[test]
    fn a_time_to_live_keeps_the_files_a_run_read() {
        let reads = FileReads::default();
        reads.record(Path::new(env!("CARGO_MANIFEST_PATH")), false);
        let rows: SourceRows = Ok(Arc::new(Given::new(
            Value::test_list(vec![]),
            LeftOut::Nothing,
            0,
        )));
        let untraced = Duration::from_secs(2);
        let ttl = RefreshPolicy::Ttl(Duration::from_secs(30));
        let (policy, watched) = Refresh::Said(ttl.clone()).keeping(&rows, &reads, untraced);
        assert_eq!((policy, watched.len()), (ttl, 1));
        let once = Refresh::Said(RefreshPolicy::Once).keeping(&rows, &reads, untraced);
        assert_eq!((once.0, once.1.len()), (RefreshPolicy::Once, 0));
    }

    #[test]
    fn a_run_past_its_deadline_is_stopped_and_an_ended_one_is_not() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let expired = Arc::new(AtomicUsize::new(0));
        let (late, ended) = (Stop::default(), Stop::default());
        for run in [&late, &ended] {
            let expired = Arc::clone(&expired);
            deadlines::stop_after(Duration::from_millis(20), run, move |run| {
                run.stop();
                expired.fetch_add(1, Ordering::Relaxed);
            });
        }
        drop(ended);
        std::thread::sleep(Duration::from_millis(200));
        assert!(late.is_stopped());
        assert_eq!(expired.load(Ordering::Relaxed), 1);
    }

    /// A closure made again on the next keystroke is the same source; one that captured
    /// something else, or is asked of something else, is not.
    #[test]
    fn a_closure_is_the_source_of_its_block_and_captures() {
        let key = |captured: i64, args: &[&str]| {
            let closure = Closure {
                block_id: nu_protocol::BlockId::new(3),
                captures: vec![(nu_protocol::VarId::new(0), Value::test_int(captured))],
            };
            closure_key(&closure, args)
        };
        assert_eq!(key(1, &["."]), key(1, &["."]));
        assert_ne!(key(1, &["."]), key(2, &["."]));
        assert_ne!(key(1, &["."]), key(1, &["etc/"]));
    }

    #[test]
    fn kickoff_dispatches_multiple_cold_sources_without_serial_foreground_waits() {
        let (engine, stack) = (EngineState::new(), Stack::new());
        let cache = table_cache(&engine);
        let req = cache.begin_request(RequestKind::Editor);

        let started = Instant::now();
        let (_, kicked) = host::kickoff(|| {
            for idx in 0..3 {
                let source = format!("cold-{idx}");
                let key = SourceKey {
                    source,
                    params: Vec::new(),
                    cwd: None,
                    env: 0,
                };
                let got = fetch(
                    &engine,
                    &stack,
                    Some(&req),
                    key,
                    Refresh::Said(RefreshPolicy::Once),
                    || {
                        move |_, _| {
                            std::thread::sleep(Duration::from_millis(60));
                            Some(Ok(Arc::new(Given::new(
                                Value::test_int(idx),
                                LeftOut::Nothing,
                                1,
                            ))))
                        }
                    },
                );
                assert!(got.rows.is_none());
                assert_eq!(got.freshness, Freshness::Refreshing);
            }
        });
        assert_eq!(kicked.len(), 3);
        assert!(started.elapsed() < Duration::from_millis(50));

        assert!(req.wait_for_all(&kicked, Duration::from_secs(2)));
        for (idx, key) in kicked.iter().enumerate() {
            let got = fetch(
                &engine,
                &stack,
                Some(&req),
                key.clone(),
                Refresh::Said(RefreshPolicy::Once),
                || move |_, _| unreachable!("already cached"),
            );
            assert_eq!(
                got.rows.unwrap().unwrap().value.as_int().unwrap(),
                idx as i64
            );
        }
    }
}
