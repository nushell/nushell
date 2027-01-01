use super::utils::wrap_error_with_input;
use crate::progress_bar::ItemProgress;
use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::{
    PipelineExecutionData, Signals,
    engine::{Closure, RunningJob},
    shell_error::generic::GenericError,
};
use rayon::prelude::*;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

const STREAM_BUFFER_SIZE: usize = 64;
const CTRL_C_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Cache of thread pools keyed by thread count.
///
/// The cache owns one `Arc` for each reusable pool. A pool is idle only while that is
/// its sole strong reference; active calls hold another `Arc`. Streaming producers keep
/// their reference until producer work finishes, so overlapping pipeline stages cannot
/// reuse a pool that is still needed for upstream progress.
///
/// Key `0` means "default size" (`ThreadPoolBuilder::num_threads(0)` → logical CPUs).
/// Distinct `-t` sizes are rare in practice, so the map is not bounded.
///
/// These pools are **dedicated to `par-each`**. We intentionally never use Rayon's
/// process-wide global pool: other commands (`glob` with dc-glob, `ls`, …) also schedule
/// work there, and sharing it with the streaming path can deadlock when pool workers
/// block on channel receives while a producer waits for a free worker.
static THREAD_POOLS: OnceLock<Mutex<HashMap<usize, Arc<rayon::ThreadPool>>>> = OnceLock::new();

fn lock_pool_cache(
    head: Span,
) -> Result<std::sync::MutexGuard<'static, HashMap<usize, Arc<rayon::ThreadPool>>>, ShellError> {
    let pools = THREAD_POOLS.get_or_init(|| Mutex::new(HashMap::new()));
    pools.lock().map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error locking thread pool cache",
            e.to_string(),
            head,
        ))
    })
}

fn build_pool(num_threads: usize, head: Span) -> Result<Arc<rayon::ThreadPool>, ShellError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(num_threads)
        // Match a typical main-thread stack so the default `recursion_limit` (50)
        // of closure calls fits on a worker instead of overflowing it.
        .stack_size(8 * 1024 * 1024)
        .build()
        .map(Arc::new)
        .map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Error creating thread pool",
                e.to_string(),
                head,
            ))
        })
}

/// Get or create a thread pool for this `par-each` invocation.
///
/// - Top-level: reuse a cached pool only when it is idle. Overlapping calls with the
///   same thread count use separate pools so streaming stages cannot starve each other.
/// - **Nested** calls (already running on a Rayon worker): always build a **private,
///   uncached** pool. Sharing the outer pool deadlocks because the streaming path
///   blocks the caller on a channel while holding a worker of that same pool.
///
/// Pool construction for the cache path runs outside the cache lock so concurrent
/// top-level callers are not blocked while OS threads are spawned. A second lookup
/// after build handles races.
fn create_pool(num_threads: usize, head: Span) -> Result<Arc<rayon::ThreadPool>, ShellError> {
    // Nested: never share a pool with the outer `par-each` (or any other Rayon pool).
    if rayon::current_thread_index().is_some() {
        // `num_threads == 0` => Rayon default (logical CPU count), same as a fresh builder.
        return build_pool(num_threads, head);
    }

    {
        let pools = lock_pool_cache(head)?;
        if let Some(pool) = pools.get(&num_threads) {
            // The cache owns one Arc. Any additional strong reference means this pool is
            // still active, possibly as an upstream streaming producer.
            if Arc::strong_count(pool) == 1 {
                return Ok(pool.clone());
            }
        }
    }

    let built = build_pool(num_threads, head)?;

    let mut pools = lock_pool_cache(head)?;
    match pools.get(&num_threads) {
        Some(pool) if Arc::strong_count(pool) == 1 => Ok(pool.clone()),
        // Another active invocation owns the cached pool. Keep this newly built pool
        // private to the current call instead of sharing the active one.
        Some(_) => Ok(built),
        None => {
            pools.insert(num_threads, built.clone());
            Ok(built)
        }
    }
}

#[derive(Clone)]
pub struct ParEach;

impl Command for ParEach {
    fn name(&self) -> &str {
        "par-each"
    }

    fn description(&self) -> &str {
        "Run a closure on each row of the input list in parallel, creating a new list with the results."
    }

    fn extra_description(&self) -> &str {
        " Uses a dedicated thread pool (idle top-level pools are reused; nested or overlapping calls use separate pools).

With `--progress`, a bar in the terminal shows how many items are done. For a list or a range, it
also shows the total and the time left. A stream, such as the output of `ls`, has no known length,
so `collect` it first for that.

What the closure prints goes above the bar. An external command that writes to the terminal itself
draws over it, so pipe or redirect its output, for example into `ignore`."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("par-each")
            .input_output_types(vec![
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Any)),
                ),
                (Type::table(), Type::List(Box::new(Type::Any))),
                (Type::Any, Type::Any),
            ])
            .named(
                "threads",
                SyntaxShape::Int,
                "The number of threads to use.",
                Some('t'),
            )
            .switch(
                "keep-order",
                "Keep sequence of output same as the order of input.",
                Some('k'),
            )
            .switch("progress", "Enable progress bar.", Some('p'))
            .required(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "The closure to run.",
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "[1 2 3] | par-each {|e| $e * 2 }",
                description: "Multiplies each number. Note that the list will become arbitrarily disordered.",
                result: None,
            },
            Example {
                example: "[1 2 3] | par-each --keep-order {|e| $e * 2 }",
                description: "Multiplies each number, keeping an original order.",
                result: Some(Value::test_list(vec![
                    Value::test_int(2),
                    Value::test_int(4),
                    Value::test_int(6),
                ])),
            },
            Example {
                example: "ls *.png | collect | par-each --progress {|f| ^optipng $f.name | complete }",
                description: "Show how far a slow loop is.",
                result: None,
            },
            Example {
                example: "1..3 | enumerate | par-each {|p| update item ($p.item * 2)} | sort-by item | get item",
                description: "Enumerate and sort-by can be used to reconstruct the original order.",
                result: Some(Value::test_list(vec![
                    Value::test_int(2),
                    Value::test_int(4),
                    Value::test_int(6),
                ])),
            },
            Example {
                example: "[foo bar baz] | par-each {|e| $e + '!' } | sort",
                description: "Output can still be sorted afterward.",
                result: Some(Value::test_list(vec![
                    Value::test_string("bar!"),
                    Value::test_string("baz!"),
                    Value::test_string("foo!"),
                ])),
            },
            Example {
                example: r#"[1 2 3] | enumerate | par-each { |e| if $e.item == 2 { $"found 2 at ($e.index)!"} }"#,
                description: "Iterate over each element, producing a list showing indexes of any 2s.",
                result: Some(Value::test_list(vec![Value::test_string("found 2 at 1!")])),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine_state, stack, call, input)
            .map(|p| p.body)
    }

    fn run_with_exit_status(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        let head = call.head;
        let closure: Closure = call.req(engine_state, stack, 0)?;
        let threads: Option<usize> = call.get_flag(engine_state, stack, "threads")?;
        let max_threads = threads.unwrap_or(0);
        let keep_order = call.has_flag(engine_state, stack, "keep-order")?;
        let signals = engine_state.signals().clone();

        if matches!(&input, PipelineData::Value(Value::Custom { val, .. }, _) if val.type_name() == "matrix")
        {
            return Err(ShellError::Generic(
                nu_protocol::shell_error::generic::GenericError::new(
                    "Unsupported type",
                    "Use `matrix map` for element-wise operations.",
                    call.head,
                ),
            ));
        }

        // Construct the evaluator once here, so a stale closure reports a single
        // error like `each` does instead of one error value per item. Empty input
        // never constructs an evaluator, so it stays a no-op like in `each`.
        // Every worker clones this evaluator instead of building its own.
        if matches!(input, PipelineData::Empty) {
            return Ok(PipelineExecutionData::empty());
        }
        let mut closure_eval = ClosureEval::try_new(engine_state, stack, closure, head)?;

        // A stream doesn't know how many items a range has.
        let progress = call
            .has_flag(engine_state, stack, "progress")?
            .then(|| Arc::new(ItemProgress::new(engine_state, &input)));
        let mut input = input.into_stream_or_original(engine_state);
        let mut metadata = input.take_metadata();
        // The closure can replace the input with unrelated values.
        if let Some(metadata) = &mut metadata {
            metadata.clear_search_highlight();
            metadata.clear_escape_filenames();
        }

        // A helper function sorts the output if needed
        let apply_order = |mut vec: Vec<(usize, Value)>| {
            if keep_order {
                // Runs under Rayon (dedicated pool via install).
                // There are no identical indexes, so unstable sorting can be used.
                vec.par_sort_unstable_by_key(|(index, _)| *index);
            }

            vec.into_iter().map(|(_, val)| val)
        };

        match input {
            PipelineData::Empty => Ok(PipelineData::empty()),
            PipelineData::Value(value, ..) => {
                let span = value.span();
                match value {
                    Value::List { vals, .. } => {
                        let pool = create_pool(max_threads, head)?;
                        if keep_order {
                            Ok(pool.install(|| {
                                let par_iter = vals.into_owned().into_par_iter().enumerate();
                                let mapped = parallel_closure_map(closure_eval, par_iter, progress);
                                apply_order(mapped.collect())
                                    .into_pipeline_data(span, signals.clone())
                            }))
                        } else {
                            let par_iter = vals.into_owned().into_par_iter();
                            let running = engine_state.routed_running_job();
                            Ok(stream_parallel_values(
                                closure_eval,
                                pool,
                                running,
                                span,
                                signals.clone(),
                                par_iter,
                                progress,
                            ))
                        }
                    }
                    Value::Range { val, .. } => {
                        let pool = create_pool(max_threads, head)?;
                        if keep_order {
                            Ok(pool.install(|| {
                                let par_iter = val
                                    .into_range_iter(span, signals.clone())
                                    .enumerate()
                                    .par_bridge();
                                let mapped = parallel_closure_map(closure_eval, par_iter, progress);
                                apply_order(mapped.collect())
                                    .into_pipeline_data(span, signals.clone())
                            }))
                        } else {
                            let par_iter = val.into_range_iter(span, signals.clone()).par_bridge();
                            let running = engine_state.routed_running_job();
                            Ok(stream_parallel_values(
                                closure_eval,
                                pool,
                                running,
                                span,
                                signals.clone(),
                                par_iter,
                                progress,
                            ))
                        }
                    }
                    // This match allows non-iterables to be accepted,
                    // which is currently considered undesirable (Nov 2022).
                    value => {
                        let mut output = closure_eval.run_with_value_and_exit_status(value)?;
                        output.body = output
                            .body
                            .filter(|v| !v.is_nothing(), engine_state.signals())?
                            .set_metadata(metadata);
                        return Ok(output);
                    }
                }
            }
            PipelineData::ListStream(stream, ..) => {
                let pool = create_pool(max_threads, head)?;
                if keep_order {
                    Ok(pool.install(|| {
                        let par_iter = stream.into_iter().enumerate().par_bridge();
                        let mapped = parallel_closure_map(closure_eval, par_iter, progress);
                        apply_order(mapped.collect()).into_pipeline_data(head, signals.clone())
                    }))
                } else {
                    let par_iter = stream.into_iter().par_bridge();
                    let running = engine_state.routed_running_job();
                    Ok(stream_parallel_values(
                        closure_eval,
                        pool,
                        running,
                        head,
                        signals.clone(),
                        par_iter,
                        progress,
                    ))
                }
            }
            PipelineData::ByteStream(stream, ..) => {
                if let Some(chunks) = stream.chunks() {
                    let pool = create_pool(max_threads, head)?;
                    if keep_order {
                        Ok(pool.install(|| {
                            let par_iter = chunks
                                .enumerate()
                                .map(move |(idx, val)| {
                                    (idx, val.unwrap_or_else(|err| Value::error(err, head)))
                                })
                                .par_bridge();
                            let mapped = parallel_closure_map(closure_eval, par_iter, progress);
                            apply_order(mapped.collect()).into_pipeline_data(head, signals.clone())
                        }))
                    } else {
                        let par_iter = chunks
                            .map(move |val| val.unwrap_or_else(|err| Value::error(err, head)))
                            .par_bridge();
                        let running = engine_state.routed_running_job();
                        Ok(stream_parallel_values(
                            closure_eval,
                            pool,
                            running,
                            head,
                            signals.clone(),
                            par_iter,
                            progress,
                        ))
                    }
                } else {
                    Ok(PipelineData::empty())
                }
            }
        }
        .and_then(|x| x.filter(|v| !v.is_nothing(), engine_state.signals()))
        .map(|data| data.set_metadata(metadata).into())
    }
}

fn stream_parallel_values(
    closure_eval: ClosureEval,
    pool: Arc<rayon::ThreadPool>,
    running: Option<RunningJob>,
    span: Span,
    signals: Signals,
    input: impl ParallelIterator<Item = Value> + 'static,
    progress: Option<Arc<ItemProgress>>,
) -> PipelineData {
    let (tx, rx) = mpsc::sync_channel(STREAM_BUFFER_SIZE);
    // Each worker clones the evaluator, whose stack already carries the
    // `recursion_count + 1` from `captures_to_stack`, so closure calls in
    // workers count toward `recursion_limit` exactly once, like the
    // `--keep-order` path.
    let worker_signals = signals.clone();

    // Keep an Arc for the lifetime of the spawned producer. For cached pools this keeps
    // `strong_count > 1`, marking the pool active until all producer work has finished.
    let pool_keepalive = pool.clone();
    let worker_progress = progress.clone();
    pool.spawn(move || {
        let map_signals = worker_signals.clone();
        let send_signals = worker_signals.clone();
        let stop = AtomicBool::new(false);

        let _ = input
            .map_init(
                move || closure_eval.clone(),
                move |closure_eval, value| {
                    if map_signals.interrupted() || stop.load(Ordering::Relaxed) {
                        return Err(());
                    }

                    let value = run_closure_on_value(closure_eval, value, &stop);
                    if let Some(progress) = &worker_progress {
                        progress.item_done();
                    }

                    if map_signals.interrupted() {
                        Err(())
                    } else {
                        Ok(value)
                    }
                },
            )
            .try_for_each(move |value| match value {
                Ok(value) => {
                    if send_signals.interrupted() {
                        Err(())
                    } else {
                        tx.send(value).map_err(|_| ())
                    }
                }
                Err(()) => Err(()),
            });

        drop(pool_keepalive);
        drop(running);
    });

    ReceiverIter::new(rx, signals, progress).into_pipeline_data(span, Signals::empty())
}

// Polls channel reads so Ctrl+C can stop blocked receives promptly.
struct ReceiverIter {
    receiver: mpsc::Receiver<Value>,
    signals: Signals,
    progress: Option<Arc<ItemProgress>>,
}

impl ReceiverIter {
    fn new(
        receiver: mpsc::Receiver<Value>,
        signals: Signals,
        progress: Option<Arc<ItemProgress>>,
    ) -> Self {
        Self {
            receiver,
            signals,
            progress,
        }
    }
}

impl Drop for ReceiverIter {
    fn drop(&mut self) {
        // The workers may keep their share of it a little longer.
        if let Some(progress) = &self.progress {
            progress.finish();
        }
    }
}

impl Iterator for ReceiverIter {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.signals.interrupted() {
                return None;
            }

            match self.receiver.recv_timeout(CTRL_C_CHECK_INTERVAL) {
                Ok(value) => return Some(value),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

/// Run the closure on one item. Sets `stop` if Ctrl+C ended an external in it: at the prompt only
/// the externals get that signal, so without this the workers would go on to the next items.
fn run_closure_on_value(closure_eval: &mut ClosureEval, value: Value, stop: &AtomicBool) -> Value {
    let span = value.span();
    let is_error = value.is_error();

    closure_eval
        .run_with_value(value)
        .and_then(|data| data.into_value(span))
        .inspect_err(|err| {
            if err.is_ctrl_c() {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .unwrap_or_else(|err| Value::error(wrap_error_with_input(err, is_error, span), span))
}

fn parallel_closure_map(
    closure_eval: ClosureEval,
    input: impl ParallelIterator<Item = (usize, Value)>,
    progress: Option<Arc<ItemProgress>>,
) -> impl ParallelIterator<Item = (usize, Value)> {
    let stop = AtomicBool::new(false);
    input
        .map_init(
            move || closure_eval.clone(),
            move |closure_eval, (index, value)| {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                let value = run_closure_on_value(closure_eval, value, &stop);
                if let Some(progress) = &progress {
                    progress.item_done();
                }
                Some((index, value))
            },
        )
        .while_some()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ParEach)
    }
}
