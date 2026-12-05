//! Running completion's sources through the session's [`TableCache`]: the providers that
//! externs name, and the pipelines whose data value completions read.
//!
//! What a source gave is fresh, stale or missing. Fresh rows are offered at once. Stale rows are
//! offered at once while a run fetches them again in the background. Missing rows are fetched by
//! a run that the request waits [`FOREGROUND`] for; past that, the run goes on in the background,
//! and whoever answers the request answers it again once the run ends (see
//! [`TableCache::wait_for_runs`]), so its rows stream into the open menu. A run that no request
//! wants any more is cancelled.
//!
//! How long rows stay fresh is the source's [`RefreshPolicy`]: a provider's `@refresh`, or by
//! default as long as the files it reads (`open`, `ls`, `glob`) do not change, or [`UNTRACED_TTL`]
//! when it runs an external command, reads what cannot be traced, or reads more files than are.

use super::{EVALUATION_STACK_SIZE, host};
use nu_completion::{
    FileRead, FileReads, Freshness, Kept, RequestKind, SourceKey, TableCache, Ticket,
};
use nu_protocol::{
    DeclId, Purity, RefreshPolicy, Value,
    ast::{Block, Expr, Traverse},
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::ControlFlow,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// How long a request waits for a source with nothing kept before it is answered without it.
const FOREGROUND: Duration = Duration::from_millis(100);
/// How long a source may run in all, in the background, before it is stopped.
pub(crate) const RUN_LIMIT: Duration = Duration::from_secs(10);
/// How long the rows of a source stay fresh when what it reads cannot be traced: it runs an
/// external command, or a builtin that reads the system rather than files (`ps`, `sys`).
const UNTRACED_TTL: Duration = Duration::from_secs(2);
/// How deep custom commands are looked through for what a source runs.
const BODIES: usize = 4;
/// The builtins whose reads are traced ([`EngineState::record_file_read`]).
const TRACED: [&str; 3] = ["open", "ls", "glob"];
/// Environment variables that change at every prompt without changing what a source gives.
const VOLATILE: [&str; 4] = ["PWD", "OLDPWD", "CMD_DURATION_MS", "LAST_EXIT_CODE"];

/// What a completion source gave: its data, or why it failed.
pub(crate) type SourceRows = Result<Arc<Value>, String>;

/// The rows completion's sources gave in this session (the providers externs name, and the
/// pipelines whose data value completions read), shared by every clone of the engine state.
pub(crate) fn table_cache(engine_state: &EngineState) -> Arc<TableCache<SourceRows>> {
    engine_state.completion.shared()
}

/// What a source gave, if anything yet, and how fresh it is.
pub(crate) struct Fetched {
    pub rows: Option<SourceRows>,
    pub freshness: Freshness,
    /// The rows were kept from an earlier run, not fetched for this request.
    pub kept: bool,
}

/// The rows of `key`: kept ones, or those of a run that `prepare` makes, waited for as
/// [`FOREGROUND`] says (longer for a script that asks; see [`host::budget`]). `prepare` is
/// called only when a run starts. A run is handed the flag that stops it and where to note the
/// files it reads, and gives `None` when stopped. With `completions.cache_size = 0` nothing is
/// kept from one request to the next, whatever `refresh` says.
pub(crate) fn fetch<R>(
    engine_state: &EngineState,
    stack: &Stack,
    key: SourceKey,
    refresh: RefreshPolicy,
    prepare: impl FnOnce() -> R,
) -> Fetched
where
    R: FnOnce(Arc<AtomicBool>, FileReads) -> Option<SourceRows> + Send + 'static,
{
    let cache = &*table_cache(engine_state);
    // A lookup outside any completion request (the status line's previews) is a request of its
    // own, as a script's: the line editor's keystrokes do not cancel its run, and live rows
    // serve it.
    let _request = (!cache.in_request()).then(|| cache.begin_request(RequestKind::Script));
    let keeps = stack.get_config(engine_state).completions.cache_size > 0;
    let refresh = if keeps { refresh } else { RefreshPolicy::Live };
    let fresh = match refresh {
        RefreshPolicy::Live => Freshness::Live,
        _ => Freshness::Fresh,
    };
    // Keeping nothing, only what this request's own run gave counts.
    let kept = |key: &SourceKey| {
        if keeps {
            cache.kept(key)
        } else {
            cache.kept_live(key)
        }
    };
    match kept(&key) {
        Kept::Fresh(rows) => {
            return Fetched {
                rows: Some(rows),
                freshness: fresh,
                kept: true,
            };
        }
        Kept::Stale(rows) => {
            if let Some(ticket) = cache.start(&key) {
                spawn(cache, ticket, refresh, prepare());
            }
            return Fetched {
                rows: Some(rows),
                freshness: Freshness::Refreshing,
                kept: true,
            };
        }
        Kept::Invalidated(stale_rows) => {
            if let Some(ticket) = cache.start(&key) {
                spawn(cache, ticket, refresh, prepare());
            }
            // A watched or traced file changed on disk: wait the foreground budget so fast
            // providers return fresh rows immediately instead of flashing stale data, falling
            // back to the invalidated rows only if the refresh exceeds the budget.
            cache.wait_for(&key, FOREGROUND);
            return match kept(&key) {
                Kept::Fresh(rows) => Fetched {
                    rows: Some(rows),
                    freshness: fresh,
                    kept: false,
                },
                _ => Fetched {
                    rows: Some(stale_rows),
                    freshness: Freshness::Refreshing,
                    kept: true,
                },
            };
        }
        Kept::Missing => {}
    }
    if let Some(ticket) = cache.start(&key) {
        spawn(cache, ticket, refresh, prepare());
    }
    cache.wait_for(&key, host::budget(FOREGROUND));
    match kept(&key) {
        Kept::Fresh(rows) => Fetched {
            rows: Some(rows),
            freshness: fresh,
            kept: false,
        },
        _ => Fetched {
            rows: None,
            freshness: Freshness::Refreshing,
            kept: false,
        },
    }
}

/// A run in flight, which ends with nothing kept if it never reports.
struct Running {
    cache: TableCache<SourceRows>,
    ticket: Option<Ticket>,
}

impl Running {
    fn finish(mut self, fetched: Option<(SourceRows, RefreshPolicy, Option<Vec<FileRead>>)>) {
        if let Some(ticket) = self.ticket.take() {
            self.cache.finish(ticket, fetched, UNTRACED_TTL);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            self.cache.finish(ticket, None, UNTRACED_TTL);
        }
    }
}

/// Run `run` for `ticket` on a thread of its own, stopped after [`RUN_LIMIT`] (see
/// [`deadlines`]), and keep what it gives as `refresh` says. A failure is asked again after
/// [`UNTRACED_TTL`] at the latest.
fn spawn(
    cache: &TableCache<SourceRows>,
    ticket: Ticket,
    refresh: RefreshPolicy,
    run: impl FnOnce(Arc<AtomicBool>, FileReads) -> Option<SourceRows> + Send + 'static,
) {
    let cancel = Arc::clone(&ticket.cancel);
    let (key, expired) = (ticket.key().clone(), cache.clone());
    deadlines::stop_after(RUN_LIMIT, &cancel, move |cancel| {
        expired.abandon(&key, cancel);
    });
    let running = Running {
        cache: cache.clone(),
        ticket: Some(ticket),
    };
    let _ = std::thread::Builder::new()
        .name("completion source".into())
        .stack_size(EVALUATION_STACK_SIZE)
        .spawn(move || {
            let reads = FileReads::default();
            let rows = super::catch_completion_panic(|| run(Arc::clone(&cancel), reads.clone()))
                .ok()
                .flatten();
            if rows.is_none() {
                cancel.store(true, Ordering::Relaxed);
            }
            let refresh = |rows: &SourceRows| match (rows, &refresh) {
                (Err(_), RefreshPolicy::Live) | (Ok(_), _) => refresh.clone(),
                (Err(_), _) => RefreshPolicy::Ttl(UNTRACED_TTL),
            };
            running.finish(
                rows.map(|rows| (refresh(&rows), rows))
                    .map(|(refresh, rows)| (rows, refresh, reads.traced())),
            );
        });
}

/// What a provider's `@refresh` says, its watched paths under `cwd`; without one, as what its
/// body runs says (see [`refresh_of_block`]).
pub(crate) fn provider_refresh(
    working_set: &StateWorkingSet,
    decl_id: DeclId,
    cwd: Option<&Path>,
) -> RefreshPolicy {
    let decl = working_set.get_decl(decl_id);
    match decl.refresh_policy() {
        Some(RefreshPolicy::Watch { paths, ttl }) => RefreshPolicy::Watch {
            paths: paths
                .iter()
                .map(|path| match cwd {
                    Some(cwd) => nu_path::expand_path_with(path, cwd, true),
                    None => path.clone(),
                })
                .collect(),
            ttl: *ttl,
        },
        Some(policy) => policy.clone(),
        None => match decl.block_id() {
            Some(block_id) => refresh_of_block(working_set, working_set.get_block(block_id)),
            None => RefreshPolicy::Ttl(UNTRACED_TTL),
        },
    }
}

/// How long what `block` gives stays fresh when nothing says: until a file it reads changes,
/// when every command it runs computes or reads traced files only; else [`UNTRACED_TTL`].
pub(crate) fn refresh_of_block(working_set: &StateWorkingSet, block: &Block) -> RefreshPolicy {
    match untraced(working_set, block, 0) {
        true => RefreshPolicy::Ttl(UNTRACED_TTL),
        false => RefreshPolicy::Once,
    }
}

/// Whether `block` runs anything whose reads are not traced.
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
                        None => {
                            let purity = working_set.get_decl_signature_shared(call.decl_id).purity;
                            purity > Purity::Const && !TRACED.contains(&decl.name())
                        }
                    }
                }
                _ => false,
            };
            match found {
                true => ControlFlow::Break(Some(())),
                false => ControlFlow::Continue(()),
            }
        })
        .is_some()
}

/// What a source called `name` is known by: its name and, for a custom command, a fingerprint
/// of its definition (its body and the names and shapes of its parameters), so that a changed
/// definition is asked again.
pub(crate) fn source_name(working_set: &StateWorkingSet, decl_id: DeclId, name: &str) -> String {
    let decl = working_set.get_decl(decl_id);
    let Some(block_id) = decl.block_id() else {
        return name.to_owned();
    };
    let mut hasher = DefaultHasher::new();
    let block = working_set.get_block(block_id);
    if let Some(span) = block.span {
        working_set.get_span_contents(span).hash(&mut hasher);
    }
    let signature = working_set.get_decl_signature_shared(decl_id);
    let positionals = (signature.required_positional.iter())
        .chain(&signature.optional_positional)
        .chain(&signature.rest_positional);
    for positional in positionals {
        positional.name.hash(&mut hasher);
        positional.shape.to_string().hash(&mut hasher);
    }
    for flag in &signature.named {
        (&flag.long, flag.short).hash(&mut hasher);
        flag.arg.as_ref().map(ToString::to_string).hash(&mut hasher);
    }
    format!("{name}#{:x}", hasher.finish())
}

/// A signature of the environment sources run in: the configuration and the environment
/// variables, but not those that change at every prompt. The variables are combined in any
/// order, so nothing is sorted or copied.
pub(crate) fn env_signature(engine_state: &EngineState, stack: &Stack) -> u64 {
    let mut hasher = DefaultHasher::new();
    engine_state.config_epoch().hash(&mut hasher);
    let mut vars = 0u64;
    for (name, value) in stack.get_env_vars(engine_state) {
        if VOLATILE.contains(&name.as_str()) {
            continue;
        }
        let mut var = DefaultHasher::new();
        name.hash(&mut var);
        if hash_text(&value, &mut var) {
            vars = vars.wrapping_add(var.finish());
        }
    }
    vars.hash(&mut hasher);
    hasher.finish()
}

/// Hash the text of a variable's value, if it is text or a list of texts (`PATH`); whether it
/// was.
fn hash_text(value: &Value, hasher: &mut DefaultHasher) -> bool {
    match value {
        Value::List { vals, .. } => {
            vals.len().hash(hasher);
            vals.iter().all(|value| hash_text(value, hasher))
        }
        Value::String { val, .. } => {
            val.hash(hasher);
            true
        }
        _ => false,
    }
}

/// The one thread that stops the runs of sources that outlast their time, rather than a
/// thread waiting beside each run.
mod deadlines {
    use nu_utils::time::Instant;
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak, atomic::AtomicBool};
    use std::time::Duration;

    type Expire = Box<dyn FnOnce(&Arc<AtomicBool>) + Send>;

    struct Deadline {
        at: Instant,
        /// The run's stop flag: gone once the run ended, and with it the deadline.
        run: Weak<AtomicBool>,
        expire: Expire,
    }

    struct Deadlines {
        pending: Mutex<Vec<Deadline>>,
        added: Condvar,
    }

    /// Call `expire` with the run's stop flag if the run whose flag is `run` is still going
    /// `after` from now.
    pub(super) fn stop_after(
        after: Duration,
        run: &Arc<AtomicBool>,
        expire: impl FnOnce(&Arc<AtomicBool>) + Send + 'static,
    ) {
        let deadlines = deadlines();
        let deadline = Deadline {
            at: Instant::now() + after,
            run: Arc::downgrade(run),
            expire: Box::new(expire),
        };
        (deadlines.pending.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .push(deadline);
        deadlines.added.notify_one();
    }

    fn deadlines() -> &'static Deadlines {
        static DEADLINES: OnceLock<Deadlines> = OnceLock::new();
        DEADLINES.get_or_init(|| {
            // The thread waits for this initialisation to end before it watches.
            let _ = std::thread::Builder::new()
                .name("completion deadlines".into())
                .spawn(|| watch(deadlines()));
            Deadlines {
                pending: Mutex::new(Vec::new()),
                added: Condvar::new(),
            }
        })
    }

    fn watch(deadlines: &Deadlines) {
        let lock = || {
            deadlines
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let mut pending = lock();
        loop {
            let now = Instant::now();
            let mut expired = Vec::new();
            let mut kept = Vec::new();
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
                pending = lock();
                continue;
            }
            pending = match pending.iter().map(|deadline| deadline.at).min() {
                Some(next) => {
                    let wait = next.saturating_duration_since(now);
                    (deadlines.added.wait_timeout(pending, wait))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => (deadlines.added.wait(pending)).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_past_its_deadline_is_stopped_and_an_ended_one_is_not() {
        use std::sync::atomic::AtomicUsize;
        let expired = Arc::new(AtomicUsize::new(0));
        let (late, ended) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        for run in [&late, &ended] {
            let expired = Arc::clone(&expired);
            deadlines::stop_after(Duration::from_millis(20), run, move |stopped| {
                stopped.store(true, Ordering::Relaxed);
                expired.fetch_add(1, Ordering::Relaxed);
            });
        }
        drop(ended);
        std::thread::sleep(Duration::from_millis(200));
        assert!(late.load(Ordering::Relaxed));
        assert_eq!(expired.load(Ordering::Relaxed), 1);
    }
}
