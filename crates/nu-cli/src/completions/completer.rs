use crate::completions::{
    ArgValueCompletion, CommandScope, CompletionOptions, Details, EVALUATION_STACK_SIZE, HelpAt,
    HelpFor, SemanticSuggestion, Slot, Source, System, ask, ask_fallback,
    base::to_reedline_span,
    cache::{CacheEnv, CacheView, CompletionCache},
    command_completions::{self, executable_files},
    condition,
    delegation::{self, Delegation, Sources, Wrapper},
    piped::{self, Flow, Nest},
    placeholder,
    trace::Trace,
    usage::{HistoryReader, UsageIndex},
};
use crate::signature_help::SignatureLabel;
use crate::syntax_highlight::{LineParseCache, NuHighlighter};
use nu_parser::{FlatShape, parse, parse_shorter_head_reading};
use nu_protocol::{
    BlockId, BuiltinCompletion, CommandWideCompleter, Completion, Config, DeclId, Flag, Record,
    Signature, Span, SuggestionKind, SyntaxShape, Type, Value, VarId,
    ast::{
        Argument, AttributeBlock, Block, Call, Comparison, Expr, Expression, ExternalArgument,
        FlagRef, FullCellPath, Operator, PathMember, PipelineRedirection, RedirectionTarget,
        Traverse,
    },
    engine::{ArgType, Closure, Command, CommandType, EngineState, Stack, StateWorkingSet},
};

use reedline::{
    Completer as ReedlineCompleter, Completions, History, Opening, Preview, Reply, Request,
    Suggestion,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread;

/// A shared list of suggestions, as the cache keeps it.
pub(crate) type Suggestions = Arc<[Suggestion]>;
use std::{borrow::Cow, ops::ControlFlow};
use strum::IntoEnumIterator;

use super::custom_completions::{DeclaredInputs, UserCompletion, completer_input};
use super::taking;

fn find_pipeline_element_by_position<'a>(
    expr: &'a Expression,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> ControlFlow<Option<&'a Expression>> {
    if !expr.span.contains(pos) && expr.span.end != pos {
        return ControlFlow::Break(None);
    }

    let recurse = |e: &'a Expression| find_pipeline_element_by_position(e, working_set, pos);
    let found = |x| ControlFlow::Break(Some(x));
    let or_self = |opt: Option<&'a Expression>| opt.map_or(found(expr), found);

    match &expr.expr {
        Expr::RowCondition(block_id)
        | Expr::Subexpression(block_id)
        | Expr::Block(block_id)
        | Expr::Closure(block_id) => {
            let block = working_set.get_block(*block_id);
            check_redirection_in_block(block, pos).map_or(ControlFlow::Continue(()), found)
        }
        Expr::Call(call) => or_self(
            call.arguments
                .iter()
                .find_map(|arg| arg.expr().and_then(|e| e.find_map(working_set, &recurse))),
        ),
        Expr::ExternalCall(head, arguments) => or_self(
            arguments
                .iter()
                .find_map(|arg| arg.expr().find_map(working_set, &recurse))
                .or_else(|| {
                    // `touches` includes the head's trailing edge (#7648).
                    touches(head.span, pos)
                        .then(|| head.as_ref().find_map(working_set, &recurse))
                        .flatten()
                }),
        ),
        Expr::BinaryOp(lhs, _, rhs) => or_self(
            lhs.find_map(working_set, &recurse)
                .or_else(|| rhs.find_map(working_set, &recurse)),
        ),
        Expr::FullCellPath(fcp) => {
            // `use std/util [E, T⌶`: the import list is the enclosing call's slot.
            if touches(fcp.head.span, pos) && matches!(fcp.head.expr, Expr::List(_)) {
                return ControlFlow::Continue(());
            }
            // A column named bare in a row condition (`size` in `where size`) is `$it.size`: the
            // variable is written nowhere, so it has the span of the member.
            if fcp
                .tail
                .first()
                .is_some_and(|member| member.span() == fcp.head.span)
            {
                return found(expr);
            }
            or_self(fcp.head.find_map(working_set, &recurse))
        }
        Expr::Var(_) => found(expr),
        Expr::AttributeBlock(ab) => or_self(
            ab.attributes
                .iter()
                .map(|attr| &attr.expr)
                .chain(std::iter::once(ab.item.as_ref()))
                .find_map(|e| e.find_map(working_set, &recurse)),
        ),
        _ => ControlFlow::Continue(()),
    }
}

/// True if expr owns trailing gap after its span.
/// Whether the text from `start` to the cursor `position` ends with an operator and a space, so
/// that what comes next is the value it works on: `1 > ⌶`, `$in.size + ⌶`.
fn awaits_operand(working_set: &StateWorkingSet, start: usize, position: usize) -> bool {
    const OPERATORS: &[&str] = &[
        "==",
        "!=",
        "<",
        "<=",
        ">",
        ">=",
        "=~",
        "!~",
        "+",
        "-",
        "*",
        "/",
        "//",
        "**",
        "++",
        "mod",
        "and",
        "or",
        "xor",
        "in",
        "not-in",
        "has",
        "not-has",
        "starts-with",
        "ends-with",
        "bit-and",
        "bit-or",
        "bit-xor",
        "bit-shl",
        "bit-shr",
        "=",
        "+=",
        "-=",
        "*=",
        "/=",
        "++=",
        "not",
        "!",
    ];
    if position <= start {
        return false;
    }
    let text = working_set.get_span_contents(Span::new(start, position));
    let text = String::from_utf8_lossy(text);
    text.ends_with(char::is_whitespace)
        && text
            .split_whitespace()
            .last()
            .is_some_and(|word| OPERATORS.contains(&word))
}

/// The cell path compared, the comparison, and the right-hand side typed so far, where `cursor` is
/// after the operator of the last comparison of the expression `term` and its right-hand side
/// is still being written (`$row.size > ⌶`, `$a.type == fi⌶`, `$a.x == 1 and $a.y != ⌶`).
fn awaited_comparison<'a>(
    working_set: &StateWorkingSet,
    term: &'a Expression,
    cursor: usize,
) -> Option<(&'a FullCellPath, Comparison, &'a Expression)> {
    // An operator that is not followed by anything is garbage to the parser, so it is read from
    // its text.
    let text = |expression: &Expression| working_set.get_span_contents(expression.span);
    let comparison = |operator: &Expression| match operator.expr {
        Expr::Operator(Operator::Comparison(comparison)) => Some(comparison),
        Expr::Garbage => Comparison::iter().find(|c| c.as_str().as_bytes() == text(operator)),
        _ => None,
    };
    let boolean = |operator: &Expression| match operator.expr {
        Expr::Operator(Operator::Boolean(_)) => true,
        Expr::Garbage => [&b"and"[..], b"or", b"xor"].contains(&text(operator)),
        _ => false,
    };
    // The last comparison: past the right-hand side of each `and`, `or` and `xor`.
    let mut term = term;
    loop {
        match &term.expr {
            Expr::BinaryOp(_, operator, rhs) if boolean(operator) => term = rhs,
            Expr::UnaryNot(inner) => term = inner,
            _ => break,
        }
    }
    let Expr::BinaryOp(lhs, operator, rhs) = &term.expr else {
        return None;
    };
    let comparison = comparison(operator)?;
    // The value is being typed, or is still to be: not one that is finished.
    let open = matches!(rhs.expr, Expr::Garbage) || rhs.span.end >= cursor;
    let Expr::FullCellPath(path) = &lhs.expr else {
        return None;
    };
    (cursor > operator.span.end && open).then_some((path.as_ref(), comparison, rhs.as_ref()))
}

/// `found` without what the call has been given already: the columns before the cursor in
/// `select name type ⌶`, and the flags in `ls -a -⌶` of a command that takes a flag once. A word
/// a rest parameter could take twice is still there to type.
fn leave_out_what_is_written(
    found: &mut Vec<SemanticSuggestion>,
    site: &CompletionSite,
    call: &Call,
    signature: &Signature,
    working_set: &StateWorkingSet,
    offset: usize,
) {
    // A completer for the whole command knows what the command's arguments can repeat, and
    // short of the end of the call the word at the cursor may be one being changed.
    if signature.complete.is_some() || site.span.end < call.span().end {
        return;
    }
    let before = |span: Span| span.end <= site.span.start;
    let text = |span: Span| String::from_utf8_lossy(working_set.get_span_contents(span));
    match &site.kind {
        SiteKind::Positional { sig_positional, .. }
            if *sig_positional
                >= signature.required_positional.len() + signature.optional_positional.len() =>
        {
            let given: Vec<_> = (call.arguments.iter())
                .filter(|argument| {
                    matches!(argument, Argument::Positional(_) | Argument::Unknown(_))
                })
                .map(Argument::span)
                .filter(|span| before(*span))
                .map(|span| text(span).trim_matches(['\'', '"', '`']).to_owned())
                .collect();
            // A completer that says what it replaces has placed its answer itself.
            let token = to_reedline_span(site.span, offset);
            found.retain(|item| {
                item.suggestion.span != token || !given.contains(&item.suggestion.value)
            });
        }
        SiteKind::FlagName { .. } if !signature.allows_unknown_args => {
            let given: Vec<_> = (call.arguments.iter())
                .filter_map(|argument| match argument {
                    Argument::Named(named) if before(argument.span()) => {
                        find_flag(signature, FlagRef::from_named(&named.0, named.1.as_ref()))
                    }
                    _ => None,
                })
                .collect();
            found.retain(|item| {
                let value = item.suggestion.value.trim_start_matches('-');
                !given.iter().any(|flag| {
                    flag.long == value || flag.short.is_some_and(|short| value == short.to_string())
                })
            });
        }
        _ => {}
    }
}

/// Whether the cursor is in a row condition, as far as its words can be read: what comes after
/// `&&` in one reads to the parser as a command of its own.
pub(super) fn in_a_condition(block: &Block, working_set: &StateWorkingSet, cursor: usize) -> bool {
    condition_start(block, working_set, cursor).is_some_and(|start| {
        condition::read(working_set.get_span_contents(Span::new(start, cursor))).is_some()
    })
}

/// Where the row condition the cursor is in starts: the innermost that the cursor is in or that
/// nothing but space comes after, up to the cursor.
fn condition_start(block: &Block, working_set: &StateWorkingSet, cursor: usize) -> Option<usize> {
    let mut conditions = Vec::new();
    block.flat_map(
        working_set,
        &|expr: &Expression| match expr.expr {
            Expr::RowCondition(_) => vec![expr.span],
            _ => vec![],
        },
        &mut conditions,
    );
    (conditions.into_iter())
        .filter(|span| span.start <= cursor)
        .filter(|span| {
            // The parser stops short of what it cannot read, `= ` and `&& ` among it.
            cursor <= span.end
                || !working_set
                    .get_span_contents(Span::new(span.end, cursor))
                    .iter()
                    .any(|c| matches!(c, b')' | b']' | b'}' | b';'))
        })
        .map(|span| span.start)
        .max()
}

/// Whether `expression` is a string whose closing quote has not been typed yet.
fn is_unclosed_string(working_set: &StateWorkingSet, expression: &Expression) -> bool {
    if !matches!(
        expression.expr,
        Expr::String(_) | Expr::StringInterpolation(_) | Expr::GlobInterpolation(..)
    ) {
        return false;
    }
    let text = working_set.get_span_contents(expression.span);
    let text = text.strip_prefix(b"$").unwrap_or(text);
    let Some((&quote, rest)) = text.split_first() else {
        return false;
    };
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return false;
    }
    // A quote the text ends with closes it unless a backslash escapes it.
    let escapes = rest
        .iter()
        .rev()
        .skip(1)
        .take_while(|&&b| b == b'\\')
        .count();
    !(rest.last() == Some(&quote) && (quote != b'"' || escapes % 2 == 0))
}

/// The variable, the members after it and the comparison of the last comparison in `text`, which
/// ends in the value being typed (`if $row.size > 1`, `while $x.a == `), as written.
fn typed_comparison(text: &str) -> Option<(String, Vec<PathMember>, Comparison)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    // The operator is the last word, or the one before the value being typed.
    let at = match text.ends_with(char::is_whitespace) {
        true => words.len().checked_sub(1)?,
        false => words.len().checked_sub(2)?,
    };
    let operator = *words.get(at)?;
    let comparison = Comparison::iter().find(|c| c.as_str() == operator)?;
    let path = words.get(at.checked_sub(1)?)?.strip_prefix('$')?;
    let mut parts = path.split('.');
    let name = parts.next().filter(|name| !name.is_empty())?;
    let members = parts
        .map(|member| match member.parse() {
            Ok(index) => PathMember::int(index, false, Span::unknown()),
            Err(_) => PathMember::string(
                member.to_owned(),
                false,
                nu_protocol::casing::Casing::Sensitive,
                Span::unknown(),
            ),
        })
        .collect();
    Some((name.to_owned(), members, comparison))
}

/// Whether `token` is the operator of a redirection (`out> `, `e>>`, `o+e>`), which the parser
/// takes for a word until its target is there.
fn is_redirection(token: &[u8]) -> bool {
    let stream = token
        .strip_suffix(b">>")
        .or_else(|| token.strip_suffix(b">"));
    stream.is_some_and(|stream| {
        matches!(
            stream,
            b"" | b"o" | b"out" | b"e" | b"err" | b"o+e" | b"out+err" | b"e+o" | b"err+out"
        )
    })
}

/// Whether `expr` is an assignment (`$x = 1`, `$x += 1`).
fn is_assignment(expr: &Expr) -> bool {
    matches!(expr, Expr::BinaryOp(_, operator, _)
        if matches!(operator.expr, Expr::Operator(Operator::Assignment(_))))
}

/// Whether `expr` is a finished operation, such as `2 + 3` or `not $x`, which another operator may
/// follow: the result of an operation is an operand like any other.
fn finishes_operand(expr: &Expr) -> bool {
    match expr {
        Expr::BinaryOp(_, _, rhs) => !is_assignment(expr) && !matches!(rhs.expr, Expr::Garbage),
        Expr::UnaryNot(inner) => !matches!(inner.expr, Expr::Garbage),
        _ => false,
    }
}

fn owns_trailing_gap(expr: &Expr) -> bool {
    match expr {
        // An element collected for the `$in` it uses is the call inside.
        Expr::Collect(_, inner) => owns_trailing_gap(&inner.expr),
        expr => matches!(
            expr,
            Expr::Call(_) | Expr::ExternalCall(_, _) | Expr::AttributeBlock(_)
        ),
    }
}

/// Whether `pos` is inside `span` or at its trailing edge.
pub(crate) fn touches(span: Span, position: usize) -> bool {
    span.contains(position) || span.end == position
}

/// The block a nesting expression runs.
fn nested_block(expr: &Expression) -> Option<BlockId> {
    match expr.expr {
        Expr::RowCondition(block_id)
        | Expr::Subexpression(block_id)
        | Expr::Block(block_id)
        | Expr::Closure(block_id) => Some(block_id),
        _ => None,
    }
}

/// The nesting expression the cursor descends into from `element`.
fn descent_expression<'a>(
    element: &'a Expression,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<&'a Expression> {
    element.find_map(working_set, &|expr: &'a Expression| {
        if !touches(expr.span, pos) {
            // Skip this subtree; the caller keeps searching its siblings.
            return ControlFlow::Break(None);
        }
        match nested_block(expr) {
            Some(_) => ControlFlow::Break(Some(expr)),
            None => ControlFlow::Continue(()),
        }
    })
}

/// The block the cursor descends into from `element`, and its span.
fn descent_from<'a>(
    element: &'a Expression,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<(BlockId, Span)> {
    let expression = descent_expression(element, working_set, pos)?;
    Some((nested_block(expression)?, expression.span))
}

/// The element the cursor is on; a trailing gap belongs to the last.
fn element_at<'a>(
    block: &'a Block,
    working_set: &StateWorkingSet,
    pos: usize,
) -> Option<&'a Expression> {
    block
        .pipelines
        .iter()
        .flat_map(|pipeline| &pipeline.elements)
        .map(|element| &element.expr)
        .find(|expr| touches(expr.span, pos))
        .or_else(|| trailing_gap_element(block, working_set, pos))
}

/// An element enclosing the cursor, the span of the nesting expression the cursor descends into
/// from it, and the block that holds it.
type Enclosing<'a> = (&'a Expression, Option<Span>, &'a Block);

/// The block the cursor is in at the start of a statement of it: right after the opening of a
/// closure, a block or a subexpression (and its parameters), or after a pipe or a semicolon in
/// it, where there is no element for the cursor to be in. A command goes there.
fn fresh_command_in<'a>(
    chain: &[Enclosing<'a>],
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<&'a Block> {
    let &(element, Some(_), _) = chain.last()? else {
        return None;
    };
    let nested = descent_expression(element, working_set, pos)?;
    let (Expr::Closure(id) | Expr::Block(id) | Expr::Subexpression(id)) = nested.expr else {
        return None;
    };
    if pos <= nested.span.start {
        return None;
    }
    // After the opening bracket, and the parameters of a closure (which are still being typed
    // if they are not closed).
    let text = working_set.get_span_contents(Span::new(nested.span.start + 1, pos));
    let text = String::from_utf8_lossy(text);
    let text = text.as_ref();
    let body = match text.trim_start().strip_prefix('|') {
        Some(rest) => rest.split_once('|')?.1,
        None => text,
    };
    // A brace may open a record, a command is not meant right against it: a gap, or a pipe or a
    // semicolon after a statement, makes a statement of its own.
    let starts = body.trim().is_empty()
        && (matches!(nested.expr, Expr::Subexpression(_)) || body.ends_with(char::is_whitespace));
    (starts || body.trim_end().ends_with(['|', ';'])).then(|| working_set.get_block(id).as_ref())
}

/// What flows into a command begun right after a pipe (`ls | ⌶`): what the last pipeline of
/// `block` leaves flowing, when only that pipe lies between its end and the cursor.
fn after_pipe(
    block: &Block,
    working_set: &StateWorkingSet,
    cursor: usize,
    flow: &Flow,
) -> Option<Type> {
    let pipeline = block.pipelines.last()?;
    let end = pipeline.elements.last()?.expr.span.end;
    let gap = working_set.get_span_contents(Span::new(end, cursor.max(end)));
    (gap.trim_ascii() == b"|")
        .then(|| flow.flowing_into(&pipeline.elements, pipeline.elements.len()))
        .flatten()
}

/// The nests of `chain`: each element with what flows into it.
fn nests_of<'a>(chain: &[Enclosing<'a>], flow: &Flow) -> Vec<Nest<'a>> {
    let mut nests = Vec::with_capacity(chain.len());
    for &(element, _, block) in chain {
        let nest = flow.nest(element, block, &nests);
        nests.push(nest);
    }
    nests
}

/// The elements enclosing the cursor, outermost first.
fn enclosing_elements<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Vec<Enclosing<'a>> {
    let mut chain = Vec::new();
    let mut block = block;

    while let Some(element) = element_at(block, working_set, pos) {
        let descent = descent_from(element, working_set, pos);
        chain.push((element, descent.map(|(_, span)| span), block));

        let Some((block_id, _)) = descent else { break };
        block = working_set.get_block(block_id);
    }

    chain
}

/// The expression the cursor completes; a strictly inner chain element beats the search.
fn innermost_expression<'a>(
    found: Option<&'a Expression>,
    chain: &[Enclosing<'a>],
) -> Option<&'a Expression> {
    let innermost = chain.last().map(|&(element, ..)| element);
    let (Some(outer), Some(inner)) = (found, innermost) else {
        return found.or(innermost);
    };

    let strictly_inside = outer.span.start <= inner.span.start
        && inner.span.end <= outer.span.end
        && inner.span != outer.span;

    Some(if strictly_inside { inner } else { outer })
}

/// The last element when the cursor trails it over whitespace.
fn trailing_gap_element<'a>(
    block: &'a Block,
    working_set: &StateWorkingSet,
    absolute_position: usize,
) -> Option<&'a Expression> {
    let expression = &block.pipelines.last()?.elements.last()?.expr;

    // The element can end past the cursor (whole files, later statements); a backwards
    // span would panic.
    if expression.span.end > absolute_position {
        return None;
    }

    let gap = working_set.get_span_contents(Span::new(expression.span.end, absolute_position));
    gap.iter()
        .all(u8::is_ascii_whitespace)
        .then_some(expression)
}

/// The span a command-name completion replaces. A parsed file may have arguments after the
/// cursor; those are not part of the command name. Keep the wider interactive span for an
/// unfinished multiword command, where the parser may read its last word as an argument.
fn command_name_span(head: Span, element: Span, cursor: usize) -> Span {
    if cursor < head.start {
        Span::point(cursor)
    } else if element.end > cursor {
        head
    } else {
        Span::new(head.start, head.end.max(element.end))
    }
}

/// Where the keyword `expression` starts with ends, when it starts with one (`if`, `alias`).
fn keyword_end(working_set: &StateWorkingSet, expression: &Expression) -> Option<usize> {
    let text = working_set.get_span_contents(expression.span);
    let word = text
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(text.len());
    let id = working_set.find_decl(&text[..word])?;
    (working_set.get_decl(id).command_type() == CommandType::Keyword)
        .then_some(expression.span.start + word)
}

/// Whether the first word of `expression` is a keyword that has subcommands (`export`).
fn heads_command_group(working_set: &StateWorkingSet, expression: &Expression) -> bool {
    let text = String::from_utf8_lossy(working_set.get_span_contents(expression.span));
    let Some(word) = text.split_whitespace().next() else {
        return false;
    };
    let is_keyword = working_set
        .find_decl(word.as_bytes())
        .is_some_and(|id| working_set.get_decl(id).command_type() == CommandType::Keyword);
    let mut has_subcommands = false;
    if is_keyword {
        working_set.traverse_commands(|name, _| {
            has_subcommands |= name
                .strip_prefix(word.as_bytes())
                .is_some_and(|rest| rest.starts_with(b" "));
        });
    }
    has_subcommands
}

/// Adds `subcommands` to `found`. Each value in `found` that names a subcommand of `parent`
/// (`checkout`, after `git`) becomes that command, so it is tagged and previewed as one, and the
/// same command among `subcommands`, there under its full name, is not offered twice.
fn link_subcommands(
    found: &mut Vec<SemanticSuggestion>,
    mut subcommands: Vec<SemanticSuggestion>,
    parent: &str,
    working_set: &StateWorkingSet,
) {
    let mut linked = HashSet::new();
    for item in found.iter_mut() {
        if !matches!(item.kind, None | Some(SuggestionKind::Value(_))) {
            continue;
        }
        let name = format!("{parent} {}", item.suggestion.value);
        if let Some(decl_id) = working_set.find_decl(name.as_bytes()) {
            let command_type = working_set.get_decl(decl_id).command_type();
            item.kind = Some(SuggestionKind::Command(command_type, Some(decl_id)));
            linked.insert(name);
        }
    }
    subcommands.retain(|subcommand| !linked.contains(&subcommand.suggestion.value));
    found.extend(subcommands);
}

/// Whether the token starts a flag; in-progress flags parse as positionals.
pub(crate) fn is_flag_text(token: impl AsRef<[u8]>) -> bool {
    token.as_ref().starts_with(b"-")
}

/// [`is_flag_text`] for the token occupying `span`.
fn is_flag_token(working_set: &StateWorkingSet, span: Span) -> bool {
    is_flag_text(working_set.get_span_contents(span))
}

/// Whether `expr` can be an operator's left-hand side.
fn is_operator_lhs(expr: &Expr) -> bool {
    match expr {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Binary(_)
        | Expr::Bool(_)
        | Expr::String(_)
        | Expr::RawString(_)
        | Expr::StringInterpolation(_)
        | Expr::GlobInterpolation(_, _)
        | Expr::DateTime(_)
        | Expr::ValueWithUnit(_)
        | Expr::Range(_)
        | Expr::FullCellPath(_)
        | Expr::CellPath(_)
        | Expr::Var(_)
        | Expr::List(_)
        | Expr::Record(_)
        | Expr::Table(_)
        | Expr::Nothing
        | Expr::Subexpression(_)
        | Expr::Block(_)
        | Expr::Closure(_)
        // `-$x` is one operand that binds tighter than every operator, like `-5`.
        | Expr::UnaryMinus(_) => true,
        Expr::AttributeBlock(_)
        | Expr::VarDecl(_)
        | Expr::Pattern(_)
        | Expr::AssignmentPattern(_)
        | Expr::Call(_)
        | Expr::ExternalCall(_, _)
        | Expr::Operator(_)
        | Expr::RowCondition(_)
        | Expr::UnaryNot(_)
        | Expr::BinaryOp(_, _, _)
        | Expr::Collect(_, _)
        | Expr::MatchBlock(_)
        | Expr::Keyword(_)
        | Expr::Filepath(_, _)
        | Expr::Directory(_, _)
        | Expr::GlobPattern(_, _)
        | Expr::ImportPattern(_)
        | Expr::Overlay(_)
        | Expr::Signature(_)
        | Expr::Garbage => false,
    }
}

/// The flag a [`FlagRef`] refers to, preserving the long/short distinction.
pub(crate) fn find_flag(signature: &Signature, flag: FlagRef<'_>) -> Option<Flag> {
    match flag {
        FlagRef::Long(n) => signature.get_long_flag(n),
        FlagRef::Short(s) => s.chars().next().and_then(|c| signature.get_short_flag(c)),
    }
}

/// The [`FlagRef`] of a last-argument flag still awaiting its value.
pub(crate) fn pending_flag_value<'a>(
    call: &'a Call,
    working_set: &StateWorkingSet,
) -> Option<FlagRef<'a>> {
    flag_awaiting_value(call, &call.arguments, working_set)
}

/// The [`FlagRef`] of a flag ending `arguments`, a prefix of `call`'s, that
/// still awaits its value.
fn flag_awaiting_value<'a>(
    call: &Call,
    arguments: &'a [Argument],
    working_set: &StateWorkingSet,
) -> Option<FlagRef<'a>> {
    let Argument::Named((name, short, None)) = arguments.last()? else {
        return None;
    };

    let flag_ref = FlagRef::from_named(name, short.as_ref());
    let signature = working_set.get_decl(call.decl_id).signature();

    find_flag(&signature, flag_ref)?
        .arg
        .is_some()
        .then_some(flag_ref)
}

/// Positional arguments before `before_index`.
fn count_positionals(call: &Call, before_index: usize) -> usize {
    call.arguments
        .iter()
        .take(before_index)
        .filter(|argument| !matches!(argument, Argument::Named(_)))
        .count()
}

/// A call and the pipeline element it lives in: the shared payload of every
/// call-bound [`SiteKind`]. Carrying them as one value keeps an element from
/// being paired with another call's arguments.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CallSite<'a> {
    pub call: &'a Call,
    pub element: &'a Expression,
}

/// A call's `Expr::RowCondition` argument. Values of this type prove the
/// condition exists, so operator/value-gap reads share one lookup and one
/// signature-slot rule instead of re-searching the arguments each time.
#[derive(Debug, Clone, Copy)]
struct RowCondition<'a> {
    site: CallSite<'a>,
    arg_slot: usize,
    block_id: BlockId,
    arg_span: Span,
}

impl<'a> RowCondition<'a> {
    fn find(site: CallSite<'a>, want: Option<Span>) -> Option<Self> {
        site.call
            .arguments
            .iter()
            .enumerate()
            .rev()
            .find_map(|(arg_slot, arg)| match arg {
                Argument::Positional(Expression {
                    expr: Expr::RowCondition(block_id),
                    span,
                    ..
                }) if want.is_none_or(|wanted| wanted == *span) => Some(Self {
                    site,
                    arg_slot,
                    block_id: *block_id,
                    arg_span: *span,
                }),
                _ => None,
            })
    }

    /// The trailing condition of `site`, if any.
    fn trailing(site: CallSite<'a>) -> Option<Self> {
        Self::find(site, None)
    }

    /// The condition whose span is `descent_span` (a File leaf promoting outward), if any.
    fn matching(site: CallSite<'a>, descent_span: Span) -> Option<Self> {
        Self::find(site, Some(descent_span))
    }

    /// Declared slot of the condition (e.g. 0 for `where`), not raw arg position, so a
    /// leading path arg cannot steal the condition's index.
    fn index(&self, working_set: &StateWorkingSet) -> usize {
        fn is_cond(shape: &SyntaxShape) -> bool {
            matches!(shape, SyntaxShape::RowCondition)
                || matches!(shape, SyntaxShape::OneOf(shapes) if shapes.iter().any(is_cond))
        }
        let signature = working_set.get_decl(self.site.call.decl_id).signature();
        signature
            .required_positional
            .iter()
            .chain(signature.optional_positional.iter())
            .enumerate()
            .find(|(_, p)| is_cond(&p.shape))
            .map(|(i, _)| i)
            .unwrap_or_else(|| count_positionals(self.site.call, self.arg_slot))
    }

    /// Positional site for this condition.
    fn site_at(
        &self,
        working_set: &StateWorkingSet,
        cursor: usize,
        span: Span,
    ) -> CompletionSite<'a> {
        CompletionSite::at(
            cursor,
            SiteKind::Positional {
                site: self.site,
                sig_positional: self.index(working_set),
                arg_slot: self.arg_slot,
            },
            span,
        )
    }

    /// Last term of the condition body, looking through the collect that `$in` in it wraps the
    /// body in: `where $in.size > 1` is a comparison like `where size > 1`.
    fn last_term(&self, working_set: &'a StateWorkingSet) -> Option<&'a Expression> {
        Some(Self::unwrapped(working_set, self.block_id)?.0)
    }

    /// The last term of the block `block_id`, and the variables that `$in` of the collects around
    /// it stand for.
    fn unwrapped(
        working_set: &'a StateWorkingSet,
        block_id: BlockId,
    ) -> Option<(&'a Expression, Vec<VarId>)> {
        let last = |id| {
            Some(
                &working_set
                    .get_block(id)
                    .pipelines
                    .last()?
                    .elements
                    .last()?
                    .expr,
            )
        };
        let mut term = last(block_id)?;
        let mut collected = Vec::new();
        while let Expr::Collect(var, inner) = &term.expr
            && let Expr::Subexpression(inner_id) = inner.expr
        {
            collected.push(*var);
            term = last(inner_id)?;
        }
        Some((term, collected))
    }
}

/// A File leaf inside a row condition is really the enclosing condition positional.
fn promote_row_condition_file<'a>(
    site: CompletionSite<'a>,
    chain: &[Enclosing<'a>],
    working_set: &StateWorkingSet,
    cursor: usize,
) -> CompletionSite<'a> {
    if !matches!(
        site.kind,
        SiteKind::File | SiteKind::Literal | SiteKind::Operand { .. }
    ) {
        return site;
    }
    for &(element, descent, _) in chain {
        let Some(descent_span) = descent else {
            continue;
        };
        let Expr::Call(call) = &element.expr else {
            continue;
        };
        if let Some(cond) = RowCondition::matching(CallSite { call, element }, descent_span) {
            return cond.site_at(working_set, cursor, site.span);
        }
    }
    site
}

/// A redirection target the cursor touches, as a file path.
fn check_redirection_target(target: &RedirectionTarget, pos: usize) -> Option<&Expression> {
    let expr = target.expr();
    expr.and_then(|expression| {
        if let Expr::String(_) = expression.expr
            && touches(expression.span, pos)
        {
            expr
        } else {
            None
        }
    })
}

/// A redirection target the cursor touches, in any block.
fn check_redirection_in_block(block: &Block, pos: usize) -> Option<&Expression> {
    block
        .pipelines
        .iter()
        .flat_map(|p| &p.elements)
        .filter_map(|e| e.redirection.as_ref())
        .find_map(|redir| match redir {
            PipelineRedirection::Single { target, .. } => check_redirection_target(target, pos),
            PipelineRedirection::Separate { out, err } => {
                check_redirection_target(out, pos).or_else(|| check_redirection_target(err, pos))
            }
        })
}

/// The redirection target the cursor touches in `block`, or in the blocks nested in it.
fn redirection_target_at<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<&'a Expression> {
    check_redirection_in_block(block, pos).or_else(|| {
        block.find_map(working_set, &|expression: &'a Expression| {
            if !touches(expression.span, pos) {
                return ControlFlow::Break(None);
            }
            match nested_block(expression) {
                Some(id) => check_redirection_in_block(working_set.get_block(id), pos)
                    .map_or(ControlFlow::Continue(()), |target| {
                        ControlFlow::Break(Some(target))
                    }),
                None => ControlFlow::Continue(()),
            }
        })
    })
}

/// The parameter of the call around `site` whose condition or closure the cursor is in.
fn enclosing_argument(site: &CompletionSite) -> Option<Arc<HelpAt>> {
    site.contexts.iter().rev().find_map(|level| {
        let Expr::Call(call) = &level.element?.expr else {
            return None;
        };
        let mut positional = 0;
        for arg in &call.arguments {
            match arg {
                Argument::Positional(expr) => {
                    let nested = matches!(expr.expr, Expr::RowCondition(_) | Expr::Closure(_));
                    if nested && expr.span.start <= site.cursor && site.cursor <= expr.span.end {
                        return Some(Arc::new(HelpAt {
                            command: HelpFor::Decl(call.decl_id),
                            slot: Slot::Positional(positional),
                        }));
                    }
                    positional += 1;
                }
                Argument::Named(..) => {}
                _ => positional += 1,
            }
        }
        None
    })
}

/// What is under the cursor at `pos` in `line`, as the one suggestion it would be, for its
/// preview: a command, a flag or an argument of the call it is in, a variable, or a path that
/// is there. `None` for anything with nothing to show.
fn hovered(engine_state: &EngineState, line: &str, pos: usize) -> Option<Completions> {
    let mut working_set = StateWorkingSet::new(engine_state);
    let offset = working_set.next_span_start();
    let block = parse(&mut working_set, None, line.as_bytes(), false);
    let at = offset + line.floor_char_boundary(pos.min(line.len()));
    let shapes = nu_parser::flatten_block(&working_set, &block);
    let (span, shape) = shapes
        .into_iter()
        .find(|(span, _)| span.start <= at && at <= span.end)?;
    let text = String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned();
    // What the line declares itself is not the engine's yet.
    let known = |decl_id: DeclId| decl_id.get() < engine_state.num_decls();
    let call = crate::signature_help::find_active_call(&block, &working_set, at, false)
        .filter(|active| known(active.call.decl_id));
    let in_call = |slot: Slot| {
        call.as_ref().map(|active| {
            Arc::new(HelpAt {
                command: HelpFor::Decl(active.call.decl_id),
                slot,
            })
        })
    };
    let (value, kind, help_at) = match shape {
        FlatShape::InternalCall(decl_id) if known(decl_id) => {
            let command_type = engine_state.get_decl(decl_id).command_type();
            let name = engine_state.get_decl(decl_id).name().to_owned();
            (
                name,
                SuggestionKind::Command(command_type, Some(decl_id)),
                None,
            )
        }
        FlatShape::External(_) => (
            text,
            SuggestionKind::Command(CommandType::External, None),
            None,
        ),
        FlatShape::Flag => (text, SuggestionKind::Flag, in_call(Slot::Flag)),
        FlatShape::Variable(_) => (text, SuggestionKind::Variable, None),
        _ => {
            let unquoted = text.trim_matches(|c| matches!(c, '\'' | '"' | '`'));
            let path = engine_state
                .cwd(None)
                .ok()
                .map(|cwd| nu_path::expand_path_with(unquoted, cwd, true));
            match path {
                Some(path) if path.is_dir() => {
                    (unquoted.to_owned(), SuggestionKind::Directory, None)
                }
                Some(path) if path.exists() => (unquoted.to_owned(), SuggestionKind::File, None),
                _ => {
                    let index = call.as_ref()?.positionals_before(at);
                    let help_at = in_call(Slot::Positional(index));
                    (text, SuggestionKind::Value(Type::Any), help_at)
                }
            }
        }
    };
    let found = SemanticSuggestion {
        suggestion: Suggestion {
            value,
            span: reedline::Span::new(span.start - offset, span.end - offset),
            ..Suggestion::default()
        },
        kind: Some(kind),
        help_at,
        ..SemanticSuggestion::default()
    };
    let details = Details::of(std::slice::from_ref(&found))?;
    Some(Completions::new(vec![found.suggestion]).with_data(details))
}

/// Whether `call` already has a value for `signature`'s rest parameter before `cursor`.
fn rest_has_begun(call: &Call, signature: &Signature, cursor: usize) -> bool {
    let named = signature.required_positional.len() + signature.optional_positional.len();
    let given = (call.arguments.iter())
        .filter(|arg| !matches!(arg, Argument::Named(..)))
        .filter(|arg| arg.span().end < cursor)
        .count();
    given > named
}

/// Whether `item` was found by completing part of the line as a command line of its own.
fn is_delegated(item: &SemanticSuggestion) -> bool {
    item.source
        .as_deref()
        .is_some_and(|source| source.starts_with("delegated"))
}

/// The text typed up to the cursor: what the worker is asked to complete.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CompletionQuery {
    typed: Arc<str>,
    /// What follows the cursor on its line: the rest of the word at the cursor, which a
    /// suggestion replaces too, and what comes after it.
    after: Arc<str>,
    /// Nothing follows the cursor, so `typed` is the whole line and the highlighter's parse of
    /// the line is a parse of it.
    at_end: bool,
    /// The placeholder (`<branch>`) the cursor is in, when it is in one: `typed` ends where it
    /// starts, so that it is an empty token of the argument it stands for.
    placeholder: Option<Placeholder>,
    /// Whether the user asked, as Tab does, rather than the suggestions following the typing.
    asked: bool,
}

/// A placeholder that is completed whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Placeholder {
    /// Where it ends, in the line.
    end: usize,
    /// How far past `end` the next placeholder of the line ends, if there is one.
    next_end: Option<usize>,
}

impl CompletionQuery {
    fn new(line: &str, cursor: usize) -> Self {
        let floored = line.floor_char_boundary(cursor.min(line.len()));
        if let Some(found) = placeholder::at(line, floored) {
            let next_end = placeholder::find(&line[found.end..])
                .first()
                .map(|next| next.end);
            return Self {
                typed: Arc::from(&line[..found.start]),
                after: Arc::from(""),
                at_end: false,
                placeholder: Some(Placeholder {
                    end: found.end,
                    next_end,
                }),
                asked: true,
            };
        }
        let rest = &line[floored..];
        Self {
            typed: Arc::from(&line[..floored]),
            after: Arc::from(rest.split('\n').next().unwrap_or_default()),
            at_end: floored == line.len(),
            placeholder: None,
            asked: true,
        }
    }

    fn typed(&self) -> &str {
        &self.typed
    }

    fn cursor(&self) -> usize {
        self.typed.len()
    }

    /// `found` without the files that cannot be where the cursor is: in `src/li⌶/mod.rs` the
    /// word goes on with a separator, so only a directory fits.
    fn fit_what_follows(&self, found: &mut Vec<SemanticSuggestion>) {
        if !self.after.starts_with(std::path::is_separator) {
            return;
        }
        let cursor = self.cursor();
        found.retain(|item| {
            item.suggestion.span.end != cursor || item.kind != Some(SuggestionKind::File)
        });
    }

    /// `found` made to replace the whole word at the cursor rather than only what is typed of
    /// it before the cursor: the rest of a name or a path's component, or a whole placeholder.
    fn widen(&self, found: &mut [SemanticSuggestion]) {
        if self.placeholder.is_some() {
            return self.fill_placeholder(found);
        }
        let cursor = self.cursor();
        for item in found {
            let span = item.suggestion.span;
            let Some(replaced) = self.typed.get(span.start..cursor) else {
                continue;
            };
            if span.end == cursor {
                item.suggestion.span.end += taking::rest_of_word(&self.after, replaced, item);
            }
        }
    }

    /// Nothing for the suggestions to follow the typing with when the word at the cursor is
    /// already a whole one: what comes next is a space, and whatever only resembles the word
    /// would be in the way. Asked for, by Tab, everything is still offered.
    fn settle_on_a_whole_word(&self, found: &mut Vec<SemanticSuggestion>) {
        if self.asked {
            return;
        }
        let cursor = self.cursor();
        let whole = |item: &SemanticSuggestion| {
            item.fixes.is_none()
                && self.typed.get(item.suggestion.span.start..cursor)
                    == Some(item.suggestion.value.as_str())
        };
        if found.iter().any(whole) {
            found.clear();
        }
    }

    /// `found` made to open the closure a command or flag that takes only one needs, once taken:
    /// `each` puts `each { ⌶ }` in the line, the cursor in its body.
    fn open_closures(&self, found: &mut [SemanticSuggestion], engine_state: &EngineState) {
        let cursor = self.cursor();
        for item in found {
            let suggestion = &item.suggestion;
            let Some(follows) = suggestion
                .span
                .end
                .checked_sub(cursor)
                .and_then(|past| self.after.get(past..))
            else {
                continue;
            };
            let Some((opening, at)) = taking::closure_opening(item, engine_state, follows) else {
                continue;
            };
            let suggestion = &mut item.suggestion;
            let name = std::mem::take(&mut suggestion.value);
            suggestion.cursor = Some(suggestion.span.start + name.len() + at);
            suggestion.value = format!("{name}{opening}");
            suggestion.display_override.get_or_insert(name);
        }
    }

    /// `found` made to complete the placeholder the query is at, if it is at one: each
    /// suggestion for the empty token replaces the whole placeholder, and the cursor then goes
    /// to the end of the next one.
    fn fill_placeholder(&self, found: &mut [SemanticSuggestion]) {
        let Some(placeholder) = self.placeholder else {
            return;
        };
        for item in found {
            let suggestion = &mut item.suggestion;
            if suggestion.span.end != self.cursor() {
                continue;
            }
            suggestion.span.end = placeholder.end;
            suggestion.cursor = placeholder
                .next_end
                .map(|next_end| suggestion.span.start + suggestion.value.len() + next_end);
        }
    }
}

/// The completion behaviour configured in `$env.config.completions`.
fn configured_options(config: &Config) -> CompletionOptions {
    CompletionOptions {
        case_sensitive: config.completions.case_sensitive,
        match_algorithm: config.completions.algorithm.into(),
        sort: config.completions.sort,
        match_description: false,
    }
}

fn isolated_stack(parent: Arc<Stack>, suppress_stdin: bool) -> Arc<Stack> {
    let stack = Stack::with_parent(parent)
        .reset_out_dest()
        .suppress_output()
        .collect_value();
    Arc::new(if suppress_stdin {
        stack.suppress_stdin()
    } else {
        stack
    })
}

/// The user completer that would run first at `site`, mirroring dispatch order. `None` when
/// no user completer runs there.
fn site_completer(site: &CompletionSite, working_set: &StateWorkingSet) -> Option<SiteCompleter> {
    let call = match &site.kind {
        SiteKind::ExternalArg { .. } => return Some(SiteCompleter::External),
        kind => kind.call_site()?.call,
    };
    let signature = working_set.get_decl(call.decl_id).signature();

    // An argument's own completer runs before the command-wide one.
    let argument_completer = match &site.kind {
        SiteKind::FlagValue { flag, .. } => {
            find_flag(&signature, *flag).and_then(|flag| flag.completion)
        }
        SiteKind::Positional { sig_positional, .. } => signature
            .get_positional(*sig_positional)
            .and_then(|positional| positional.completion.clone()),
        // Dispatch also runs the positional completer here for `def --wrapped`.
        SiteKind::FlagName { sig_positional, .. } if signature.allows_unknown_args => signature
            .get_positional(*sig_positional)
            .and_then(|positional| positional.completion.clone()),
        _ => None,
    };
    if let Some(Completion::Command(decl_id)) = argument_completer {
        return Some(SiteCompleter::Decl(decl_id));
    }

    match signature.complete {
        Some(CommandWideCompleter::Command(decl_id)) => Some(SiteCompleter::Decl(decl_id)),
        Some(CommandWideCompleter::External) => Some(SiteCompleter::External),
        None => None,
    }
}

/// The user completer a site would run.
enum SiteCompleter {
    /// A named declaration carrying `@interactive` directly.
    Decl(DeclId),
    /// The configured external closure; interactivity is read from the command it dispatches to.
    External,
}

/// Whether `command` carries the marker attribute `@marker`, seeing through aliases as execution
/// does.
pub(crate) fn has_marker(command: &dyn Command, marker: &str) -> bool {
    command
        .attributes()
        .iter()
        .any(|(name, value)| name == marker && value.as_bool().unwrap_or(false))
        || command
            .as_alias()
            .and_then(|alias| alias.command.as_deref())
            .is_some_and(|wrapped| has_marker(wrapped, marker))
}

/// The program an external call's head runs, seeing through aliases: an alias keeps its own name
/// as the call's head, while its arguments come from the command it wraps, and a wrapper is
/// recognized by the program it runs.
fn external_program(working_set: &StateWorkingSet, head: &Expression) -> String {
    let mut name = String::from_utf8_lossy(working_set.get_span_contents(head.span))
        .trim_start_matches('^')
        .to_owned();
    // An alias of an alias is still read through; the parser refuses a cycle.
    for _ in 0..MAX_ALIAS_DEPTH {
        let Some(alias) = working_set
            .find_decl(name.as_bytes())
            .and_then(|decl_id| working_set.get_decl(decl_id).as_alias())
        else {
            break;
        };
        name = match &alias.wrapped_call.expr {
            Expr::ExternalCall(head, _) => {
                String::from_utf8_lossy(working_set.get_span_contents(head.span))
                    .trim_start_matches('^')
                    .to_owned()
            }
            Expr::Call(call) => working_set.get_decl(call.decl_id).name().to_owned(),
            _ => break,
        };
    }
    name
}

/// How many aliases are read through when a head names another alias. Deep enough for any chain a
/// parser accepts, and a stop for one it does not.
const MAX_ALIAS_DEPTH: usize = 16;

/// Whether `decl` names an `@interactive` command.
pub(crate) fn decl_is_interactive(working_set: &StateWorkingSet, decl_id: DeclId) -> bool {
    has_marker(working_set.get_decl(decl_id), "interactive")
}

/// Whether the configured external completer closure runs an `@interactive` command. A closure
/// cannot carry the attribute itself, so we see through it to the command producing its result
/// — the terminal call of its block — exactly as a named completer carries the attribute.
pub(crate) fn closure_is_interactive(working_set: &StateWorkingSet, closure: &Closure) -> bool {
    let block = working_set.get_block(closure.block_id);
    matches!(
        block
            .pipelines
            .last()
            .and_then(|pipeline| pipeline.elements.last())
            .map(|element| &element.expr.expr),
        Some(Expr::Call(call)) if decl_is_interactive(working_set, call.decl_id)
    )
}

/// What the cursor is completing; each variant carries exactly the AST it needs.
#[derive(Debug, Clone)]
pub(crate) enum SiteKind<'a> {
    /// A command head; `node` is the whole call (for `^`/`%` sigils).
    Command { node: Option<&'a Expression> },
    /// A flag name being typed (`--`, `-x`). `sig_positional` and `arg_slot` are the
    /// positional the token binds to instead when the command is `def --wrapped`.
    FlagName {
        site: CallSite<'a>,
        sig_positional: usize,
        arg_slot: usize,
    },
    /// The value of a flag; `flag` keeps long/short identity.
    FlagValue {
        site: CallSite<'a>,
        flag: FlagRef<'a>,
        arg_slot: usize,
    },
    /// A positional argument; `sig_positional` indexes the signature.
    Positional {
        site: CallSite<'a>,
        sig_positional: usize,
        arg_slot: usize,
    },
    /// A binary-operator position trailing `lhs`.
    Operator { lhs: &'a Expression },
    /// The value after a comparison, `$row.name == ⌶`: what the cell path `path` holds in the
    /// rows it names may be offered. To a user completer it is a variable position, as any
    /// expression awaiting an operand is.
    Operand {
        head: OperandHead,
        members: Vec<PathMember>,
        comparison: Comparison,
    },
    /// A cell path into `path`.
    CellPath { path: &'a FullCellPath },
    /// A `$var` name.
    Variable,
    /// An attribute name.
    AttributeName,
    /// The item an attribute block decorates.
    AttributableItem,
    /// An argument of a bare external call.
    ExternalArg { call: &'a Expression, index: usize },
    /// A file path (the fallback).
    File,
    /// A literal, a block or the like being written: nothing completes it, and no path is meant.
    /// To a user completer it is a file position, as it always was.
    Literal,
}

impl<'a> SiteKind<'a> {
    /// A command head backed by its whole call (for sigil detection).
    fn command(node: &'a Expression) -> Self {
        Self::Command { node: Some(node) }
    }

    /// The [`ResolvedCursor`] a user completer sees.
    pub(crate) fn resolved(&self) -> ResolvedCursor<'a> {
        match *self {
            Self::Command { .. } => ResolvedCursor::Command,
            Self::FlagName { .. } => ResolvedCursor::FlagName,
            Self::FlagValue { flag, .. } => ResolvedCursor::FlagValue { flag: flag.name() },
            Self::Positional { sig_positional, .. } => ResolvedCursor::Positional {
                index: sig_positional,
            },
            Self::Operator { .. } => ResolvedCursor::Operator,
            Self::CellPath { .. } => ResolvedCursor::CellPath,
            Self::Variable | Self::Operand { .. } => ResolvedCursor::Variable,
            Self::AttributeName => ResolvedCursor::AttributeName,
            Self::AttributableItem => ResolvedCursor::AttributableItem,
            Self::ExternalArg { index, .. } => ResolvedCursor::ExternalArg { index },
            Self::File | Self::Literal => ResolvedCursor::File,
        }
    }

    /// The element this kind is backed by, if any.
    fn element(&self) -> Option<&'a Expression> {
        match *self {
            Self::Command { node } => node,
            Self::FlagName { site, .. }
            | Self::FlagValue { site, .. }
            | Self::Positional { site, .. } => Some(site.element),
            Self::ExternalArg { call, .. } => Some(call),
            _ => None,
        }
    }

    /// The call this kind completes arguments for, if any.
    pub(crate) fn call_site(&self) -> Option<CallSite<'a>> {
        match *self {
            Self::FlagName { site, .. }
            | Self::FlagValue { site, .. }
            | Self::Positional { site, .. } => Some(site),
            _ => None,
        }
    }
}

/// The variable a compared cell path starts with, known by its id where the parser read the
/// expression, else by the name written, where it could not (`if $row.type == ⌶` has no body yet).
#[derive(Debug, Clone)]
pub(crate) enum OperandHead {
    Var(VarId),
    Named(String),
}

/// What the cursor completes, as a user completer sees it in `cursor.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedCursor<'a> {
    /// A command head.
    Command,
    /// A flag name.
    FlagName,
    /// The value of a flag; `flag` is the long name.
    FlagValue { flag: &'a str },
    /// A positional argument.
    Positional { index: usize },
    /// A binary-operator position.
    Operator,
    /// A cell path.
    CellPath,
    /// A `$var` name.
    Variable,
    /// An attribute name.
    AttributeName,
    /// The item an attribute block decorates.
    AttributableItem,
    /// An argument of a bare external call; externals have no signature, so flags count.
    ExternalArg { index: usize },
    /// A file path.
    File,
}

impl ResolvedCursor<'_> {
    /// The `cursor.kind` discriminant.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::FlagName => "flag-name",
            Self::FlagValue { .. } => "flag-value",
            Self::Positional { .. } => "positional",
            Self::Operator => "operator",
            Self::CellPath => "cell-path",
            Self::Variable => "variable",
            Self::AttributeName => "attribute-name",
            Self::AttributableItem => "attributable-item",
            Self::ExternalArg { .. } => "external-arg",
            Self::File => "file",
        }
    }

    /// The record a completer's `cursor` gets; the caller adds `token`/`byte`.
    pub(crate) fn into_record(self, span: Span) -> Record {
        let mut record = Record::new();
        record.insert("kind", Value::string(self.kind(), span));

        match self {
            Self::FlagValue { flag } => record.insert("flag", Value::string(flag, span)),
            Self::Positional { index } | Self::ExternalArg { index } => {
                record.insert("index", Value::int(index as i64, span))
            }
            _ => None,
        };

        record
    }
}

/// One nesting level the cursor lives in, as a completer sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Level<'a> {
    /// What the cursor completes at this level.
    pub cursor: ResolvedCursor<'a>,
    /// The element this level is; the source of its tokens.
    pub element: Option<&'a Expression>,
    /// The nesting expression the cursor descends into (all but the last level).
    pub descent: Option<Span>,
}

/// A resolved completion site: kind, span, typed prefix, cursor, and enclosing contexts.
#[derive(Debug, Clone)]
pub(crate) struct CompletionSite<'a> {
    pub kind: SiteKind<'a>,
    pub span: Span,
    pub typed_prefix: Cow<'a, str>,
    /// The cursor, in absolute working-set (span) coordinates.
    pub cursor: usize,
    /// Enclosing contexts, outermost first; empty until resolved.
    pub contexts: Vec<Level<'a>>,
    /// The pipeline elements the cursor is nested in, outermost first, with what flows into
    /// each: see [`piped`].
    pub nests: Vec<Nest<'a>>,
    /// What flows into the element the cursor is in, when anything does.
    pub piped: Option<Type>,
    /// The span of the pipeline elements before the one the cursor is in, which can be run to
    /// read the data that flows into it: see [`data`](super::data).
    pub prior: Option<Span>,
    /// The pipeline that `$in` at the start of [`Self::prior`] stands for.
    pub feed: Option<Span>,
    /// What the variable heading the cell path under the cursor stands for, where it names the
    /// rows piped in: `$in`, a closure's row, a condition's `$it`.
    pub rows: Option<Type>,
    /// The `let` and `const` statements the pipeline at [`Self::prior`] may read the variables of.
    pub prelude: Vec<Span>,
}

impl<'a> CompletionSite<'a> {
    /// Site whose replacement span contains the cursor.
    fn at(cursor: usize, kind: SiteKind<'a>, span: Span) -> Self {
        debug_assert!(
            touches(span, cursor),
            "a {} site spans {}..{}, which the cursor at {cursor} is not on",
            kind.resolved().kind(),
            span.start,
            span.end,
        );
        Self {
            kind,
            span,
            typed_prefix: Cow::Borrowed(""),
            cursor: 0,
            contexts: Vec::new(),
            nests: Vec::new(),
            piped: None,
            prior: None,
            feed: None,
            rows: None,
            prelude: Vec::new(),
        }
    }

    /// This site as its own single context.
    fn own_context(&self) -> Level<'a> {
        Level {
            cursor: self.kind.resolved(),
            element: self.kind.element(),
            descent: None,
        }
    }
}

/// What a source said of a request: a custom completer's `message`, or why one failed, a
/// delegated source included. Clones share the text.
#[derive(Clone, Default)]
pub(crate) struct Notice(Rc<RefCell<Said>>);

#[derive(Default)]
struct Said {
    message: Option<String>,
    failure: Option<String>,
}

impl Notice {
    /// Records `message`, which a completer chose to say; the last one said stands.
    pub(crate) fn say(&self, message: impl Into<String>) {
        self.0.borrow_mut().message = Some(message.into());
    }

    /// Records why a source failed; the last failure stands.
    pub(crate) fn fail(&self, failure: impl Into<String>) {
        self.0.borrow_mut().failure = Some(failure.into());
    }

    /// What was said since the last take, forgotten: a message, or else a failure.
    pub(crate) fn take(&self) -> Option<String> {
        self.take_beside(false)
    }

    /// [`Self::take`] for an answer that `offers` something or not: a failure says why there is
    /// nothing, and beside what other sources offered it is noise.
    pub(crate) fn take_beside(&self, offers: bool) -> Option<String> {
        let said = std::mem::take(&mut *self.0.borrow_mut());
        said.message.or(said.failure.filter(|_| !offers))
    }
}

/// Completions for one commandline against borrowed state.
pub struct CompletionEngine<'a> {
    engine_state: &'a EngineState,
    /// An isolated child of the caller's stack.
    stack: Arc<Stack>,
    options: CompletionOptions,
    /// Set while completing a line delegated from another; see [`delegation`].
    delegation: Option<Arc<Delegation>>,
    /// How much the user has used each command and argument, when the history is known.
    usage: Option<Arc<UsageIndex>>,
    /// What earlier requests found out: the executables on `PATH`, the entries of directories,
    /// what custom completers returned.
    cache: CacheView,
    /// The highlighter's parse of the line being edited, shared when the cursor is at its end.
    parse_cache: Option<LineParseCache>,
    /// What is found out while completing, when it is wanted: see [`Self::traced`].
    trace: Option<Trace>,
    /// Why there is nothing to suggest, when a source said so.
    notice: Notice,
}

/// What one dispatch completes: the engine's state, the commandline up to the cursor, and
/// once a site is resolved (see [`Context::at_site`]) the token the cursor is in.
#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub working_set: &'a StateWorkingSet<'a>,
    pub stack: &'a Stack,
    pub options: &'a CompletionOptions,
    /// What the answer replaces, in working-set coordinates.
    pub span: Span,
    /// The text of the token up to the cursor, which the candidates are matched against.
    pub prefix: &'a [u8],
    /// Start of [`Self::buffer`] in working-set coordinates; `span - offset` indexes it.
    pub offset: usize,
    /// The commandline (or file) up to the cursor.
    pub buffer: &'a str,
    /// The nesting levels the cursor lives in, read by a completer declaring `contexts`.
    pub contexts: &'a [Level<'a>],
    /// Set while the line is one delegated from another: where it is from, and what stands
    /// in for the local machine's paths and commands.
    pub delegation: Option<&'a Delegation>,
    /// What the history says about the commands and arguments the user runs, to break
    /// near-ties between candidates.
    pub usage: Option<&'a Arc<UsageIndex>>,
    /// What earlier requests found out; see [`CacheView`].
    pub cache: &'a CacheView,
    /// The rows whose columns the token may name: what is piped into a command that takes
    /// columns, or what the variable heading the token's cell path stands for.
    pub rows: Option<&'a Type>,
    /// What is piped into the command the token is in, which a completer reads as `place.input`
    /// and the commands that take it rank by.
    pub piped: Option<&'a Type>,
    /// The span of the pipeline before the element the token is in, when the token may name the
    /// columns or keys of its data (`get ⌶`) or a value in it, so that it is worth reading: see
    /// [`data`](super::data).
    pub prior: Option<Span>,
    /// The `let` and `const` statements before the cursor, in the blocks that enclose it,
    /// outermost first: the variables the pipeline at [`Self::prior`] may read, which
    /// [`data`](super::data) declares first when it runs it.
    pub prelude: &'a [Span],
    /// The pipeline that `$in` at the start of [`Self::prior`] stands for, when it is one.
    pub feed: Option<Span>,
    /// Set when the completion is being traced; see [`Trace`].
    pub trace: Option<&'a Trace>,
    /// Where a source says why it has nothing to suggest.
    pub notice: &'a Notice,
}

impl<'a> Context<'a> {
    pub(crate) fn prefix_str(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(self.prefix)
    }

    /// The cursor in working-set (span) coordinates.
    fn absolute_cursor(&self) -> usize {
        self.offset + self.buffer.len()
    }

    /// A working-set offset as a byte index into [`Self::buffer`], saturating so
    /// spans before the buffer can't underflow.
    fn relative(&self, absolute: usize) -> usize {
        absolute.saturating_sub(self.offset)
    }

    /// The command the token is an argument of: the call the cursor is innermost in, by the name
    /// the history knows it by (`git checkout`, or `cargo` for an external).
    pub(crate) fn command_head(&self) -> Option<String> {
        let call = self.contexts.last()?.element?;
        match &call.expr {
            Expr::Call(call) => Some(self.working_set.get_decl(call.decl_id).name().to_owned()),
            Expr::ExternalCall(head, _) => {
                let name = String::from_utf8_lossy(self.working_set.get_span_contents(head.span));
                Some(name.trim_start_matches(['^', '%']).to_owned())
            }
            _ => None,
        }
    }

    /// Attach a resolved site: its token, and the levels the cursor lives in, which a
    /// completer declaring a `contexts` parameter reads.
    pub(crate) fn at_site(self, site: &'a CompletionSite<'a>) -> Self {
        Self {
            span: site.span,
            prefix: site.typed_prefix.as_bytes(),
            contexts: &site.contexts,
            piped: site.piped.as_ref(),
            prior: site.prior,
            prelude: &site.prelude,
            feed: site.feed,
            ..self
        }
    }

    /// Replace the whole token at `span`, including an untyped suffix in a parsed file, but
    /// match only the text before the cursor.
    pub(crate) fn token(self, span: Span) -> Self {
        let typed = Span::new(span.start, span.end.min(self.absolute_cursor()));
        Self {
            span,
            prefix: self.working_set.get_span_contents(typed),
            ..self
        }
    }
}

impl<'engine> CompletionEngine<'engine> {
    /// A completer for one synchronous query; only the stack is copied.
    pub fn new(engine_state: &'engine EngineState, stack: &Stack) -> Self {
        Self::isolated(engine_state, Arc::new(stack.clone()), false)
    }

    /// Like [`Self::new`], on a shared, stdin-suppressed stack.
    fn isolated(
        engine_state: &'engine EngineState,
        stack: Arc<Stack>,
        suppress_stdin: bool,
    ) -> Self {
        let stack = isolated_stack(stack, suppress_stdin);
        let options = configured_options(&stack.get_config(engine_state));
        Self {
            engine_state,
            stack,
            options,
            delegation: None,
            usage: None,
            cache: CacheView::disabled(),
            parse_cache: None,
            trace: None,
            notice: Notice::default(),
        }
    }

    /// The same engine, recording how it answers in `trace`. A traced engine never runs an
    /// `@interactive` completer, which needs the terminal the line editor holds.
    #[must_use]
    pub(crate) fn traced(mut self, trace: Trace) -> Self {
        self.trace = Some(trace);
        self
    }

    /// The same engine, ranking candidates by how much `usage` says the user has used them.
    #[must_use]
    pub(crate) fn with_usage(mut self, usage: Option<Arc<UsageIndex>>) -> Self {
        self.usage = usage;
        self
    }

    /// The same engine, sharing `parse_cache` for a line with nothing after the cursor.
    #[must_use]
    fn with_parse_cache(mut self, parse_cache: Option<LineParseCache>) -> Self {
        self.parse_cache = parse_cache;
        self
    }

    /// The same engine, remembering what it finds out in `cache`.
    #[must_use]
    fn with_cache(mut self, cache: CacheView) -> Self {
        self.cache = cache;
        self
    }

    /// The same engine, remembering what it finds out in `cache`, which is sized as the
    /// configuration says and valid for the environment the engine runs in: how the line editor
    /// keeps its own.
    #[must_use]
    pub(crate) fn caching_in(self, cache: &CompletionCache) -> Self {
        let size = self
            .stack
            .get_config(self.engine_state)
            .completions
            .cache_size;
        cache.set_capacity(size.try_into().unwrap_or(0));
        let env = CacheEnv::of(self.engine_state, &self.stack);
        self.with_cache(CacheView::new(cache.clone(), env))
    }

    /// An engine for a line delegated from the one `ctx` completes. The stack is `ctx`'s own,
    /// which is already isolated, with stdin suppressed where the original's was.
    pub(crate) fn delegated(ctx: &Context<'engine>, delegation: Delegation) -> Self {
        Self {
            engine_state: ctx.working_set.permanent_state,
            stack: Arc::new(ctx.stack.clone()),
            options: ctx.options.clone(),
            delegation: Some(Arc::new(delegation)),
            usage: ctx.usage.cloned(),
            cache: ctx.cache.clone(),
            parse_cache: None,
            trace: ctx.trace.cloned(),
            notice: ctx.notice.clone(),
        }
    }

    /// Complete `line`, which began at byte `from` of the line it was cut from, as a command
    /// line of its own naming a program: `sudo l` is not `let` and `sudo ls` is not Nushell's
    /// `ls`. `untyped` is the rest of the word the cursor is in, which a parsed file has past
    /// the cursor. What comes back is placed on the original line.
    pub(crate) fn complete_program_line(
        &self,
        line: &str,
        untyped: &str,
        from: usize,
    ) -> Vec<SemanticSuggestion> {
        let mut working_set = StateWorkingSet::new(self.engine_state);

        // A leading `^` makes the head an external command: only programs complete, and
        // Nushell's own commands of the same name do not take the call. It is not on the
        // original line, so the spans are moved back by its width.
        let remote = self
            .delegation
            .as_deref()
            .is_some_and(Delegation::is_remote);
        let force_program = !line.starts_with(['^', '%'])
            && (remote
                || line
                    .split_once(char::is_whitespace)
                    .is_none_or(|(head, _)| delegation::names_builtin(&working_set, head)));
        let program = if force_program { "^" } else { "" };

        let text = format!("{program}{line}{untyped}");
        let cursor = program.len() + line.len();
        let offset = working_set.next_span_start();
        let block = parse(&mut working_set, Some("completer"), text.as_bytes(), false);

        let mut found = self.fetch_completions_by_block(
            block,
            self.context(&working_set, &text[..cursor], offset),
            &text,
        );
        // A span that started `n` bytes in now starts at `n - program + from`. Spans that began
        // inside the program land on `from`.
        let remap = |at: usize| at.saturating_sub(program.len()).saturating_add(from);
        for item in &mut found {
            let span = &mut item.suggestion.span;
            *span = reedline::Span::new(remap(span.start), remap(span.end));
        }
        found
    }

    /// Answer one request.
    fn answer(&self, query: &CompletionQuery) -> Completions {
        let found = self.finished(query);
        let line = format!("{}{}", query.typed(), query.after);
        let details = Details::of(&found).map(|details| self.with_usages(details, &found, &line));
        let suggestions: Suggestions = found
            .into_iter()
            .map(|semantic_suggestion| semantic_suggestion.suggestion)
            .collect();

        // What a source said of the line, a reason when there is nothing or a word beside what
        // there is (a host misspelt), goes on the hint line while nothing is selected.
        let message = self.notice.take_beside(!suggestions.is_empty());
        let completions = Completions::new(suggestions);
        let completions = match details {
            Some(details) => completions.with_data(details),
            None => completions,
        };
        match message {
            Some(message) => completions.with_message(message),
            None => completions,
        }
    }

    /// `details` with the usage of each command among `found`, for the hint line while it is
    /// selected. A command declared on the line itself is not the engine's yet, and has none, and
    /// one already written out on `line` has its usage on the status line already.
    fn with_usages(
        &self,
        mut details: Details,
        found: &[SemanticSuggestion],
        line: &str,
    ) -> Details {
        for (detail, item) in details.0.iter_mut().zip(found) {
            let span = item.suggestion.span;
            let written = line.get(span.start..span.end) == Some(item.suggestion.value.as_str());
            if let Some(SuggestionKind::Command(_, Some(decl_id))) = detail.kind
                && decl_id.get() < self.engine_state.num_decls()
                && !written
            {
                // What it takes: its name is on the row and its flags are a `-` away.
                let signature = self.engine_state.get_decl(decl_id).signature();
                let label = SignatureLabel::new(&signature);
                detail.usage = label
                    .positional_part(0)
                    .map(|first| label.parts[first..].join(" "));
            }
        }
        details
    }

    /// [`Self::dispatch_query`], each suggestion replacing the whole word at the cursor.
    fn complete_query(&self, query: &CompletionQuery) -> Vec<SemanticSuggestion> {
        self.notice.take();
        let mut found = self.dispatch_query(query);
        query.fit_what_follows(&mut found);
        query.widen(&mut found);
        found
    }

    /// Completes `query`, from the parse the highlighter already made of the line when the
    /// cursor is at its end, which is how a line is nearly always completed. The highlighter
    /// parses without loading modules, so a line it could not parse in full is parsed again here.
    fn dispatch_query(&self, query: &CompletionQuery) -> Vec<SemanticSuggestion> {
        if query.at_end
            && let Some(parse_cache) = &self.parse_cache
        {
            let parsed = parse_cache.parsed(self.engine_state, query.typed());
            if !parsed.skipped_module_load {
                let working_set = parsed.working_set(self.engine_state);
                return self.fetch_completions_by_block(
                    Arc::clone(&parsed.block),
                    self.context(&working_set, query.typed(), parsed.global_span_offset),
                    query.typed(),
                );
            }
        }
        self.dispatch_completions_at(query.typed(), query.cursor())
    }

    pub fn fetch_completions_at(&self, line: &str, position: usize) -> Vec<SemanticSuggestion> {
        self.complete_query(&CompletionQuery::new(line, position))
    }

    /// [`Self::fetch_completions_at`] as the line editor is answered: a command that takes only
    /// a closure opens it once taken. Editors with snippets of their own, as through the
    /// language server, are not given these.
    pub(crate) fn fetch_completions_for_editor(
        &self,
        line: &str,
        position: usize,
    ) -> Vec<SemanticSuggestion> {
        self.finished(&CompletionQuery::new(line, position))
    }

    /// The suggestions for `query` as they are offered: an alias folded into the command it
    /// renames, and a command that takes only a closure opening it.
    fn finished(&self, query: &CompletionQuery) -> Vec<SemanticSuggestion> {
        let mut found = self.complete_query(query);
        command_completions::fold_renames(&mut found, &StateWorkingSet::new(self.engine_state));
        query.settle_on_a_whole_word(&mut found);
        query.open_closures(&mut found, self.engine_state);
        found
    }

    /// Input record for a completer, menu source, or `commandline complete --input`.
    /// Site identity (`$token`/`$place`) is always the parsed site; reedline's
    /// replacement range never enters here.
    pub fn completer_input_at(&self, line: &str, position: usize, wanted: DeclaredInputs) -> Value {
        self.input_at(line, position, wanted)
    }

    fn input_at(&self, line: &str, position: usize, wanted: DeclaredInputs) -> Value {
        let cursor = line.floor_char_boundary(position.min(line.len()));
        let sliced_line = &line[..cursor];

        let mut working_set = StateWorkingSet::new(self.engine_state);
        let offset = working_set.next_span_start();
        let block = parse(
            &mut working_set,
            Some("completer"),
            sliced_line.as_bytes(),
            false,
        );

        let context = self.context(&working_set, sliced_line, offset);
        let site = Self::resolve_completion_site(&block, &context, sliced_line);
        completer_input(&context.at_site(&site), wanted)
    }

    /// Whether the completer that would run at `position` must run inline (`@interactive`)
    /// rather than on the background worker. Parses and resolves the site; runs no completer.
    pub(crate) fn interactive_completer_at(&self, line: &str, position: usize) -> bool {
        let safe_position = line.floor_char_boundary(position);
        let sliced_line = &line[..safe_position];

        let mut working_set = StateWorkingSet::new(self.engine_state);
        let offset = working_set.next_span_start();
        let block = parse(
            &mut working_set,
            Some("completer"),
            sliced_line.as_bytes(),
            false,
        );

        let context = self.context(&working_set, sliced_line, offset);
        let site = Self::resolve_completion_site(&block, &context, sliced_line);

        self.site_is_interactive(&site, &working_set)
            || self
                .with_shorter_head_reading(&site, &context, sliced_line, |engine, shorter, ctx| {
                    engine.site_is_interactive(shorter, ctx.working_set)
                })
                .unwrap_or(false)
    }

    /// Whether the completer that would run first at `site` is interactive.
    fn site_is_interactive(&self, site: &CompletionSite, working_set: &StateWorkingSet) -> bool {
        match site_completer(site, working_set) {
            Some(SiteCompleter::Decl(decl_id)) => decl_is_interactive(working_set, decl_id),
            Some(SiteCompleter::External) => self
                .stack
                .get_config(self.engine_state)
                .completions
                .external
                .completer
                .as_ref()
                .is_some_and(|closure| closure_is_interactive(working_set, closure)),
            None => false,
        }
    }

    fn dispatch_completions_at(&self, line: &str, position: usize) -> Vec<SemanticSuggestion> {
        let safe_position = line.floor_char_boundary(position);
        // Parse only up to the cursor.
        let sliced_line = &line[..safe_position];

        let mut working_set = StateWorkingSet::new(self.engine_state);
        let span_offset = working_set.next_span_start();

        let block = parse(
            &mut working_set,
            Some("completer"),
            sliced_line.as_bytes(),
            false,
        );

        self.fetch_completions_by_block(
            block,
            self.context(&working_set, sliced_line, span_offset),
            sliced_line,
        )
    }

    pub fn fetch_completions_within_file(
        &self,
        filename: &str,
        position: usize,
        contents: &str,
    ) -> Vec<SemanticSuggestion> {
        let mut working_set = StateWorkingSet::new(self.engine_state);

        // `parse` must run first: it registers the file and its spans in `working_set`.
        let block = parse(&mut working_set, Some(filename), contents.as_bytes(), false);

        let Some(file_span) = working_set.get_span_for_filename(filename) else {
            return Vec::new();
        };

        let cursor = contents.floor_char_boundary(position.min(contents.len()));
        self.fetch_completions_by_block(
            block,
            self.context(&working_set, &contents[..cursor], file_span.start),
            contents,
        )
    }

    /// `context` holds the commandline; `contents` is the text the block was parsed from.
    fn fetch_completions_by_block(
        &self,
        block: Arc<Block>,
        context: Context,
        contents: &str,
    ) -> Vec<SemanticSuggestion> {
        let site = Self::resolve_completion_site(&block, &context, contents);
        if let Some(helped) =
            Self::help_in_condition(&block, &site, context).filter(|found| !found.is_empty())
        {
            return helped;
        }
        let flowing =
            (site.piped.clone()).or_else(|| piped::block_input(context.working_set, &site.nests));
        // In a file, what comes after the cursor is no part of what is open at it.
        let before = contents.get(..context.relative(site.cursor));
        if let Some(helped) = before.and_then(|typed| {
            super::records::help(
                &block,
                site.cursor,
                typed,
                flowing.as_ref(),
                &context.at_site(&site),
            )
        }) {
            return helped;
        }
        let dispatched = self.dispatch_completion_site(&site, context);

        // A multi-word head is ambiguous: offer the shorter command's argument reading too.
        let mut found = self.complete_multiword_head_as_argument(&site, &context, contents);
        found.extend(dispatched);
        found
    }

    /// What the row condition the cursor is in calls for that its parse does not say: what is
    /// meant by a word from another language, which is answered alone until it is put right, and
    /// the connector or span of time that comes next. `None` for what the sites of the parse
    /// complete, such as a column, an operator or a value read from the data.
    fn help_in_condition(
        block: &Block,
        site: &CompletionSite,
        context: Context,
    ) -> Option<Vec<SemanticSuggestion>> {
        let working_set = context.working_set;
        let start = condition_start(block, working_set, site.cursor)?;
        let text = working_set.get_span_contents(Span::new(start, site.cursor));
        let reading = condition::read(text)?;
        let within = |range: &Range<usize>| Span::new(start + range.start, start + range.end);
        if let Some(slip) = reading.slips.first() {
            let grows = slip.meant.len() as isize - slip.written.len() as isize;
            return Some(vec![SemanticSuggestion {
                suggestion: Suggestion {
                    value: slip.meant.clone(),
                    span: to_reedline_span(within(&slip.span), context.offset),
                    cursor: context.relative(site.cursor).checked_add_signed(grows),
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::Operator),
                source: Some(Cow::Borrowed("what is meant")),
                fixes: Some(slip.written.clone()),
                ..SemanticSuggestion::default()
            }]);
        }
        let token = context.at_site(site).token(within(&reading.typed));
        match reading.next {
            condition::Next::Connector => Some(ask([Source::Connectors], &token)),
            condition::Next::Value {
                operator,
                left: Some(left),
                ..
            } if matches!(operator.as_str(), "+" | "-") && left.starts_with("(date") => {
                Some(ask([Source::Durations], &token))
            }
            _ => None,
        }
    }

    /// `baz --test bar` can also read as the value of `baz --test`'s flag.
    fn complete_multiword_head_as_argument(
        &self,
        site: &CompletionSite,
        context: &Context,
        contents: &str,
    ) -> Vec<SemanticSuggestion> {
        self.with_shorter_head_reading(site, context, contents, |engine, shorter, ctx| {
            let mut found = engine.dispatch_completion_site(shorter, ctx);
            // Keep only the argument value; drop command-kind results.
            found.retain(|candidate| {
                let command = matches!(candidate.kind, Some(SuggestionKind::Command(..)));
                if let (true, Some(trace)) = (command, ctx.trace) {
                    trace.dropped(
                        candidate.source.as_deref(),
                        candidate.suggestion.value.clone(),
                        "a command: the shorter reading of the head completes an argument",
                    );
                }
                !command
            });
            found
        })
        .unwrap_or_default()
    }

    /// Run `f` on the shorter command's reading of an ambiguous multi-word head (`foo bar`
    /// also reading as `foo`'s argument), with a context over the parse of that reading. One
    /// re-parse shared by dispatch and interactive routing so they cannot drift. `None` when
    /// there is no distinct argument site.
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

        // Owns the spans the resolved site borrows.
        let mut shorter_ws = StateWorkingSet::new(self.engine_state);
        let _ = shorter_ws.add_file("completer", contents.as_bytes());
        let shorter = parse_shorter_head_reading(&mut shorter_ws, site.span, None)?;

        let mut shorter_site = Self::finalize_site(
            Self::resolve_expression_site(&shorter, site.cursor, &shorter_ws),
            context,
            contents,
        );
        // A command-head result means no distinct argument; leave it to the primary dispatch.
        if matches!(shorter_site.kind, SiteKind::Command { .. }) {
            return None;
        }
        // A single-expression re-parse has no enclosing chain.
        shorter_site.contexts = vec![shorter_site.own_context()];
        shorter_site.piped = site.piped.clone();

        Some(f(
            self,
            &shorter_site,
            Context {
                working_set: &shorter_ws,
                ..*context
            },
        ))
    }

    /// The suggestions at `site`.
    fn dispatch_completion_site<'a>(
        &'a self,
        site: &'a CompletionSite<'a>,
        context: Context<'a>,
    ) -> Vec<SemanticSuggestion> {
        let context = context.at_site(site);
        if let Some(trace) = context.trace {
            trace.reading(site, &context);
        }

        match &site.kind {
            SiteKind::Command { node } => {
                // A cursor before a leading `^`/`%` is outside the command name.
                // Inserting a name there would put it in front of the sigil.
                if node.is_some_and(|node| match &node.expr {
                    Expr::Call(call) => site.cursor < call.head.start,
                    Expr::ExternalCall(head, _) => site.cursor < head.span.start,
                    _ => false,
                }) {
                    return Vec::new();
                }
                let mut found = ask(
                    [Source::Commands {
                        scope: self.command_scope_for_head(*node, site.span, context.working_set),
                        quoted: false,
                        parent: None,
                    }],
                    &context.token(site.span),
                );
                // What is piped in, for a preview of each command at work on it.
                if let Some(prior) = site.prior {
                    let input: Arc<str> =
                        String::from_utf8_lossy(context.working_set.get_span_contents(prior))
                            .trim()
                            .into();
                    for item in &mut found {
                        item.input = Some(Arc::clone(&input));
                    }
                }

                // A command group (`export zzz`) has no files to fall back on, and a word that is
                // no path is no program to run from one: only `./run`, `~/bin/run` and `/bin/ls`
                // are, as the shell runs them.
                let group = node.is_some_and(|node| matches!(node.expr, Expr::Garbage));
                let typed = String::from_utf8_lossy(context.prefix);
                let path_like = typed
                    .trim_start_matches(['"', '\'', '`', '^'])
                    .starts_with(['.', '~'])
                    || typed.contains(std::path::is_separator);
                if found.is_empty() && !group && path_like {
                    ask_fallback([Source::Paths { directories: false }], &context)
                } else {
                    found
                }
            }

            SiteKind::FlagName { .. }
            | SiteKind::FlagValue { .. }
            | SiteKind::Positional { .. } => self.dispatch_call_completion_site(site, &context),

            SiteKind::Operator { lhs } => ask(
                [Source::Operators(lhs)],
                &Context {
                    rows: site.rows.as_ref(),
                    ..context
                },
            ),

            SiteKind::Operand {
                members,
                comparison,
                ..
            } => ask(
                [Source::Operand {
                    members: members.clone(),
                    operator: *comparison,
                }],
                &context,
            ),

            SiteKind::CellPath { path } => {
                let mut found = ask(
                    [Source::CellPath {
                        path,
                        cursor: site.cursor,
                    }],
                    &Context {
                        rows: site.rows.as_ref(),
                        ..context
                    },
                );
                // A column named in a condition or closure of a call (`where size`) has the
                // call's help for that parameter.
                if let Some(at) = enclosing_argument(site) {
                    for item in &mut found {
                        item.help_at.get_or_insert_with(|| Arc::clone(&at));
                    }
                }
                found
            }

            SiteKind::Variable if context.prefix.starts_with(b"$") => {
                ask([Source::Variables], &context)
            }
            SiteKind::Variable => Vec::new(),

            SiteKind::AttributeName => ask([Source::Attributes], &context),

            SiteKind::AttributableItem => ask([Source::Attributables], &context),

            SiteKind::ExternalArg { call, .. } => {
                // A program that is no command at all is most likely a slip: the command meant is
                // the answer, in its place, wherever the cursor is on its line. What its
                // arguments would complete to is for a line that runs.
                let meant = match &call.expr {
                    Expr::ExternalCall(head, _) => self.command_meant(head, &context),
                    _ => None,
                };
                match meant {
                    Some(meant) => vec![meant],
                    None => self.dispatch_external_arg(site, &context),
                }
            }

            SiteKind::File => ask([Source::Paths { directories: false }], &context),

            SiteKind::Literal => Vec::new(),
        }
    }

    /// Complete an external call argument: its wrapped command line, or else the configured
    /// external completer, then files unless that answers or subcommands extend the call.
    /// The command meant by the head `head` of an external call, when it names no command,
    /// internal or on `PATH`, nor a path: the best match for it, put in its place.
    fn command_meant(&self, head: &Expression, context: &Context) -> Option<SemanticSuggestion> {
        let program = String::from_utf8_lossy(context.working_set.get_span_contents(head.span));
        let program = program.trim_start_matches('^');
        // A line for another machine knows its commands only by asking it.
        let known = context.delegation.is_some()
            || program.contains(std::path::is_separator)
            || program.is_empty()
            || Wrapper::named(program).is_some()
            || context.working_set.find_decl(program.as_bytes()).is_some()
            || (executable_files(context).iter()).any(|(name, _)| name == program);
        if known || head.span.start >= head.span.end {
            return None;
        }
        let found = ask(
            [Source::Commands {
                scope: CommandScope::All,
                quoted: false,
                parent: None,
            }],
            &context.token(head.span),
        );
        // A slip is close to what was meant: two edits at most, a swap counting as one, case
        // aside.
        let letters = |text: &str| -> Vec<String> {
            use unicode_segmentation::UnicodeSegmentation;
            text.to_lowercase()
                .graphemes(true)
                .map(str::to_owned)
                .collect()
        };
        let typed = letters(program);
        let mut meant = found.into_iter().find(|item| {
            let value = &item.suggestion.value;
            value != program
                && !value.contains(' ')
                && super::rank::damerau_levenshtein(&typed, &letters(value)) <= 2
        })?;
        // The arguments after it are kept as they are, and the cursor stays where it is on them.
        meant.suggestion.append_whitespace = false;
        let grows = meant.suggestion.value.len() as isize - program.len() as isize;
        meant.suggestion.cursor = context
            .relative(context.absolute_cursor())
            .checked_add_signed(grows);
        meant.source = Some(Cow::Borrowed("the command meant"));
        meant.fixes = Some(program.to_owned());
        Some(meant)
    }

    fn dispatch_external_arg(
        &self,
        site: &CompletionSite,
        context: &Context,
    ) -> Vec<SemanticSuggestion> {
        let SiteKind::ExternalArg {
            call: external_call,
            index,
        } = &site.kind
        else {
            return Vec::new();
        };
        let Expr::ExternalCall(head, arguments) = &external_call.expr else {
            return Vec::new();
        };
        let working_set = context.working_set;

        // A wrapper's command line completes as one of its own. An alias keeps its own name as
        // the head, so what it wraps is what says whether the line is a wrapper's.
        let mut on_option_value = false;
        if let Some(wrapper) = Wrapper::named(&external_program(working_set, head)) {
            let before = || {
                arguments
                    .iter()
                    .take(*index)
                    .map(|argument| argument.expr().span)
            };
            if let Some(wrapped) = Self::complete_wrapped(wrapper, before(), site, context) {
                return wrapped;
            }
            let (_, words) = Self::wrapper_words(before(), site, context);
            on_option_value = wrapper.pending_value(&words).is_some();
        }

        // Subcommands extending this call suppress the file fallback.
        let subcommands =
            self.subcommand_suggestions(context, external_call.span.start, site.cursor, None);

        let mut sources = Vec::new();
        // The user's configured external completer, which answers for this machine.
        if let Some(completer) = self
            .stack
            .get_config(self.engine_state)
            .completions
            .external
            .completer
            .as_ref()
            .filter(|_| !context.delegation.is_some_and(Delegation::is_remote))
        {
            sources.push(Source::Custom(UserCompletion::closure(
                working_set,
                completer,
            )));
        }
        // Files, when the source leaves the slot open. The value of a wrapper's option is not
        // one unless the wrapper says so.
        if subcommands.is_empty() && !on_option_value {
            sources.push(Source::Paths { directories: false });
        }

        let mut found = ask(sources, context);
        // What a completer lists after the program's name may name its subcommands.
        let program = String::from_utf8_lossy(working_set.get_span_contents(head.span));
        match index {
            0 => link_subcommands(
                &mut found,
                subcommands,
                program.trim_start_matches('^'),
                working_set,
            ),
            _ => found.extend(subcommands),
        }
        let at = Arc::new(HelpAt {
            command: HelpFor::External(program.trim_start_matches('^').to_owned()),
            slot: Slot::Argument,
        });
        for item in &mut found {
            if !matches!(item.kind, Some(SuggestionKind::Command(..))) {
                item.help_at.get_or_insert_with(|| Arc::clone(&at));
            }
        }
        found
    }

    /// The words of a wrapper's arguments up to the cursor, `before` the one under it and that
    /// one last, and where each starts on the line.
    fn wrapper_words<'a>(
        before: impl Iterator<Item = Span>,
        site: &'a CompletionSite,
        context: &Context<'a>,
    ) -> (Vec<usize>, Vec<&'a str>) {
        let text = context.buffer;
        let on_line = |absolute: usize| absolute.saturating_sub(context.offset);

        let mut starts = Vec::new();
        let mut words = Vec::new();
        for span in before {
            starts.push(on_line(span.start));
            // An alias expands to the call it wraps, and its arguments keep the spans of the
            // alias definition. They are not on this line, but they are words of the wrapper
            // all the same, and say where its command starts.
            let on_this_line =
                span.start >= context.offset && span.end <= context.offset + text.len();
            let word = if on_this_line {
                text.get(on_line(span.start)..on_line(span.end))
                    .unwrap_or_default()
            } else {
                std::str::from_utf8(context.working_set.get_span_contents(span)).unwrap_or_default()
            };
            words.push(word);
        }
        starts.push(on_line(site.span.start));
        words.push(&site.typed_prefix);
        (starts, words)
    }

    /// The command line a wrapper runs, completed as a line of its own when the cursor is in it.
    /// `before` are the spans of the wrapper's arguments ahead of the one under the cursor.
    /// `None` when the cursor is on the wrapper's own options.
    fn complete_wrapped(
        wrapper: &Wrapper,
        before: impl Iterator<Item = Span>,
        site: &CompletionSite,
        context: &Context,
    ) -> Option<Vec<SemanticSuggestion>> {
        let (starts, words) = Self::wrapper_words(before, site, context);

        // The value of an option is not part of the command line: what is listed for it, if
        // anything is.
        let Some(start) = wrapper.command_start(&words) else {
            let value = wrapper.pending_value(&words)??;
            return Some(ask([value.source()], context));
        };
        let wrapped = *starts.get(start)?;
        // `env` takes `NAME=value` where the command may start.
        let mut found = match wrapper.lists_assignments() && start + 1 == words.len() {
            true => ask([Source::System(System::EnvAssignments)], context),
            false => Vec::new(),
        };
        found.extend(delegation::complete(context, wrapped, Sources::default())?);
        Some(found)
    }

    /// Dispatch completions for call-bound sites.
    fn dispatch_call_completion_site(
        &self,
        site: &CompletionSite,
        context: &Context,
    ) -> Vec<SemanticSuggestion> {
        // Only call-bound kinds carry a call; anything else is an error here.
        let call = match &site.kind {
            SiteKind::FlagName { site, .. }
            | SiteKind::FlagValue { site, .. }
            | SiteKind::Positional { site, .. } => site.call,
            _ => return Vec::new(),
        };

        let declaration = context.working_set.get_decl(call.decl_id);
        // An argument that names columns names those of what is piped into the call, though
        // not where a condition awaits something else (`where size > ⌶`).
        // The value after the operator of a condition is read from the data, nothing else.
        if matches!(site.kind, SiteKind::Positional { .. })
            && let Some((members, operator)) = Self::operand_of(site, context)
        {
            return ask([Source::Operand { members, operator }], context);
        }
        let awaits_column = Self::awaits_column(site, context);
        let context = &Context {
            rows: (site.piped.as_ref()).filter(|ty| !piped::is_unknown(ty) && awaits_column),
            prior: site.prior.filter(|_| awaits_column),
            ..*context
        };

        // Nushell's own `exec` runs the command it is given, so that is a line of its own too.
        if matches!(site.kind, SiteKind::Positional { .. })
            && declaration.command_type() == CommandType::Builtin
            && let Some(wrapper) = Wrapper::named(declaration.name())
            && wrapper.shadowed_by_builtin()
        {
            let before = call
                .arguments
                .iter()
                .map(|argument| argument.span())
                .filter(|span| span.start < site.span.start);
            if let Some(wrapped) = Self::complete_wrapped(wrapper, before, site, context) {
                return wrapped;
            }
        }

        let signature = declaration.signature();

        // Subcommands are always offered and suppress the file-path fallback.
        let subcommands = self.subcommand_suggestions(
            context,
            call.head.start,
            site.cursor,
            Some(declaration.name()),
        );

        // Value kinds share one shape; only the `ArgType`, completer lookup, and the
        // `declared_shape` used for the empty-slot fallback differ.
        let argument_value = |arg_type, custom, arg_idx, declared_shape| {
            ask(
                self.value_sources(
                    custom,
                    ArgValueCompletion {
                        call,
                        arg_type,
                        arg_idx,
                        declared_shape,
                        cursor: site.cursor,
                    },
                    context,
                    &signature,
                    subcommands.is_empty(),
                ),
                context,
            )
        };

        let mut found = match &site.kind {
            // A word like a flag that comes after the rest of the arguments has begun belongs to
            // what they are, when the rest is a command line of its own: `ssh host ls -l`. The
            // rest's completer says so by delegating it.
            SiteKind::FlagName {
                sig_positional,
                arg_slot,
                ..
            } if let Some(rest) = signature
                .rest_positional
                .as_ref()
                .filter(|rest| rest.completion.is_some())
                .filter(|_| rest_has_begun(call, &signature, site.cursor))
                && let Some(delegated) = Some(argument_value(
                    ArgType::Positional(*sig_positional),
                    rest.completion.clone(),
                    *arg_slot,
                    Some(rest.shape.clone()),
                ))
                .filter(|answered| answered.iter().any(is_delegated)) =>
            {
                delegated
            }
            SiteKind::FlagName {
                sig_positional,
                arg_slot,
                ..
            } => match signature
                .get_positional(*sig_positional)
                .filter(|positional| {
                    signature.allows_unknown_args && positional.completion.is_some()
                }) {
                // `def --wrapped` binds an unknown `--x` to a positional, so its declared
                // completer answers next to the flags (#19097); it already falls back to
                // the command-wide one. An undeclared one would only list files.
                Some(positional) => {
                    let mut flags = ask([Source::Flags(call.decl_id)], context);
                    flags.extend(argument_value(
                        ArgType::Positional(*sig_positional),
                        positional.completion.clone(),
                        *arg_slot,
                        Some(positional.shape.clone()),
                    ));
                    flags
                }
                None => self.complete_flag_names(call.decl_id, context, &signature),
            },
            SiteKind::FlagValue { flag, arg_slot, .. } => {
                let resolved = find_flag(&signature, *flag);
                argument_value(
                    ArgType::Flag(Cow::Borrowed(flag.name())),
                    resolved.as_ref().and_then(|flag| flag.completion.clone()),
                    *arg_slot,
                    resolved.as_ref().and_then(|flag| flag.arg.clone()),
                )
            }
            SiteKind::Positional {
                sig_positional,
                arg_slot,
                ..
            } => {
                let positional = signature.get_positional(*sig_positional);
                argument_value(
                    ArgType::Positional(*sig_positional),
                    positional.and_then(|positional| positional.completion.clone()),
                    *arg_slot,
                    positional.map(|positional| positional.shape.clone()),
                )
            }
            _ => Vec::new(),
        };

        leave_out_what_is_written(
            &mut found,
            site,
            call,
            &signature,
            context.working_set,
            context.offset,
        );
        link_subcommands(
            &mut found,
            subcommands,
            declaration.name(),
            context.working_set,
        );
        // Whatever is offered here sits in a flag or a parameter of the call, which its
        // preview has help for. (A subcommand is a command, with help of its own.)
        let slot = match &site.kind {
            SiteKind::FlagName { .. } => Some(Slot::Flag),
            SiteKind::FlagValue { flag, .. } => Some(Slot::FlagValue(flag.name().to_owned())),
            SiteKind::Positional { sig_positional, .. } => Some(Slot::Positional(*sig_positional)),
            _ => None,
        };
        if let Some(slot) = slot {
            let at = Arc::new(HelpAt {
                command: HelpFor::Decl(call.decl_id),
                slot,
            });
            for item in &mut found {
                if !matches!(item.kind, Some(SuggestionKind::Command(_, Some(_)))) {
                    item.help_at.get_or_insert_with(|| Arc::clone(&at));
                }
            }
        }
        found
    }

    /// Resolve the contextual state and constraints at the cursor's location.
    pub(crate) fn resolve_completion_site<'a>(
        block: &'a Block,
        context: &Context<'a>,
        contents: &'a str,
    ) -> CompletionSite<'a> {
        let working_set = context.working_set;
        let absolute_position = context.absolute_cursor();

        // The closures and subexpressions the cursor is nested in, outermost first.
        let chain = enclosing_elements(block, working_set, absolute_position);

        // The token whose span the cursor is inside of, or at the trailing edge of.
        let touched_expression = block
            .find_map(working_set, &|expression: &Expression| {
                find_pipeline_element_by_position(expression, working_set, absolute_position)
            })
            .or_else(|| check_redirection_in_block(block, absolute_position));

        // The target of a redirection is where a path belongs.
        let target = redirection_target_at(block, working_set, absolute_position);
        let mut site = match innermost_expression(touched_expression, &chain) {
            Some(expression) if target.is_some_and(|target| std::ptr::eq(target, expression)) => {
                CompletionSite::at(absolute_position, SiteKind::File, expression.span)
            }
            Some(expression) => {
                Self::resolve_expression_site(expression, absolute_position, working_set)
            }
            None => Self::resolve_fallback_site(block, working_set, absolute_position),
        };

        site = promote_row_condition_file(site, &chain, working_set, absolute_position);
        // The start of a closure, a block or a subexpression, or the place after a pipe in one,
        // is where a command goes.
        let fresh = target
            .is_none()
            .then(|| fresh_command_in(&chain, working_set, absolute_position))
            .flatten();
        if fresh.is_some() {
            site = CompletionSite::at(
                absolute_position,
                SiteKind::Command { node: None },
                Span::point(absolute_position),
            );
        }

        site.contexts = Self::contexts_of(&chain, working_set, absolute_position, &site);
        let flow = Flow::new(working_set, context.stack);
        site.nests = nests_of(&chain, &flow);
        let own = site.kind.element().and_then(|element| {
            // An element that uses `$in` is collected, and its nest is the collect around it.
            (site.nests.iter()).position(|nest| {
                std::ptr::eq(nest.element, element)
                    || matches!(&nest.element.expr, Expr::Collect(_, inner) if std::ptr::eq(inner.as_ref(), element))
            })
        });
        // What flows into the first element of a block is what flows into the call that runs it.
        site.piped = own.and_then(|at| {
            let nest = &site.nests[at];
            (nest.input.clone()).or_else(|| piped::block_input(working_set, &site.nests[..at]))
        });
        // A site with no element of its own (a variable, an operator, an operand) is still in
        // one: the nest whose element holds the cursor says what flows into it.
        if site.piped.is_none() {
            site.piped = (site.nests.iter().rev())
                .find(|nest| touches(nest.element.span, absolute_position))
                .and_then(|nest| nest.input.clone())
                .or_else(|| piped::block_input(working_set, &site.nests));
        }
        site.prior = own.and_then(|at| {
            let nest = &site.nests[at];
            nest.prior.or(nest.feed)
        });
        site.feed = own.and_then(|at| site.nests[at].feed);
        site.rows = Self::head_rows(&site, working_set);
        // The row a cell path starts with is read from the data its condition or closure is run on.
        if let Some(source) = Self::head_prior(&site, working_set) {
            site.prior = Some(source.span);
            site.feed = source.feed;
        }
        site.prelude = Self::prelude_of(&chain, working_set);
        if matches!(site.kind, SiteKind::Command { node: None }) {
            let flow = flow.within_nests(&site.nests);
            site.piped = after_pipe(
                fresh.unwrap_or(block),
                working_set,
                absolute_position,
                &flow,
            );
            // Nothing before the cursor in a block: what flows into the block flows into it.
            if fresh.is_some() && site.piped.is_none() {
                site.piped = piped::block_input(working_set, &site.nests);
            }
        }
        Self::finalize_site(site, context, contents)
    }

    /// The chain of contexts the cursor lives in, outermost first. `site` supplies the
    /// innermost one, so it stays the resolution the dispatcher itself acts on rather than
    /// a second, possibly disagreeing, reading of the same position.
    fn contexts_of<'a>(
        chain: &[Enclosing<'a>],
        working_set: &'a StateWorkingSet,
        absolute_position: usize,
        site: &CompletionSite<'a>,
    ) -> Vec<Level<'a>> {
        let target_element = site.kind.element();

        // Locate the target element's index or default to the final index safely.
        let innermost_index = target_element
            .and_then(|target| {
                chain
                    .iter()
                    .position(|(candidate, ..)| std::ptr::eq(*candidate, target))
            })
            .unwrap_or_else(|| chain.len().saturating_sub(1));

        chain[..innermost_index]
            .iter()
            .map(|&(expression, descent, _)| Level {
                cursor: Self::resolve_expression_site(expression, absolute_position, working_set)
                    .kind
                    .resolved(),
                element: Some(expression),
                descent,
            })
            .chain(std::iter::once(Level {
                element: target_element.or_else(|| {
                    chain
                        .get(innermost_index)
                        .map(|&(expression, ..)| expression)
                }),
                ..site.own_context()
            }))
            .collect()
    }

    /// The variable heading the cell path of `site`.
    fn head_var(site: &CompletionSite, working_set: &StateWorkingSet) -> Option<VarId> {
        let path = match &site.kind {
            SiteKind::Operand {
                head: OperandHead::Var(id),
                ..
            } => return Some(*id),
            // The variable of that name that a closure or a loop around the cursor declares.
            SiteKind::Operand {
                head: OperandHead::Named(name),
                ..
            } => {
                let declared_as = |id: VarId| {
                    let declaration = working_set.get_variable(id).declaration_span;
                    working_set.get_span_contents(declaration) == name.as_bytes()
                };
                return (site.nests.iter().rev())
                    .flat_map(|nest| &nest.rows)
                    .map(|(id, _)| *id)
                    .find(|&id| declared_as(id))
                    .or_else(|| (name == "in").then_some(nu_protocol::IN_VARIABLE_ID));
            }
            SiteKind::CellPath { path } => path,
            SiteKind::Operator { lhs } => match &lhs.expr {
                Expr::FullCellPath(path) => path.as_ref(),
                _ => return None,
            },
            _ => return None,
        };
        match path.head.expr {
            Expr::Var(var_id) => Some(var_id),
            _ => None,
        }
    }

    /// What the variable heading the cell path of `site` stands for, if it names the rows piped in.
    fn head_rows(site: &CompletionSite, working_set: &StateWorkingSet) -> Option<Type> {
        let var_id = Self::head_var(site, working_set)?;
        let rows = piped::rows_named(working_set, &site.nests, var_id)
            .filter(|rows| !piped::is_unknown(rows))?;
        // `$in` in the condition of `where` is a row of what is piped in, as a parameter is.
        let of_a_condition = site.nests.iter().any(|nest| {
            matches!(&nest.element.expr, Expr::Collect(id, inner)
                if (*id == var_id || var_id == nu_protocol::IN_VARIABLE_ID)
                    && matches!(&inner.expr, Expr::Call(call)
                        if working_set.get_decl(call.decl_id).name() == "where"))
        });
        Some(if of_a_condition {
            piped::row_of(&rows)
        } else {
            rows
        })
    }

    /// The pipeline whose rows the variable heading the cell path of `site` stands for, when the
    /// condition or closure it is a parameter of is run on each of them.
    fn head_prior(site: &CompletionSite, working_set: &StateWorkingSet) -> Option<piped::Source> {
        piped::rows_source(&site.nests, Self::head_var(site, working_set)?)
    }

    /// The `let` and `const` statements that come before the elements of `chain`, each in its own
    /// block, outermost first: the variables the pipelines the cursor is nested in may read.
    fn prelude_of(chain: &[Enclosing], working_set: &StateWorkingSet) -> Vec<Span> {
        /// How many statements are kept, the nearest ones.
        const KEPT: usize = 16;
        let mut statements = Vec::new();
        for &(element, _, block) in chain {
            for pipeline in &block.pipelines {
                if (pipeline.elements.iter())
                    .any(|candidate| std::ptr::eq(&candidate.expr, element))
                {
                    break;
                }
                if let [only] = pipeline.elements.as_slice()
                    && only.redirection.is_none()
                    && let Expr::Call(call) = &only.expr.expr
                    && piped::is_binding(working_set, call)
                {
                    statements.push(only.expr.span);
                }
            }
        }
        statements.split_off(statements.len().saturating_sub(KEPT))
    }

    /// Fill `typed_prefix`/`cursor` from the final span so they never disagree.
    fn finalize_site<'a>(
        mut site: CompletionSite<'a>,
        context: &Context,
        contents: &'a str,
    ) -> CompletionSite<'a> {
        let token_start = context.relative(site.span.start);
        site.typed_prefix = contents
            .get(token_start..context.buffer.len())
            .map(Cow::Borrowed)
            .unwrap_or(Cow::Borrowed(""));
        site.cursor = context.absolute_cursor();
        site
    }

    fn resolve_expression_site<'a>(
        expression: &'a Expression,
        absolute_position: usize,
        working_set: &'a StateWorkingSet,
    ) -> CompletionSite<'a> {
        // The parser gives up on `export` and `export d`, leaving garbage; they are still the
        // start of a command (`export def`) whatever follows the cursor.
        if matches!(expression.expr, Expr::Garbage) && heads_command_group(working_set, expression)
        {
            return CompletionSite::at(
                absolute_position,
                SiteKind::command(expression),
                Span::new(
                    expression.span.start,
                    expression.span.end.max(absolute_position),
                ),
            );
        }
        // Past any other keyword the parser could not read yet (`if `, `alias `, `match `) comes a
        // name being declared or an expression: no file, and a variable once `$` is typed.
        if matches!(expression.expr, Expr::Garbage)
            && keyword_end(working_set, expression).is_some_and(|end| absolute_position > end)
        {
            let typed = working_set.get_span_contents(Span::new(
                expression.span.start,
                absolute_position.min(expression.span.end),
            ));
            let start = typed
                .iter()
                .rposition(u8::is_ascii_whitespace)
                .map_or(absolute_position, |gap| expression.span.start + gap + 1);
            let start = if absolute_position > expression.span.end {
                absolute_position
            } else {
                start
            };
            // A condition the parser could not read yet (`if $row.type == ⌶`) still compares a
            // column of a row.
            let text = String::from_utf8_lossy(working_set.get_span_contents(Span::new(
                expression.span.start,
                absolute_position.min(expression.span.end),
            )));
            if let Some((name, members, comparison)) = typed_comparison(&text) {
                return CompletionSite::at(
                    absolute_position,
                    SiteKind::Operand {
                        head: OperandHead::Named(name),
                        members,
                        comparison,
                    },
                    Span::new(start, absolute_position),
                );
            }
            return CompletionSite::at(
                absolute_position,
                SiteKind::Variable,
                Span::new(start, absolute_position),
            );
        }

        // An element collected for the `$in` it uses is the call inside, which the lines below
        // leave to the call's own sites.
        let expression = match &expression.expr {
            Expr::Collect(_, inner) if matches!(inner.expr, Expr::Call(_)) => inner.as_ref(),
            _ => expression,
        };
        // The value of a comparison of a column of the rows a closure is run on is read from them.
        if !matches!(expression.expr, Expr::Call(_) | Expr::ExternalCall(..))
            && let Some(site) = Self::operand_site(expression, absolute_position, working_set)
        {
            return site;
        }

        // What an operator is still waiting for is a value of the user's to write: a file is no
        // more likely than anything else. (`not` and `!` before nothing parse as a program.)
        let negation = matches!(&expression.expr, Expr::ExternalCall(head, arguments)
            if arguments.is_empty()
                && matches!(working_set.get_span_contents(head.span), b"not" | b"!"));
        if (negation || !matches!(expression.expr, Expr::Call(_) | Expr::ExternalCall(..)))
            && awaits_operand(working_set, expression.span.start, absolute_position)
        {
            return CompletionSite::at(
                absolute_position,
                SiteKind::Variable,
                Span::point(absolute_position),
            );
        }

        // Cursor past expression: only calls/attribute blocks own trailing gap.
        if absolute_position > expression.span.end && !owns_trailing_gap(&expression.expr) {
            let kind = if is_unclosed_string(working_set, expression) {
                // The cursor is in the text of the string, which no operator follows.
                SiteKind::Literal
            } else if is_operator_lhs(&expression.expr) || finishes_operand(&expression.expr) {
                SiteKind::Operator { lhs: expression }
            } else if is_assignment(&expression.expr) {
                // A statement is done: whatever comes next is a new one, after a separator.
                SiteKind::Variable
            } else if matches!(expression.expr, Expr::BinaryOp(..) | Expr::UnaryNot(_)) {
                // An operation the parser could not read (`1 2`) is no path either.
                SiteKind::Literal
            } else {
                SiteKind::File
            };
            return CompletionSite::at(absolute_position, kind, Span::point(absolute_position));
        }

        // Default to file completion; overridden below where the expression warrants it.
        match &expression.expr {
            Expr::Call(call) => Self::resolve_call_site(
                CallSite {
                    call,
                    element: expression,
                },
                absolute_position,
                working_set,
            ),
            Expr::ExternalCall(head, arguments) => {
                Self::resolve_external_call_site(expression, head, arguments, absolute_position)
            }
            Expr::AttributeBlock(attribute_block) => {
                Self::resolve_attribute_site(attribute_block, absolute_position)
            }
            Expr::Var(_) => {
                CompletionSite::at(absolute_position, SiteKind::Variable, expression.span)
            }
            // `$foo` alone is the variable; `$foo.bar` or `$foo.` is a cell path.
            Expr::FullCellPath(full_cell_path) => {
                let has_dot = working_set
                    .get_span_contents(expression.span)
                    .ends_with(b".");

                let kind = if full_cell_path.tail.is_empty() && !has_dot {
                    SiteKind::Variable
                } else {
                    SiteKind::CellPath {
                        path: full_cell_path,
                    }
                };

                CompletionSite::at(absolute_position, kind, expression.span)
            }
            // Operator site only on its token; otherwise resolve value side.
            Expr::BinaryOp(left_hand_side, operator, right_hand_side) => {
                let value_side = match absolute_position {
                    before if before < operator.span.start => Some(left_hand_side),
                    after if after > operator.span.end => Some(right_hand_side),
                    _ => None,
                };

                match value_side {
                    Some(side) => {
                        Self::resolve_expression_site(side, absolute_position, working_set)
                    }
                    None => CompletionSite::at(
                        absolute_position,
                        SiteKind::Operator {
                            lhs: left_hand_side.as_ref(),
                        },
                        operator.span,
                    ),
                }
            }
            // `$in` in an element has it collected: the element is what is inside.
            Expr::Collect(_, inner) => {
                Self::resolve_expression_site(inner, absolute_position, working_set)
            }
            // A literal or a block is a value being written, which is no path.
            expr if is_operator_lhs(expr) => {
                CompletionSite::at(absolute_position, SiteKind::Literal, expression.span)
            }
            _ => CompletionSite::at(absolute_position, SiteKind::File, expression.span),
        }
    }

    /// The site of the value being written after the last comparison of `expression`, when that
    /// compares a cell path of a variable and the cursor is after its operator: nothing is known
    /// of the values of anything else, and none is a path.
    fn operand_site<'a>(
        expression: &'a Expression,
        absolute_position: usize,
        working_set: &StateWorkingSet,
    ) -> Option<CompletionSite<'a>> {
        let (path, comparison, value) =
            awaited_comparison(working_set, expression, absolute_position)?;
        let span = match value.expr {
            Expr::Garbage => Span::point(absolute_position),
            _ if value.span.start <= absolute_position => value.span,
            _ => Span::point(absolute_position),
        };
        let kind = match path.head.expr {
            Expr::Var(id) => SiteKind::Operand {
                head: OperandHead::Var(id),
                members: path.tail.clone(),
                comparison,
            },
            _ => SiteKind::Literal,
        };
        Some(CompletionSite::at(absolute_position, kind, span))
    }

    /// The site of a pattern of a `match` on a cell path of a variable (`match $row.type { ⌶`),
    /// where the values that column holds may be written: the cursor is where an arm begins, or in
    /// the first word of it.
    fn match_pattern_site<'a>(
        site: CallSite<'a>,
        absolute_position: usize,
        working_set: &StateWorkingSet,
    ) -> Option<CompletionSite<'a>> {
        let declaration = working_set.get_decl(site.call.decl_id);
        if declaration.command_type() != CommandType::Keyword || declaration.name() != "match" {
            return None;
        }
        let Expr::FullCellPath(path) = &site.call.positional_iter().next()?.expr else {
            return None;
        };
        let Expr::Var(id) = path.head.expr else {
            return None;
        };
        let text = String::from_utf8_lossy(
            working_set.get_span_contents(Span::new(path.head.span.end, absolute_position)),
        );
        // Where the arm under the cursor begins, in the braces of the match: after the opening
        // brace, a comma or a line, unless it is past the `=>` of the arm.
        let (mut depth, mut begins, mut in_result, mut at) = (0usize, 0, false, 0);
        for (index, c) in text.char_indices() {
            match c {
                '{' | '[' | '(' => {
                    depth += 1;
                    if depth == 1 {
                        (begins, in_result) = (index + 1, false);
                    }
                }
                '}' | ']' | ')' => depth = depth.checked_sub(1)?,
                ',' | '\n' if depth == 1 => (begins, in_result) = (index + 1, false),
                '>' if depth == 1 && text[..index].ends_with('=') => in_result = true,
                _ => {}
            }
            at = index + c.len_utf8();
        }
        let typed = text.get(begins..at)?.trim_start();
        if depth != 1 || in_result || typed.contains(char::is_whitespace) {
            return None;
        }
        Some(CompletionSite::at(
            absolute_position,
            SiteKind::Operand {
                head: OperandHead::Var(id),
                members: path.tail.clone(),
                comparison: Comparison::Equal,
            },
            Span::new(absolute_position - typed.len(), absolute_position),
        ))
    }

    /// The site of the value of the comparison a condition ends with, in an `if` or `while` whose
    /// condition the parser could not read yet (`if $row.type == ⌶`, before the block is typed):
    /// the variable is known by the name written.
    fn condition_operand_site<'a>(
        site: CallSite<'a>,
        absolute_position: usize,
        working_set: &StateWorkingSet,
    ) -> Option<CompletionSite<'a>> {
        let declaration = working_set.get_decl(site.call.decl_id);
        if declaration.command_type() != CommandType::Keyword
            || !matches!(declaration.name(), "if" | "while" | "where")
        {
            return None;
        }
        let condition = Span::new(site.call.head.end, absolute_position);
        let text = String::from_utf8_lossy(working_set.get_span_contents(condition));
        let (name, members, comparison) = typed_comparison(&text)?;
        // `where` names its row `$it` or `$in`; the first is the condition's own to read.
        if declaration.name() == "where" && name != "in" {
            return None;
        }
        let typed = text.rsplit(char::is_whitespace).next().map_or(0, str::len);
        Some(CompletionSite::at(
            absolute_position,
            SiteKind::Operand {
                head: OperandHead::Named(name),
                members,
                comparison,
            },
            Span::new(absolute_position - typed, absolute_position),
        ))
    }

    /// Resolve a bare external call; the head completes as a command, else
    /// [`SiteKind::ExternalArg`].
    fn resolve_external_call_site<'a>(
        expression: &'a Expression,
        head: &'a Expression,
        arguments: &'a [ExternalArgument],
        absolute_position: usize,
    ) -> CompletionSite<'a> {
        if absolute_position <= head.span.end {
            return CompletionSite::at(
                absolute_position,
                SiteKind::command(expression),
                command_name_span(head.span, expression.span, absolute_position),
            );
        }

        // An existing argument the cursor touches, or else the trailing empty slot.
        let (index, span) = arguments
            .iter()
            .enumerate()
            .find_map(|(index, argument)| {
                touches(argument.expr().span, absolute_position)
                    .then_some((index, argument.expr().span))
            })
            .unwrap_or((arguments.len(), Span::point(absolute_position)));

        CompletionSite::at(
            absolute_position,
            SiteKind::ExternalArg {
                call: expression,
                index,
            },
            span,
        )
    }

    /// Classify the cursor in a call, most specific first: head, existing argument,
    /// row-condition operator/value gaps, then the trailing slot.
    fn resolve_call_site<'a>(
        site: CallSite<'a>,
        absolute_position: usize,
        working_set: &'a StateWorkingSet,
    ) -> CompletionSite<'a> {
        if absolute_position <= site.call.head.end {
            return CompletionSite::at(
                absolute_position,
                SiteKind::command(site.element),
                command_name_span(site.call.head, site.element.span, absolute_position),
            );
        }
        // A condition that is an expression (`if $row.size > ⌶`) is no argument to read as a path.
        site.call
            .positional_iter()
            .filter(|argument| touches(argument.span, absolute_position))
            .find_map(|argument| {
                // The guards and results of the arms of a `match` are expressions too.
                let arms = match &argument.expr {
                    Expr::MatchBlock(arms) => arms.as_slice(),
                    _ => &[],
                };
                (arms.iter())
                    .flat_map(|arm| [arm.guard.as_deref(), Some(&arm.body)])
                    .flatten()
                    .chain(std::iter::once(argument))
                    .find_map(|term| Self::operand_site(term, absolute_position, working_set))
            })
            .or_else(|| Self::condition_operand_site(site, absolute_position, working_set))
            .or_else(|| Self::match_pattern_site(site, absolute_position, working_set))
            .or_else(|| Self::argument_touching(site, absolute_position, working_set))
            .or_else(|| Self::expression_gap_operator(site, working_set, absolute_position))
            .or_else(|| Self::row_condition_operator(site, working_set, absolute_position))
            .or_else(|| Self::row_condition_value_gap(site, working_set, absolute_position))
            .unwrap_or_else(|| Self::trailing_slot(site, working_set, absolute_position))
    }

    /// The existing argument the cursor touches, if any.
    fn argument_touching<'a>(
        site: CallSite<'a>,
        absolute_position: usize,
        working_set: &StateWorkingSet,
    ) -> Option<CompletionSite<'a>> {
        let (argument_index, argument) = site
            .call
            .arguments
            .iter()
            .enumerate()
            .find(|(_, argument)| touches(argument.span(), absolute_position))?;
        Some(Self::resolve_argument_site(
            site,
            argument,
            argument_index,
            absolute_position,
            working_set,
        ))
    }

    /// Classify the trailing slot (flag value, flag name, or positional) by the
    /// trailing non-whitespace token.
    fn trailing_slot<'a>(
        site: CallSite<'a>,
        working_set: &StateWorkingSet,
        absolute_position: usize,
    ) -> CompletionSite<'a> {
        let CallSite { call, .. } = site;
        // Only the arguments before the cursor: in a parsed file, or with the
        // cursor moved back, more can follow it.
        let before = call
            .arguments
            .iter()
            .take_while(|argument| argument.span().end <= absolute_position)
            .count();
        let gap_start = call.arguments[..before]
            .last()
            .map_or(call.head.end, |argument| argument.span().end)
            .min(absolute_position);

        let gap = working_set.get_span_contents(Span::new(gap_start, absolute_position));

        // A redirection with no target yet is read as an argument of the command: its target is
        // a path, whatever the command takes. (A `>` that is garbage to the parser compares:
        // `if 1 > ⌶`.)
        if call.arguments[..before]
            .last()
            .filter(|argument| !matches!(argument.expr().map(|e| &e.expr), Some(Expr::Garbage)))
            .is_some_and(|argument| is_redirection(working_set.get_span_contents(argument.span())))
            && gap.iter().all(u8::is_ascii_whitespace)
        {
            return CompletionSite::at(
                absolute_position,
                SiteKind::File,
                Span::point(absolute_position),
            );
        }

        // Start just past the last whitespace in the gap.
        let token_start = gap
            .iter()
            .rposition(u8::is_ascii_whitespace)
            .map_or(gap_start, |index| gap_start + index + 1);

        let trailing_token = Span::new(token_start, absolute_position);
        let token_is_flag = is_flag_token(working_set, trailing_token);

        let point = Span::point(absolute_position);

        if let Some(flag_ref) = flag_awaiting_value(call, &call.arguments[..before], working_set) {
            // `arg_slot` past the arguments before the cursor: no node exists yet;
            // `ArgValueCompletion` reads `None`.
            CompletionSite::at(
                absolute_position,
                SiteKind::FlagValue {
                    site,
                    flag: flag_ref,
                    arg_slot: before,
                },
                point,
            )
        } else {
            let sig_positional = count_positionals(call, before);
            let arg_slot = before;
            if token_is_flag {
                CompletionSite::at(
                    absolute_position,
                    SiteKind::FlagName {
                        site,
                        sig_positional,
                        arg_slot,
                    },
                    trailing_token,
                )
            } else {
                CompletionSite::at(
                    absolute_position,
                    SiteKind::Positional {
                        site,
                        sig_positional,
                        arg_slot,
                    },
                    point,
                )
            }
        }
    }

    /// Trailing `where $in.name ⌶` is an operator position too: a condition written as an
    /// expression is an argument the call takes whole, and what follows its last operand in the
    /// gap goes on with it, not a new argument.
    fn expression_gap_operator<'a>(
        site: CallSite<'a>,
        working_set: &StateWorkingSet,
        absolute_position: usize,
    ) -> Option<CompletionSite<'a>> {
        let signature = working_set.get_decl(site.call.decl_id).signature();
        let index = site.call.positional_iter().count().checked_sub(1)?;
        let takes_expression = |shape: &SyntaxShape| {
            matches!(
                shape,
                SyntaxShape::MathExpression | SyntaxShape::RowCondition
            )
        };
        let shape = &signature.get_positional(index)?.shape;
        if !(takes_expression(shape)
            || matches!(shape, SyntaxShape::OneOf(shapes) if shapes.iter().any(takes_expression)))
        {
            return None;
        }
        let argument = site.call.positional_iter().last()?;
        // Past the `and`, `or` and `xor` it goes on with: the last operand.
        let mut term = argument;
        while let Expr::BinaryOp(_, operator, rhs) = &term.expr
            && matches!(operator.expr, Expr::Operator(Operator::Boolean(_)))
        {
            term = rhs;
        }
        (absolute_position > term.span.end
            && is_operator_lhs(&term.expr)
            && working_set
                .get_span_contents(Span::new(term.span.end, absolute_position))
                .iter()
                .all(u8::is_ascii_whitespace))
        .then(|| {
            CompletionSite::at(
                absolute_position,
                SiteKind::Operator { lhs: term },
                Span::point(absolute_position),
            )
        })
    }

    /// Trailing `where name ⌶` is an operator position.
    fn row_condition_operator<'a>(
        site: CallSite<'a>,
        working_set: &'a StateWorkingSet,
        absolute_position: usize,
    ) -> Option<CompletionSite<'a>> {
        let mut last_term = RowCondition::trailing(site)?.last_term(working_set)?;
        // Of a chain, what the last `and`, `or` or `xor` goes on with.
        while let Expr::BinaryOp(_, operator, rhs) = &last_term.expr
            && matches!(operator.expr, Expr::Operator(Operator::Boolean(_)))
        {
            last_term = rhs;
        }
        (absolute_position > last_term.span.end
            && is_operator_lhs(&last_term.expr)
            && working_set
                .get_span_contents(Span::new(last_term.span.end, absolute_position))
                .iter()
                .all(u8::is_ascii_whitespace))
        .then(|| {
            CompletionSite::at(
                absolute_position,
                SiteKind::Operator { lhs: last_term },
                Span::point(absolute_position),
            )
        })
    }

    /// `where size > ⌶` / `where size > 1 ⌶` is still the condition, not a new positional.
    fn row_condition_value_gap<'a>(
        site: CallSite<'a>,
        working_set: &'a StateWorkingSet,
        absolute_position: usize,
    ) -> Option<CompletionSite<'a>> {
        let cond = RowCondition::trailing(site)?;
        let last_term = cond.last_term(working_set)?;
        // The end of what the condition has so far: the operator of a comparison, or a lone `not`,
        // which the parser takes for garbage.
        let begun_at = match &last_term.expr {
            Expr::BinaryOp(_, operator, _) => operator.span.end,
            Expr::Garbage if working_set.get_span_contents(last_term.span) == b"not" => {
                last_term.span.end
            }
            _ => return None,
        };
        (absolute_position >= cond.arg_span.end
            && absolute_position > begun_at
            && working_set
                .get_span_contents(Span::new(cond.arg_span.end, absolute_position))
                .iter()
                .all(u8::is_ascii_whitespace))
        .then(|| {
            cond.site_at(
                working_set,
                absolute_position,
                Span::point(absolute_position),
            )
        })
    }

    fn resolve_argument_site<'a>(
        site: CallSite<'a>,
        argument: &'a Argument,
        argument_index: usize,
        absolute_position: usize,
        working_set: &StateWorkingSet,
    ) -> CompletionSite<'a> {
        let sig_positional = count_positionals(site.call, argument_index);
        let flag_name = SiteKind::FlagName {
            site,
            sig_positional,
            arg_slot: argument_index,
        };

        let (kind, span) = match argument {
            Argument::Named((name, short, optional_value)) => {
                if let Some(value_expression) = optional_value
                    .as_ref()
                    .filter(|value| touches(value.span, absolute_position))
                {
                    (
                        SiteKind::FlagValue {
                            site,
                            flag: FlagRef::from_named(name, short.as_ref()),
                            arg_slot: argument_index,
                        },
                        value_expression.span,
                    )
                } else {
                    // Only the name is completed; `Argument::span` would cover the value after it.
                    (flag_name, name.span)
                }
            }
            // A positional/unknown token starting with `-` is a flag name being typed.
            Argument::Positional(_) | Argument::Unknown(_) => {
                let kind = if is_flag_token(working_set, argument.span()) {
                    flag_name
                } else {
                    SiteKind::Positional {
                        site,
                        sig_positional,
                        arg_slot: argument_index,
                    }
                };
                (kind, argument.span())
            }
            Argument::Spread(_) => (SiteKind::File, argument.span()),
        };

        CompletionSite::at(absolute_position, kind, span)
    }

    fn resolve_attribute_site<'a>(
        attribute_block: &'a AttributeBlock,
        absolute_position: usize,
    ) -> CompletionSite<'a> {
        if let Some(attribute) = attribute_block
            .attributes
            .iter()
            .find(|attribute| touches(attribute.expr.span, absolute_position))
        {
            return CompletionSite::at(
                absolute_position,
                SiteKind::AttributeName,
                attribute.expr.span,
            );
        }

        if touches(attribute_block.item.span, absolute_position) {
            return CompletionSite::at(
                absolute_position,
                SiteKind::AttributableItem,
                attribute_block.item.span,
            );
        }

        // Past the last attribute is the item's slot; earlier gaps type another attribute.
        let kind = match attribute_block.attributes.last() {
            Some(last) if absolute_position >= last.expr.span.end => SiteKind::AttributableItem,
            _ => SiteKind::AttributeName,
        };

        CompletionSite::at(absolute_position, kind, Span::point(absolute_position))
    }

    fn resolve_fallback_site<'a>(
        block: &'a Block,
        working_set: &'a StateWorkingSet,
        absolute_position: usize,
    ) -> CompletionSite<'a> {
        let last_element = block
            .pipelines
            .last()
            .and_then(|pipeline| pipeline.elements.last())
            .map(|element| &element.expr);

        // A bare `@` opens an attribute name; trailing an attribute block completes its item.
        let kind = if last_element
            .map(|element| working_set.get_span_contents(element.span))
            .is_some_and(|bytes| bytes.ends_with(b"@"))
        {
            SiteKind::AttributeName
        } else if matches!(last_element.map(|e| &e.expr), Some(Expr::AttributeBlock(_))) {
            SiteKind::AttributableItem
        } else {
            SiteKind::Command { node: None }
        };

        CompletionSite::at(absolute_position, kind, Span::point(absolute_position))
    }
    /// The column and comparison a value is awaited for, where the cursor is after the operator of
    /// the last comparison of a row condition (`where size > ⌶`, `where type == fi⌶`,
    /// `where a == 1 and b != ⌶`), and the column is one of the row.
    fn operand_of(
        site: &CompletionSite,
        context: &Context,
    ) -> Option<(Vec<PathMember>, Comparison)> {
        let condition = RowCondition::trailing(site.kind.call_site()?)?;
        let block = context.working_set.get_block(condition.block_id);
        let signature = &block.signature;
        let row = (signature.required_positional.first())
            .or(signature.optional_positional.first())?
            .var_id?;
        let (term, collected) = RowCondition::unwrapped(context.working_set, condition.block_id)?;
        let (path, comparison, _) = awaited_comparison(context.working_set, term, site.cursor)?;
        matches!(path.head.expr, Expr::Var(id) if id == row || collected.contains(&id))
            .then(|| (path.tail.clone(), comparison))
    }

    /// Whether a column may come next in the row condition `site` is in, if it is in one: not
    /// before the operator or the value after it, only at its start or after `and`, `or`, `xor`
    /// and `not`.
    fn awaits_column(site: &CompletionSite, context: &Context) -> bool {
        let Some(condition) = site.kind.call_site().and_then(RowCondition::trailing) else {
            return true;
        };
        let typed = Span::new(
            condition.arg_span.start,
            site.cursor.max(condition.arg_span.start),
        );
        let typed = context.working_set.get_span_contents(typed).trim_ascii();
        let last = typed
            .rsplit(u8::is_ascii_whitespace)
            .next()
            .unwrap_or_default();
        typed.is_empty() || [&b"and"[..], b"or", b"xor", b"not"].contains(&last)
    }

    /// The sources that complete the value in `slot`, in the order they are asked: the completer
    /// the argument declares, the command-wide one, a plugin's, and the files its type calls for.
    /// `need_fallback` allows files for an untyped argument, see [`ArgValueCompletion::path_source`].
    fn value_sources<'a>(
        &self,
        custom: Option<Completion>,
        slot: ArgValueCompletion<'a>,
        context: &Context<'a>,
        signature: &Signature,
        need_fallback: bool,
    ) -> Vec<Source<'a>> {
        let working_set = context.working_set;
        let mut sources = Vec::new();

        match custom {
            Some(Completion::Builtin(kind)) => {
                self.builtin_sources(kind, &slot, context, &mut sources)
            }
            // A user-defined completer, called with the unified input record.
            Some(Completion::Command(decl_id)) => {
                sources.push(match UserCompletion::parameter(working_set, decl_id) {
                    Some(completer) => Source::Custom(completer),
                    None => {
                        // A builtin/plugin runs no block; empty beats dumping the directory.
                        log::error!(
                            "`{}` cannot be used as a completer: it runs no block",
                            working_set.get_decl(decl_id).name()
                        );
                        Source::Nothing
                    }
                });
            }
            Some(Completion::List(list)) => sources.push(Source::List(list)),
            None => {}
        }

        sources.extend(
            self.command_wide(signature, working_set)
                .map(Source::CommandWide),
        );

        // Command-specific completions come from the argument's `BuiltinCompletion` above;
        // here are the generic argument-value fallbacks.
        // An untyped slot of a command the user declared may hold a path (a builtin's `any` is a
        // value: `echo`, `append`, `http post`'s body); past the signature only a command that
        // takes unknown arguments has one. A column is never a path.
        let columns = slot.names_columns();
        let declared_by_user = matches!(
            working_set.get_decl(slot.call.decl_id).command_type(),
            CommandType::Custom | CommandType::External | CommandType::Alias
        );
        let files = slot.path_source(
            need_fallback
                && declared_by_user
                && (slot.declared_shape.is_some() || signature.allows_unknown_args),
        );
        sources.push(Source::Dynamic(slot));
        if columns {
            sources.push(Source::Columns);
        } else {
            sources.extend(files);
        }
        sources
    }

    /// The sources of a [`BuiltinCompletion`] a command declared for its argument.
    fn builtin_sources<'a>(
        &self,
        kind: BuiltinCompletion,
        slot: &ArgValueCompletion<'a>,
        context: &Context<'a>,
        sources: &mut Vec<Source<'a>>,
    ) {
        match kind {
            BuiltinCompletion::NuFile {
                std_virtual_path, ..
            } => sources.extend([
                Source::Modules { std_virtual_path },
                Source::ModuleFiles { std_virtual_path },
            ]),
            BuiltinCompletion::ModuleExports => {
                sources.push(slot.module_exports(context));
            }
            BuiltinCompletion::EnvVar => sources.push(Source::EnvVars),
            BuiltinCompletion::Overlay => {}
            BuiltinCompletion::Column => sources.push(Source::Columns),
            BuiltinCompletion::Process => sources.push(Source::System(System::Processes)),
            BuiltinCompletion::Command { internal_only } => sources.push(Source::Commands {
                scope: if internal_only {
                    CommandScope::InternalsOnly
                } else {
                    CommandScope::All
                },
                quoted: true,
                parent: None,
            }),
            BuiltinCompletion::Path { dirs, .. } => {
                sources.push(Source::Paths { directories: dirs })
            }
        }
    }

    /// The flags of the command, then what its command-wide completer, such as an external one,
    /// adds: it often lists the declared flags too.
    fn complete_flag_names(
        &self,
        decl_id: DeclId,
        context: &Context,
        signature: &Signature,
    ) -> Vec<SemanticSuggestion> {
        let mut found = ask([Source::Flags(decl_id)], context);
        let more = ask(
            self.command_wide(signature, context.working_set)
                .map(Source::CommandWide),
            context,
        );
        let new: Vec<_> = more
            .into_iter()
            .filter(|new| {
                let known = found
                    .iter()
                    .any(|known| known.suggestion.value == new.suggestion.value);
                if let (true, Some(trace)) = (known, context.trace) {
                    trace.dropped(
                        new.source.as_deref(),
                        new.suggestion.value.clone(),
                        "duplicate",
                    );
                }
                !known
            })
            .collect();
        found.extend(new);
        found
    }

    /// Command scope for a head, honouring a leading sigil: `^` → externals only, `%` →
    /// builtins only, otherwise everything. The sigil is the byte between the call's own
    /// span and its head span.
    fn command_scope_for_head(
        &self,
        node: Option<&Expression>,
        span: Span,
        working_set: &StateWorkingSet,
    ) -> CommandScope {
        let sigil = node
            .filter(|node| node.span.start < span.start)
            .and_then(|node| working_set.get_span_contents(node.span).first().copied());

        match sigil {
            Some(b'^') => CommandScope::ExternalsOnly,
            Some(b'%') => CommandScope::BuiltinsOnly,
            _ => CommandScope::All,
        }
    }

    /// Internal commands whose name extends the line so far (`foo test⌶` also offers
    /// `foo test bar`); externals are excluded, since a multi-word line names only
    /// internal subcommands. When the line already names the command `parent`, only its
    /// subcommands are offered.
    fn subcommand_suggestions(
        &self,
        context: &Context,
        command_start: usize,
        cursor: usize,
        parent: Option<&str>,
    ) -> Vec<SemanticSuggestion> {
        if cursor <= command_start {
            return Vec::new();
        }
        ask(
            [Source::Commands {
                scope: CommandScope::InternalsOnly,
                quoted: false,
                parent,
            }],
            &context.token(Span::new(command_start, cursor)),
        )
    }

    /// The command-wide completer of `signature`, which answers for the whole call.
    fn command_wide(
        &self,
        signature: &Signature,
        working_set: &StateWorkingSet,
    ) -> Option<UserCompletion> {
        match signature.complete {
            Some(CommandWideCompleter::Command(decl_id)) => {
                UserCompletion::command(working_set, decl_id)
            }
            Some(CommandWideCompleter::External) => self
                .stack
                .get_config(self.engine_state)
                .completions
                .external
                .completer
                .as_ref()
                .map(|closure| UserCompletion::closure(working_set, closure)),
            None => None,
        }
    }

    /// A context over `text`, the commandline up to the cursor, which starts at `offset` in the
    /// working set. It has no token until [`Context::at_site`] gives it one.
    pub(crate) fn context<'a>(
        &'a self,
        working_set: &'a StateWorkingSet,
        text: &'a str,
        offset: usize,
    ) -> Context<'a> {
        Context {
            working_set,
            stack: self.stack.as_ref(),
            options: &self.options,
            span: Span::unknown(),
            prefix: &[],
            offset,
            buffer: text,
            contexts: &[],
            delegation: self.delegation.as_deref(),
            usage: self.usage.as_ref(),
            cache: &self.cache,
            rows: None,
            piped: None,
            prior: None,
            prelude: &[],
            feed: None,
            trace: self.trace.as_ref(),
            notice: &self.notice,
        }
    }

    /// Why the last completion offered nothing, when a source said so.
    pub fn message(&self) -> Option<String> {
        self.notice.take()
    }
}

pub struct NuCompleter {
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
    /// What completion remembers, shared with the completers of the next prompts.
    cache: CompletionCache,
    /// `cache`, for the environment this completer runs in.
    view: CacheView,
    /// Opens the history for reading off the editor's thread, when it can be opened again.
    history: Option<HistoryReader>,
    /// Whether the history was checked for new lines: once per completer, at the first request
    /// that has it.
    learned: bool,
    /// The highlighter's parse of the line being edited, if it is shared; see
    /// [`Self::share_parse_of`].
    parse_cache: Option<LineParseCache>,
    /// The background worker's queue, started on the first request it needs.
    worker: Option<mpsc::Sender<Job>>,
    /// The line and the cursor of the last request, which a click on an example in a preview
    /// takes the example over.
    last_request: Option<(String, usize)>,
    /// The width the last preview was asked for, to lay it out the same for a click.
    preview_width: u16,
}

/// A request the background worker answers.
struct Job {
    query: CompletionQuery,
    reply: Reply<Completions>,
    /// What the history said when the request was made.
    usage: Option<Arc<UsageIndex>>,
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
        // Read fresh each prompt so `cache_size` config changes take effect.
        let cache_size = stack.get_config(&engine_state).completions.cache_size;
        cache.set_capacity(cache_size.try_into().unwrap_or(0));
        Self {
            history: None,
            engine_state,
            stack,
            view: CacheView::new(cache.clone(), env),
            cache,
            learned: false,
            parse_cache: None,
            worker: None,
            last_request: None,
            preview_width: 0,
        }
    }

    /// Completes from the parse that `highlighter` makes of the line being edited when the
    /// cursor is at its end, so a keystroke parses the line once for painting and completing.
    /// Completes with its own parse otherwise.
    #[must_use]
    pub fn share_parse_of(self, highlighter: &NuHighlighter) -> Self {
        self.with_parse_cache(highlighter.parse_cache())
    }

    /// Reads the history for [`Self::learn_usage`] with `reader`, on a thread of its own: the
    /// line editor's history belongs to its thread.
    #[must_use]
    pub(crate) fn with_history_reader(mut self, reader: Option<HistoryReader>) -> Self {
        self.history = reader;
        self
    }

    /// [`Self::share_parse_of`], for the cache itself.
    #[must_use]
    pub(crate) fn with_parse_cache(mut self, parse_cache: LineParseCache) -> Self {
        self.parse_cache = Some(parse_cache);
        self
    }

    /// Ranks candidates the user runs often and lately higher, from the `history`. The index is
    /// shared with the next prompt's completer, and read again only when the history has grown,
    /// off the calling thread where the history can be opened again. It is checked once per
    /// completer; later calls change nothing.
    pub fn learn_usage(&mut self, history: &dyn History) {
        if !self.learned {
            self.learned = true;
            let engine_state = Arc::clone(&self.engine_state);
            self.cache
                .learn_usage(history, self.history.as_ref(), move |name| {
                    engine_state.find_decl(name.as_bytes(), &[]).is_some()
                });
        }
    }

    /// An engine over this completer's state, on an isolated stack with stdin suppressed
    /// where `suppress_stdin`.
    fn engine(&self, suppress_stdin: bool) -> CompletionEngine<'_> {
        CompletionEngine::isolated(&self.engine_state, Arc::clone(&self.stack), suppress_stdin)
            .with_usage(self.cache.usage())
            .with_cache(self.view.clone())
            .with_parse_cache(self.parse_cache.clone())
    }

    /// A worker that answers the newest of the requests sent to it and drops the rest.
    fn spawn_worker(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        view: CacheView,
        parse_cache: Option<LineParseCache>,
    ) -> mpsc::Sender<Job> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let _ = thread::Builder::new()
            .name("completion worker".into())
            .stack_size(EVALUATION_STACK_SIZE)
            .spawn(move || {
                // The thread owns the state; nothing is cloned per query.
                let mut engine = CompletionEngine::isolated(&engine_state, stack, true)
                    .with_cache(view)
                    .with_parse_cache(parse_cache);
                while let Ok(mut job) = queue.recv() {
                    while let Ok(newer) = queue.try_recv() {
                        job = newer;
                    }
                    if !job.reply.is_current() {
                        continue;
                    }
                    engine.usage = job.usage.take();
                    job.reply.send(engine.answer(&job.query));
                }
            });
        jobs
    }

    /// Whether the completer that would run at `pos` is `@interactive`, so
    /// [`Completer::complete`] answers it on the calling thread, and only when asked,
    /// rather than on the background worker.
    pub fn is_interactive_at(&self, line: &str, pos: usize) -> bool {
        CompletionEngine::isolated(&self.engine_state, Arc::clone(&self.stack), false)
            .interactive_completer_at(line, pos)
    }

    /// Completes `line` at `pos` on this thread, for tests and callers that
    /// cannot wait on a reply. Like [`Completer::complete`], it runs an
    /// `@interactive` completer every time: a cancelled picker must run again.
    pub fn complete_blocking(&mut self, line: &str, pos: usize) -> Suggestions {
        self.complete_blocking_with_message(line, pos).0
    }

    /// [`Self::complete_blocking`], and why there is nothing to suggest when a source said so.
    pub fn complete_blocking_with_message(
        &mut self,
        line: &str,
        pos: usize,
    ) -> (Suggestions, Option<String>) {
        let query = CompletionQuery::new(line, pos);
        let interactive = self.is_interactive_at(query.typed(), query.cursor());
        let answer = self.engine(!interactive).answer(&query);
        (answer.items, answer.message)
    }
}

impl ReedlineCompleter for NuCompleter {
    fn hover(&mut self, line: &str, pos: usize, width: u16, reply: Reply<Preview>) {
        let engine_state = Arc::clone(&self.engine_state);
        let stack = Arc::clone(&self.stack);
        let line = line.to_owned();
        // A slow disk, or a pipeline run for a preview, must not hold up the key that moved.
        let _ = thread::Builder::new()
            .name("completion hover".into())
            .stack_size(EVALUATION_STACK_SIZE)
            .spawn(move || {
                if !reply.is_current() {
                    return;
                }
                let hovered = hovered(&engine_state, &line, pos);
                let preview = super::preview::hover(
                    &engine_state,
                    &stack,
                    hovered.as_ref(),
                    width,
                    &line,
                    pos,
                );
                reply.send(preview);
            });
    }

    fn preview(
        &mut self,
        completions: &Completions,
        index: usize,
        width: u16,
        reply: Reply<Preview>,
    ) {
        self.preview_width = width;
        let engine_state = Arc::clone(&self.engine_state);
        let stack = Arc::clone(&self.stack);
        let completions = completions.clone();
        let place = self.last_request.clone();
        // A slow disk, or a closure, must not hold up the keystroke that asked.
        let _ = thread::Builder::new()
            .name("completion preview".into())
            .stack_size(EVALUATION_STACK_SIZE)
            .spawn(move || {
                if reply.is_current() {
                    reply.send(super::preview::preview(
                        &engine_state,
                        &stack,
                        &completions,
                        index,
                        width,
                        place
                            .as_ref()
                            .map(|(line, cursor)| (line.as_str(), *cursor)),
                    ));
                }
            });
    }

    fn preview_clicked(
        &mut self,
        completions: &Completions,
        index: usize,
        row: usize,
    ) -> Option<Suggestion> {
        let (line, cursor) = self.last_request.as_ref()?;
        // The same layout as the preview that was drawn, which says which rows hold examples.
        let (_, examples) = super::preview::preview_with_examples(
            &self.engine_state,
            &self.stack,
            completions,
            index,
            self.preview_width,
            Some((line, *cursor)),
        );
        let (_, code) = examples.iter().find(|(rows, _)| rows.contains(&row))?;
        Some(super::examples::take(code, line, *cursor))
    }

    /// What the line can only go on with after the space just typed: a closure for `each`,
    /// `= ` for `let x`, the parameters of a `def`.
    fn opening(&mut self, line: &str, pos: usize) -> Option<Opening> {
        if !self
            .stack
            .get_config(&self.engine_state)
            .completions
            .opening
        {
            return None;
        }
        let (text, cursor) = taking::what_must_follow(&self.engine_state, line, pos)?;
        Some(Opening { text, cursor })
    }

    fn complete(&mut self, request: Request<'_>, reply: Reply<Completions>) {
        self.last_request = Some((request.line.to_owned(), request.cursor));
        // An empty line is the prompt waiting: every command there is would be offered to it
        // unasked.
        if !request.asked && request.line.trim().is_empty() {
            reply.send(Completions::default());
            return;
        }
        self.learn_usage(request.history);
        let mut query = CompletionQuery::new(request.line, request.cursor);
        query.asked = request.asked;

        // Interactive completers run on the UI thread, which owns the
        // terminal, and only when asked: typing never opens a picker.
        if self
            .engine(false)
            .interactive_completer_at(query.typed(), query.cursor())
        {
            if request.asked {
                reply.send(self.engine(false).answer(&query));
            }
            return;
        }

        let worker = self.worker.get_or_insert_with(|| {
            Self::spawn_worker(
                Arc::clone(&self.engine_state),
                Arc::clone(&self.stack),
                self.view.clone(),
                self.parse_cache.clone(),
            )
        });
        let job = Job {
            query,
            reply,
            usage: self.cache.usage(),
        };
        if let Err(mpsc::SendError(job)) = worker.send(job) {
            // The worker died (a completer closure panicked past its guard):
            // answer here, and start another next time.
            self.worker = None;
            job.reply.send(self.engine(false).answer(&job.query));
        }
    }
}

#[cfg(test)]
mod completer_tests {
    use super::*;

    fn test_engine() -> Arc<EngineState> {
        let mut engine =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let delta = StateWorkingSet::new(&engine).render();
        engine.merge_delta(delta).expect("merge_delta");
        Arc::new(engine)
    }

    /// Corpus covering resolver branches.
    const CORPUS: &[&str] = &[
        "ls",
        "ls foo",
        "ls foo bar",
        "ls --long",
        "ls --long foo",
        "ls -a foo",
        "^ls foo",
        "sudo ls foo",
        "ls | where size > 1",
        "ls | where size > 1 ",
        "ls foo ",
        "1 + 2 ",
        "$env.PATH ",
        "ls | where size > ",
        "ls | where size >",
        "ls | where name == foo and size > 2",
        "1 + 2",
        "1 + ",
        "1 ",
        "$env.PATH",
        "$env.",
        "$nu",
        "each { |x| $x.name }",
        "let x = (ls | where name == foo)",
        "def foo [] { ls }",
        "@example\ndef foo [] {}",
        "use std/util [",
        "ls é foo",
        "",
        " ",
    ];

    /// All sites must contain cursor.
    /// A whole file puts arguments after the cursor, so a gap before them is
    /// not the call's trailing slot. Every position completes without a panic.
    #[test]
    fn a_gap_before_later_arguments_completes_at_every_position() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());
        for text in [
            "str trim -- foo",
            "ls  foo",
            "str trim  --char x bar",
            "echo a  | str trim  -c x",
        ] {
            for position in 0..=text.len() {
                let _ = engine.fetch_completions_within_file("gap.nu", position, text);
            }
        }
    }

    #[test]
    fn every_site_holds_the_cursor() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());

        for line in CORPUS {
            for cursor in (0..=line.len()).filter(|at| line.is_char_boundary(*at)) {
                let contents = &line[..cursor];
                let mut working_set = StateWorkingSet::new(&engine_state);
                let offset = working_set.next_span_start();
                let block = parse(&mut working_set, Some("sweep"), contents.as_bytes(), false);
                let context = engine.context(&working_set, contents, offset);
                let site = CompletionEngine::resolve_completion_site(&block, &context, contents);
                assert!(
                    touches(site.span, cursor + offset),
                    "{line:?} at {cursor}: a {} site spans {}..{}, off the cursor at {}",
                    site.kind.resolved().kind(),
                    site.span.start,
                    site.span.end,
                    cursor + offset,
                );
            }
        }
    }

    /// `commandline complete --input` place.kind/index for the HackMD where-size cases.
    fn place_of(engine: &CompletionEngine, line: &str) -> (String, Option<i64>) {
        let input = engine.completer_input_at(line, line.len(), DeclaredInputs::all());
        let place = input.get_data_by_key("place").expect("place field");
        let kind = place
            .get_data_by_key("kind")
            .expect("kind")
            .as_str()
            .expect("kind string")
            .to_string();
        let index = place.get_data_by_key("index").and_then(|v| v.as_int().ok());
        (kind, index)
    }

    /// HackMD issue 6: operator vs value vs trailing positional index of `where`.
    #[test]
    fn where_size_place_kind_matches_hackmd() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());

        assert_eq!(
            place_of(&engine, "ls | where size >"),
            ("operator".into(), None),
            "cursor on `>` is an operator site"
        );
        assert_eq!(
            place_of(&engine, "ls | where size > 1"),
            ("positional".into(), Some(0)),
            "cursor on the comparison value is where's condition, not a file"
        );
        assert_eq!(
            place_of(&engine, "ls | where size > "),
            ("positional".into(), Some(0)),
            "trailing space after `>` is still where's only positional (index 0)"
        );
    }

    /// Mid-token and mid-flag adversarial cases for place/token agreement.
    #[test]
    fn token_span_matches_place_target_for_flags_and_values() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());

        let check = |line: &str, cursor: usize, text: &str, start: usize| {
            let input = engine.completer_input_at(line, cursor, DeclaredInputs::all());
            let token = input.get_data_by_key("token").expect("token");
            assert_eq!(
                token.get_data_by_key("text").unwrap().as_str().unwrap(),
                text,
                "token.text for {line:?}@{cursor}"
            );
            assert_eq!(
                token
                    .get_data_by_key("span")
                    .unwrap()
                    .get_data_by_key("start")
                    .unwrap()
                    .as_int()
                    .unwrap(),
                start as i64,
                "token.span.start for {line:?}@{cursor}"
            );
            let place = input.get_data_by_key("place").expect("place");
            assert_eq!(
                place
                    .get_data_by_key("target")
                    .unwrap()
                    .get_data_by_key("start")
                    .unwrap()
                    .as_int()
                    .unwrap(),
                start as i64,
                "place.target.start for {line:?}@{cursor}"
            );
        };

        check("ls -al", 6, "-al", 3);
        // Cursor mid-flag: only text up to the cursor is parsed, so the token is the prefix.
        check("ls -al", 4, "-", 3);
        check("ls -al", 5, "-a", 3);
        check("str tri", 7, "tri", 4);
        check("str tri", 5, "t", 4); // mid-token prefix
        check("str tri", 6, "tr", 4);

        // Mid-cursor where-size: prefix-parsed site matches place.target.
        check("ls | where size > 1", 13, "si", 11); // mid-`size`
        check("ls | where size > 1", 15, "size", 11);
        check("ls | where size > 1", 17, ">", 16); // on operator
        check("ls | where size > 1", 19, "1", 18); // on value
        check("ls | where size > ", 18, "", 18); // trailing space after `>`
    }

    /// Token text/span equals target shown to completer.
    #[test]
    fn the_token_is_what_the_answer_replaces() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());

        let range = |record: &Value, field: &str| {
            let span = record.get_data_by_key(field).expect("a span field");
            let at = |end| {
                span.get_data_by_key(end)
                    .and_then(|value| value.as_int().ok())
                    .expect("an offset") as usize
            };
            (at("start"), at("end"))
        };

        for line in CORPUS {
            for cursor in (0..=line.len()).filter(|at| line.is_char_boundary(*at)) {
                let contents = &line[..cursor];
                let input = engine.completer_input_at(contents, cursor, DeclaredInputs::all());

                let token = input.get_data_by_key("token").expect("a token");
                let place = input.get_data_by_key("place").expect("a place");
                let text = token
                    .get_data_by_key("text")
                    .and_then(|value| value.coerce_into_string().ok())
                    .expect("the token's text");

                let at = range(&token, "span");
                let target = range(&place, "target");
                assert_eq!(
                    at,
                    (target.0, target.1.min(contents.len())),
                    "{line:?} at {cursor}: the token is not the target the completer saw"
                );
                assert_eq!(
                    Some(text.as_str()),
                    contents.get(at.0..at.1),
                    "{line:?} at {cursor}: the token is not the text it spans"
                );
            }
        }
    }

    /// Adversarial: bare `where` must stay a Call (not Garbage→File). `ls | where` is
    /// command; `ls | where ` is positional 0 — same shape as `get`.
    #[test]
    fn pipeline_head_where_is_command_not_file() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());
        for line in ["ls | where", "ls | get", "ls | each", "ls | filter"] {
            let (kind, _) = place_of(&engine, line);
            assert_eq!(
                kind, "command",
                "{line:?} at EOL should be command head, got {kind}"
            );
        }
        // Trailing space after where: first positional (condition), not bare File.
        let (kind, index) = place_of(&engine, "ls | where ");
        assert_eq!(kind, "positional", "ls | where  trailing: got {kind}");
        assert_eq!(index, Some(0), "where condition is positional 0");
    }

    /// RowConditionSlot prefers the signature's condition index, not raw arg counting —
    /// a leading path arg must not steal index 0 from the condition.
    #[test]
    fn row_condition_index_follows_signature_slot_not_arg_order() {
        use nu_protocol::engine::{Call as EngineCall, Command, CommandType};
        use nu_protocol::{Category, PipelineData, ShellError, Signature, SyntaxShape};

        #[derive(Clone)]
        struct MyWhere;
        impl Command for MyWhere {
            fn name(&self) -> &str {
                "mywhere"
            }
            fn description(&self) -> &str {
                "test: path then row condition"
            }
            fn signature(&self) -> Signature {
                Signature::build(self.name())
                    .required("path", SyntaxShape::Filepath, "path")
                    .required("cond", SyntaxShape::RowCondition, "condition")
                    .category(Category::Custom("test".into()))
            }
            fn run(
                &self,
                _engine_state: &EngineState,
                _stack: &mut Stack,
                _call: &EngineCall,
                _input: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                Ok(PipelineData::empty())
            }
            fn command_type(&self) -> CommandType {
                CommandType::Builtin
            }
        }

        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        {
            let mut working_set = StateWorkingSet::new(&engine_state);
            working_set.add_decl(Box::new(MyWhere));
            engine_state
                .merge_delta(working_set.render())
                .expect("merge mywhere");
        }
        let engine_state = Arc::new(engine_state);
        let engine = CompletionEngine::new(&engine_state, &Stack::new());

        assert_eq!(
            place_of(&engine, "mywhere ./data size > 1"),
            ("positional".into(), Some(1)),
            "condition after a path arg is signature index 1"
        );
        assert_eq!(
            place_of(&engine, "mywhere ./data size > "),
            ("positional".into(), Some(1)),
            "trailing gap after operator stays condition index 1"
        );
        assert_eq!(
            place_of(&engine, "mywhere ./da"),
            ("positional".into(), Some(0)),
            "path arg stays index 0"
        );
    }

    /// Adversarial operators/units/nested pipeline places.
    #[test]
    fn where_operator_variants_and_downstream_get() {
        let engine_state = test_engine();
        let engine = CompletionEngine::new(&engine_state, &Stack::new());
        assert_eq!(
            place_of(&engine, "ls | where size >= 1"),
            ("positional".into(), Some(0))
        );
        assert_eq!(
            place_of(&engine, "ls | where size =="),
            ("operator".into(), None)
        );
        assert_eq!(
            place_of(&engine, "ls | where size == "),
            ("positional".into(), Some(0))
        );
        assert_eq!(
            place_of(&engine, "ls | where size > 1kb"),
            ("positional".into(), Some(0))
        );
        assert_eq!(
            place_of(&engine, "ls | where size > 1 | get name"),
            ("positional".into(), Some(0))
        );
        assert_eq!(
            place_of(&engine, "ls | where size > 1 | get "),
            ("positional".into(), Some(0))
        );
        // Incomplete pipe is a command head.
        assert_eq!(place_of(&engine, "ls |"), ("command".into(), None));
        assert_eq!(place_of(&engine, "ls | "), ("command".into(), None));
    }

    /// A cursor mid-char or past the end must not panic or split a char; `typed()` slices
    /// the buffer directly.
    #[test]
    fn the_cursor_is_clamped_to_a_char_boundary() {
        // "é" occupies bytes 3..5, so a cursor at 4 is mid-character.
        assert_eq!(CompletionQuery::new("ls é", 4).typed(), "ls ");

        let past_end = CompletionQuery::new("ls", 99);
        assert_eq!(past_end.typed(), "ls");
        assert_eq!(past_end.cursor(), 2);

        let empty = CompletionQuery::new("", 7);
        assert_eq!(empty.typed(), "");
        assert_eq!(empty.cursor(), 0);
    }

    fn apply_source(engine: &mut EngineState, stack: &mut Stack, source: &[u8]) {
        use nu_engine::eval_block;
        use nu_protocol::{PipelineData, debugger::WithoutDebug};

        let mut working_set = StateWorkingSet::new(engine);
        let block = parse(&mut working_set, None, source, false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        engine
            .merge_delta(working_set.render())
            .expect("merge_delta");
        eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty())
            .expect("eval source");
        engine.merge_env(stack).expect("merge_env");
    }

    fn apply_stack_local_source(engine: &mut EngineState, stack: &mut Stack, source: &[u8]) {
        use nu_engine::eval_block;
        use nu_protocol::{PipelineData, debugger::WithoutDebug};

        let mut working_set = StateWorkingSet::new(engine);
        let block = parse(&mut working_set, None, source, false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        engine
            .merge_delta(working_set.render())
            .expect("merge_delta");
        eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty())
            .expect("eval source");
    }

    /// A line whose completion the cache keeps: `t ` asks a parameter completer that takes no
    /// input, whose list does not depend on the token.
    const KEPT_LINE: &str = "t ";

    /// `engine` and `stack` with the `t` command and its completer defined.
    fn with_t(engine: &EngineState, stack: &mut Stack) -> EngineState {
        let mut engine = engine.clone();
        apply_source(
            &mut engine,
            stack,
            b"def comp [] { [apple banana] }\ndef t [x: string@comp] {}",
        );
        engine
    }

    /// How many custom answers this completer's cache holds in its environment.
    fn kept(completer: &NuCompleter) -> usize {
        completer.view.answers_kept()
    }

    /// The worker runs on an isolated stack and must still produce identical results.
    #[test]
    fn background_result_matches_the_synchronous_engine() {
        let engine = test_engine();
        let mut completer = NuCompleter::new(engine.clone(), Arc::new(Stack::new()));

        let sorted = |mut values: Vec<String>| {
            values.sort();
            values
        };
        let expected = sorted(
            CompletionEngine::new(&engine, &Stack::new())
                .fetch_completions_for_editor("ls | c", 6)
                .into_iter()
                .map(|s| s.suggestion.value)
                .collect(),
        );
        assert!(expected.iter().any(|value| value == "cd"));

        let settled = sorted(
            completer
                .complete_blocking("ls | c", 6)
                .iter()
                .map(|s| s.value.clone())
                .collect(),
        );
        assert_eq!(expected, settled);
    }

    /// The values `completer` offers at the end of `line`.
    fn values(completer: &mut NuCompleter, line: &str) -> Vec<String> {
        completer
            .complete_blocking(line, line.len())
            .iter()
            .map(|suggestion| suggestion.value.clone())
            .collect()
    }

    /// What a custom completer returned is kept, and narrowing the token ranks it again.
    #[test]
    fn a_custom_answer_is_kept_and_narrowed_again() {
        let mut stack = Stack::new();
        let engine = Arc::new(with_t(&test_engine(), &mut stack));
        let mut completer = NuCompleter::new(engine, Arc::new(stack));
        assert_eq!(kept(&completer), 0);

        // Only the completer's own: `t` names a command, so `to csv` is not a reading of `t `.
        assert_eq!(values(&mut completer, "t "), ["apple", "banana"]);
        assert_eq!(kept(&completer), 1);
        assert_eq!(values(&mut completer, "t ba"), ["banana"]);
        assert_eq!(values(&mut completer, "t a"), ["apple", "banana"]);
        // One answer served all three tokens.
        assert_eq!(kept(&completer), 1);
    }

    /// A completer that is handed the token can answer differently for each, so it runs
    /// every time.
    #[test]
    fn a_completer_that_reads_the_token_is_not_kept() {
        let mut stack = Stack::new();
        let mut engine = (*test_engine()).clone();
        apply_source(
            &mut engine,
            &mut stack,
            b"def comp [token: record] { [$\"($token.text)1\" $\"($token.text)2\"] }\n\
              def t [x: string@comp] {}",
        );
        let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
        assert_eq!(values(&mut completer, "t x"), ["x1", "x2"]);
        assert_eq!(kept(&completer), 0);
    }

    /// A cache handed to a new per-prompt completer must still answer the previous prompt's
    /// questions.
    #[test]
    fn cache_outlives_the_completer_that_filled_it() {
        let mut stack = Stack::new();
        let engine = Arc::new(with_t(&test_engine(), &mut stack));
        let stack = Arc::new(stack);
        let cache = CompletionCache::default();

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), stack.clone(), cache.clone());
        assert!(!filling_prompt.complete_blocking(KEPT_LINE, 2).is_empty());
        drop(filling_prompt);

        let next_prompt = NuCompleter::with_cache(engine, stack, cache);
        assert_eq!(
            kept(&next_prompt),
            1,
            "a carried-over answer should be there"
        );
    }

    /// ...but not across a `cd`/`$env.PATH` change, the reason [`CacheEnv`] exists.
    #[test]
    fn cache_is_not_reused_in_a_different_environment() {
        use nu_protocol::Value;

        let mut stack = Stack::new();
        let engine = Arc::new(with_t(&test_engine(), &mut stack));
        let cache = CompletionCache::default();

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), Arc::new(stack.clone()), cache.clone());
        assert!(!filling_prompt.complete_blocking(KEPT_LINE, 2).is_empty());

        let mut moved = stack;
        moved.add_env_var(
            "PATH".into(),
            Value::string("/somewhere/else", Span::unknown()),
        );
        let next_prompt = NuCompleter::with_cache(engine, Arc::new(moved), cache);
        assert_eq!(
            kept(&next_prompt),
            0,
            "answers from another environment must not be served"
        );
    }

    /// Any `$env.config` assignment, including ones that are not completion
    /// settings, must not keep serving the previous prompt's answers.
    #[rstest::rstest]
    #[case::external_completer(
        b"$env.config.completions.external.completer = {|spans| [from-second]}",
        Some("from-second")
    )]
    #[case::unrelated_config(b"$env.config.float_precision = 5", None)]
    fn cache_is_not_reused_after_config_changes(
        #[case] later: &[u8],
        #[case] expected_external: Option<&str>,
    ) {
        let mut engine = (*test_engine()).clone();
        let mut stack = Stack::new();
        apply_source(
            &mut engine,
            &mut stack,
            b"$env.config.completions.external.completer = {|spans| [from-first]}",
        );
        let engine = with_t(&engine, &mut stack);
        let first_env = CacheEnv::of(&engine, &stack);
        let engine = Arc::new(engine);
        let stack = Arc::new(stack);
        let cache = CompletionCache::default();

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), stack.clone(), cache.clone());
        assert!(!filling_prompt.complete_blocking(KEPT_LINE, 2).is_empty());
        drop(filling_prompt);

        let mut engine = (*engine).clone();
        let mut stack = (*stack).clone();
        apply_source(&mut engine, &mut stack, later);
        let second_env = CacheEnv::of(&engine, &stack);
        assert_ne!(
            first_env, second_env,
            "a config assignment must change the cache fingerprint"
        );

        let mut next_prompt = NuCompleter::with_cache(Arc::new(engine), Arc::new(stack), cache);
        assert_eq!(
            kept(&next_prompt),
            0,
            "answers computed under a previous config must not be served"
        );

        if let Some(expected) = expected_external {
            let values: Vec<_> = next_prompt
                .complete_blocking("extcommand x", 12)
                .iter()
                .map(|s| s.value.clone())
                .collect();
            assert_eq!(values, [expected], "the newly assigned completer must run");
        }
    }

    /// Stack-local config updates have not reached `engine_state.config_epoch()` yet, but
    /// they still shape completion behavior and must invalidate shared cache entries.
    #[test]
    fn cache_is_not_reused_after_stack_local_config_changes() {
        let engine = test_engine();
        let cache = CompletionCache::default();

        let mut first_stack = Stack::new();
        let engine = Arc::new(with_t(&engine, &mut first_stack));
        let mut second_stack = first_stack.clone();
        first_stack.config = Some({
            let mut config = engine.get_config().as_ref().clone();
            config.float_precision = 5;
            Arc::new(config)
        });

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), Arc::new(first_stack), cache.clone());
        assert!(!filling_prompt.complete_blocking(KEPT_LINE, 2).is_empty());
        drop(filling_prompt);

        second_stack.config = Some({
            let mut config = engine.get_config().as_ref().clone();
            config.float_precision = 6;
            Arc::new(config)
        });

        let next_prompt = NuCompleter::with_cache(engine, Arc::new(second_stack), cache);
        assert_eq!(
            kept(&next_prompt),
            0,
            "answers from another stack-local config must not be served"
        );
    }

    /// A stack-local external completer change must run the new completer.
    #[test]
    fn cache_is_not_reused_after_stack_local_external_completer_changes() {
        let mut engine = (*test_engine()).clone();
        let mut first_stack = Stack::new();
        apply_stack_local_source(
            &mut engine,
            &mut first_stack,
            b"$env.config.completions.external.completer = {|buffer| [from-first]}",
        );
        let mut second_stack = Stack::new();
        apply_stack_local_source(
            &mut engine,
            &mut second_stack,
            b"$env.config.completions.external.completer = {|buffer| [from-second]}",
        );
        let engine = Arc::new(engine);
        let cache = CompletionCache::default();

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), Arc::new(first_stack), cache.clone());
        let first_values: Vec<_> = filling_prompt
            .complete_blocking("extcommand x", 12)
            .iter()
            .map(|s| s.value.clone())
            .collect();
        assert_eq!(first_values, ["from-first"]);
        drop(filling_prompt);

        let mut next_prompt = NuCompleter::with_cache(engine, Arc::new(second_stack), cache);
        let second_values: Vec<_> = next_prompt
            .complete_blocking("extcommand x", 12)
            .iter()
            .map(|s| s.value.clone())
            .collect();
        assert_eq!(second_values, ["from-second"]);
    }

    /// `cache_size = 0` must keep nothing, even in a cache that was carried over.
    #[test]
    fn cache_size_zero_disables_the_cache() {
        let mut stack = Stack::new();
        let mut engine = with_t(&test_engine(), &mut stack);
        let mut config = engine.get_config().as_ref().clone();
        config.completions.cache_size = 0;
        engine.set_config(config);
        let engine = Arc::new(engine);
        let stack = Arc::new(stack);
        let cache = CompletionCache::default();

        let mut filling_prompt =
            NuCompleter::with_cache(engine.clone(), stack.clone(), cache.clone());
        assert!(!filling_prompt.complete_blocking(KEPT_LINE, 2).is_empty());
        assert_eq!(kept(&filling_prompt), 0, "a disabled cache keeps nothing");
    }

    /// Stack-local `cache_size` changes should take effect before the config is merged
    /// into `EngineState`.
    #[test]
    fn stack_local_cache_size_zero_disables_the_cache() {
        let mut stack = Stack::new();
        let engine = Arc::new(with_t(&test_engine(), &mut stack));
        stack.config = Some({
            let mut config = engine.get_config().as_ref().clone();
            config.completions.cache_size = 0;
            Arc::new(config)
        });
        let cache = CompletionCache::default();

        let mut disabled_prompt =
            NuCompleter::with_cache(engine.clone(), Arc::new(stack), cache.clone());
        assert!(!disabled_prompt.complete_blocking(KEPT_LINE, 2).is_empty());
        assert_eq!(kept(&disabled_prompt), 0);
    }

    /// An answer is kept only for the line before the token: another line is another question.
    #[test]
    fn another_line_before_the_token_is_another_question() {
        let mut stack = Stack::new();
        let engine = Arc::new(with_t(&test_engine(), &mut stack));
        let mut completer = NuCompleter::new(engine, Arc::new(stack));
        assert!(!completer.complete_blocking("t ", 2).is_empty());
        assert!(!completer.complete_blocking("echo (t ", 8).is_empty());
        assert_eq!(kept(&completer), 2);
    }

    /// With the cursor at the end of the line, completing reads the parse that the highlighter
    /// makes of it, and the highlighter then finds it already made; elsewhere in the line it
    /// parses for itself. Either way the answer is the same.
    #[test]
    fn a_line_is_completed_from_the_highlighters_parse() {
        let engine = test_engine();
        let stack = Arc::new(Stack::new());
        let highlighter = NuHighlighter::new(engine.clone(), stack.clone());
        let mut sharing =
            NuCompleter::new(engine.clone(), stack.clone()).share_parse_of(&highlighter);
        let mut alone = NuCompleter::new(engine, stack);

        let line = "ls | c";
        assert!(!highlighter.parse_cache().holds(line));
        let answer = sharing.complete_blocking(line, line.len());
        assert!(highlighter.parse_cache().holds(line));
        assert!(!answer.is_empty());
        assert_eq!(answer, alone.complete_blocking(line, line.len()));

        // A cursor with text after it parses the whole line differently from what is before it.
        let line = "ls | cd x";
        let answer = sharing.complete_blocking(line, 6);
        assert!(!highlighter.parse_cache().holds(line));
        assert_eq!(answer, alone.complete_blocking(line, 6));
    }

    /// The highlighter parses without loading modules; a line that has a `use` it did not load
    /// is completed from a parse of its own.
    #[test]
    fn a_line_the_highlighter_could_not_parse_in_full_is_parsed_again() {
        let engine = test_engine();
        let stack = Arc::new(Stack::new());
        let highlighter = NuHighlighter::new(engine.clone(), stack.clone());
        let mut sharing =
            NuCompleter::new(engine.clone(), stack.clone()).share_parse_of(&highlighter);
        let mut alone = NuCompleter::new(engine, stack);

        let line = "use std/assert; assert e";
        let answer = sharing.complete_blocking(line, line.len());
        assert!(highlighter.parse_cache().holds(line));
        assert_eq!(answer, alone.complete_blocking(line, line.len()));
    }

    /// The fields a custom completer returns beyond the known ones travel with the answer, by
    /// the index of the suggestion they belong to.
    #[test]
    fn extra_fields_of_a_custom_completer_ride_with_the_answer() {
        let mut engine = (*test_engine()).clone();
        let mut stack = Stack::new();
        apply_source(
            &mut engine,
            &mut stack,
            b"def comp [] { [{value: main, remote: origin}, {value: topic}, {value: trunk, remote: fork, age: 2hr}] }
              def t [x: string@comp] {}",
        );
        let completer = CompletionEngine::isolated(&engine, Arc::new(stack), true);
        let answer = completer.answer(&CompletionQuery::new("t ", 2));

        let values: Vec<_> = answer.items.iter().map(|s| s.value.as_str()).collect();
        let details = answer.data::<Details>().expect("the answer's data");
        assert_eq!(details.0.len(), values.len());
        assert_eq!(details.columns(), ["remote", "age"]);
        let remote_of = |value: &str| {
            let at = values.iter().position(|v| *v == value)?;
            let record = details.0[at].fields.as_ref()?;
            record.get("remote")?.coerce_string().ok()
        };
        assert_eq!(remote_of("main").as_deref(), Some("origin"));
        assert_eq!(remote_of("topic"), None);
        assert_eq!(remote_of("trunk").as_deref(), Some("fork"));

        // An answer with no suggestions carries no data.
        let plain = completer.answer(&CompletionQuery::new("t zzzz", 6));
        assert!(plain.data.is_none());
    }

    /// An unsorted completer's order is kept rather than re-sorted.
    #[test]
    fn an_unsorted_completer_keeps_the_producers_order() {
        let mut engine =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        // An unsorted (`sort: false`) command-wide completer.
        let src = "
            def comp [token] { {completions: [zzz-two, zzz-one], options: {sort: false, filter: false}} }
            @complete comp
            def --wrapped my-cmd [...rest] {}";
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine);
            parse(&mut working_set, None, src.as_bytes(), false);
            assert!(
                working_set.parse_errors.is_empty(),
                "{:?}",
                working_set.parse_errors
            );
            working_set.render()
        };
        engine.merge_delta(delta).expect("merge_delta");
        let engine = Arc::new(engine);

        let mut completer = NuCompleter::new(engine, Arc::new(Stack::new()));
        for line in ["my-cmd zzz", "my-cmd zzz-"] {
            let values: Vec<_> = completer
                .complete_blocking(line, line.len())
                .iter()
                .map(|s| s.value.clone())
                .collect();
            assert_eq!(
                values,
                ["zzz-two", "zzz-one"],
                "{line:?}: producer order, unsorted"
            );
        }
    }

    /// A completer over an engine that has `git checkout`, three examples of it, and a flag;
    /// it has seen `git ch` completed with the cursor at its end and a preview drawn.
    fn completer_with_examples() -> (NuCompleter, DeclId) {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(
            &mut working_set,
            None,
            br#"
            # Switch branches.
            @example "Create a branch" "git checkout -b <branch>"
            @example "Create a branch from a ref" "git checkout -b <branch> <ref>"
            @example "Go back" "git checkout -"
            export extern "git checkout" [
                --branch(-b): string # The new branch.
                target?: string # What to check out.
            ]"#,
            false,
        );
        assert!(working_set.parse_errors.is_empty());
        engine_state
            .merge_delta(working_set.render())
            .expect("merge_delta");
        let decl_id = engine_state
            .find_decl(b"git checkout", &[])
            .expect("the command");
        let mut stack = Stack::new();
        let cwd = std::env::current_dir().expect("a current directory");
        stack.add_env_var(
            "PWD".into(),
            Value::string(cwd.to_string_lossy(), Span::unknown()),
        );
        let mut completer = NuCompleter::new(Arc::new(engine_state), Arc::new(stack));
        completer.last_request = Some(("git ch".into(), 6));
        completer.preview_width = 70;
        (completer, decl_id)
    }

    /// The answer with one suggestion, `value` as the details say.
    fn one_suggestion(value: &str, detail: crate::completions::Detail) -> Completions {
        Completions::new(vec![Suggestion {
            value: value.into(),
            ..Suggestion::default()
        }])
        .with_data(Details(vec![detail]))
    }

    #[test]
    fn a_click_on_an_example_of_a_command_preview_takes_it_over_the_command() {
        use crate::completions::Detail;
        let (mut completer, decl_id) = completer_with_examples();
        let completions = one_suggestion(
            "git checkout",
            Detail {
                kind: Some(SuggestionKind::Command(
                    CommandType::External,
                    Some(decl_id),
                )),
                ..Detail::default()
            },
        );
        let (shown, examples) = crate::completions::preview::preview_with_examples(
            &completer.engine_state,
            &completer.stack,
            &completions,
            0,
            70,
            None,
        );
        // The first two examples are folded in `rows`, the third is behind the fold.
        assert_eq!(examples.len(), 3, "{shown:#?}");
        assert!(examples[2].0.start >= shown.rows.len());

        // The last row of an example block is its code.
        for (rows, code) in &examples {
            let taken = completer
                .preview_clicked(&completions, 0, rows.end - 1)
                .expect("an example");
            assert_eq!(&taken.value, code);
            assert_eq!((taken.span.start, taken.span.end), (0, 6));
        }
        let taken = completer
            .preview_clicked(&completions, 0, examples[1].0.end - 1)
            .expect("the second example");
        assert_eq!(taken.value, "git checkout -b <branch> <ref>");
        // The cursor is on the first placeholder, the end of `<branch>`.
        assert_eq!(taken.cursor, Some("git checkout -b <branch>".len()));

        // A row that is not an example, such as the blank between two, selects as before.
        let between = (0..shown.rows.len() + shown.more.len())
            .find(|row| examples.iter().all(|(rows, _)| !rows.contains(row)))
            .expect("a row between examples");
        assert!(
            completer
                .preview_clicked(&completions, 0, between)
                .is_none()
        );
        assert!(completer.preview_clicked(&completions, 0, 999).is_none());
    }

    #[test]
    fn a_click_under_a_flags_help_takes_an_example_that_uses_it() {
        use crate::completions::Detail;
        let (mut completer, decl_id) = completer_with_examples();
        let completions = one_suggestion(
            "--branch",
            Detail {
                kind: Some(SuggestionKind::Flag),
                help_at: Some(Arc::new(HelpAt {
                    command: HelpFor::Decl(decl_id),
                    slot: Slot::Flag,
                })),
                ..Detail::default()
            },
        );
        let (_, examples) = crate::completions::preview::preview_with_examples(
            &completer.engine_state,
            &completer.stack,
            &completions,
            0,
            70,
            None,
        );
        assert_eq!(examples.len(), 2);
        for (rows, _) in &examples {
            let taken = completer
                .preview_clicked(&completions, 0, rows.end - 1)
                .expect("an example");
            assert!(taken.value.starts_with("git checkout -b "), "{taken:?}");
        }
        // The blank row between them is not one.
        assert!(
            completer
                .preview_clicked(&completions, 0, examples[0].0.end)
                .is_none()
        );
    }
}
