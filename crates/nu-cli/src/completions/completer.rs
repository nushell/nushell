use super::{
    custom_completions::{DeclaredInputs, UserCompletion, completer_input},
    on_demand::{Loaded, Loader, OnDemand, Wait},
    quote::unquote,
    taking,
};
use crate::{
    completions::{
        ArgValueCompletion, CommandScope, CompletionOptions, HelpAt, Kinds, SemanticSuggestion,
        Slot, Source, System, ask, ask_as,
        base::to_reedline_span,
        cache::{CacheEnv, CacheView, CompletionCache},
        command_completions::{self, executable_files, run_name},
        condition, declared,
        delegation::{self, Delegation},
        tables::{FOREGROUND, RUN_LIMIT, TableRequest, table_cache},
        trace::{Role, Trace},
        usage::{HistoryReader, UsageIndex},
    },
    signature_help::SignatureLabel,
    syntax_highlight::{LineParseCache, NuHighlighter},
};
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use nu_completion::{RequestKind, script::Dialect};
use nu_parser::{
    cursor::{self as syntax, CursorSite, Frame, SpecPart, Wants},
    flow::{self as piped, Flow, Nest},
    parse, parse_shorter_head_reading,
};
use nu_protocol::{
    BlockId, BuiltinCompletion, CommandNames, CommandWideCompleter, Completion, Config, DeclId,
    Record, Signature, Span, SuggestionKind, SyntaxShape, Type, Value, VarId,
    ast::{
        Argument, Block, Call, Comparison, Expr, Expression, ExternalArgument, FlagRef,
        FullCellPath, Operator, PathMember, Pipeline, Traverse,
    },
    engine::{ArgType, Closure, CommandType, EngineState, RunningJob, Stack, StateWorkingSet},
};
use reedline::{
    Completer as ReedlineCompleter, CompletionOrigin, CompletionResult, CompletionStatus,
    Suggestions, TerminalTakenSignal, Wake,
};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    ops::{ControlFlow, Range},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const STREAMED: usize = 4;
const STREAM_SLICE: Duration = Duration::from_millis(50);
const MAX_ALIAS_DEPTH: usize = 16;

/// Suggestions (each carrying its [`Detail`] via [`Suggestion::data`]) and any source notice.
pub(crate) struct Answer {
    pub(crate) items: Suggestions,
    pub(crate) message: Option<String>,
}

/// The block to complete in: `block`, or a group its text leaves open at the cursor when `block`
/// lost the group ([`syntax::reread_open_groups`]). `typed` is the text up to the cursor, which
/// starts at `offset`.
fn read_at_cursor(
    ws: &mut StateWorkingSet,
    block: Arc<Block>,
    offset: usize,
    typed: &str,
) -> Arc<Block> {
    let text = Span::new(offset, offset + typed.len());
    match syntax::reread_open_groups(ws, &block, text, text.end) {
        Some(group) => Arc::new(group),
        None => block,
    }
}

fn span_str<'a>(ws: &'a StateWorkingSet, span: Span) -> Cow<'a, str> {
    String::from_utf8_lossy(ws.get_span_contents(span))
}

/// Whether the token starts a flag; in-progress flags parse as positionals.
pub(crate) fn is_flag_text(token: impl AsRef<[u8]>) -> bool {
    token.as_ref().starts_with(b"-")
}

/// Whether `decl_id` names an `@interactive` command, or an alias of one.
pub(crate) fn decl_is_interactive(working_set: &StateWorkingSet, decl_id: DeclId) -> bool {
    let command = working_set.get_decl(decl_id);
    std::iter::successors(Some(command), |command| {
        command.as_alias()?.command.as_deref()
    })
    .flat_map(|command| command.attributes())
    .any(|(name, value)| name == "interactive" && value.as_bool().unwrap_or(false))
}

/// Whether `block_id` ends with a call of an `@interactive` command.
pub(crate) fn block_is_interactive(working_set: &StateWorkingSet, block_id: BlockId) -> bool {
    let last = working_set.get_block(block_id).pipelines.last();
    matches!(
        last.and_then(|p| p.elements.last()).map(|el| &el.expr.expr),
        Some(Expr::Call(c)) if decl_is_interactive(working_set, c.decl_id)
    )
}

/// Whether the configured external completer closure ends with an `@interactive` command call.
/// A closure cannot carry the attribute itself, so it is seen through to the command whose
/// result it gives, as a named completer carries the attribute.
pub(crate) fn closure_is_interactive(working_set: &StateWorkingSet, closure: &Closure) -> bool {
    block_is_interactive(working_set, closure.block_id)
}

/// What a completer takes the terminal from the line editor with: an `@interactive` completer,
/// and a menu source that runs one.
#[derive(Clone, Default)]
pub(crate) struct TerminalTaken {
    signal: Option<TerminalTakenSignal>,
    /// Whether the terminal reports keys as the kitty protocol does, as the prompt asks it to
    /// and a picker does not.
    kitty_active: Arc<AtomicBool>,
    #[cfg(test)]
    marks: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

impl TerminalTaken {
    pub(crate) fn new(signal: TerminalTakenSignal) -> Self {
        Self {
            signal: Some(signal),
            ..Self::default()
        }
    }

    /// One that counts its marks, for tests.
    #[cfg(test)]
    pub(crate) fn counted() -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
        let marks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let taken = Self {
            marks: Some(Arc::clone(&marks)),
            ..Self::default()
        };
        (taken, marks)
    }

    /// Take the terminal until the guard is dropped, with its keys as they are without the kitty
    /// protocol. The line editor then asks where the prompt is at its next paint.
    pub(crate) fn take(&self) -> KittyScope<'_> {
        if let Some(signal) = &self.signal {
            signal.took_terminal();
        }
        #[cfg(test)]
        if let Some(marks) = &self.marks {
            marks.fetch_add(1, Ordering::Relaxed);
        }
        self.kitty_scope(false)
    }

    /// Turn the kitty protocol on or off until the guard is dropped.
    pub(crate) fn kitty_scope(&self, enable: bool) -> KittyScope<'_> {
        let previous = self.kitty_active.load(Ordering::Relaxed);
        self.set_kitty(enable);
        KittyScope {
            terminal: self,
            previous,
        }
    }

    fn set_kitty(&self, enable: bool) {
        if self.kitty_active.load(Ordering::Relaxed) == enable {
            return;
        }
        let result = if enable {
            crossterm::execute!(
                std::io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )
        } else {
            crossterm::execute!(std::io::stdout(), PopKeyboardEnhancementFlags)
        };
        if result.is_ok() {
            self.kitty_active.store(enable, Ordering::Relaxed);
        }
    }
}

/// Leaves the kitty protocol as it was when dropped.
#[must_use]
pub(crate) struct KittyScope<'a> {
    terminal: &'a TerminalTaken,
    previous: bool,
}

impl Drop for KittyScope<'_> {
    fn drop(&mut self) {
        self.terminal.set_kitty(self.previous);
    }
}

fn unwrap_collect(mut expr: &Expression) -> &Expression {
    while let Expr::Collect(_, inner) = &expr.expr {
        expr = inner;
    }
    expr
}

fn same_element(a: &Expression, b: &Expression) -> bool {
    std::ptr::eq(a, b) || std::ptr::eq(unwrap_collect(a), b)
}

/// Drop candidates already given earlier on `call` (`select name type ⌶`, `ls -a -⌶`).
fn leave_out_what_is_written(
    found: &mut Vec<SemanticSuggestion>,
    site: &CompletionSite,
    call: &Call,
    sig: &Signature,
    ws: &StateWorkingSet,
    offset: usize,
) {
    if sig.complete.is_some() || site.span.end < call.span().end {
        return;
    }
    let before = |span: Span| span.end <= site.span.start;
    match &site.kind {
        SiteKind::Call {
            slot: Slot::Positional(index),
            ..
        } if *index >= sig.required_positional.len() + sig.optional_positional.len() => {
            let given: Vec<_> = call
                .arguments
                .iter()
                .filter(|a| {
                    matches!(a, Argument::Positional(_) | Argument::Unknown(_)) && before(a.span())
                })
                .map(|a| unquote(&span_str(ws, a.span())).into_owned())
                .collect();
            let token = to_reedline_span(site.span, offset);
            // Both as they are written: an offer is spelled for the parser, quoted as need be.
            found.retain(|i| {
                i.suggestion.span != token
                    || !given
                        .iter()
                        .any(|word| *word == unquote(&i.suggestion.value))
            });
        }
        SiteKind::Call {
            slot: Slot::FlagName,
            ..
        } if !sig.allows_unknown_args => {
            let given: Vec<_> = call
                .arguments
                .iter()
                .filter_map(|a| match a {
                    Argument::Named(n) if before(a.span()) => {
                        syntax::find_flag(sig, FlagRef::from_named(&n.0, n.1.as_ref()))
                    }
                    _ => None,
                })
                .collect();
            found.retain(|item| {
                let val = item.suggestion.value.trim_start_matches('-');
                !given
                    .iter()
                    .any(|f| f.long == val || f.short.is_some_and(|s| val == s.to_string()))
            });
        }
        _ => {}
    }
}

fn nested_block(expr: &Expression) -> Option<BlockId> {
    match expr.expr {
        Expr::RowCondition(id) | Expr::Subexpression(id) | Expr::Block(id) | Expr::Closure(id) => {
            Some(id)
        }
        _ => None,
    }
}

fn descent_expression<'a>(
    element: &'a Expression,
    ws: &'a StateWorkingSet,
    pos: usize,
) -> Option<&'a Expression> {
    element.find_map(ws, &|expr: &'a Expression| {
        if !expr.span.touches(pos) {
            ControlFlow::Break(None)
        } else if nested_block(expr).is_some() {
            ControlFlow::Break(Some(expr))
        } else {
            ControlFlow::Continue(())
        }
    })
}

fn after_pipe<'a>(
    block: &'a Block,
    ws: &StateWorkingSet,
    cursor: usize,
    flow: &Flow<'a>,
) -> Option<Type> {
    let pipeline = block.pipelines.last()?;
    let end = pipeline.elements.last()?.expr.span.end;
    (ws.get_span_contents(Span::new(end, cursor.max(end)))
        .trim_ascii()
        == b"|")
        .then(|| flow.flowing_into(&block.pipelines, pipeline.elements.len()))
        .flatten()
}

/// How the words of a call go on to name a command.
enum GoesOn {
    /// As the first words of these commands. A head that has subcommands takes one of them, and
    /// nothing else until it is named.
    Subcommands(Vec<SemanticSuggestion>),
    /// As a slip of the names of these commands: the head names nothing, and is the first word
    /// of nothing. They are offered beside what the head would take as a program.
    Corrections(Vec<SemanticSuggestion>),
}

impl GoesOn {
    /// Whether these are all the call takes at the cursor.
    fn is_all_that_is_taken(&self) -> bool {
        matches!(self, Self::Subcommands(subcommands) if !subcommands.is_empty())
    }

    fn offers(&self) -> &[SemanticSuggestion] {
        match self {
            Self::Subcommands(offers) | Self::Corrections(offers) => offers,
        }
    }

    fn into_offers(self) -> Vec<SemanticSuggestion> {
        match self {
            Self::Subcommands(offers) | Self::Corrections(offers) => offers,
        }
    }
}

/// Tag values in `found` matching a subcommand of `parent` as commands and append non-duplicates.
fn link_subcommands(
    found: &mut Vec<SemanticSuggestion>,
    mut subcommands: Vec<SemanticSuggestion>,
    parent: &str,
    ctx: &Context,
) {
    let ws = ctx.working_set;
    let mut linked = HashSet::new();
    for item in found.iter_mut() {
        if matches!(item.detail.kind, None | Some(SuggestionKind::Value(_))) {
            let name = format!("{parent} {}", item.suggestion.value);
            if let Some(id) = ws.find_decl(name.as_bytes()) {
                item.detail.kind = Some(SuggestionKind::Command(
                    ws.get_decl(id).command_type(),
                    Some(id),
                ));
                linked.insert(name);
            }
        }
    }
    subcommands.retain(|sub| !linked.contains(&sub.suggestion.value));
    merge_new(found, subcommands, ctx);
}

fn attach_help_at(found: &mut [SemanticSuggestion], at: Arc<HelpAt>, skip_any_cmd: bool) {
    for item in found {
        if !matches!(item.detail.kind, Some(SuggestionKind::Command(_, d)) if skip_any_cmd || d.is_some())
        {
            item.detail.help_at.get_or_insert_with(|| Arc::clone(&at));
        }
    }
}

/// A call and the pipeline element it lives in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CallSite<'a> {
    pub call: &'a Call,
    pub element: &'a Expression,
}

fn call_site<'a>(frames: &[Frame<'a>], call: &'a Call) -> Option<CallSite<'a>> {
    let mut elements = frames.iter().rev().map(|f| unwrap_collect(f.element));
    let first = elements.clone().next()?;
    let element = elements
        .find(|el| matches!(&el.expr, Expr::Call(c) if std::ptr::eq(c.as_ref(), call)))
        .unwrap_or(first);
    Some(CallSite { call, element })
}

fn external_of<'a>(
    frames: &[Frame<'a>],
    head: &Expression,
) -> Option<(&'a Expression, &'a [ExternalArgument])> {
    frames
        .iter()
        .rev()
        .find_map(|frame| match &unwrap_collect(frame.element).expr {
            Expr::ExternalCall(h, args) if std::ptr::eq(h.as_ref(), head) => {
                Some((unwrap_collect(frame.element), &args[..]))
            }
            _ => None,
        })
}

fn argument_slot(call: &Call, at: usize) -> usize {
    call.arguments
        .iter()
        .position(|a| a.span().touches(at))
        .unwrap_or_else(|| {
            call.arguments
                .iter()
                .take_while(|a| a.span().end <= at)
                .count()
        })
}

fn command_node<'a>(frames: &[Frame<'a>], at: usize) -> Option<&'a Expression> {
    let el = unwrap_collect(frames.last()?.element);
    let on_head = match &el.expr {
        Expr::Call(call) => at <= call.head.end,
        Expr::ExternalCall(head, _) => at <= head.span.end,
        _ => true,
    };
    (on_head && el.span.touches(at)).then_some(el)
}

fn argument_at<'a>(frames: &[Frame<'a>], at: usize) -> Option<(SiteKind<'a>, Span)> {
    let element = unwrap_collect(frames.last()?.element);
    let Expr::Call(call) = &element.expr else {
        return None;
    };
    let (argument, arg) = call
        .arguments
        .iter()
        .enumerate()
        .find(|(_, a)| a.span().touches(at))?;
    let (slot, span) = match arg {
        Argument::Named((name, short, Some(val))) if val.span.touches(at) => {
            let flag = FlagRef::from_named(name, short.as_ref());
            (Slot::FlagValue(flag), val.span)
        }
        Argument::Positional(_) | Argument::Unknown(_) => (
            Slot::Positional(call.positionals_before(argument)),
            arg.span(),
        ),
        Argument::Named(_) | Argument::Spread(_) => return None,
    };
    let site = CallSite { call, element };
    Some((
        SiteKind::Call {
            site,
            slot,
            argument,
        },
        span,
    ))
}

/// The side of a comparison that is written, whose values are offered for the other side: a
/// column of the rows of a variable.
#[derive(Debug, Clone)]
pub(crate) struct Operand {
    /// The variable, which a parse that went wrong knows only by its name.
    pub head: OperandHead,
    /// The path to the column in its rows.
    pub members: Vec<PathMember>,
    pub comparison: Comparison,
    /// The words that the command whose rows they are says the column holds.
    pub words: Vec<String>,
}

impl Operand {
    /// The operand `lhs` is, where `op` compares it and it is a variable or a path into one.
    fn of(ws: &StateWorkingSet, lhs: &Expression, op: Operator) -> Option<Self> {
        let Operator::Comparison(comparison) = op else {
            return None;
        };
        let named = |span: Span| {
            let s = std::str::from_utf8(ws.get_span_contents(span).strip_prefix(b"$")?).ok()?;
            (!s.is_empty()).then(|| OperandHead::Named(s.to_owned()))
        };
        let (head, members) = match &lhs.expr {
            Expr::FullCellPath(p) => match p.head.expr {
                Expr::Var(id) => (OperandHead::Var(id), p.tail.clone()),
                Expr::Garbage => (named(p.head.span)?, p.tail.clone()),
                _ => return None,
            },
            Expr::Var(id) => (OperandHead::Var(*id), Vec::new()),
            Expr::Garbage => (named(lhs.span)?, Vec::new()),
            _ => return None,
        };
        Some(Self {
            head,
            members,
            comparison,
            words: Vec::new(),
        })
    }
}

fn level_cursor(element: &Expression, at: usize) -> ResolvedCursor<'_> {
    match &element.expr {
        Expr::Call(call) => {
            match call
                .arguments
                .iter()
                .enumerate()
                .find(|(_, a)| a.span().touches(at))
            {
                Some((_, Argument::Named((l, s, _)))) => {
                    ResolvedCursor::Call(Slot::FlagValue(FlagRef::from_named(l, s.as_ref()).name()))
                }
                Some((argument, _)) => {
                    ResolvedCursor::Call(Slot::Positional(call.positionals_before(argument)))
                }
                None => ResolvedCursor::File,
            }
        }
        Expr::ExternalCall(_, args) => ResolvedCursor::ExternalArg {
            index: args
                .iter()
                .position(|a| a.expr().span.touches(at))
                .unwrap_or(args.len()),
        },
        _ => ResolvedCursor::File,
    }
}

/// Nearest `let` and `const` statements preceding `frames`, outermost first.
fn prelude_of(frames: &[Frame], ws: &StateWorkingSet) -> Vec<Span> {
    let mut stmts: Vec<Span> = frames
        .iter()
        .flat_map(|f| f.block.pipelines.iter().take(f.pipeline))
        .filter_map(|p| match p.elements.as_slice() {
            [only]
                if only.redirection.is_none()
                    && matches!(&only.expr.expr, Expr::Call(c) if piped::is_binding(ws, c)) =>
            {
                Some(only.expr.span)
            }
            _ => None,
        })
        .collect();
    stmts.split_off(stmts.len().saturating_sub(16))
}

fn enclosing_argument(site: &CompletionSite) -> Option<Arc<HelpAt>> {
    site.contexts.iter().rev().find_map(|level| {
        let Expr::Call(call) = &level.element?.expr else {
            return None;
        };
        let (argument, _) = call.arguments.iter().enumerate().find(|(_, arg)| {
            matches!(arg, Argument::Positional(e)
                if matches!(e.expr, Expr::RowCondition(_) | Expr::Closure(_))
                    && e.span.touches(site.cursor))
        })?;
        Some(Arc::new(HelpAt {
            command: call.decl_id,
            slot: Slot::Positional(call.positionals_before(argument)),
        }))
    })
}

fn rest_has_begun(call: &Call, sig: &Signature, cursor: usize) -> bool {
    let named = sig.required_positional.len() + sig.optional_positional.len();
    call.arguments
        .iter()
        .filter(|a| !matches!(a, Argument::Named(..)) && a.span().end < cursor)
        .count()
        > named
}

fn with_trailing_words<'a>(
    atoms: &mut Vec<nu_completion::Atom<'a>>,
    hole: usize,
    site: &CompletionSite,
    context: &Context<'a>,
) {
    if hole + 1 == atoms.len() {
        let from = site.cursor.saturating_sub(context.offset);
        atoms.extend(syntax::trailing_atoms(context.after, from));
    }
}

/// Text typed up to the cursor and any trailing context on the current line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CompletionQuery {
    typed: Arc<str>,
    after: Arc<str>,
    at_end: bool,
    placeholder: Option<usize>,
}

impl CompletionQuery {
    /// What is asked at `cursor` of the line of a prompt, where a `<word>` the cursor is in
    /// stands for a value that is still to be given.
    fn new(line: &str, cursor: usize) -> Self {
        let cursor = line.floor_char_boundary(cursor.min(line.len()));
        Self::replacing(line, cursor, syntax::placeholder_at(line, cursor))
    }

    /// What is asked at `cursor` of a file, where a `<word>` is what it says.
    fn in_file(contents: &str, cursor: usize) -> Self {
        let cursor = contents.floor_char_boundary(cursor.min(contents.len()));
        Self::replacing(contents, cursor, None)
    }

    /// What is asked at `cursor` of `text`, which is in `placeholder` where it is in one.
    fn replacing(text: &str, cursor: usize, placeholder: Option<Range<usize>>) -> Self {
        let (cut, end) = placeholder
            .as_ref()
            .map_or((cursor, cursor), |found| (found.start, found.end));
        Self {
            typed: Arc::from(&text[..cut]),
            // The rest of the line without its end, `\r\n` as well as `\n`: a line's end is no
            // space that follows a value.
            after: Arc::from(text[end..].lines().next().unwrap_or_default()),
            at_end: placeholder.is_none() && cursor == text.len(),
            placeholder: placeholder.map(|found| found.end),
        }
    }

    fn typed(&self) -> &str {
        &self.typed
    }
    fn cursor(&self) -> usize {
        self.typed.len()
    }

    fn fit_what_follows(&self, found: &mut Vec<SemanticSuggestion>) {
        if self.after.starts_with(std::path::is_separator) {
            let cursor = self.cursor();
            found.retain(|i| {
                i.suggestion.span.end != cursor || i.detail.kind != Some(SuggestionKind::File)
            });
        }
    }

    fn widen(&self, found: &mut [SemanticSuggestion]) {
        let cursor = self.cursor();
        let in_a_word = taking::in_a_word(&self.typed);
        for item in found {
            if item.suggestion.span.end != cursor {
                continue;
            }
            let start = item.suggestion.span.start;
            let replaced = self.typed.get(start..cursor);
            if let Some(end) = self.placeholder {
                item.suggestion.span.end = end;
                // What is finished goes on to the next placeholder, if there is one.
                if std::mem::take(&mut item.suggestion.append_whitespace)
                    && let Some(next) = taking::next_placeholder(&self.after)
                {
                    item.suggestion.span.end += next.cursor;
                    item.suggestion.opening = Some(next);
                }
            } else if replaced.is_some_and(|word| word.starts_with(['"', '\'', '`'])) {
                item.suggestion.span.end = self.quoted_end(start);
                taking::keep_what_follows(&self.after, cursor, item);
            } else if in_a_word && replaced.is_some() {
                item.suggestion.span.end += taking::rest_of_word(&self.after, item);
            }
            // The space that would follow the value is already there, or none belongs there.
            let from = self.placeholder.unwrap_or(cursor);
            let follows = self.after.get(item.suggestion.span.end - from..);
            let closes = |c: char| c.is_whitespace() || matches!(c, ')' | ']' | '}' | '"' | '\'');
            if follows.is_some_and(|follows| follows.starts_with(closes)) {
                item.suggestion.append_whitespace = false;
            }
        }
    }

    /// Where the word that starts with a quote at `start` ends, as the lexer reads the line: past
    /// its closing quote, and what goes on after it. A quote that nothing closes takes nothing
    /// after the cursor, as the rest of the line is not yet in the string.
    fn quoted_end(&self, start: usize) -> usize {
        let cursor = self.cursor();
        let word = format!("{}{}", &self.typed[start..], self.after);
        let (tokens, error) = nu_parser::lex(word.as_bytes(), start, &[], &[], false);
        let closed = |token: &&nu_parser::Token| {
            (error.as_ref()).is_none_or(|error| !token.span.contains_span(error.span()))
        };
        (tokens.first().filter(closed))
            .map_or(cursor, |token| token.span.end)
            .max(cursor)
    }

    fn open_closures(&self, found: &mut [SemanticSuggestion], engine_state: &EngineState) {
        let cursor = self.cursor();
        for item in found {
            if let Some(follows) = item
                .suggestion
                .span
                .end
                .checked_sub(cursor)
                .and_then(|p| self.after.get(p..))
            {
                let opening = taking::closure_opening(item, engine_state, follows);
                item.suggestion.opening = opening.or(item.suggestion.opening.take());
            }
        }
    }
}

pub(crate) fn isolated_stack(
    engine_state: &EngineState,
    parent: Arc<Stack>,
    suppress_stdin: bool,
) -> Arc<Stack> {
    let mut stack = Stack::with_parent(parent)
        .reset_out_dest()
        .suppress_output()
        .collect_value();
    let mut config = (*stack.get_config(engine_state)).clone();
    config.hooks = nu_protocol::Hooks::default();
    stack.config = Some(Arc::new(config));
    Arc::new(if suppress_stdin {
        stack.suppress_stdin()
    } else {
        stack
    })
}

enum SiteCompleter {
    Decl(DeclId),
    External,
}

/// What a signature declares of a value in a slot of a call.
struct Declared<'a> {
    arg_type: ArgType<'a>,
    completion: Option<Completion>,
    shape: Option<SyntaxShape>,
}

impl<'a> Declared<'a> {
    /// What `sig` declares of the value in `slot`, which is `None` for the name of a flag.
    fn of(slot: Slot<FlagRef<'a>>, sig: &Signature) -> Option<Self> {
        Some(match slot {
            Slot::FlagName => return None,
            Slot::FlagValue(flag) => {
                let declared = syntax::find_flag(sig, flag);
                Self {
                    arg_type: ArgType::Flag(Cow::Borrowed(flag.name())),
                    completion: declared.and_then(|flag| flag.completion.clone()),
                    shape: declared.and_then(|flag| flag.arg.clone()),
                }
            }
            Slot::Positional(index) => Self::positional(index, sig.get_positional(index)?),
        })
    }

    /// What `positional`, the positional parameter at `index`, declares.
    fn positional(index: usize, positional: &nu_protocol::PositionalArg) -> Self {
        Self {
            arg_type: ArgType::Positional(index),
            completion: positional.completion.clone(),
            shape: Some(positional.shape.clone()),
        }
    }
}

fn site_completer(site: &CompletionSite, working_set: &StateWorkingSet) -> Option<SiteCompleter> {
    let (call, slot, argument) = match site.kind {
        SiteKind::ExternalArg { .. } => return Some(SiteCompleter::External),
        SiteKind::Call {
            site,
            slot,
            argument,
        } => (site.call, slot, argument),
        _ => return None,
    };
    let sig = working_set.get_decl(call.decl_id).signature();
    let arg_comp = match slot {
        // A command that takes what it does not declare may take a flag where a value goes.
        Slot::FlagName if sig.allows_unknown_args => sig
            .get_positional(call.positionals_before(argument))
            .and_then(|p| p.completion.clone()),
        slot => Declared::of(slot, &sig).and_then(|declared| declared.completion),
    };
    if let Some(Completion::Command(id)) = arg_comp {
        return Some(SiteCompleter::Decl(id));
    }
    match sig.complete {
        Some(CommandWideCompleter::Command(id)) => Some(SiteCompleter::Decl(id)),
        Some(CommandWideCompleter::External) => Some(SiteCompleter::External),
        None => None,
    }
}

/// Program an external call's head runs, seeing through alias chains.
pub(crate) fn external_program(ws: &StateWorkingSet, head: &Expression) -> String {
    let mut name = span_str(ws, head.span).trim_start_matches('^').to_owned();
    for _ in 0..MAX_ALIAS_DEPTH {
        let Some(alias) = ws
            .find_decl(name.as_bytes())
            .and_then(|id| ws.get_decl(id).as_alias())
        else {
            break;
        };
        name = match &alias.wrapped_call.expr {
            Expr::ExternalCall(h, _) => span_str(ws, h.span).trim_start_matches('^').to_owned(),
            Expr::Call(c) => ws.get_decl(c.decl_id).name().to_owned(),
            _ => break,
        };
    }
    name
}

/// What the cursor is completing; each variant carries the AST it needs.
#[derive(Debug, Clone)]
pub(crate) enum SiteKind<'a> {
    Command {
        node: Option<&'a Expression>,
        scope: CommandScope,
    },
    /// An argument of a call, in `slot`. `argument` is its index among the call's arguments.
    Call {
        site: CallSite<'a>,
        slot: Slot<FlagRef<'a>>,
        argument: usize,
    },
    Operator {
        lhs: &'a Expression,
    },
    Operand(Operand),
    CellPath {
        path: &'a FullCellPath,
    },
    Variable,
    AttributeName,
    AttributableItem,
    ExternalArg {
        call: &'a Expression,
        index: usize,
    },
    File,
    Literal,
    Spec(SpecPart),
}

impl<'a> SiteKind<'a> {
    pub(crate) fn resolved(&self) -> ResolvedCursor<'a> {
        match *self {
            Self::Command { .. } => ResolvedCursor::Command,
            Self::Call { slot, .. } => ResolvedCursor::Call(slot.map_flag(FlagRef::name)),
            Self::Operator { .. } => ResolvedCursor::Operator,
            Self::CellPath { .. } => ResolvedCursor::CellPath,
            Self::Variable | Self::Operand { .. } => ResolvedCursor::Variable,
            Self::AttributeName => ResolvedCursor::AttributeName,
            Self::AttributableItem => ResolvedCursor::AttributableItem,
            Self::ExternalArg { index, .. } => ResolvedCursor::ExternalArg { index },
            Self::File | Self::Literal | Self::Spec(_) => ResolvedCursor::File,
        }
    }

    fn element(&self) -> Option<&'a Expression> {
        match *self {
            Self::Command { node, .. } => node,
            Self::ExternalArg { call, .. } => Some(call),
            _ => self.call_site().map(|s| s.element),
        }
    }

    pub(crate) fn call_site(&self) -> Option<CallSite<'a>> {
        match *self {
            Self::Call { site, .. } => Some(site),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum OperandHead {
    Var(VarId),
    Named(String),
}

/// What the cursor completes, as a user completer sees it in `cursor.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedCursor<'a> {
    Command,
    /// An argument of a call, its flag named by its name.
    Call(Slot<&'a str>),
    Operator,
    CellPath,
    Variable,
    AttributeName,
    AttributableItem,
    ExternalArg {
        index: usize,
    },
    File,
}

impl ResolvedCursor<'_> {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Call(Slot::FlagName) => "flag-name",
            Self::Call(Slot::FlagValue(_)) => "flag-value",
            Self::Call(Slot::Positional(_)) => "positional",
            Self::Operator => "operator",
            Self::CellPath => "cell-path",
            Self::Variable => "variable",
            Self::AttributeName => "attribute-name",
            Self::AttributableItem => "attributable-item",
            Self::ExternalArg { .. } => "external-arg",
            Self::File => "file",
        }
    }

    pub(crate) fn into_record(self, span: Span) -> Record {
        let mut record = Record::new();
        record.insert("kind", Value::string(self.kind(), span));
        match self {
            Self::Call(Slot::FlagValue(flag)) => {
                record.insert("flag", Value::string(flag, span));
            }
            Self::Call(Slot::Positional(index)) | Self::ExternalArg { index } => {
                record.insert("index", Value::int(index as i64, span));
            }
            _ => {}
        }
        record
    }
}

/// One nesting level the cursor lives in, as a completer sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Level<'a> {
    pub cursor: ResolvedCursor<'a>,
    pub element: Option<&'a Expression>,
    pub descent: Option<Span>,
}

/// A resolved completion site: kind, span, typed prefix, cursor, and enclosing flow/contexts.
#[derive(Debug, Clone)]
pub(crate) struct CompletionSite<'a> {
    pub kind: SiteKind<'a>,
    pub span: Span,
    pub typed_prefix: Cow<'a, str>,
    pub cursor: usize,
    pub contexts: Vec<Level<'a>>,
    pub nests: Vec<Nest<'a>>,
    pub piped: Option<Type>,
    /// Whether `piped` comes over a bar right before the word's command, and not into the block
    /// that its pipeline begins.
    pub after_bar: bool,
    pub prior: Option<Span>,
    pub feed: Option<Span>,
    pub rows: Option<Type>,
    pub prelude: Vec<Span>,
    /// What is compared in the condition the cursor is in, the other side of which it is on.
    condition_operand: Option<Operand>,
}

impl<'a> CompletionSite<'a> {
    fn at(cursor: usize, kind: SiteKind<'a>, span: Span) -> Self {
        debug_assert!(span.touches(cursor));
        Self {
            kind,
            span,
            typed_prefix: Cow::Borrowed(""),
            cursor: 0,
            contexts: Vec::new(),
            nests: Vec::new(),
            piped: None,
            after_bar: false,
            prior: None,
            feed: None,
            rows: None,
            prelude: Vec::new(),
            condition_operand: None,
        }
    }

    fn own_context(&self) -> Level<'a> {
        Level {
            cursor: self.kind.resolved(),
            element: self.kind.element(),
            descent: None,
        }
    }
}

/// Shared source message / failure cell for a single request.
#[derive(Clone, Default)]
pub(crate) struct Notice(Rc<RefCell<(Option<String>, Option<String>)>>);

impl Notice {
    pub(crate) fn say(&self, msg: impl Into<String>) {
        self.0.borrow_mut().0 = Some(msg.into());
    }
    pub(crate) fn fail(&self, err: impl Into<String>) {
        self.0.borrow_mut().1 = Some(err.into());
    }
    pub(crate) fn take(&self) -> Option<String> {
        self.take_beside(false)
    }

    pub(crate) fn take_beside(&self, offers: bool) -> Option<String> {
        let (msg, fail) = std::mem::take(&mut *self.0.borrow_mut());
        msg.or(fail.filter(|_| !offers))
    }
}

/// Whether a question has the terminal, which an `@interactive` source takes to ask the user.
/// Only a question of the line editor on its own thread has it, given by the [`NuCompleter`]
/// that asks it, or one of a command that the editor runs. Any other leaves the terminal, and
/// stdin, to whoever has them: what reads stdin reads nothing, and an `@interactive` source is
/// not asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Terminal {
    Held,
    Left,
}

/// Completions for one commandline against borrowed state. What completes a part of the line
/// differently (another machine's, in another directory) is a clone that differs in that.
#[derive(Clone)]
pub struct CompletionEngine<'a> {
    pub(crate) engine_state: &'a EngineState,
    pub(crate) stack: Arc<Stack>,
    /// Whether it has the terminal, which no engine that [`Self::new`] makes has.
    pub(crate) terminal: Terminal,
    pub(crate) options: CompletionOptions,
    pub(crate) delegation: Option<Arc<Delegation>>,
    pub(crate) usage: Option<Arc<UsageIndex>>,
    pub(crate) cache: CacheView,
    parse_cache: Option<LineParseCache>,
    pub(crate) trace: Option<Trace>,
    pub(crate) notice: Notice,
    pub(crate) include_blocked: bool,
    /// The request of the session's table cache that all the sources of the line are run for.
    pub(crate) asking: Rc<TableRequest>,
    /// How long the first answer waits for those sources.
    patience: Duration,
}

/// One question asked of the engine: the line, and the parse it is read in. Every source asked
/// for it reads the same request, and the engine through it.
#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub engine: &'a CompletionEngine<'a>,
    pub working_set: &'a StateWorkingSet<'a>,
    /// Where the line starts in the parse's spans.
    pub offset: usize,
    /// The line up to the cursor.
    pub buffer: &'a str,
    /// The line after the cursor.
    pub after: &'a str,
}

impl<'a> std::ops::Deref for Request<'a> {
    type Target = CompletionEngine<'a>;

    fn deref(&self) -> &CompletionEngine<'a> {
        self.engine
    }
}

impl<'a> Request<'a> {
    /// The context of no word in particular.
    pub(crate) fn context(&'a self) -> Context<'a> {
        Context {
            request: self,
            span: Span::unknown(),
            prefix: &[],
            site: None,
            rows: None,
            prior: None,
        }
    }
}

/// Where a source is asked: the word it completes (`span`, and `prefix`, what of it is typed),
/// at the site of the line it is in, for a [`Request`] it reads through.
#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub request: &'a Request<'a>,
    pub span: Span,
    pub prefix: &'a [u8],
    /// The site the word is at, if it was read from a line.
    pub site: Option<&'a CompletionSite<'a>>,
    /// The type of the rows the word is asked about, where the site says it is about rows.
    pub rows: Option<&'a Type>,
    /// The expression whose value flows into the word's call, to evaluate.
    pub prior: Option<Span>,
}

impl<'a> std::ops::Deref for Context<'a> {
    type Target = Request<'a>;

    fn deref(&self) -> &Request<'a> {
        self.request
    }
}

impl<'a> Context<'a> {
    /// An offer of `value`, a `kind`, in place of the word that is completed.
    pub(crate) fn offer(
        &self,
        value: impl Into<String>,
        kind: SuggestionKind,
    ) -> SemanticSuggestion {
        SemanticSuggestion::new(value, kind, to_reedline_span(self.span, self.offset))
    }

    pub(crate) fn prefix_str(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(self.prefix)
    }

    /// The configuration as it is now: what the code that ran before the question set is in
    /// the stack, and not yet in the engine.
    pub(crate) fn config(&self) -> Arc<Config> {
        self.stack.get_config(self.working_set.permanent_state)
    }
    fn absolute_cursor(&self) -> usize {
        self.offset + self.buffer.len()
    }
    fn relative(&self, absolute: usize) -> usize {
        absolute.saturating_sub(self.offset)
    }

    /// The calls and pipelines the word is inside, innermost last.
    pub(crate) fn contexts(&self) -> &'a [Level<'a>] {
        self.site.map_or(&[], |site| &site.contexts)
    }
    /// The type piped into the word's call.
    pub(crate) fn piped(&self) -> Option<&'a Type> {
        self.site?.piped.as_ref()
    }
    /// What is piped into the word's command where a bar is before it.
    pub(crate) fn after_bar(&self) -> Option<&'a Type> {
        self.piped()
            .filter(|_| self.site.is_some_and(|site| site.after_bar))
    }
    /// The statements before the word's pipeline that its values depend on.
    pub(crate) fn prelude(&self) -> &'a [Span] {
        self.site.map_or(&[], |site| &site.prelude)
    }
    /// The pipeline that feeds the word's call, to evaluate.
    pub(crate) fn feed(&self) -> Option<Span> {
        self.site?.feed
    }

    pub(crate) fn command_head(&self) -> Option<String> {
        match &self.contexts().last()?.element?.expr {
            Expr::Call(call) => Some(self.working_set.get_decl(call.decl_id).name().to_owned()),
            Expr::ExternalCall(head, _) => Some(
                span_str(self.working_set, head.span)
                    .trim_start_matches(['^', '%'])
                    .to_owned(),
            ),
            _ => None,
        }
    }

    pub(crate) fn at_site(self, site: &'a CompletionSite<'a>) -> Self {
        Self {
            span: site.span,
            prefix: site.typed_prefix.as_bytes(),
            site: Some(site),
            prior: site.prior,
            ..self
        }
    }

    /// The value of the word where what is typed of it reads `--name=value` or `key=value`: a
    /// name before the last `=` with no path separator or quote in it, so neither a path that
    /// holds `=` nor an open string (`"a=b`) is an assignment.
    pub(crate) fn assigned_value(self) -> Option<Self> {
        let eq = self.prefix.iter().rposition(|&byte| byte == b'=')?;
        let name = &self.prefix[..eq];
        let plain = !name.is_empty()
            && !name
                .iter()
                .any(|byte| matches!(byte, b'/' | b'\\' | b'"' | b'\'' | b'`'));
        plain.then(|| self.token(Span::new(self.span.start + eq + 1, self.span.end)))
    }

    pub(crate) fn token(self, span: Span) -> Self {
        let typed = Span::new(
            span.start,
            span.end.min(self.absolute_cursor()).max(span.start),
        );
        Self {
            span,
            prefix: self.working_set.get_span_contents(typed),
            ..self
        }
    }
}

fn visible_name(working_set: &StateWorkingSet, decl_id: DeclId) -> Option<String> {
    let name = working_set.find_decl_name(decl_id).or_else(|| {
        super::sources::active_overlay_frames(working_set)
            .into_iter()
            .find_map(|ov| {
                ov.decls
                    .iter()
                    .find(|(_, id)| **id == decl_id)
                    .map(|(n, _)| n.as_slice())
            })
    })?;
    Some(String::from_utf8_lossy(name).into_owned())
}

fn merge_new(found: &mut Vec<SemanticSuggestion>, more: Vec<SemanticSuggestion>, ctx: &Context) {
    for new in more {
        if found
            .iter()
            .any(|k| k.suggestion.value.trim_end() == new.suggestion.value.trim_end())
        {
            if let Some(trace) = &ctx.trace {
                trace.dropped(
                    new.detail.source.as_deref(),
                    new.suggestion.value,
                    "duplicate",
                );
            }
        } else {
            found.push(new);
        }
    }
}

fn configured_options(config: &Config) -> CompletionOptions {
    let c = &config.completions;
    CompletionOptions {
        case_sensitive: c.case_sensitive,
        match_algorithm: c.algorithm.into(),
        sort: c.sort,
        match_description: false,
    }
}

impl<'engine> CompletionEngine<'engine> {
    /// An engine for one line, which `loaded` has the completion modules of. It leaves the
    /// terminal to whoever has it (see [`Terminal`]). Its first answer waits as long as a prompt
    /// does for the sources it runs, and [as long as they run](Self::patient) for a script.
    pub fn new(loaded: &'engine Loaded, stack: &Stack) -> Self {
        Self::isolated(loaded, Arc::new(stack.clone()), Terminal::Left)
    }

    /// As [`Self::new`], for a command that the line editor runs, which has the terminal.
    pub(crate) fn with_terminal(loaded: &'engine Loaded, stack: &Stack) -> Self {
        Self::isolated(loaded, Arc::new(stack.clone()), Terminal::Held)
    }

    fn isolated(engine_state: &'engine EngineState, stack: Arc<Stack>, terminal: Terminal) -> Self {
        let stack = isolated_stack(engine_state, stack, terminal == Terminal::Left);
        let options = configured_options(&stack.get_config(engine_state));
        Self {
            engine_state,
            stack,
            terminal,
            options,
            delegation: None,
            usage: None,
            cache: CacheView::disabled(),
            parse_cache: None,
            trace: None,
            notice: Notice::default(),
            include_blocked: false,
            asking: Rc::new(table_cache(engine_state).begin_request(RequestKind::Script)),
            patience: FOREGROUND,
        }
    }

    /// Answer the line editor, whose question takes the place of its question before: the runs
    /// that only that one wanted are stopped.
    #[must_use]
    fn for_editor(mut self) -> Self {
        self.asking = Rc::new(table_cache(self.engine_state).begin_request(RequestKind::Editor));
        self
    }

    /// Wait for slow sources until they are stopped, for a script that asked for the answer and
    /// is not typing on.
    #[must_use]
    pub(crate) fn patient(mut self) -> Self {
        self.patience = RUN_LIMIT;
        self
    }

    /// What `answer` says once the sources it asks have ended, or patience did, and how many
    /// runs had ended by then.
    pub(crate) fn settled<T>(&self, answer: impl FnMut() -> T) -> (u64, T) {
        self.asking.settled(self.patience, answer)
    }

    #[must_use]
    pub(crate) fn traced(mut self, trace: Trace) -> Self {
        self.trace = Some(trace);
        self
    }

    #[must_use]
    pub(crate) fn with_usage(mut self, usage: Option<Arc<UsageIndex>>) -> Self {
        self.usage = usage;
        self
    }

    #[must_use]
    pub(crate) fn caching_in(mut self, cache: &CompletionCache) -> Self {
        let answers = self
            .stack
            .get_config(self.engine_state)
            .completions
            .cache
            .answers;
        cache.set_capacity(answers.try_into().unwrap_or(0));
        self.cache = CacheView::new(cache.clone(), CacheEnv::of(self.engine_state, &self.stack));
        self
    }

    pub(crate) fn delegated(ctx: &Context<'engine>, delegation: Delegation) -> Self {
        Self {
            delegation: Some(Arc::new(delegation)),
            ..ctx.engine.clone()
        }
    }

    #[must_use]
    pub fn with_blocked_items(mut self, include_blocked: bool) -> Self {
        self.include_blocked = include_blocked;
        self
    }

    /// Whether the line is one that another machine runs.
    fn is_remote(&self) -> bool {
        (self.delegation.as_deref()).is_some_and(Delegation::is_remote)
    }

    fn external_completer(&self) -> Option<Closure> {
        self.stack
            .get_config(self.engine_state)
            .completions
            .external
            .completer
            .clone()
    }

    /// The suggestions for `line` completed as a command line of its own.
    pub(crate) fn complete_program_line(
        &self,
        line: &str,
        untyped: &str,
        from: usize,
    ) -> Vec<SemanticSuggestion> {
        let mut ws = StateWorkingSet::for_editing(self.engine_state);
        let in_nushell = (self.delegation.as_deref())
            .is_some_and(|delegation| delegation.reader == Dialect::Nushell);
        let force_prog = !in_nushell
            && !line.starts_with(['^', '%'])
            && (self.is_remote()
                || line
                    .split_once(char::is_whitespace)
                    .is_none_or(|(h, _)| delegation::names_builtin(&ws, h)));
        let prog = if force_prog { "^" } else { "" };
        let text = format!("{prog}{line}{untyped}");
        let cursor = prog.len() + line.len();
        let offset = ws.next_span_start();
        let block = parse(&mut ws, Some("completer"), text.as_bytes(), false);
        let request = self.request(&ws, &text[..cursor], offset);
        let mut found = self.fetch_completions_by_block(block, request.context(), &text);
        let remap = |at: usize| at.saturating_sub(prog.len()).saturating_add(from);
        for item in &mut found {
            let s = &mut item.suggestion.span;
            *s = reedline::Span::new(remap(s.start), remap(s.end));
        }
        found
    }

    fn answer(&self, query: &CompletionQuery) -> Answer {
        let found = self.finished(query);
        let line = format!("{}{}", query.typed(), query.after);
        let config = self.stack.get_config(self.engine_state);
        let kinds = Kinds::new(&config);
        let items: Suggestions = found
            .into_iter()
            .map(|mut item| {
                let span = item.suggestion.span;
                if let Some(SuggestionKind::Command(_, Some(id))) = item.detail.kind
                    && id.get() < self.engine_state.num_decls()
                    && line.get(span.start..span.end) != Some(item.suggestion.value.as_str())
                {
                    let label = SignatureLabel::new(&self.engine_state.get_decl(id).signature());
                    item.detail.usage =
                        label.positional_part(0).map(|i| label.parts[i..].join(" "));
                }
                item.into_suggestion(&kinds, &config)
            })
            .collect();
        Answer {
            message: self.notice.take_beside(!items.is_empty()),
            items,
        }
    }

    fn answer_streaming(
        &self,
        query: &CompletionQuery,
        slice: Duration,
        mut answered: impl FnMut(Answer, bool) -> bool,
        superseded: impl Fn() -> bool,
    ) {
        let request = &self.asking;
        let (mut seen, mut answer) = self.settled(|| self.answer(query));
        for streamed in 0.. {
            request.cancel_unwanted();
            let more = (request.kind == RequestKind::Script || streamed < STREAMED)
                && !request.is_over(seen);
            if !answered(answer, more) || !more {
                return;
            }
            while !request.wait_for_runs(seen, slice) {
                if superseded() {
                    return;
                }
            }
            if superseded() {
                return;
            }
            seen = request.runs_ended();
            answer = self.answer(query);
        }
    }

    fn with_parsed_prefix<R>(
        &self,
        line: &str,
        position: usize,
        at_end: bool,
        f: impl FnOnce(&StateWorkingSet<'engine>, &str, usize, Arc<Block>) -> R,
    ) -> R {
        let (sliced, mut ws, offset, block) = match &self.parse_cache {
            Some(parse_cache) if at_end => {
                let parsed = parse_cache.parsed(self.engine_state, line);
                if parsed.skipped_module_load {
                    self.parse_sliced(line, position)
                } else {
                    let ws = parsed.working_set(self.engine_state);
                    (line, ws, parsed.global_span_offset, parsed.block)
                }
            }
            _ => self.parse_sliced(line, position),
        };
        let block = read_at_cursor(&mut ws, block, offset, sliced);
        f(&ws, sliced, offset, block)
    }

    /// The suggestions for `query` with what its sources gave so far. An answer made again starts
    /// over in what it says beside them.
    fn complete_query(&self, query: &CompletionQuery) -> Vec<SemanticSuggestion> {
        self.notice.take();
        if let Some(trace) = &self.trace {
            trace.restart();
        }
        let after = if query.at_end { "" } else { &*query.after };
        let mut found = self.with_parsed_prefix(
            query.typed(),
            query.cursor(),
            query.at_end,
            |ws, s, off, b| {
                let request = Request {
                    after,
                    ..self.request(ws, s, off)
                };
                self.fetch_completions_by_block(b, request.context(), s)
            },
        );
        query.fit_what_follows(&mut found);
        query.widen(&mut found);
        if !self.include_blocked {
            found.retain(|item| item.detail.blocked_by.is_none());
        }
        found
    }

    pub fn fetch_completions_at(&self, line: &str, position: usize) -> Vec<SemanticSuggestion> {
        let query = CompletionQuery::new(line, position);
        self.settled(|| self.complete_query(&query)).1
    }

    pub(crate) fn fetch_completions_for_editor(
        &self,
        line: &str,
        position: usize,
    ) -> Vec<SemanticSuggestion> {
        let query = CompletionQuery::new(line, position);
        self.settled(|| self.finished(&query)).1
    }

    fn finished(&self, query: &CompletionQuery) -> Vec<SemanticSuggestion> {
        let mut found = self.complete_query(query);
        command_completions::fold_renames(&mut found, &StateWorkingSet::new(self.engine_state));
        if self.stack.get_config(self.engine_state).completions.opening {
            query.open_closures(&mut found, self.engine_state);
        }
        found
    }

    fn parse_sliced<'s>(
        &self,
        line: &'s str,
        position: usize,
    ) -> (&'s str, StateWorkingSet<'engine>, usize, Arc<Block>) {
        let sliced = &line[..line.floor_char_boundary(position.min(line.len()))];
        let mut ws = StateWorkingSet::for_editing(self.engine_state);
        let offset = ws.next_span_start();
        let block = parse(&mut ws, Some("completer"), sliced.as_bytes(), false);
        (sliced, ws, offset, block)
    }

    /// Input record for a completer, menu source, or `commandline complete --input`.
    pub fn completer_input_at(&self, line: &str, position: usize, wanted: DeclaredInputs) -> Value {
        let (sliced, mut ws, offset, block) = self.parse_sliced(line, position);
        let block = read_at_cursor(&mut ws, block, offset, sliced);
        let request = self.request(&ws, sliced, offset);
        let ctx = request.context();
        completer_input(
            &ctx.at_site(&Self::resolve_completion_site(&block, &ctx, sliced)),
            wanted,
        )
    }

    /// Whether the completer that would run at `position` must run inline (`@interactive`).
    pub(crate) fn interactive_completer_at(&self, line: &str, position: usize) -> bool {
        let at_end = line.floor_char_boundary(position.min(line.len())) == line.len();
        self.with_parsed_prefix(line, position, at_end, |ws, sliced, offset, block| {
            let request = self.request(ws, sliced, offset);
            let ctx = request.context();
            let site = Self::resolve_completion_site(&block, &ctx, sliced);
            self.site_is_interactive(&site, ws)
                || self
                    .with_shorter_head_reading(&site, &ctx, sliced, |eng, shorter, c| {
                        eng.site_is_interactive(shorter, c.working_set)
                    })
                    .unwrap_or(false)
        })
    }

    fn site_is_interactive(&self, site: &CompletionSite, ws: &StateWorkingSet) -> bool {
        match site_completer(site, ws) {
            Some(SiteCompleter::Decl(id)) => decl_is_interactive(ws, id),
            Some(SiteCompleter::External) => self
                .external_completer()
                .is_some_and(|c| closure_is_interactive(ws, &c)),
            None => false,
        }
    }

    /// What is offered at `position` of the file `filename`, which says `contents`: what a
    /// prompt offers for the text before the cursor with the rest of its line after it, in a
    /// session that has what the whole file defines. A command is called above where a file
    /// defines it, which a prompt that has read only what is above the cursor would not know.
    /// A variable is not: it is known from where it is made, which what is above the cursor
    /// says.
    pub fn fetch_completions_within_file(
        &self,
        filename: &str,
        position: usize,
        contents: &str,
    ) -> Vec<SemanticSuggestion> {
        let mut ws = StateWorkingSet::for_editing(self.engine_state);
        parse(&mut ws, Some(filename), contents.as_bytes(), false);
        let mut delta = ws.render();
        for (_, overlay) in delta.scope.iter_mut().flat_map(|frame| &mut frame.overlays) {
            overlay.vars.clear();
        }
        let mut defined = self.engine_state.clone();
        let query = CompletionQuery::in_file(contents, position);
        let merged = defined.merge_delta(delta).is_ok();
        let engine = if merged { &self.over(&defined) } else { self };
        engine.settled(|| engine.complete_query(&query)).1
    }

    /// This engine over another state: one that defines more than the one it was made for.
    fn over<'other>(&self, engine_state: &'other EngineState) -> CompletionEngine<'other>
    where
        'engine: 'other,
    {
        CompletionEngine {
            engine_state,
            // What is kept of a line is of the line as the state it was read in reads it.
            parse_cache: None,
            ..self.clone()
        }
    }

    fn fetch_completions_by_block(
        &self,
        block: Arc<Block>,
        context: Context,
        contents: &str,
    ) -> Vec<SemanticSuggestion> {
        let site = Self::resolve_completion_site(&block, &context, contents);
        let site_ctx = context.at_site(&site);
        if let Some(helped) =
            condition::help(&block, site.cursor, &site_ctx).filter(|v| !v.is_empty())
        {
            return helped;
        }
        let flowing = site
            .piped
            .clone()
            .or_else(|| piped::block_input(context.working_set, &site.nests));
        if let Some(helped) = contents
            .get(..context.relative(site.cursor))
            .and_then(|typed| {
                super::records::help(&block, site.cursor, typed, flowing.as_ref(), &site_ctx)
            })
        {
            return helped;
        }
        let dispatched = self.dispatch_completion_site(&site, context);
        let mut found = self
            .with_shorter_head_reading(&site, &context, contents, |eng, shorter, ctx| {
                let mut found = eng.dispatch_completion_site(shorter, ctx);
                found.retain(|c| {
                    let is_cmd = matches!(c.detail.kind, Some(SuggestionKind::Command(..)));
                    if let (true, Some(trace)) = (is_cmd, &ctx.trace) {
                        trace.dropped(
                            c.detail.source.as_deref(),
                            c.suggestion.value.clone(),
                            "a command: the shorter reading of the head completes an argument",
                        );
                    }
                    !is_cmd
                });
                found
            })
            .unwrap_or_default();
        found.extend(dispatched);
        found
    }

    fn with_shorter_head_reading<T>(
        &self,
        site: &CompletionSite,
        context: &Context,
        contents: &str,
        f: impl FnOnce(&Self, &CompletionSite, Context) -> T,
    ) -> Option<T> {
        if !matches!(site.kind, SiteKind::Command { .. })
            || !context
                .working_set
                .get_span_contents(site.span)
                .iter()
                .any(u8::is_ascii_whitespace)
        {
            return None;
        }
        let mut shorter_ws = StateWorkingSet::for_editing(self.engine_state);
        let _ = shorter_ws.add_file("completer", contents.as_bytes());
        let shorter = parse_shorter_head_reading(&mut shorter_ws, site.span, None)?;
        let text = Span::new(shorter.span.start, shorter.span.end.max(site.cursor));
        let block = Block::from(std::iter::once(Pipeline::from_vec(vec![shorter])));
        let cursor = syntax::analyze(&shorter_ws, &block, text, site.cursor);
        let read = Self::read_site(&cursor, &shorter_ws, site.cursor);
        let mut shorter_site = Self::finalize_site(read, context, contents);
        if matches!(shorter_site.kind, SiteKind::Command { .. }) {
            return None;
        }
        shorter_site.contexts = vec![shorter_site.own_context()];
        shorter_site.piped = site.piped.clone();
        let request = Request {
            working_set: &shorter_ws,
            ..*context.request
        };
        Some(f(self, &shorter_site, request.context()))
    }

    fn dispatch_completion_site<'a>(
        &'a self,
        site: &'a CompletionSite<'a>,
        context: Context<'a>,
    ) -> Vec<SemanticSuggestion> {
        let context = context.at_site(site);
        if let Some(trace) = &context.trace {
            trace.reading(site, &context);
        }
        match &site.kind {
            &SiteKind::Command { node, scope } => {
                if node.is_some_and(|n| match &n.expr {
                    Expr::Call(c) => site.cursor < c.head.start,
                    Expr::ExternalCall(h, _) => site.cursor < h.span.start,
                    _ => false,
                }) {
                    return Vec::new();
                }
                let cmd_src = Source::Commands {
                    scope,
                    quoted: false,
                    parents: &[],
                };
                let mut found = ask([cmd_src], &context.token(site.span));
                if let Some(prior) = site.prior {
                    let input: Arc<str> = span_str(context.working_set, prior).trim().into();
                    for item in &mut found {
                        item.detail.input = Some(Arc::clone(&input));
                    }
                }
                // A path names a program to run, where a program can be named.
                let runs_a_path =
                    scope.externals() && !node.is_some_and(|n| matches!(n.expr, Expr::Garbage));
                let typed = context.prefix_str();
                let path_like = typed
                    .trim_start_matches(['"', '\'', '`', '^'])
                    .starts_with(['.', '~'])
                    || typed.contains(std::path::is_separator);
                if found.is_empty() && runs_a_path && path_like {
                    ask_as(
                        Role::Fallback,
                        [Source::Paths { directories: false }],
                        &context,
                    )
                    .0
                } else {
                    found
                }
            }
            SiteKind::Call { .. } => self.dispatch_call_completion_site(site, &context),
            SiteKind::Operator { lhs } => ask(
                [Source::Operators(lhs)],
                &Context {
                    rows: site.rows.as_ref(),
                    ..context
                },
            ),
            SiteKind::Operand(operand) => ask(
                [Source::Operand(operand)],
                &Context {
                    rows: site.rows.as_ref(),
                    ..context
                },
            ),
            SiteKind::CellPath { path } => {
                let src = Source::CellPath {
                    path,
                    cursor: site.cursor,
                };
                let mut found = ask(
                    [src],
                    &Context {
                        rows: site.rows.as_ref(),
                        ..context
                    },
                );
                if let Some(at) = enclosing_argument(site) {
                    attach_help_at(&mut found, at, false);
                }
                found
            }
            SiteKind::Variable if context.prefix.starts_with(b"$") => {
                ask([Source::Variables], &context)
            }
            SiteKind::Variable | SiteKind::Literal => Vec::new(),
            SiteKind::AttributeName => ask([Source::Attributes], &context),
            SiteKind::Spec(part) => ask([Source::Spec(part)], &context),
            SiteKind::AttributableItem => ask([Source::Attributables], &context),
            SiteKind::ExternalArg { .. } => self.dispatch_external_arg(site, &context),
            SiteKind::File => ask([Source::Paths { directories: false }], &context),
        }
    }

    fn command_meant(&self, head: &Expression, context: &Context) -> Option<SemanticSuggestion> {
        let raw = span_str(context.working_set, head.span);
        let prog = raw.trim_start_matches('^');
        let known = context.delegation.is_some()
            || prog.contains(std::path::is_separator)
            || prog.is_empty()
            || context.working_set.find_decl(prog.as_bytes()).is_some()
            || executable_files(context)
                .iter()
                .any(|(name, _)| name == prog || run_name(name) == prog)
            || crate::repl::editor_is_resolved(self.engine_state, &context.stack, prog);
        if known || head.span.start >= head.span.end {
            return None;
        }
        let cmd_src = Source::Commands {
            scope: CommandScope::All,
            quoted: false,
            parents: &[],
        };
        let mut meant = ask([cmd_src], &context.token(head.span))
            .into_iter()
            .find(|item| {
                let v = &item.suggestion.value;
                // A program is meant by the name it is run by, which is not its file's on Windows.
                let name = match item.detail.kind {
                    Some(SuggestionKind::Command(CommandType::External, None)) => run_name(v),
                    _ => v,
                };
                v != prog && !v.contains(' ') && super::rank::misspells(prog, name).is_some()
            })?;
        meant.suggestion.append_whitespace = false;
        meant.detail.source = Some(Cow::Borrowed("the command meant"));
        meant.detail.fixes = Some(prog.to_owned());
        Some(meant)
    }

    fn answer_declared_atoms(
        &self,
        context: &Context,
        atoms: &[nu_completion::Atom<'_>],
        hole: usize,
        typed_in_hole: usize,
    ) -> Option<nu_completion::Answer> {
        let world = if context.is_remote() {
            nu_completion::World::Named("remote".into())
        } else {
            nu_completion::World::Local
        };
        declared::answer_atoms_in_world(context, &world, atoms, hole, typed_in_hole)
    }

    fn dispatch_external_arg(
        &self,
        site: &CompletionSite,
        context: &Context,
    ) -> Vec<SemanticSuggestion> {
        let SiteKind::ExternalArg {
            call: ext_call,
            index,
        } = &site.kind
        else {
            return Vec::new();
        };
        let Expr::ExternalCall(head, args) = &ext_call.expr else {
            return Vec::new();
        };
        let ws = context.working_set;
        let (mut atoms, hole, typed) =
            syntax::external_atoms(ws, head, args, site.cursor, context.offset);
        with_trailing_words(&mut atoms, hole, site, context);
        let prog_raw = external_program(ws, head);
        if let Some(first) = atoms.first_mut() {
            first.text = Some(prog_raw.as_str());
        }
        if let Some(ans) = self.answer_declared_atoms(context, &atoms, hole, typed)
            && let Some(found) = declared::suggestions_from_answer(&ans, context, &prog_raw, hole)
        {
            return found;
        }

        let resolved_head = match &head.expr {
            Expr::String(name) | Expr::GlobPattern(name, _)
                if ws.get_span_contents(head.span) != name.as_bytes()
                    || ws.find_decl(name.as_bytes()).is_some()
                    || crate::repl::editor_is_resolved(self.engine_state, &self.stack, name) =>
            {
                Some(name.as_str())
            }
            _ => None,
        };
        let subcommands = self.subcommand_suggestions(
            context,
            ext_call.span.start,
            site.cursor,
            head.span,
            resolved_head,
        );
        // A head that names nothing, and goes on to nothing, is most likely a command misspelt.
        if resolved_head.is_none()
            && subcommands.offers().is_empty()
            && let Some(meant) = self.command_meant(head, context)
        {
            return vec![meant];
        }
        let ext_comp = self.external_completer().filter(|_| !context.is_remote());

        // A program that is run as one is still the program an `extern` declares, and what the
        // declaration names to complete all of it completes it.
        let declared_wide = ws
            .find_decl(prog_raw.as_bytes())
            .map(|id| ws.get_decl(id))
            .filter(|decl| decl.is_known_external())
            .and_then(|decl| self.command_wide(&decl.signature(), ws));
        let mut sources = Vec::new();
        match (declared_wide, &ext_comp) {
            (Some(wide), _) => sources.push(Source::CommandWide(wide)),
            (None, Some(comp)) => sources.push(Source::Custom(UserCompletion::closure(ws, comp))),
            (None, None) => {}
        }
        if !subcommands.is_all_that_is_taken() {
            sources.push(Source::ExternalPaths);
        }
        let subcommands = subcommands.into_offers();
        let mut found = ask(sources, context);
        let clean_prog = span_str(ws, head.span).trim_start_matches('^').to_owned();
        if *index == 0 {
            link_subcommands(&mut found, subcommands, &clean_prog, context);
        } else {
            // A line that was handed back to itself has found them already.
            merge_new(&mut found, subcommands, context);
        }
        if let Some(command) = ws.find_decl(clean_prog.as_bytes()) {
            let help = HelpAt {
                command,
                slot: Slot::FlagName,
            };
            attach_help_at(&mut found, Arc::new(help), true);
        }
        found
    }

    fn dispatch_call_completion_site(
        &self,
        site: &CompletionSite,
        context: &Context,
    ) -> Vec<SemanticSuggestion> {
        let SiteKind::Call {
            site: CallSite { call, .. },
            slot,
            argument,
        } = site.kind
        else {
            return Vec::new();
        };
        let decl = context.working_set.get_decl(call.decl_id);

        if matches!(slot, Slot::Positional(_))
            && let Some(operand) = &site.condition_operand
        {
            let context = &Context {
                rows: site.rows.as_ref(),
                ..*context
            };
            return ask([Source::Operand(operand)], context);
        }

        let awaits_col = Self::awaits_column(site, context);
        let context = &Context {
            rows: site
                .piped
                .as_ref()
                .filter(|ty| !piped::is_unknown(ty) && awaits_col),
            prior: site.prior.filter(|_| awaits_col),
            ..*context
        };

        let is_exec = matches!(slot, Slot::Positional(_))
            && decl.command_type() == CommandType::Builtin
            && decl.name() == "exec";
        if is_exec
            || (decl.is_known_external() && !self.site_is_interactive(site, context.working_set))
        {
            let (mut atoms, hole, typed) =
                syntax::native_atoms(context.working_set, call, site.cursor, context.offset);
            if !is_exec {
                with_trailing_words(&mut atoms, hole, site, context);
            }
            if let Some(ans) = self.answer_declared_atoms(context, &atoms, hole, typed)
                && (!is_exec || declared::has_delegation(&ans))
                && let Some(mut declared_found) =
                    declared::suggestions_from_answer(&ans, context, decl.name(), hole)
            {
                if !is_exec
                    && (slot == Slot::FlagName || declared::leaves_fallback(&ans))
                    && let Some(wide) = self
                        .command_wide(&decl.signature(), context.working_set)
                        .filter(|w| !w.is_interactive())
                {
                    let extra = ask([Source::CommandWide(wide)], context);
                    merge_new(&mut declared_found, extra, context);
                }
                return declared_found;
            }
        }

        let sig = decl.signature();
        let resolved_head = visible_name(context.working_set, call.decl_id);
        let subcommands = self.subcommand_suggestions(
            context,
            call.head.start,
            site.cursor,
            call.head,
            Some(resolved_head.as_deref().unwrap_or_default()),
        );
        let subcommands = subcommands.into_offers();
        let arg_val = |declared: Declared| {
            let slot = ArgValueCompletion {
                call,
                arg_type: declared.arg_type,
                arg_idx: argument,
                declared_shape: declared.shape,
                cursor: site.cursor,
            };
            let sources = self.value_sources(
                declared.completion,
                slot,
                context,
                &sig,
                subcommands.is_empty(),
            );
            ask(sources, context)
        };

        let next = call.positionals_before(argument);
        let pos_val = |pos| arg_val(Declared::positional(next, pos));
        let mut found = match slot {
            Slot::FlagName
                if let Some(rest) = sig.rest_positional.as_ref().filter(|r| {
                    r.completion.is_some() && rest_has_begun(call, &sig, site.cursor)
                }) && let Some(del) = Some(pos_val(rest))
                    .filter(|values| values.iter().any(|item| item.delegated)) =>
            {
                del
            }
            Slot::FlagName => {
                let mut flags = ask([Source::Flags(call.decl_id)], context);
                let wide = self.command_wide(&sig, context.working_set);
                if let Some(pos) = sig
                    .get_positional(next)
                    .filter(|p| sig.allows_unknown_args && p.completion.is_some())
                {
                    let pos_inter = matches!(
                        &pos.completion,
                        Some(Completion::Command(id))
                            if UserCompletion::parameter(context.working_set, *id)
                                .is_some_and(|c| c.is_interactive())
                    );
                    let alongside = wide.filter(|w| !w.is_interactive() && !pos_inter);
                    let values = pos_val(pos);
                    let ran = alongside.as_ref().is_some_and(|w| {
                        values
                            .iter()
                            .any(|v| v.detail.source.as_deref() == Some(&*w.source))
                    });
                    merge_new(&mut flags, values, context);
                    if let Some(w) = alongside.filter(|_| !ran) {
                        merge_new(&mut flags, ask([Source::CommandWide(w)], context), context);
                    }
                } else {
                    merge_new(
                        &mut flags,
                        ask(wide.map(Source::CommandWide), context),
                        context,
                    );
                }
                flags
            }
            slot => Declared::of(slot, &sig).map(arg_val).unwrap_or_default(),
        };

        let (ws, offset) = (context.working_set, context.offset);
        leave_out_what_is_written(&mut found, site, call, &sig, ws, offset);
        link_subcommands(&mut found, subcommands, decl.name(), context);
        let help = HelpAt {
            command: call.decl_id,
            slot: slot.map_flag(|flag| flag.name().to_owned()),
        };
        attach_help_at(&mut found, Arc::new(help), false);
        found
    }

    pub(crate) fn resolve_completion_site<'a>(
        block: &'a Block,
        context: &Context<'a>,
        contents: &'a str,
    ) -> CompletionSite<'a> {
        let ws = context.working_set;
        let at = context.absolute_cursor();
        let text = Span::new(
            context.offset,
            context.offset + contents.len().max(context.buffer.len()),
        );
        let cursor = syntax::analyze(ws, block, text, at);
        let mut site = Self::read_site(&cursor, ws, at);

        let eval_var = |head: &Expression, tail: &[PathMember]| {
            super::cell_path_completions::eval_cell_path(ws, &context.stack, head, tail, head.span)
                .ok()
                .map(|v| piped::sampled_type(&v))
        };
        let flow = Flow::new(ws).with_vars(&eval_var);
        site.nests = flow.nests(&cursor.frames);
        site.contexts = Self::levels(&cursor.frames, ws, at, &site);
        let own = site
            .kind
            .element()
            .and_then(|el| site.nests.iter().position(|n| same_element(n.element, el)));
        site.piped = own
            .and_then(|i| {
                site.nests[i]
                    .input
                    .clone()
                    .or_else(|| piped::block_input(ws, &site.nests[..i]))
            })
            .or_else(|| {
                site.nests
                    .iter()
                    .rev()
                    .find(|n| n.element.span.touches(at))
                    .and_then(|n| n.input.clone())
                    .or_else(|| piped::block_input(ws, &site.nests))
            });
        site.after_bar = own.is_some_and(|idx| site.nests[idx].input.is_some());
        site.prior = own.and_then(|idx| site.nests[idx].prior.or(site.nests[idx].feed));
        site.feed = own.and_then(|idx| site.nests[idx].feed);

        let (rows, head_src) = Self::resolve_head_flow(&site, ws, &flow);
        site.rows = rows;
        if site.condition_operand.is_some() || site.rows.is_some() || head_src.is_some() {
            site.prior = head_src.as_ref().map(|s| s.span);
            site.feed = head_src.and_then(|s| s.feed);
        }
        if let Some(prior) = site.prior
            && let (Some(operand), _) | (None, SiteKind::Operand(operand)) =
                (&mut site.condition_operand, &mut site.kind)
            && let [PathMember::String { val: column, .. }] = operand.members.as_slice()
        {
            operand.words = piped::words_of_column(ws, block, prior, column).unwrap_or_default();
        }

        site.prelude = prelude_of(&cursor.frames, ws);
        if matches!(
            site.kind,
            SiteKind::Command {
                node: None,
                scope: CommandScope::All | CommandScope::ExternalsOnly
            }
        ) {
            let fresh = cursor
                .frames
                .last()
                .and_then(|f| descent_expression(f.element, ws, at))
                .and_then(nested_block)
                .map(|id| ws.get_block(id).as_ref());
            let over_bar = after_pipe(
                fresh.unwrap_or(block),
                ws,
                at,
                &flow.within_nests(&site.nests),
            );
            site.after_bar = over_bar.is_some();
            site.piped =
                over_bar.or_else(|| fresh.and_then(|_| piped::block_input(ws, &site.nests)));
        }
        Self::finalize_site(site, context, contents)
    }

    fn read_site<'a>(
        cursor: &CursorSite<'a>,
        ws: &'a StateWorkingSet,
        at: usize,
    ) -> CompletionSite<'a> {
        let frames = cursor.frames.as_slice();
        let mut span = cursor.replace;

        let written_in_condition = matches!(
            cursor.wants,
            Wants::Operand { .. }
                | Wants::Connector { .. }
                | Wants::Unit { .. }
                | Wants::Path
                | Wants::Literal
                | Wants::RowCondition { .. }
        );
        if written_in_condition
            && let Some((call, index)) = cursor.condition
            && let Some(site) = call_site(frames, call)
        {
            let kind = SiteKind::Call {
                site,
                slot: Slot::Positional(index),
                argument: argument_slot(call, at),
            };
            let mut out = CompletionSite::at(at, kind, span);
            if let Wants::Operand { lhs, op } = &cursor.wants {
                out.condition_operand = Operand::of(ws, lhs, *op);
            }
            return out;
        }

        let kind = match &cursor.wants {
            &Wants::Command { scope } => SiteKind::Command {
                node: command_node(frames, at),
                scope,
            },
            &Wants::Call {
                call,
                slot,
                argument,
            } => call_site(frames, call).map_or(SiteKind::File, |site| SiteKind::Call {
                site,
                slot,
                argument,
            }),
            Wants::External { head, .. } => {
                external_of(frames, head).map_or(SiteKind::File, |(call, args)| {
                    let index = args
                        .iter()
                        .position(|a| a.expr().span.touches(at))
                        .unwrap_or(args.len());
                    SiteKind::ExternalArg { call, index }
                })
            }
            Wants::CellPath { path, .. } => match &path.expr {
                Expr::FullCellPath(full) => {
                    span = path.span;
                    SiteKind::CellPath { path: full }
                }
                _ => SiteKind::File,
            },
            Wants::Variable => SiteKind::Variable,
            Wants::Operator { lhs } | Wants::Connector { lhs } | Wants::Unit { lhs, .. } => {
                SiteKind::Operator { lhs }
            }
            Wants::Operand { lhs, op } => {
                Operand::of(ws, lhs, *op).map_or(SiteKind::Literal, SiteKind::Operand)
            }
            Wants::Attribute => SiteKind::AttributeName,
            Wants::AttributableItem => SiteKind::AttributableItem,
            Wants::Comment => SiteKind::Literal,
            Wants::Spec(part) => SiteKind::Spec(part.clone()),
            Wants::Redirection
            | Wants::Path
            | Wants::RecordKey { .. }
            | Wants::RecordValue { .. }
            | Wants::Literal
            | Wants::RowCondition { .. } => match argument_at(frames, at) {
                Some((kind, argument)) => {
                    span = argument;
                    kind
                }
                None if matches!(cursor.wants, Wants::Redirection | Wants::Path) => SiteKind::File,
                None => SiteKind::Literal,
            },
        };
        CompletionSite::at(at, kind, span)
    }

    fn levels<'a>(
        frames: &[Frame<'a>],
        ws: &'a StateWorkingSet,
        at: usize,
        site: &CompletionSite<'a>,
    ) -> Vec<Level<'a>> {
        let own = site.kind.element();
        let innermost = own
            .and_then(|el| frames.iter().position(|f| same_element(f.element, el)))
            .unwrap_or_else(|| frames.len().saturating_sub(1));
        let outer = frames.iter().take(innermost).map(|frame| {
            let el = unwrap_collect(frame.element);
            let descent = descent_expression(el, ws, at).map(|n| n.span);
            Level {
                cursor: level_cursor(el, at),
                element: Some(el),
                descent,
            }
        });
        let element = own.or_else(|| frames.get(innermost).map(|f| unwrap_collect(f.element)));
        outer
            .chain(std::iter::once(Level {
                element,
                ..site.own_context()
            }))
            .collect()
    }

    fn resolve_head_flow<'a>(
        site: &CompletionSite<'a>,
        ws: &StateWorkingSet,
        flow: &Flow<'a>,
    ) -> (Option<Type>, Option<piped::Source>) {
        let resolve = |head: &OperandHead| match head {
            OperandHead::Var(id) => Some(*id),
            OperandHead::Named(name) => site
                .nests
                .iter()
                .rev()
                .flat_map(|n| &n.rows)
                .map(|(id, _)| *id)
                .find(|&id| {
                    ws.get_span_contents(ws.get_variable(id).declaration_span) == name.as_bytes()
                })
                .or_else(|| (name == "in").then_some(nu_protocol::IN_VARIABLE_ID)),
        };
        let var_of = |expr: &Expression| match expr.expr {
            Expr::Var(id) => Some(id),
            _ => None,
        };
        let var_id = match (&site.condition_operand, &site.kind) {
            (Some(Operand { head, .. }), _) | (None, SiteKind::Operand(Operand { head, .. })) => {
                resolve(head)
            }
            (None, SiteKind::CellPath { path }) => var_of(&path.head),
            (None, SiteKind::Operator { lhs }) => match &lhs.expr {
                Expr::FullCellPath(p) => var_of(&p.head),
                _ => None,
            },
            _ => None,
        };
        let Some(var_id) = var_id else {
            return (None, None);
        };
        let decl_span = ws.get_variable(var_id).declaration_span;
        let synthetic_in = decl_span.start == decl_span.end;
        let ids = [
            Some(var_id),
            synthetic_in.then_some(nu_protocol::IN_VARIABLE_ID),
        ];
        let rows = ids
            .into_iter()
            .flatten()
            .find_map(|id| piped::rows_named(ws, &site.nests, id))
            .or_else(|| flow.within_nests(&site.nests).held(var_id, piped::BODIES))
            .filter(|r| !piped::is_unknown(r))
            .map(|rows| {
                let in_where = site.nests.iter().any(|nest| {
                    let Expr::Collect(id, inner) = &nest.element.expr else {
                        return false;
                    };
                    let same_var =
                        *id == var_id || synthetic_in || var_id == nu_protocol::IN_VARIABLE_ID;
                    let Expr::Call(c) = &inner.expr else {
                        return false;
                    };
                    same_var && ws.get_decl(c.decl_id).name() == "where"
                });
                if in_where { piped::row_of(&rows) } else { rows }
            });
        let prior = ids
            .into_iter()
            .flatten()
            .find_map(|id| piped::rows_source(&site.nests, id));
        (rows, prior)
    }

    fn finalize_site<'a>(
        mut site: CompletionSite<'a>,
        context: &Context,
        contents: &'a str,
    ) -> CompletionSite<'a> {
        let token_start = context.relative(site.span.start);
        site.typed_prefix = contents
            .get(token_start..context.buffer.len())
            .map_or(Cow::Borrowed(""), Cow::Borrowed);
        site.cursor = context.absolute_cursor();
        site
    }

    fn awaits_column(site: &CompletionSite, context: &Context) -> bool {
        let Some(condition) = site.kind.call_site().and_then(|cs| {
            cs.call.arguments.iter().rev().find_map(|arg| match arg {
                Argument::Positional(Expression {
                    expr: Expr::RowCondition(_),
                    span,
                    ..
                }) => Some(*span),
                _ => None,
            })
        }) else {
            return true;
        };
        let typed = context
            .working_set
            .get_span_contents(Span::new(condition.start, site.cursor.max(condition.start)))
            .trim_ascii();
        let last = typed
            .rsplit(u8::is_ascii_whitespace)
            .next()
            .unwrap_or_default();
        typed.is_empty() || [&b"and"[..], b"or", b"xor", b"not"].contains(&last)
    }

    fn value_sources<'a>(
        &self,
        custom: Option<Completion>,
        slot: ArgValueCompletion<'a>,
        context: &Context<'a>,
        sig: &Signature,
        need_fallback: bool,
    ) -> Vec<Source<'a>> {
        let ws = context.working_set;
        let closed_custom = matches!(
            &custom,
            Some(
                Completion::List(_)
                    | Completion::Builtin(
                        BuiltinCompletion::Command(_)
                            | BuiltinCompletion::EnvVar
                            | BuiltinCompletion::Column
                            | BuiltinCompletion::Process
                            | BuiltinCompletion::ModuleExports
                    )
            )
        );
        let mut sources = match custom {
            Some(Completion::Builtin(kind)) => match kind {
                BuiltinCompletion::NuFile(file) => {
                    vec![Source::Modules(file), Source::ModuleFiles(file)]
                }
                BuiltinCompletion::ModuleExports => vec![slot.module_exports(context)],
                BuiltinCompletion::EnvVar => vec![Source::EnvVars],
                BuiltinCompletion::Overlay => vec![Source::Overlays],
                BuiltinCompletion::Command(CommandNames::Internal)
                    if let Some((parent, start)) = slot.earlier_words(ws) =>
                {
                    vec![Source::Subcommands { parent, start }]
                }
                BuiltinCompletion::Column => vec![Source::Columns],
                BuiltinCompletion::Process => vec![Source::System(System::Processes)],
                BuiltinCompletion::Command(commands) => {
                    let scope = match commands {
                        CommandNames::Internal => CommandScope::InternalsOnly,
                        CommandNames::All => CommandScope::All,
                    };
                    vec![Source::Commands {
                        scope,
                        quoted: true,
                        parents: &[],
                    }]
                }
                BuiltinCompletion::Path(arg) => vec![Source::Paths {
                    directories: arg.directories(),
                }],
            },
            Some(Completion::Command(id)) => match UserCompletion::parameter(ws, id) {
                Some(completer) => vec![Source::Custom(completer)],
                None => {
                    let name = ws.get_decl(id).name();
                    log::error!("`{name}` cannot be used as a completer: it runs no block");
                    vec![Source::Nothing]
                }
            },
            Some(Completion::List(list)) => vec![Source::List(list)],
            Some(Completion::Table(_) | Completion::Delegation(_)) | None => Vec::new(),
        };

        sources.extend(self.command_wide(sig, ws).map(Source::CommandWide));
        let keywords = slot.keywords();
        if !keywords.is_empty() {
            sources.push(Source::List(nu_utils::NuCow::Owned(keywords)));
        }
        let columns = slot.names_columns();
        let declared_by_user = matches!(
            ws.get_decl(slot.call.decl_id).command_type(),
            CommandType::Custom | CommandType::External | CommandType::Alias
        );
        let fallback_paths = need_fallback
            && declared_by_user
            && (slot.declared_shape.is_some() || sig.allows_unknown_args);
        let files = (!closed_custom)
            .then(|| slot.path_source(fallback_paths))
            .flatten();
        sources.push(Source::Dynamic(slot));
        if columns {
            sources.push(Source::Columns);
        } else {
            sources.extend(files);
        }
        sources
    }

    /// How the words written from `command_start` to `cursor` go on to name a command. Their
    /// `head` is what the parser read as the command, which is `resolved` where it names one,
    /// by the name it is known as.
    fn subcommand_suggestions(
        &self,
        context: &Context,
        command_start: usize,
        cursor: usize,
        head: Span,
        resolved: Option<&str>,
    ) -> GoesOn {
        if cursor <= command_start {
            return GoesOn::Subcommands(Vec::new());
        }
        let named = |parents: &[&str]| {
            let scope = CommandScope::InternalsOnly;
            let source = Source::Commands {
                scope,
                quoted: false,
                parents,
            };
            ask([source], &context.token(Span::new(command_start, cursor)))
        };
        let typed = span_str(context.working_set, head);
        let parents: Vec<&str> = [Some(typed.as_ref()), resolved]
            .into_iter()
            .flatten()
            .filter(|p| !p.trim_ascii().is_empty())
            .collect();
        let subcommands = if parents.is_empty() {
            Vec::new()
        } else {
            named(&parents)
        };
        if resolved.is_some() || !subcommands.is_empty() {
            GoesOn::Subcommands(subcommands)
        } else {
            GoesOn::Corrections(named(&[]))
        }
    }

    fn command_wide(&self, sig: &Signature, ws: &StateWorkingSet) -> Option<UserCompletion> {
        match sig.complete {
            Some(CommandWideCompleter::Command(id)) => UserCompletion::command(ws, id),
            Some(CommandWideCompleter::External) => self
                .external_completer()
                .map(|c| UserCompletion::closure(ws, &c)),
            None => None,
        }
    }

    /// The request for `text`, the line up to the cursor, which starts at `offset` in the spans of
    /// `working_set`.
    pub(crate) fn request<'a>(
        &'a self,
        working_set: &'a StateWorkingSet,
        text: &'a str,
        offset: usize,
    ) -> Request<'a> {
        Request {
            engine: self,
            working_set,
            offset,
            buffer: text,
            after: "",
        }
    }

    /// What `request` asks, asked of this engine.
    pub(crate) fn asked<'a>(&'a self, request: &Request<'a>) -> Request<'a> {
        Request {
            engine: self,
            ..*request
        }
    }

    /// What the line editor says on its hint line beside the completions: why nothing matched
    /// only when nothing is `offered`.
    pub fn message(&self, offered: bool) -> Option<String> {
        self.notice.take_beside(offered)
    }
}

pub struct NuCompleter {
    asker: Asker,
    cache: CompletionCache,
    history: Option<HistoryReader>,
    learned: bool,
    /// The line editor's wake: with it the worker wakes the editor for each answer, and the
    /// editor sleeps instead of asking on a timer.
    wake: Option<Wake>,
    worker: Option<Worker>,
    /// The suggestions the editor was last given as final, and the line they were made for.
    shown: Option<(CompletionOrigin, Suggestions)>,
    ready: Option<Answered>,
    picked: Option<(CompletionQuery, Suggestions)>,
    terminal_taken: TerminalTaken,
    /// Whether the editor reads on while the worker answers, `completions.background`. Without
    /// it, Tab is answered here before the editor takes the next key.
    background: bool,
}

/// What makes the engine of each line the editor asks about: the completer has one for the
/// questions it answers itself, and its worker another.
#[derive(Clone)]
struct Asker {
    /// The engine state of the line last completed, with the modules it names.
    loader: Loader,
    stack: Arc<Stack>,
    view: CacheView,
    parse_cache: Option<LineParseCache>,
    include_blocked: bool,
}

impl Asker {
    /// An engine for the line last loaded, which has the `terminal` or leaves it to the line
    /// editor, which then shows what its sources print above the prompt.
    fn engine(&self, terminal: Terminal, usage: Option<Arc<UsageIndex>>) -> CompletionEngine<'_> {
        let loaded = &self.loader.loaded;
        let engine_state = match terminal {
            Terminal::Held => loaded,
            Terminal::Left => loaded.routed(),
        };
        CompletionEngine {
            usage,
            cache: self.view.clone(),
            parse_cache: self.parse_cache.clone(),
            include_blocked: self.include_blocked,
            ..CompletionEngine::isolated(engine_state, Arc::clone(&self.stack), terminal)
        }
    }
}

/// An answer for a line: its suggestions, and whether more are to come.
type Answered = (CompletionQuery, Suggestions, bool);

/// A question for the worker: its number, the line, how the commands of the history are used,
/// and the job that the line editor counts as running until the last answer is sent, which holds
/// what the completion prints until the editor can show it above the prompt.
type Question = (u64, CompletionQuery, Option<Arc<UsageIndex>>, RunningJob);

struct Worker {
    requests: mpsc::Sender<Question>,
    /// The answers, each with the number of the question it answers.
    answers: mpsc::Receiver<(u64, Answered)>,
    /// The question asked last, by its number, until its last answer comes. A line asked
    /// again is another question, which an answer to the one before does not answer.
    pending: Option<(u64, CompletionQuery)>,
    /// How many questions it was asked.
    asked: u64,
}

fn is_decl(loaded: &Loaded) -> impl Fn(&str) -> bool + use<> {
    let loaded = loaded.clone();
    move |name| loaded.find_decl(name.as_bytes(), &[]).is_some()
}

impl NuCompleter {
    pub fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>) -> Self {
        Self::with_cache(engine_state, stack, CompletionCache::default())
    }

    pub(crate) fn with_cache(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        cache: CompletionCache,
    ) -> Self {
        let env = CacheEnv::of(&engine_state, &stack);
        let completions = &stack.get_config(&engine_state).completions;
        cache.set_capacity(completions.cache.answers.try_into().unwrap_or(0));
        let background = completions.background;
        Self {
            asker: Asker {
                loader: Loader::new(engine_state, None),
                stack,
                view: CacheView::new(cache.clone(), env),
                parse_cache: None,
                include_blocked: false,
            },
            history: None,
            cache,
            learned: false,
            wake: None,
            worker: None,
            shown: None,
            ready: None,
            picked: None,
            terminal_taken: TerminalTaken::default(),
            background,
        }
    }

    /// Give this completer the signal it marks when an `@interactive` completer runs.
    #[must_use]
    pub(crate) fn with_terminal_taken(mut self, terminal_taken: TerminalTaken) -> Self {
        self.terminal_taken = terminal_taken;
        self
    }

    /// Complete each line with the completion modules it names, from `on_demand`.
    #[must_use]
    pub(crate) fn loading_on_demand(mut self, on_demand: Arc<OnDemand>) -> Self {
        self.asker.loader.on_demand = Some(on_demand);
        self
    }

    /// Wake the line editor, through its [`Reedline::wake`](reedline::Reedline::wake), whenever
    /// a background completion has something to show.
    #[must_use]
    pub fn waking(mut self, wake: Wake) -> Self {
        self.wake = Some(wake);
        self
    }

    #[must_use]
    pub fn share_parse_of(mut self, highlighter: &NuHighlighter) -> Self {
        self.asker.parse_cache = Some(highlighter.parse_cache());
        self
    }

    #[must_use]
    pub(crate) fn with_parse_cache(mut self, cache: LineParseCache) -> Self {
        self.asker.parse_cache = Some(cache);
        self
    }

    #[must_use]
    pub(crate) fn with_history_reader(mut self, reader: Option<HistoryReader>) -> Self {
        self.history = reader;
        self
    }

    #[must_use]
    pub fn with_blocked_items(mut self, include_blocked: bool) -> Self {
        self.asker.include_blocked = include_blocked;
        self
    }

    pub fn learn_usage(&mut self, history: &dyn reedline::History) {
        self.learned = true;
        self.cache
            .learn_usage_from(history, is_decl(&self.asker.loader.loaded));
    }

    fn engine(&self, terminal: Terminal) -> CompletionEngine<'_> {
        self.asker.engine(terminal, self.cache.usage())
    }

    /// The one answer to a question of the line editor that is answered on its own thread, with
    /// the terminal.
    fn answer_here(&self, query: &CompletionQuery) -> Suggestions {
        let engine = self.engine(Terminal::Held).for_editor();
        engine.settled(|| engine.answer(query)).1.items
    }

    fn spawn_worker(&self) -> Option<Worker> {
        let (requests, request_rx) = mpsc::channel::<Question>();
        let (answer_tx, answers) = mpsc::channel();
        let (mut asker, wake) = (self.asker.clone(), self.wake.clone());
        std::thread::Builder::new()
            .name("completion worker".into())
            .stack_size(super::EVALUATION_STACK_SIZE)
            .spawn(move || {
                let newer = RefCell::new(None);
                while let Some(mut request) = newer.take().or_else(|| request_rx.recv().ok()) {
                    while let Ok(next) = request_rx.try_recv() {
                        request = next;
                    }
                    let (asked, query, usage, running) = request;
                    let mut running = Some(running);
                    asker.loader.load(query.typed(), Wait::Yes);
                    let mut gone = false;
                    asker
                        .engine(Terminal::Left, usage)
                        .for_editor()
                        .answer_streaming(
                            &query,
                            STREAM_SLICE,
                            |answer, more| {
                                // The job ends before its last answer is sent, so that what it
                                // printed is shown once the editor sees the answer.
                                if !more {
                                    running.take();
                                }
                                let answered = (query.clone(), answer.items, more);
                                gone = answer_tx.send((asked, answered)).is_err();
                                if !gone && let Some(wake) = &wake {
                                    wake.wake();
                                }
                                !gone
                            },
                            || match request_rx.try_recv() {
                                Ok(req) => {
                                    *newer.borrow_mut() = Some(req);
                                    true
                                }
                                Err(mpsc::TryRecvError::Empty) => false,
                                Err(mpsc::TryRecvError::Disconnected) => true,
                            },
                        );
                    if gone {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Worker {
            requests,
            answers,
            pending: None,
            asked: 0,
        })
    }

    fn drain_answers(&mut self) -> bool {
        let mut arrived = false;
        while let Some(worker) = self.worker.as_mut() {
            match worker.answers.try_recv() {
                Ok((asked, (query, items, more))) => {
                    if worker
                        .pending
                        .as_ref()
                        .is_some_and(|(pending, _)| *pending == asked)
                    {
                        arrived = true;
                        if !more {
                            worker.pending = None;
                        }
                        self.ready = Some((query, items, more));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                // A worker that ended without answering, as one that panicked does, is gone,
                // and the next question starts another rather than waiting on it.
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    break;
                }
            }
        }
        arrived
    }

    pub fn is_interactive_at(&self, line: &str, pos: usize) -> bool {
        self.engine(Terminal::Held)
            .interactive_completer_at(line, pos)
    }

    pub fn complete_blocking(&mut self, line: &str, pos: usize) -> Suggestions {
        self.complete_blocking_with_message(line, pos).0
    }

    pub fn complete_for_editor(
        &mut self,
        line: &str,
        pos: usize,
        wanted: impl Fn() -> bool,
    ) -> Suggestions {
        let query = CompletionQuery::new(line, pos);
        self.asker.loader.load(query.typed(), Wait::Yes);
        let mut answered = None;
        self.engine(Terminal::Left).for_editor().answer_streaming(
            &query,
            STREAM_SLICE,
            |answer, more| {
                let keep_waiting = more && answer.items.is_empty();
                if !keep_waiting {
                    answered = Some(answer);
                }
                keep_waiting
            },
            || !wanted(),
        );
        answered.map(|a| a.items).unwrap_or_default()
    }

    pub fn complete_blocking_with_message(
        &mut self,
        line: &str,
        pos: usize,
    ) -> (Suggestions, Option<String>) {
        let query = CompletionQuery::new(line, pos);
        self.asker.loader.load(query.typed(), Wait::Yes);
        let terminal = match self.is_interactive_at(query.typed(), query.cursor()) {
            true => Terminal::Held,
            false => Terminal::Left,
        };
        let mut last = None;
        self.engine(terminal).answer_streaming(
            &query,
            RUN_LIMIT,
            |answer, _| {
                last = Some(answer);
                true
            },
            || false,
        );
        last.map_or_else(|| (Suggestions::default(), None), |a| (a.items, a.message))
    }
}

impl ReedlineCompleter for NuCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        if !self.learned {
            self.learned = true;
            self.cache
                .learn_usage(self.history.as_ref(), is_decl(&self.asker.loader.loaded));
        }
        let query = CompletionQuery::new(line, pos);
        let origin = CompletionOrigin::new(line, pos);
        // What has landed, for the questions answered here; the worker waits for the rest.
        self.asker.loader.load(query.typed(), Wait::No);
        self.drain_answers();
        if let Some((picked, items)) = &self.picked
            && *picked == query
        {
            return CompletionResult::fresh(items.clone());
        }
        if let Some((_, items, more)) = self.ready.take_if(|(ready, ..)| *ready == query) {
            if more {
                self.ready = Some((query, items.clone(), true));
                return CompletionResult::stale_or_pending(items, origin);
            }
            self.shown = Some((origin, items.clone()));
            return CompletionResult::fresh(items);
        }

        let interactive = self.is_interactive_at(query.typed(), query.cursor());
        if interactive || !self.background {
            let taken = interactive.then(|| self.terminal_taken.take());
            let items = self.answer_here(&query);
            drop(taken);
            self.picked = (!items.is_empty()).then(|| (query, items.clone()));
            self.shown = Some((origin, items.clone()));
            return CompletionResult::fresh(items);
        }

        if self.worker.is_none() {
            self.worker = self.spawn_worker();
        }
        let usage = self.cache.usage();
        let Some(worker) = self.worker.as_mut() else {
            return CompletionResult::fresh(self.answer_here(&query));
        };
        if worker
            .pending
            .as_ref()
            .is_none_or(|(_, pending)| *pending != query)
        {
            let running = self.asker.loader.loaded.job_output.job_running();
            worker.asked += 1;
            let question = (worker.asked, query.clone(), usage, running);
            if worker.requests.send(question).is_ok() {
                self.ready = None;
                worker.pending = Some((worker.asked, query));
            } else {
                self.worker = None;
            }
        }
        // What was shown stands for the line it was made for, which the editor compares with
        // the line on screen before it takes anything from it.
        match &self.shown {
            Some((made_for, items)) => {
                CompletionResult::stale_or_pending(items.clone(), made_for.clone())
            }
            None => CompletionResult::Pending,
        }
    }

    fn poll_completion(&mut self) -> CompletionStatus {
        let arrived = self.drain_answers();
        match self.worker.as_ref() {
            Some(_) if arrived => CompletionStatus::Ready,
            Some(worker) if worker.pending.is_some() => match self.wake {
                Some(_) => CompletionStatus::WillWake,
                None => CompletionStatus::Pending,
            },
            _ => CompletionStatus::Idle,
        }
    }
}

#[cfg(test)]
#[path = "completer_tests.rs"]
mod completer_tests;
