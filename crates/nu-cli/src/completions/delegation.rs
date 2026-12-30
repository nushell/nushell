//! Completion delegation: completing part of a line as a command line of its own.
//!
//! Wrapper commands (`sudo`, `env`, `timeout`, ...) are declared in [`super::declared`] and route
//! their command tail here via `Deferred::CommandLine`. A custom completer may also ask for
//! delegation by returning `{delegate: {from: <int>}}`. Both end in [`complete`], which completes
//! `buffer[from..]` the way it would be completed if it were typed on a line by itself, and moves
//! the spans of the answer back onto the original line.

use crate::completions::{
    Context, Origin, SemanticSuggestion,
    completer::CompletionEngine,
    completion_common,
    custom_completions::{
        catch_completion_panic, engine_state_for_completion, panic_to_shell_error, report,
    },
    data, host,
    quote::Quote,
    tables::{self, Refresh},
};
use nu_completion::{FileReads, Stop, script::Dialect};
use nu_engine::eval_block_with_early_return;
use nu_protocol::{
    PipelineData, RefreshPolicy, ShellError, Span, Value,
    debugger::WithoutDebug,
    engine::{Closure, CommandType, StateWorkingSet},
};
use std::{borrow::Cow, sync::Arc};

/// How many delegations may nest.
pub(crate) const MAX_DEPTH: usize = 8;

/// Closures standing in for the local machine while a delegated line is completed.
#[derive(Clone, Default)]
pub(crate) struct Sources {
    pub(crate) paths: Option<Arc<Closure>>,
    pub(crate) commands: Option<Arc<Closure>>,
    pub(crate) inside: Option<Quote>,
}

impl Sources {
    fn or(self, inherited: &Sources) -> Self {
        Self {
            paths: self.paths.or_else(|| inherited.paths.clone()),
            commands: self.commands.or_else(|| inherited.commands.clone()),
            inside: self.inside.or(inherited.inside),
        }
    }
}

/// The state a delegated line is completed under, carried by its [`Context`].
#[derive(Clone)]
pub(crate) struct Delegation {
    pub(crate) depth: usize,
    pub(crate) sources: Sources,
    pub(crate) literal: bool,
    /// Who runs the line. A shell runs the program that has the name of a command of Nushell.
    pub(crate) reader: Dialect,
}

impl Delegation {
    fn step(ctx: &Context, sources: Sources, literal: bool, reader: Dialect) -> Option<Self> {
        let (depth, sources) = (ctx.delegation.as_deref()).map_or((0, sources.clone()), |around| {
            (around.depth, sources.or(&around.sources))
        });
        if depth >= MAX_DEPTH {
            if !literal {
                report(format!(
                    "completion delegates more than {MAX_DEPTH} levels deep; giving up"
                ));
            }
            return None;
        }
        Some(Self {
            depth: depth + 1,
            sources,
            literal,
            reader,
        })
    }

    pub(crate) fn is_remote(&self) -> bool {
        self.sources.paths.is_some() || self.sources.commands.is_some()
    }

    pub(crate) fn directory_entries(&self, ctx: &Context, dir: &str) -> Option<Listed> {
        Some(names_from(ctx, self.sources.paths.as_deref()?, &[dir]))
    }

    pub(crate) fn command_names(&self, ctx: &Context) -> Option<Listed> {
        Some(names_from(ctx, self.sources.commands.as_deref()?, &[]))
    }
}

#[derive(Default)]
pub(crate) struct Listed {
    pub(crate) names: Arc<[String]>,
    pub(crate) origin: Origin,
}

/// What `closure` lists for `args`, run as a source of the session's table cache: off the
/// asking thread, stopped when nothing wants it or it outlasts its time, and kept for
/// [`LISTED_LIFETIME`]. What it lists stands for another machine, so neither the directory nor
/// the environment here says when it changes.
fn names_from(ctx: &Context, closure: &Closure, args: &[&str]) -> Listed {
    let told = tables::closure_told(ctx.working_set, closure, args);
    let refresh = Refresh::Said(RefreshPolicy::Ttl(LISTED_LIFETIME));
    let engine_state = ctx.working_set.permanent_state;
    let fetched = tables::fetch(engine_state, &ctx.stack, &ctx.asking, told, refresh, || {
        listing(ctx, closure, args)
    });
    let origin = if fetched.kept {
        Origin::Cached
    } else {
        Origin::Live
    };
    match fetched
        .rows
        .map(|rows| rows.and_then(|given| names_of(&given.value)))
    {
        Some(Ok(names)) => Listed { names, origin },
        Some(Err(failure)) => {
            ctx.notice.fail(failure);
            Listed::default()
        }
        // Still being listed: the names come with a later answer.
        None => Listed::default(),
    }
}

/// How long what a delegated source listed is offered again without asking it.
const LISTED_LIFETIME: std::time::Duration = std::time::Duration::from_secs(30);

/// The names a delegated source gave: a list of them, or a text of one per line.
fn names_of(value: &Value) -> Result<Arc<[String]>, String> {
    match value {
        Value::List { vals, .. } => Ok(vals
            .iter()
            .filter_map(|name| name.coerce_str().ok().map(Cow::into_owned))
            .filter(|name| !name.is_empty())
            .collect()),
        Value::String { val, .. } => Ok(val.lines().map(str::to_owned).collect()),
        other => {
            let said = format!(
                "a delegated source must return a list of names; got {}",
                other.get_type()
            );
            report(said.clone());
            Err(said)
        }
    }
}

/// The run of `closure` with `args`, which the table cache starts on a worker.
fn listing(
    ctx: &Context,
    closure: &Closure,
    args: &[&str],
) -> impl FnOnce(Stop, FileReads) -> Option<tables::SourceRows> + Send + 'static {
    let working_set = ctx.working_set;
    let block = working_set.get_block(closure.block_id).clone();
    let mut stack = ctx
        .stack
        .captures_to_stack_preserve_out_dest(closure.captures.clone());
    let params = block
        .signature
        .required_positional
        .iter()
        .chain(&block.signature.optional_positional);
    for (param, arg) in params.zip(args) {
        if let Some(var_id) = param.var_id {
            stack.add_var(var_id, Value::string(*arg, ctx.span));
        }
    }
    let is_permanent = closure.block_id.get() < working_set.permanent_state.num_blocks();
    let mut engine = engine_state_for_completion(working_set, is_permanent).into_owned();
    let span = ctx.span;
    move |stop: Stop, _: FileReads| {
        host::stopped_by(&mut engine, &stop);
        let listed = catch_completion_panic(|| {
            eval_block_with_early_return::<WithoutDebug>(
                &engine,
                &mut stack,
                &block,
                PipelineData::empty(),
            )
            .and_then(|data| data::bounded(data.body))
        })
        .unwrap_or_else(|payload| Err(panic_to_shell_error(payload.as_ref(), span)));
        if let Err(err) = &listed
            && !matches!(err, ShellError::Generic(_))
        {
            report(format!("a delegated source failed: {err}"));
        }
        (!stop.is_stopped()).then(|| listed.map(Arc::new).map_err(|err| err.to_string()))
    }
}

/// Complete `ctx.buffer[from..]` as a command line of its own that `reader` runs, under `sources`.
pub(crate) fn complete(
    ctx: &Context,
    from: usize,
    reader: Dialect,
    sources: Sources,
) -> Option<Vec<SemanticSuggestion>> {
    let line = ctx.buffer.get(from..)?;
    let delegation = Delegation::step(ctx, sources, false, reader)?;
    let typed_end = ctx.offset + ctx.buffer.len();
    let untyped = (ctx.span.end > typed_end)
        .then(|| {
            ctx.working_set
                .get_span_contents(Span::new(typed_end, ctx.span.end))
        })
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default();

    let mut found =
        CompletionEngine::delegated(ctx, delegation).complete_program_line(line, untyped, from);
    mark_delegated(&mut found);
    Some(found)
}

fn mark_delegated(found: &mut [SemanticSuggestion]) {
    for item in found {
        item.delegated = true;
        item.detail.source = Some(Cow::Owned(match item.detail.source.take() {
            Some(inner) => format!("delegated: {inner}"),
            None => "delegated".to_owned(),
        }));
    }
}

/// Complete `ctx.buffer[from..]` as a path on another machine, which `sources.paths` lists.
pub(crate) fn complete_path(
    ctx: &Context,
    from: usize,
    sources: Sources,
) -> Option<Vec<SemanticSuggestion>> {
    ctx.buffer.get(from..)?;
    let delegation = Delegation::step(ctx, sources, true, Dialect::Shell)?;
    let word = Span::new(ctx.offset + from, ctx.span.end.max(ctx.offset + from));
    let engine = CompletionEngine::delegated(ctx, delegation);
    let word_ctx = Context {
        request: &engine.asked(ctx.request),
        ..ctx.token(word)
    };
    let mut found = completion_common::paths(&word_ctx, false).suggestions(&word_ctx);
    mark_delegated(&mut found);
    Some(found)
}

/// Whether `word` names a command Nushell defines itself rather than a program.
pub(crate) fn names_builtin(working_set: &StateWorkingSet, word: &str) -> bool {
    working_set
        .find_decl(word.as_bytes())
        .is_some_and(|decl_id| {
            !matches!(
                working_set.get_decl(decl_id).command_type(),
                CommandType::Custom | CommandType::External
            )
        })
}
