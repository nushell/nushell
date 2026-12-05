//! Single-pass cursor analyzer over a parsed [`Block`] and [`StateWorkingSet`].
//!
//! Instead of speculatively reparsing the input line with placeholder tokens, [`analyze`] walks
//! the AST once via [`nu_protocol::ast::path_at`], inspects surrounding source bytes/tokens where
//! needed (trailing spaces, unclosed quotes, `--` end-of-options), and returns the exact syntactic
//! site [`CursorSite`] the cursor occupies, with the pipeline elements it is nested in
//! ([`Frame`]s, which [`crate::flow::Flow::nests`] types).
//!
//! Text that was never parsed, such as an example or a help page, is read with the lexer:
//! [`element_range`], [`words`] and [`placeholders`].

use crate::{TokenContents, lex};
use nu_completion::Atom;
use nu_completion::script::Quoting;
use nu_protocol::{
    BlockId, Flag, Record, Signature, Span, Value, VarId,
    ast::{
        Argument, Block, Call, Expr, Expression, ExternalArgument, FlagRef, MatchPattern, Operator,
        PathMember, RecordItem, Role, each_element, path_at,
    },
    engine::StateWorkingSet,
};
use std::ops::{ControlFlow, Range};

/// The analyzed syntactic position of the cursor in a parsed block.
#[derive(Debug, Clone)]
pub struct CursorSite<'a> {
    /// Cursor byte offset in `working_set` global span coordinates.
    pub at: usize,
    /// Span of the fragment to replace in `working_set` global coordinates.
    pub replace: Span,
    /// Text before `at` inside `replace`.
    pub prefix: String,
    /// What syntactic construct is wanted at `at`.
    pub wants: Wants<'a>,
    /// Top-level `(pipeline_idx, element_idx)` enclosing `at`, if any.
    pub pipeline_element: Option<(usize, usize)>,
    /// The pipeline elements the cursor is nested in, outermost first.
    pub frames: Vec<Frame<'a>>,
    /// The call whose row condition holds the cursor, with that condition's positional index:
    /// what the condition's operands and gaps are to a completer (`where size > ⌶`).
    pub condition: Option<(&'a Call, usize)>,
}

/// A pipeline element the cursor is nested in: element `index` of pipeline `pipeline` of `block`.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub block: &'a Block,
    pub element: &'a Expression,
    pub pipeline: usize,
    pub index: usize,
}

/// What syntactic construct the cursor is asking to complete.
#[derive(Debug, Clone)]
pub enum Wants<'a> {
    /// A command head (internal, external, alias, or directory). `sigil` is the `^` or `%`
    /// written before it; `%` names internal commands only.
    Command {
        allow_external: bool,
        sigil: Option<u8>,
    },
    /// A flag name (`-`, `--`, `-f`, `--fl`) on an internal/extern call. `wrapped` is the
    /// positional the token binds to instead, for a `def --wrapped` command.
    ///
    /// Never emitted after `--` ([`Call::end_of_options`]).
    Flag {
        call: &'a Call,
        long: bool,
        wrapped: Option<usize>,
    },
    /// The value of a named flag on a call (`--flag <here>` or `--flag=<here>`).
    FlagValue {
        call: &'a Call,
        flag: FlagRef<'a>,
        attached: bool,
    },
    /// A positional argument of a call.
    Arg {
        call: &'a Call,
        positional_index: usize,
        arg_index: Option<usize>,
        after_end_of_options: bool,
    },
    /// An external call (`^cmd ...` or bare external command).
    External {
        head: &'a Expression,
        args: &'a [ExternalArgument],
    },
    /// A cell path traversal on a head expression (`$x.a.b`, `($x).foo`, `$in.bar`); `path` is
    /// the whole [`Expr::FullCellPath`] expression.
    CellPath {
        head: &'a Expression,
        members: Vec<PathMember>,
        path: &'a Expression,
    },
    /// A variable name (`$`, `$foo`).
    Variable,
    /// A binary operator following `lhs` (e.g. inside `where size <here>`).
    Operator { lhs: &'a Expression },
    /// The right-hand operand of `lhs <op> <here>` (e.g. `where type == <here>`).
    Operand { lhs: &'a Expression, op: Operator },
    /// What joins `lhs`, a finished comparison of a condition, to the next: `and`, `or`, `xor`.
    Connector { lhs: &'a Expression },
    /// After a number compared in a condition: its unit, written apart (`10 kb`), or a connector.
    /// `lhs` is the comparison.
    Unit { number: Span, lhs: &'a Expression },
    /// A column/field position at the start of a row condition (`where <here>`).
    RowCondition { block_id: BlockId },
    /// A record key inside `{ ... }`.
    RecordKey { existing: Vec<String> },
    /// A record value for `key` inside `{ key: <here> }`.
    RecordValue { key: String },
    /// A command attribute (`@<here>`).
    Attribute,
    /// The definition an attribute block decorates (`@example ... <here>`).
    AttributableItem,
    /// A type annotation (`let x: <here>`).
    TypeName,
    /// A redirection target (`o> <here>`).
    Redirection,
    /// A bare or quoted string/path literal with no tighter syntactic owner.
    Path,
    /// A value being written (a number, a block, the text of an open string, the gap before a
    /// sigil): nothing completes it, and no path is meant.
    Literal,
    /// A part of the completion language being written in an `extern` or a `type`.
    Spec(SpecPart),
}

/// What the cursor completes in the completion language: in an `extern`'s body or name, or the
/// right-hand side of a `type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecPart {
    /// A source after `@`: a provider, a builtin table, or a `$const` table.
    CompleterSource,
    /// A column of `source` after `@source.`.
    CompleterColumn { source: String },
    /// A column of `source` to fix, in `@source.column(⌶)` or after a comma there.
    CompleterFilterKey { source: String },
    /// The value the column `key` of `source` is fixed to, in `@source.column(key: ⌶)`.
    CompleterFilterValue { source: String, key: String },
    /// A flag of the extern `parent`, in a route that names a section of it
    /// (`extern "iptables -⌶"`).
    RouteFlag { parent: String },
    /// A type, after the `:` of a hole or a flag, or in `list<⌶>`.
    TypeName,
}

impl CursorSite<'_> {
    /// What the cursor completes, as a user completer reads it in `cursor.kind`.
    pub fn kind(&self) -> &'static str {
        match &self.wants {
            Wants::Command { .. } => "command",
            Wants::Flag { .. } => "flag-name",
            Wants::FlagValue { .. } => "flag-value",
            Wants::Arg { .. } | Wants::RowCondition { .. } => "positional",
            Wants::External { .. } => "external-arg",
            Wants::CellPath { .. } => "cell-path",
            Wants::Variable => "variable",
            Wants::Operator { .. } => "operator",
            Wants::Attribute => "attribute-name",
            Wants::AttributableItem => "attributable-item",
            // In a call's condition, what is being written is that call's argument.
            Wants::Operand { .. }
            | Wants::Connector { .. }
            | Wants::Unit { .. }
            | Wants::Path
            | Wants::Literal
                if self.condition.is_some() =>
            {
                "positional"
            }
            Wants::Operand { .. } => "variable",
            Wants::Connector { .. } | Wants::Unit { .. } => "operator",
            Wants::RecordKey { .. }
            | Wants::RecordValue { .. }
            | Wants::TypeName
            | Wants::Redirection
            | Wants::Path
            | Wants::Literal => "file",
            Wants::Spec(_) => "spec",
        }
    }

    /// The `cursor` record a user completer is given: its [`kind`](Self::kind), the flag of a
    /// flag value, and the index of a positional or an external argument.
    pub fn record(&self, span: Span) -> Record {
        let mut record = Record::new();
        record.push("kind", Value::string(self.kind(), span));
        let index = match &self.wants {
            Wants::FlagValue { flag, .. } => {
                record.push("flag", Value::string(flag.name(), span));
                None
            }
            Wants::Arg {
                positional_index, ..
            } => Some(*positional_index),
            Wants::External { args, .. } => Some(
                args.iter()
                    .position(|arg| arg.expr().span.touches(self.at))
                    .unwrap_or(args.len()),
            ),
            _ if self.kind() == "positional" => self.condition.map(|(_, index)| index),
            _ => None,
        };
        if let Some(index) = index {
            record.push("index", Value::int(index as i64, span));
        }
        record
    }
}

/// Analyze `block` at global byte offset `at` (inside `file_span`) in a single pass.
pub fn analyze<'a>(
    working_set: &'a StateWorkingSet,
    block: &'a Block,
    file_span: Span,
    at: usize,
) -> CursorSite<'a> {
    let at = at.clamp(file_span.start, file_span.end);
    let path = path_at(block, working_set, at);
    let mut site = if path.is_empty() {
        analyze_gap(working_set, block, file_span.start, at)
    } else {
        let mut site = analyze_path(working_set, &path, at);
        // A gap inside a block holds the frame of the element before it already.
        let inner = std::mem::take(&mut site.frames);
        site.frames = frames(working_set, block, &path);
        site.frames.extend(inner);
        site.condition = site.condition.or_else(|| condition_of(&path));
        site
    };
    site.pipeline_element = site
        .frames
        .first()
        .map(|frame| (frame.pipeline, frame.index));
    site
}

/// The site of a cursor `path` leads to, innermost first.
fn analyze_path<'a>(
    working_set: &'a StateWorkingSet,
    path: &[(Role, &'a Expression)],
    at: usize,
) -> CursorSite<'a> {
    let here = |span: Span, wants| site(at, span, slice_before(working_set, span, at), wants);
    let Some(&(leaf_role, leaf)) = path.last() else {
        return here(Span::point(at), Wants::Path);
    };

    // Attributes (`@foo`) and the item they decorate.
    if matches!(leaf_role, Role::Attribute(_)) {
        return here(leaf.span, Wants::Attribute);
    }
    if leaf_role == Role::AttributeItem
        && !matches!(&leaf.expr, Expr::Call(call) if at > call.head.end)
    {
        // Typing `@` directly creates an AttributeBlock with a zero-width Garbage item touching `@`.
        let on_at = path
            .iter()
            .rev()
            .skip(1)
            .find_map(|(_, e)| match &e.expr {
                Expr::AttributeBlock(ab) => Some((e.span, ab)),
                _ => None,
            })
            .is_some_and(|(span, ab)| {
                ab.attributes
                    .last()
                    .is_some_and(|a| matches!(a.expr.expr, Expr::Garbage))
                    || working_set
                        .get_span_contents(Span::new(span.start, at.max(span.start)))
                        .trim_ascii_end()
                        .ends_with(b"@")
            });
        if on_at {
            return here(Span::point(at), Wants::Attribute);
        }
        return here(leaf.span, Wants::AttributableItem);
    }
    if let Expr::AttributeBlock(attributes) = &leaf.expr {
        let past = (attributes.attributes.last()).is_some_and(|last| {
            !matches!(last.expr.expr, Expr::Garbage) && at > last.expr.span.end
        });
        let wants = if past {
            Wants::AttributableItem
        } else {
            Wants::Attribute
        };
        return here(Span::point(at), wants);
    }

    if leaf_role == Role::Redirection {
        return here(leaf.span, Wants::Redirection);
    }

    if let Some(found) = spec_site(working_set, path, at) {
        return found;
    }

    let typed = slice_before(working_set, leaf.span, at);
    if typed.starts_with('$')
        && !typed.starts_with("$\"")
        && !typed.starts_with("$'")
        && !typed.contains('.')
    {
        return site(at, leaf.span, typed, Wants::Variable);
    }

    if let Some(found) = check_cell_path(working_set, path, at)
        .or_else(|| check_record(working_set, path, at))
        .or_else(|| check_condition(working_set, path, at))
    {
        return found;
    }

    // The innermost call holding the cursor, unless it is in a block, list or record that
    // is an argument of the call.
    for (index, (_, expression)) in path.iter().enumerate().rev() {
        let nested = || {
            path[index + 1..].iter().any(|(_, child)| {
                matches!(
                    child.expr,
                    Expr::Block(_)
                        | Expr::Closure(_)
                        | Expr::Subexpression(_)
                        | Expr::RowCondition(_)
                        | Expr::List(_)
                        | Expr::Record(_)
                        | Expr::Table(_)
                )
            })
        };
        match &expression.expr {
            Expr::ExternalCall(head, args) => {
                return analyze_external(working_set, expression, head, args, at);
            }
            Expr::Call(call) if !nested() => {
                return analyze_call(working_set, call, expression.span, at);
            }
            _ => {}
        }
    }

    // A gap inside a block: a fresh command, or what follows the expression before it.
    if let Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id) = leaf.expr {
        let text = working_set.get_span_contents(leaf.span);
        let closed = match text.first() {
            Some(b'{') => text.len() > 1 && text.last() == Some(&b'}'),
            Some(b'(') => text.len() > 1 && text.last() == Some(&b')'),
            _ => false,
        };
        let inner = working_set.get_block(id);
        let in_open_body = !closed
            && at == leaf.span.end
            && (text == b"("
                || !inner.pipelines.is_empty()
                || text.last().is_some_and(u8::is_ascii_whitespace));
        if leaf.span.start < at && (at < leaf.span.end || in_open_body) {
            // Past the opening bracket, which a block that is a value (`let x = 1 | ...`) has none of.
            let start = leaf.span.start + usize::from(matches!(text.first(), Some(b'{' | b'(')));
            return analyze_gap(working_set, inner, start, at);
        }
    }
    if let Some(block_id) = path
        .iter()
        .rev()
        .find_map(|(_, expression)| match expression.expr {
            Expr::RowCondition(id) => Some(id),
            _ => None,
        })
    {
        if let Expr::RowCondition(_) = leaf.expr
            && let Some(wants) = last_before(working_set, working_set.get_block(block_id), at)
                .and_then(|(_, last)| after_operand(working_set, last, true))
        {
            return here(Span::point(at), wants);
        }
        let span = match leaf.expr {
            Expr::RowCondition(_) => Span::point(at),
            _ => leaf.span,
        };
        return here(span, Wants::RowCondition { block_id });
    }

    // A word that starts a pipeline element is a command — except `Garbage` preceded by an
    // expression token (`1 + zz-f`), where the parser dropped the left-hand side on error.
    if matches!(leaf_role, Role::Pipeline { .. } | Role::BlockBody)
        && matches!(
            leaf.expr,
            Expr::String(_) | Expr::GlobPattern(_, _) | Expr::Garbage | Expr::Nothing
        )
    {
        if matches!(leaf.expr, Expr::Garbage) {
            let start = path
                .iter()
                .rev()
                .skip(1)
                .find_map(|(_, e)| match e.expr {
                    Expr::Block(_) | Expr::Closure(_) | Expr::Subexpression(_) => {
                        Some(e.span.start + 1)
                    }
                    _ => None,
                })
                .unwrap_or(0);
            let before = working_set
                .get_span_contents(Span::new(start.min(leaf.span.start), leaf.span.start))
                .trim_ascii_end();
            let starts_statement = before.is_empty()
                || matches!(
                    before.last(),
                    Some(b'|' | b';' | b'\n' | b'(' | b'{' | b'^' | b'%')
                );
            if !starts_statement {
                return here(leaf.span, Wants::Literal);
            }
        }
        return command(working_set, leaf.span, leaf.span, at);
    }

    // Inside an interpolated string (`$"zz`) or list/table literal (`[zz`), bare text is a value,
    // not a file path (unless an enclosing call argument claims it).
    let in_value_container = path
        .iter()
        .rev()
        .skip(1)
        .take_while(|(_, e)| {
            !matches!(
                e.expr,
                Expr::Subexpression(_) | Expr::Block(_) | Expr::Closure(_)
            )
        })
        .any(|(_, e)| {
            matches!(
                e.expr,
                Expr::StringInterpolation(_) | Expr::List(_) | Expr::Table(_)
            )
        });
    if in_value_container {
        return here(leaf.span, Wants::Literal);
    }

    // A word may be a path; a value being written (a number, a list, a block) is none.
    let wants = match leaf.expr {
        Expr::String(_)
        | Expr::RawString(_)
        | Expr::GlobPattern(..)
        | Expr::Filepath(..)
        | Expr::Directory(..)
        | Expr::Garbage => Wants::Path,
        _ if is_operator_lhs(&leaf.expr) => Wants::Literal,
        _ => Wants::Path,
    };
    here(leaf.span, wants)
}

/// The site of a cursor no expression touches, in `block` whose text starts at `start`: after a
/// separator a command, else what follows the element before it.
fn analyze_gap<'a>(
    working_set: &'a StateWorkingSet,
    block: &'a Block,
    start: usize,
    at: usize,
) -> CursorSite<'a> {
    let point = |wants| site(at, Span::point(at), String::new(), wants);
    let before = working_set.get_span_contents(Span::new(start.min(at), at));
    let trimmed = before.trim_ascii_end();
    if trimmed.ends_with(b"@") {
        return point(Wants::Attribute);
    }
    // After an attribute block separated by `;` or newline (`@example; ⌶`), an attributable item follows.
    if let Some((_, prev)) = last_before_allowing(working_set, block, at, |b| {
        matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b';')
    }) && matches!(unwrap_collect(prev).expr, Expr::AttributeBlock(_))
    {
        return point(Wants::AttributableItem);
    }
    let has_newline_gap = before[trimmed.len()..].contains(&b'\n');
    let fresh = trimmed.is_empty()
        || has_newline_gap
        || matches!(
            trimmed.last(),
            Some(b'|' | b';' | b'\n' | b'(' | b'{' | b'^' | b'%')
        );
    let last = (!fresh)
        .then(|| last_before(working_set, block, at))
        .flatten();
    let Some((role, element)) = last else {
        let sigil = trimmed.last().copied().filter(|b| matches!(b, b'^' | b'%'));
        return point(Wants::Command {
            allow_external: sigil != Some(b'%'),
            sigil,
        });
    };
    let mut site = match &unwrap_collect(element).expr {
        Expr::Call(call) => analyze_call(working_set, call, element.span, at),
        Expr::ExternalCall(head, args) => analyze_external(working_set, element, head, args, at),
        Expr::AttributeBlock(_) => point(Wants::AttributableItem),
        _ if is_unclosed_string(working_set, element) => point(Wants::Literal),
        _ => point(after_operand(working_set, element, false).unwrap_or(Wants::Path)),
    };
    if let Role::Pipeline {
        pipeline,
        element: index,
    } = role
    {
        site.frames = vec![Frame {
            block,
            element,
            pipeline,
            index,
        }];
    }
    site
}

/// The last element of `block` that ends before `at`, with only blanks between them.
fn last_before<'a>(
    working_set: &StateWorkingSet,
    block: &'a Block,
    at: usize,
) -> Option<(Role, &'a Expression)> {
    last_before_allowing(working_set, block, at, |b| matches!(b, b' ' | b'\t'))
}

fn last_before_allowing<'a>(
    working_set: &StateWorkingSet,
    block: &'a Block,
    at: usize,
    gap_ok: impl Fn(u8) -> bool,
) -> Option<(Role, &'a Expression)> {
    let mut last: Option<(Role, &'a Expression)> = None;
    let _ = each_element(block, &mut |role, expression| {
        if expression.span.end <= at
            && last.is_none_or(|(_, previous)| expression.span.end >= previous.span.end)
        {
            last = Some((role, expression));
        }
        ControlFlow::<()>::Continue(())
    });
    last.filter(|(_, expression)| {
        (working_set.get_span_contents(Span::new(expression.span.end, at)))
            .iter()
            .copied()
            .all(gap_ok)
    })
}

/// What may follow `expression`, a finished operand, past a blank: an operator, or, in a
/// condition (`in_condition`), what joins a comparison to the next or the unit of a number.
fn after_operand<'a>(
    working_set: &'a StateWorkingSet,
    expression: &'a Expression,
    in_condition: bool,
) -> Option<Wants<'a>> {
    let expression = unwrap_collect_in(working_set, expression);
    Some(match &expression.expr {
        Expr::Keyword(keyword) => return after_operand(working_set, &keyword.expr, in_condition),
        Expr::BinaryOp(lhs, operator, rhs) => match (&operator.expr, &rhs.expr) {
            (Expr::Operator(Operator::Assignment(_)), _) => Wants::Variable,
            (Expr::Operator(op), Expr::Garbage) => Wants::Operand { lhs, op: *op },
            // Incomplete binary op (`where a == ⌶`): parser emits Garbage for both op and rhs.
            (Expr::Garbage, Expr::Garbage) => Wants::Literal,
            (Expr::Operator(Operator::Comparison(_)), Expr::Int(_) | Expr::Float(_))
                if in_condition =>
            {
                Wants::Unit {
                    number: rhs.span,
                    lhs: expression,
                }
            }
            (Expr::Operator(Operator::Comparison(_)), _) if in_condition => {
                Wants::Connector { lhs: expression }
            }
            (Expr::Operator(Operator::Boolean(_)), _) if in_condition => {
                // `size > 1b and name ⌶`: `rhs` is a bare column awaiting its comparison operator;
                // only a completed comparison or negation awaits the next connector.
                if matches!(rhs.expr, Expr::BinaryOp(..) | Expr::UnaryNot(_)) {
                    return after_operand(working_set, rhs, true);
                }
                Wants::Operator { lhs: rhs }
            }
            _ => Wants::Operator { lhs: expression },
        },
        Expr::UnaryNot(inner) if matches!(inner.expr, Expr::Garbage) => Wants::Literal,
        Expr::UnaryNot(_) if in_condition => Wants::Connector { lhs: expression },
        expr if is_operator_lhs(expr) || matches!(expr, Expr::UnaryNot(_)) => {
            Wants::Operator { lhs: expression }
        }
        _ => return None,
    })
}

/// The expression an element collected for the `$in` it uses stands for.
fn unwrap_collect(expression: &Expression) -> &Expression {
    match &expression.expr {
        Expr::Collect(_, inner) => unwrap_collect(inner),
        _ => expression,
    }
}

/// Like [`unwrap_collect`], also stepping through the synthetic [`Expr::Subexpression`] that
/// `compile_block` wraps around a row condition using `$in` (`where $in.name == ⌶`).
fn unwrap_collect_in<'a>(
    working_set: &'a StateWorkingSet,
    mut expression: &'a Expression,
) -> &'a Expression {
    while let Expr::Collect(_, inner) = &expression.expr {
        match inner.expr {
            Expr::Subexpression(id) => {
                let Some(last) = working_set
                    .get_block(id)
                    .pipelines
                    .last()
                    .and_then(|pipeline| pipeline.elements.last())
                else {
                    return inner;
                };
                expression = &last.expr;
            }
            _ => expression = inner,
        }
    }
    expression
}

/// The site of a cursor in the external call `call` (`head args`).
fn analyze_external<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Expression,
    head: &'a Expression,
    args: &'a [ExternalArgument],
    at: usize,
) -> CursorSite<'a> {
    if at <= head.span.end {
        return command(working_set, head.span, call.span, at);
    }
    let replace = (args.iter().map(|arg| arg.expr().span))
        .find(|span| span.touches(at))
        .unwrap_or_else(|| Span::point(at));
    let prefix = slice_before(working_set, replace, at);
    site(at, replace, prefix, Wants::External { head, args })
}

/// A command head at `head` of the element at `element`: the whole element when the cursor
/// ends it, so a multi-word name is replaced whole; nothing before a sigil.
fn command<'a>(
    working_set: &StateWorkingSet,
    head: Span,
    element: Span,
    at: usize,
) -> CursorSite<'a> {
    let is_sigil = |byte: &u8| matches!(byte, b'^' | b'%');
    let before = head
        .start
        .checked_sub(1)
        .map(|start| Span::new(start, head.start));
    let sigil = (working_set.get_span_contents(head).first().copied())
        .filter(is_sigil)
        .or_else(|| {
            let before = working_set.get_span_contents(before?);
            before.first().copied().filter(is_sigil)
        });
    if at < head.start {
        return site(at, Span::point(at), String::new(), Wants::Literal);
    }
    let replace = if element.end > at {
        head
    } else {
        Span::new(head.start, head.end.max(element.end))
    };
    let wants = Wants::Command {
        allow_external: sigil != Some(b'%'),
        sigil,
    };
    site(at, replace, slice_before(working_set, replace, at), wants)
}

fn analyze_call<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
    element: Span,
    at: usize,
) -> CursorSite<'a> {
    if at <= call.head.end {
        return command(working_set, call.head, element, at);
    }
    let point = |wants| site(at, Span::point(at), String::new(), wants);
    let sig = working_set.get_decl_signature_shared(call.decl_id);
    // Typing `--` itself is starting a long flag; only tokens strictly past `--` are after end-of-options.
    if let Some(eoo) = call.end_of_options
        && eoo.touches(at)
    {
        let raw = slice_before(working_set, eoo, at);
        let wrapped = sig
            .allows_unknown_args
            .then(|| call.positionals_before(call.arguments.len()));
        return site(
            at,
            eoo,
            raw,
            Wants::Flag {
                call,
                long: true,
                wrapped,
            },
        );
    }
    let after_eoo = call.end_of_options.is_some_and(|eoo| at > eoo.end);

    // An argument the cursor touches.
    for (i, arg) in call.arguments.iter().enumerate() {
        let sp = arg.span();
        if !sp.touches(at) {
            continue;
        }
        match arg {
            Argument::Named((long, short, val_expr)) => {
                let flag = FlagRef::from_named(long, short.as_ref());
                let name_span = short
                    .as_ref()
                    .filter(|_| long.item.is_empty())
                    .unwrap_or(long)
                    .span;
                if let Some(val) = val_expr
                    && val.span.touches(at)
                {
                    let attached = val.span.start > name_span.end
                        && working_set
                            .get_span_contents(Span::new(name_span.end, val.span.start))
                            .contains(&b'=');
                    let prefix = slice_before(working_set, val.span, at);
                    return site(
                        at,
                        val.span,
                        prefix,
                        Wants::FlagValue {
                            call,
                            flag,
                            attached,
                        },
                    );
                }
                let raw = slice_before(working_set, sp, at);
                // `--flag=` with the value still empty.
                if let Some(eq) = raw.find('=') {
                    let value = Span::new(sp.start + eq + 1, sp.end.max(at));
                    let prefix = slice_before(working_set, value, at);
                    let attached = true;
                    return site(
                        at,
                        value,
                        prefix,
                        Wants::FlagValue {
                            call,
                            flag,
                            attached,
                        },
                    );
                }
                if !after_eoo {
                    // Only the name is completed: the argument's span would cover a value after it.
                    let long = raw.starts_with("--");
                    let name = if name_span.touches(at) { name_span } else { sp };
                    let raw = slice_before(working_set, name, at);
                    return site(
                        at,
                        name,
                        raw,
                        Wants::Flag {
                            call,
                            long,
                            wrapped: None,
                        },
                    );
                }
            }
            // The lexer can split a trailing escape out of its unclosed quoted argument, as in
            // `"say\`: the escape belongs to the argument before it.
            Argument::Positional(expr)
                if matches!(expr.expr, Expr::Garbage)
                    && working_set.get_span_contents(expr.span) == b"\\"
                    && let Some(previous) =
                        i.checked_sub(1).and_then(|p| call.arguments.get(p))
                    && matches!(previous, Argument::Positional(_))
                    && previous.span().end == expr.span.start
                    && working_set.parse_errors.iter().any(|error| {
                        matches!(error, nu_protocol::ParseError::Unclosed(delimiter, opener, _, _)
                            if delimiter == "\"" && opener.start == previous.span().start)
                    }) =>
            {
                let span = Span::new(previous.span().start, expr.span.end);
                let wants = Wants::Arg {
                    call,
                    positional_index: call.positionals_before(i - 1),
                    arg_index: Some(i - 1),
                    after_end_of_options: after_eoo,
                };
                return site(at, span, slice_before(working_set, span, at), wants);
            }
            Argument::Positional(expr) | Argument::Unknown(expr) | Argument::Spread(expr) => {
                let raw = slice_before(working_set, expr.span, at);
                // An unfinished or unknown flag parses as a positional (`ls --lo`, `ls -`); a
                // `def --wrapped` command binds it to its positional.
                if !after_eoo && raw.starts_with('-') && !matches!(arg, Argument::Spread(_)) {
                    let long = raw.starts_with("--");
                    let wrapped = sig.allows_unknown_args.then(|| call.positionals_before(i));
                    return site(
                        at,
                        expr.span,
                        raw,
                        Wants::Flag {
                            call,
                            long,
                            wrapped,
                        },
                    );
                }
                let wants = Wants::Arg {
                    call,
                    positional_index: call.positionals_before(i),
                    arg_index: Some(i),
                    after_end_of_options: after_eoo,
                };
                return site(at, expr.span, raw, wants);
            }
        }
    }

    // In the blank after the arguments: the value of a flag that awaits one.
    if let Some(flag) = pending_flag_value(call, working_set, at) {
        return point(Wants::FlagValue {
            call,
            flag,
            attached: false,
        });
    }

    // What follows a condition or an expression argument (`where size ⌶`, `if $x > 1 ⌶`).
    let positionals = || {
        (call.arguments.iter())
            .take_while(|arg| arg.span().end <= at)
            .filter(|arg| matches!(arg, Argument::Positional(_) | Argument::Unknown(_)))
            .count()
    };
    if let Some(Argument::Positional(last)) =
        (call.arguments.iter()).rfind(|arg| arg.span().end <= at)
        && working_set
            .get_span_contents(Span::new(last.span.end, at))
            .iter()
            .all(u8::is_ascii_whitespace)
    {
        let pos_idx = positionals().saturating_sub(1);
        let is_row_cond = sig
            .get_positional(pos_idx)
            .is_some_and(|p| p.shape == nu_protocol::SyntaxShape::RowCondition);
        let unwrapped = unwrap_collect(last);
        let found = match unwrapped.expr {
            Expr::RowCondition(id) => {
                let wants = last_before(working_set, working_set.get_block(id), at)
                    .and_then(|(_, term)| after_operand(working_set, term, true))
                    .unwrap_or(Wants::RowCondition { block_id: id });
                Some((wants, true))
            }
            Expr::Subexpression(id) if is_row_cond => {
                let wants = last_before(working_set, working_set.get_block(id), at)
                    .and_then(|(_, term)| after_operand(working_set, term, true))
                    .unwrap_or(Wants::Literal);
                Some((wants, true))
            }
            Expr::BinaryOp(..) | Expr::UnaryNot(_) | Expr::Keyword(_) => {
                after_operand(working_set, unwrapped, is_row_cond).map(|wants| (wants, is_row_cond))
            }
            Expr::FullCellPath(_) if is_row_cond => {
                after_operand(working_set, unwrapped, true).map(|wants| (wants, true))
            }
            _ => None,
        };
        if let Some((wants, in_condition)) = found {
            let mut site = point(wants);
            site.condition = in_condition.then_some((call, pos_idx));
            return site;
        }
    }

    point(Wants::Arg {
        call,
        positional_index: positionals(),
        arg_index: None,
        after_end_of_options: after_eoo,
    })
}

/// The flag `flag` refers to in `sig`, keeping long/short identity.
pub fn find_flag<'a>(sig: &'a Signature, flag: FlagRef<'_>) -> Option<&'a Flag> {
    sig.flag(flag)
}

/// The flag of `call` that ends the arguments before `cursor` and still awaits its value
/// (`--flag ⌶`): a flag that takes one, given nothing (or nothing the parser could read).
pub fn pending_flag_value<'a>(
    call: &'a Call,
    working_set: &StateWorkingSet,
    cursor: usize,
) -> Option<FlagRef<'a>> {
    let Argument::Named((long, short, value)) = call
        .arguments
        .iter()
        .rfind(|arg| arg.span().end <= cursor)?
    else {
        return None;
    };
    if value.as_ref().is_some_and(|value| {
        !matches!(value.expr, Expr::Garbage) || value.span.start < value.span.end
    }) {
        return None;
    }
    let flag = FlagRef::from_named(long, short.as_ref());
    let sig = working_set.get_decl_signature_shared(call.decl_id);
    find_flag(&sig, flag)?.arg.is_some().then_some(flag)
}

/// The elements of `root` and of the blocks `path` descends into, outermost first.
fn frames<'a>(
    working_set: &'a StateWorkingSet,
    root: &'a Block,
    path: &[(Role, &'a Expression)],
) -> Vec<Frame<'a>> {
    let mut block = root;
    let mut frames = Vec::new();
    for &(role, element) in path {
        if let Role::Pipeline {
            pipeline,
            element: index,
        } = role
        {
            frames.push(Frame {
                block,
                element,
                pipeline,
                index,
            });
        }
        if let Expr::Block(id)
        | Expr::Closure(id)
        | Expr::Subexpression(id)
        | Expr::RowCondition(id) = element.expr
        {
            block = working_set.get_block(id).as_ref();
        }
    }
    frames
}

/// The innermost call whose row condition `path` descends into, with no call between them, and
/// that condition's positional index.
fn condition_of<'a>(path: &[(Role, &'a Expression)]) -> Option<(&'a Call, usize)> {
    (0..path.len().saturating_sub(1)).rev().find_map(|index| {
        let (_, parent) = path[index];
        let (role, argument) = path[index + 1];
        let Expr::Call(call) = &parent.expr else {
            return None;
        };
        let Role::CallArg(arg) = role else {
            return None;
        };
        let calls_within = path[index + 2..]
            .iter()
            .any(|(_, inner)| matches!(inner.expr, Expr::Call(_) | Expr::ExternalCall(..)));
        (matches!(argument.expr, Expr::RowCondition(_)) && !calls_within)
            .then(|| (call.as_ref(), call.positionals_before(arg)))
    })
}

fn check_cell_path<'a>(
    working_set: &'a StateWorkingSet,
    path: &[(Role, &'a Expression)],
    at: usize,
) -> Option<CursorSite<'a>> {
    path.iter().rev().find_map(|(_, expr)| {
        let Expr::FullCellPath(fcp) = &expr.expr else {
            return None;
        };
        // Only when the cursor is past the head (on `.` or a member after it), or on a column
        // named bare in a row condition (`size` in `where size`): `$it.size`, the variable written
        // nowhere, has the span of the member.
        let bare = (fcp.tail.first()).is_some_and(|member| member.span() == fcp.head.span);
        if at <= fcp.head.span.end && !bare {
            return None;
        }
        let mut members = Vec::new();
        let mut replace = Span::point(at);
        for member in &fcp.tail {
            let span = member.span();
            if span.touches(at) {
                replace = span;
                break;
            }
            if span.end < at {
                members.push(member.clone());
            }
        }
        let prefix = slice_before(working_set, replace, at);
        let (head, path) = (&fcp.head, *expr);
        Some(site(
            at,
            replace,
            prefix,
            Wants::CellPath {
                head,
                members,
                path,
            },
        ))
    })
}

fn check_record<'a>(
    working_set: &'a StateWorkingSet,
    path: &[(Role, &'a Expression)],
    at: usize,
) -> Option<CursorSite<'a>> {
    let (idx, items, record) = path.iter().enumerate().rev().find_map(|(idx, (_, expr))| {
        let Expr::Record(items) = &expr.expr else {
            return None;
        };
        Some((idx, items, expr))
    })?;
    let existing: Vec<String> = items
        .iter()
        .filter_map(|item| match item {
            RecordItem::Pair(k, _) => k.as_string(),
            RecordItem::Spread(_, _) => None,
        })
        .collect();
    let key_of = |pair: Option<&RecordItem>| match pair {
        Some(RecordItem::Pair(k, _)) => k.as_string(),
        _ => None,
    };
    let point = |wants| site(at, Span::point(at), String::new(), wants);

    match path.get(idx + 1) {
        Some((Role::RecordKey(_), child)) => {
            let prefix = slice_before(working_set, child.span, at);
            Some(site(at, child.span, prefix, Wants::RecordKey { existing }))
        }
        // A value, unless the cursor is deeper in an expression of it (e.g. a call with flags).
        Some((Role::RecordVal(pair), child))
            if idx + 2 == path.len()
                && !matches!(
                    child.expr,
                    Expr::Call(_)
                        | Expr::ExternalCall(..)
                        | Expr::Block(_)
                        | Expr::Closure(_)
                        | Expr::Subexpression(_)
                ) =>
        {
            let key = key_of(items.get(*pair))?;
            let prefix = slice_before(working_set, child.span, at);
            Some(site(at, child.span, prefix, Wants::RecordValue { key }))
        }
        Some(_) => None,
        // In the blank directly inside `{ ... }`: a value after a `:`, else a key.
        None => {
            let before = working_set.get_span_contents(Span::new(record.span.start, at));
            match key_of(items.last()) {
                Some(key) if before.trim_ascii_end().ends_with(b":") => {
                    Some(point(Wants::RecordValue { key }))
                }
                _ => Some(point(Wants::RecordKey { existing })),
            }
        }
    }
}

fn check_condition<'a>(
    working_set: &'a StateWorkingSet,
    path: &[(Role, &'a Expression)],
    at: usize,
) -> Option<CursorSite<'a>> {
    path.iter().enumerate().rev().find_map(|(index, (_, expr))| {
        let Expr::BinaryOp(lhs, op_expr, rhs) = &expr.expr else {
            return None;
        };
        // A subexpression, block or closure in the operand, as in `a == (^ext ⌶`, is completed
        // for what is in it.
        if path[index + 1..].iter().any(|(_, inner)| {
            matches!(
                inner.expr,
                Expr::Subexpression(_) | Expr::Block(_) | Expr::Closure(_)
            )
        }) {
            return None;
        }
        if op_expr.span.touches(at) {
            let prefix = slice_before(working_set, op_expr.span, at);
            return Some(site(at, op_expr.span, prefix, Wants::Operator { lhs }));
        }
        if !rhs.span.touches(at) {
            return None;
        }
        if matches!(
            rhs.expr,
            Expr::Call(_)
                | Expr::ExternalCall(..)
                | Expr::Block(_)
                | Expr::Closure(_)
                | Expr::Subexpression(_)
                | Expr::Record(_)
                | Expr::List(_)
                | Expr::Table(_)
                | Expr::Var(_)
        ) || matches!(&rhs.expr, Expr::FullCellPath(p) if !p.tail.is_empty() || matches!(p.head.expr, Expr::Var(_)))
        {
            return None;
        }
        let prefix = slice_before(working_set, rhs.span, at);
        let wants = match op_expr.expr {
            Expr::Operator(op) => Wants::Operand { lhs, op },
            _ => Wants::Literal,
        };
        Some(site(at, rhs.span, prefix, wants))
    })
}

/// Whether `expr` can be an operator's left-hand side: a value, not a statement or a word.
fn is_operator_lhs(expr: &Expr) -> bool {
    matches!(
        expr,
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
            | Expr::UnaryMinus(_)
    )
}

/// Whether `expression` is a string whose closing quote is not written yet.
fn is_unclosed_string(working_set: &StateWorkingSet, expression: &Expression) -> bool {
    let text = working_set.get_span_contents(expression.span);
    matches!(
        expression.expr,
        Expr::String(_) | Expr::RawString(_) | Expr::Garbage
    ) && text
        .first()
        .filter(|quote| matches!(quote, b'"' | b'\'' | b'`'))
        .is_some_and(|quote| text.len() < 2 || text.last() != Some(quote))
}

/// Extract [`nu_completion::Atom`]s and cursor hole `(atoms, hole, typed_in_hole)` for an
/// [`Expr::ExternalCall`] at global byte offset `cursor`.
pub fn external_atoms<'a>(
    working_set: &'a StateWorkingSet,
    head: &'a Expression,
    args: &'a [ExternalArgument],
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    locate_hole(external_words(working_set, head, args, base), cursor, base)
}

/// The words of an [`Expr::ExternalCall`] as [`nu_completion::Atom`]s, their spans counted
/// from `base`.
pub fn external_words<'a>(
    working_set: &'a StateWorkingSet,
    head: &'a Expression,
    args: &'a [ExternalArgument],
    base: usize,
) -> Vec<Atom<'a>> {
    let mut atoms = Vec::with_capacity(args.len() + 2);
    atoms.push(expr_to_atom(working_set, head, false, base));
    for arg in args {
        match arg {
            ExternalArgument::Regular(e) => atoms.push(expr_to_atom(working_set, e, false, base)),
            ExternalArgument::Spread(e) => atoms.push(expr_to_atom(working_set, e, true, base)),
        }
    }
    atoms
}

/// The words of `after`, the text right of the cursor on its line, that continue the call the
/// cursor is in, as atoms starting at byte `at` of the line: the call's later arguments, which
/// narrow what is offered for earlier ones (`ffmpeg -c:v ⌶ out.webm`). The rest of the word at
/// the cursor is not one of them; they end where the call does (a pipe, `;`, a redirection, or
/// the bracket that closes an enclosing subexpression). A quoted word is read without its
/// quotes; one whose quotes escape characters is left unread.
pub fn trailing_atoms(after: &str, at: usize) -> Vec<Atom<'_>> {
    let after = &after[..call_end(after)];
    let (tokens, _) = lex(after.as_bytes(), 0, &[], &[], true);
    let mut atoms = Vec::new();
    for token in tokens {
        if token.contents != TokenContents::Item {
            break;
        }
        // The rest of the word at the cursor.
        if token.span.start == 0 {
            continue;
        }
        let (start, end) = (token.span.start, token.span.end);
        let text = &after[start..end];
        let span = at + start..at + end;
        let quote = text
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\'' | '`'));
        let atom = match quote {
            Some(quote) if text.len() >= 2 && text.ends_with(quote) => {
                let inner = &text[1..text.len() - 1];
                let quoting = match quote {
                    '"' => Quoting::Double,
                    '\'' => Quoting::Single,
                    _ => Quoting::Bare,
                };
                let escaped = quote == '"' && inner.contains('\\');
                Atom {
                    text: (!escaped).then_some(inner),
                    spread: false,
                    inner: Some(span.start + 1..span.end - 1),
                    span,
                    quoting,
                }
            }
            _ => Atom::bare(text, span),
        };
        atoms.push(atom);
    }
    atoms
}

/// Where the call that `text` continues ends: at the first bracket outside quotes that closes
/// one opened before `text`.
fn call_end(text: &str) -> usize {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' | '`' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => return i,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            },
        }
    }
    text.len()
}

/// Extract [`nu_completion::Atom`]s and cursor hole `(atoms, hole, typed_in_hole)` for an
/// internal [`Call`] at global byte offset `cursor`.
pub fn native_atoms<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    locate_hole(native_words(working_set, call, base), cursor, base)
}

/// The words of an internal [`Call`] as [`nu_completion::Atom`]s, a command name of several
/// words (`git checkout`) as one each, their spans counted from `base`.
pub fn native_words<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
    base: usize,
) -> Vec<Atom<'a>> {
    let mut atoms = Vec::with_capacity(call.arguments.len() + 3);
    let head_written = std::str::from_utf8(working_set.get_span_contents(call.head)).ok();
    let head_start = call.head.start.saturating_sub(base);
    let head_end = call.head.end.saturating_sub(base);
    // When an alias wraps an extern (`export alias makers = cargo make`), `call.head` holds the
    // alias span (`makers`) while `call.decl_id` points to the aliased command (`cargo make` or
    // `cargo`). Prefer the resolved declaration name so completion routes through the target
    // family (Gap I).
    let decl_name = working_set
        .find_decl_name(call.decl_id)
        .and_then(|b| std::str::from_utf8(b).ok())
        .or_else(|| {
            let name = working_set.get_decl(call.decl_id).name();
            (name != "main").then_some(name)
        });
    let resolved_via_alias = matches!(
        (head_written, decl_name),
        (Some(written), Some(resolved))
            if written != resolved
                && !working_set.has_extern_family(
                    written.split_whitespace().next().unwrap_or(written).as_bytes()
                )
    );
    let head_raw = if resolved_via_alias {
        decl_name
    } else {
        head_written.or(decl_name)
    };
    // Split multi-word command names (`git checkout`) into separate route atoms.
    if let Some(h) = head_raw {
        if resolved_via_alias {
            let parts: Vec<&str> = h.split_whitespace().collect();
            for (i, part) in parts.iter().enumerate() {
                let span = if i + 1 == parts.len() {
                    head_start..head_end
                } else {
                    head_start..head_start
                };
                atoms.push(Atom::bare(part, span));
            }
        } else {
            let mut off = 0usize;
            for part in h.split_whitespace() {
                let pos = h[off..].find(part).unwrap_or(0) + off;
                let s = head_start + pos;
                let e = s + part.len();
                atoms.push(Atom::bare(part, s..e));
                off = pos + part.len();
            }
        }
    } else {
        atoms.push(Atom {
            text: None,
            spread: false,
            span: head_start..head_end,
            inner: None,
            quoting: Quoting::Bare,
        });
    }

    let mut last_flag_span: Option<Span> = None;
    for arg in &call.arguments {
        match arg {
            Argument::Named((long, short, val)) => {
                let flag_span = short
                    .as_ref()
                    .filter(|_| long.item.is_empty())
                    .unwrap_or(long)
                    .span;
                // Dedupe clustered short flags (`-la`) that share one source span.
                if last_flag_span != Some(flag_span) {
                    last_flag_span = Some(flag_span);
                    let in_line = flag_span.start >= base;
                    let fs = flag_span.start.saturating_sub(base);
                    let fe = if in_line {
                        flag_span.end.saturating_sub(base)
                    } else {
                        0
                    };
                    let text = std::str::from_utf8(working_set.get_span_contents(flag_span)).ok();
                    atoms.push(Atom {
                        text,
                        spread: false,
                        span: if in_line { fs..fe } else { 0..0 },
                        inner: if in_line { text.map(|_| fs..fe) } else { None },
                        quoting: Quoting::Bare,
                    });
                }
                // Skip attached value (`--flag=val`) when already inside `flag_span`.
                if let Some(v) = val
                    && v.span.start >= flag_span.end
                {
                    atoms.push(expr_to_atom(working_set, v, false, base));
                }
            }
            Argument::Positional(e) | Argument::Unknown(e) => {
                atoms.push(expr_to_atom(working_set, e, false, base));
            }
            Argument::Spread(e) => {
                atoms.push(expr_to_atom(working_set, e, true, base));
            }
        }
    }

    if let Some(eoo) = call.end_of_options {
        let s = eoo.start.saturating_sub(base);
        let e = eoo.end.saturating_sub(base);
        // `allows_unknown_args` calls (like `exec`) may already retain `--` in `call.arguments`.
        if !atoms.iter().any(|a| a.span == (s..e)) {
            let pos = atoms
                .iter()
                .position(|a| a.span.start >= s)
                .unwrap_or(atoms.len());
            atoms.insert(pos, Atom::bare("--", s..e));
        }
    }
    atoms
}

fn expr_to_atom<'a>(
    working_set: &'a StateWorkingSet,
    expr: &'a Expression,
    spread: bool,
    base: usize,
) -> Atom<'a> {
    let raw_bytes = working_set.get_span_contents(expr.span);
    let in_line = expr.span.start >= base;
    let span = if in_line {
        expr.span.start.saturating_sub(base)..expr.span.end.saturating_sub(base)
    } else {
        0..0
    };
    let Ok(raw) = std::str::from_utf8(raw_bytes) else {
        return Atom {
            text: None,
            spread,
            span,
            inner: None,
            quoting: Quoting::Bare,
        };
    };

    // Dynamic expressions (variables, subexpressions, interpolations) are opaque atoms.
    let is_static = matches!(
        expr.expr,
        Expr::String(_)
            | Expr::RawString(_)
            | Expr::GlobPattern(_, _)
            | Expr::Filepath(_, _)
            | Expr::Directory(_, _)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Bool(_)
            | Expr::Garbage
    );
    if !is_static {
        return Atom {
            text: None,
            spread,
            span,
            inner: None,
            quoting: Quoting::Bare,
        };
    }

    let (quoting, text, inner) = if let Some(rest) = raw.strip_prefix('\'') {
        if let Some(inner_text) = rest.strip_suffix('\'') {
            (
                Quoting::Single,
                Some(inner_text),
                in_line.then(|| (span.start + 1)..span.end.saturating_sub(1)),
            )
        } else {
            (
                Quoting::Single,
                Some(rest),
                in_line.then(|| (span.start + 1)..span.end),
            )
        }
    } else if let Some(rest) = raw.strip_prefix('"') {
        if let Some(inner_text) = rest.strip_suffix('"') {
            (
                Quoting::Double,
                Some(inner_text),
                in_line.then(|| (span.start + 1)..span.end.saturating_sub(1)),
            )
        } else {
            (
                Quoting::Double,
                Some(rest),
                in_line.then(|| (span.start + 1)..span.end),
            )
        }
    } else if let Some(rest) = raw.strip_prefix('`') {
        if let Some(inner_text) = rest.strip_suffix('`') {
            (
                Quoting::Bare,
                Some(inner_text),
                in_line.then(|| (span.start + 1)..span.end.saturating_sub(1)),
            )
        } else {
            (
                Quoting::Bare,
                Some(rest),
                in_line.then(|| (span.start + 1)..span.end),
            )
        }
    } else {
        (Quoting::Bare, Some(raw), in_line.then(|| span.clone()))
    };

    Atom {
        text,
        spread,
        span,
        inner,
        quoting,
    }
}

fn locate_hole<'a>(
    mut atoms: Vec<Atom<'a>>,
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    let rel = cursor.saturating_sub(base);
    for (i, atom) in atoms.iter().enumerate() {
        if atom.span.start <= rel && rel <= atom.span.end {
            let typed = match &atom.inner {
                Some(inner) => rel.clamp(inner.start, inner.end) - inner.start,
                None => 0,
            };
            return (atoms, i, typed);
        }
    }
    // Cursor sits in whitespace between/after atoms: insert an empty atom at `rel..rel`.
    let insert_at = atoms
        .iter()
        .position(|a| a.span.start > rel)
        .unwrap_or(atoms.len());
    atoms.insert(insert_at, Atom::bare("", rel..rel));
    (atoms, insert_at, 0)
}

/// Push each variable a destructuring `pattern` declares, by the name it is written with.
fn push_pattern(
    ws: &StateWorkingSet,
    pattern: &MatchPattern,
    push: &mut impl FnMut(String, VarId),
) {
    for id in pattern.variables() {
        let span = ws.get_variable(id).declaration_span;
        let raw = String::from_utf8_lossy(ws.get_span_contents(span));
        let name = raw
            .trim_start_matches("..")
            .trim_start_matches('$')
            .to_owned();
        if !name.is_empty() {
            push(name, id);
        }
    }
}

/// Collect variables declared in `block` (and its enclosing scopes) before `at`.
pub fn visible_variables(
    working_set: &StateWorkingSet,
    block: &Block,
    at: usize,
) -> Vec<(String, VarId)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut push = |name: String, id: VarId| {
        if seen.insert(name.clone()) {
            out.push((name, id));
        }
    };

    // Walk enclosing blocks along `path_at` to pick up closure parameters & `let`/`mut` before `at`.
    fn collect_block(
        ws: &StateWorkingSet,
        blk: &Block,
        at: usize,
        push: &mut impl FnMut(String, VarId),
    ) {
        for p in blk
            .signature
            .required_positional
            .iter()
            .chain(&blk.signature.optional_positional)
            .chain(&blk.signature.rest_positional)
        {
            if let Some(id) = p.var_id
                && !p.name.is_empty()
            {
                push(p.name.clone(), id);
            }
        }
        for f in &blk.signature.named {
            if let Some(id) = f.var_id
                && !f.long.is_empty()
            {
                push(f.long.clone(), id);
            }
        }
        // `{|{$name}| ..}` binds the variables of the pattern, not the parameter.
        for (_, pattern) in &blk.parameter_patterns {
            push_pattern(ws, pattern, push);
        }
        for pipeline in &blk.pipelines {
            for elem in &pipeline.elements {
                if elem.expr.span.start > at {
                    continue;
                }
                if let Expr::Call(call) = &elem.expr.expr
                    && let Some(first) = call.positional_iter().next()
                    && first.span.end <= at
                {
                    match &first.expr {
                        Expr::VarDecl(id) => {
                            let raw = String::from_utf8_lossy(ws.get_span_contents(first.span));
                            let name = raw.trim_start_matches('$').to_owned();
                            if !name.is_empty() {
                                push(name, *id);
                            }
                        }
                        // `let {$a, $b} = ..` declares the variables of its pattern.
                        Expr::Pattern(pattern) => push_pattern(ws, pattern, push),
                        _ => {}
                    }
                }
            }
        }
    }

    collect_block(working_set, block, at, &mut push);
    for (_, expr) in path_at(block, working_set, at) {
        if let Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id) = expr.expr {
            collect_block(working_set, working_set.get_block(id), at, &mut push);
        }
    }
    out
}

/// The pipeline element of `src` that `at` is in, as a byte range: between the `|`, `;` and
/// newlines nearest it, within the innermost brackets that hold it. Quotes and comments are
/// read as the lexer reads them.
pub fn element_range(src: &[u8], at: usize) -> Range<usize> {
    element_within(src, 0, at.min(src.len()))
}

/// [`element_range`] in `src`, which starts at byte `offset` of the text `at` is in.
fn element_within(src: &[u8], offset: usize, at: usize) -> Range<usize> {
    let (tokens, _) = lex(src, offset, &[], &[], true);
    let (mut start, mut end) = (offset, offset + src.len());
    for token in &tokens {
        let span = token.span;
        match token.contents {
            TokenContents::Item => {
                let (Some(rel_start), Some(rel_end)) =
                    (span.start.checked_sub(offset), span.end.checked_sub(offset))
                else {
                    continue;
                };
                let Some(text) = src.get(rel_start..rel_end) else {
                    continue;
                };
                let Some(close) = text.first().and_then(|&open| closing(open)) else {
                    continue;
                };
                let closed = text.len() > 1 && text.last() == Some(&close);
                let inner_end = if closed { span.end - 1 } else { span.end };
                if span.start < at && at <= inner_end {
                    let inner = &text[1..inner_end - span.start];
                    return element_within(inner, span.start + 1, at);
                }
            }
            TokenContents::Pipe
            | TokenContents::PipePipe
            | TokenContents::ErrGreaterPipe
            | TokenContents::OutErrGreaterPipe
            | TokenContents::Semicolon
            | TokenContents::Eol => {
                if span.end <= at {
                    start = span.end;
                } else if span.start >= at {
                    end = span.start;
                    break;
                }
            }
            _ => {}
        }
    }
    start..end
}

/// The bracket that closes `open`, if it opens one.
fn closing(open: u8) -> Option<u8> {
    match open {
        b'(' => Some(b')'),
        b'{' => Some(b'}'),
        b'[' => Some(b']'),
        _ => None,
    }
}

/// The words of `src` as the lexer reads them, a quoted or bracketed one whole, with their byte
/// ranges: a pipe or a `;` is a word of its own, comments and line ends are none.
pub fn words(src: &[u8]) -> Vec<(Range<usize>, &[u8])> {
    let (tokens, _) = lex(src, 0, &[], &[], true);
    tokens
        .into_iter()
        .filter(|token| !matches!(token.contents, TokenContents::Comment | TokenContents::Eol))
        .filter_map(|token| {
            let range = token.span.start..token.span.end;
            Some((range.clone(), src.get(range)?))
        })
        .collect()
}

/// The byte ranges of the placeholders in `src`, each from its `<` to its `>`: words that are
/// a name in angle brackets (`git checkout -b <branch>`). The name is letters, digits, `_` and
/// `-`, and a placeholder starts a word, so a type such as `list<int>` is none.
pub fn placeholders(src: &str) -> Vec<Range<usize>> {
    let is_name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    src.match_indices('<')
        .filter_map(|(start, _)| {
            let name = &src[start + 1..];
            let len = name.find('>').filter(|&len| len > 0)?;
            let starts_a_word = src[..start]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_alphanumeric() && before != '_');
            (name[..len].chars().all(is_name_char) && starts_a_word)
                .then_some(start..start + len + 2)
        })
        .collect()
}

/// The site of a cursor in the completion language: the body or the name of an `extern`, or the
/// right-hand side of a `type`. The text is read up to the cursor, as it is while being written.
fn spec_site<'a>(
    working_set: &StateWorkingSet,
    path: &[(Role, &'a Expression)],
    at: usize,
) -> Option<CursorSite<'a>> {
    let (call_at, call) = path
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, (_, expression))| match &expression.expr {
            Expr::Call(call) => Some((index, call)),
            _ => None,
        })?;
    let name = working_set.get_decl(call.decl_id).name();
    let (region, in_route) = match name.strip_prefix("export ").unwrap_or(name) {
        "extern" => {
            let leaf = path.last()?.1;
            match &leaf.expr {
                Expr::Signature(_) | Expr::ExternSignature(_) => (leaf.span, false),
                Expr::String(_)
                    if call
                        .positional_iter()
                        .next()
                        .is_some_and(|n| n.span == leaf.span) =>
                {
                    (leaf.span, true)
                }
                _ => return None,
            }
        }
        "type" => {
            path[call_at + 1..]
                .iter()
                .find_map(|(_, expression)| match &expression.expr {
                    Expr::Keyword(keyword) if keyword.keyword.as_ref() == b"=" => {
                        Some((keyword.expr.span, false))
                    }
                    _ => None,
                })?
        }
        _ => return None,
    };
    if at < region.start || at > region.end {
        return None;
    }
    let before = working_set.get_span_contents(Span::new(region.start, at));
    let (part, typed) = spec_part(before, in_route)?;
    let replace = Span::new(at - typed, at);
    let prefix = String::from_utf8_lossy(&before[before.len() - typed..]).into_owned();
    Some(site(at, replace, prefix, Wants::Spec(part)))
}

/// What is being written at the end of `before`, the text of a part of the completion language
/// up to the cursor, and how many of its bytes the word being typed takes. `in_route` reads an
/// extern's name.
fn spec_part(before: &[u8], in_route: bool) -> Option<(SpecPart, usize)> {
    let is_word = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'$');
    let typed = before.iter().rev().take_while(|byte| is_word(byte)).count();
    let start = before.len() - typed;
    let word = &before[start..];
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();

    if in_route {
        // In a hole of the name, `"git checkout <b: string@⌶"`: written like a hole of a body.
        if let Some(open) = before.iter().rposition(|byte| *byte == b'<')
            && !before[open..].contains(&b'>')
        {
            return spec_part(&before[open + 1..], false);
        }
        // A flag of the parent, after its words: `"iptables -⌶"`.
        let written = (before[..start].strip_prefix(b"\""))
            .or_else(|| before[..start].strip_prefix(b"'"))
            .unwrap_or(&before[..start]);
        let flag = word.starts_with(b"-") && written.last().is_some_and(u8::is_ascii_whitespace);
        let parent: Vec<&[u8]> = (written.split(u8::is_ascii_whitespace))
            .filter(|word| !word.is_empty())
            .take_while(|word| !word.starts_with(b"-"))
            .collect();
        return (flag && !parent.is_empty()).then(|| {
            let parent = text(&parent.join(&b' '));
            (SpecPart::RouteFlag { parent }, typed)
        });
    }
    // Nothing completes inside a literal or a quoted spelling.
    if inside_quotes(&before[..start]) {
        return None;
    }
    // The source a `@` at `at` names: the word after it, up to `end`.
    let source_before = |end: usize| -> Option<String> {
        let name_len = before[..end]
            .iter()
            .rev()
            .take_while(|b| is_word(b))
            .count();
        let name_start = end - name_len;
        (name_len > 0 && name_start > 0 && before[name_start - 1] == b'@')
            .then(|| text(&before[name_start..end]))
    };
    match before[..start].last() {
        Some(b'@') => return Some((SpecPart::CompleterSource, typed)),
        Some(b'.') => {
            let source = source_before(start - 1)?;
            return Some((SpecPart::CompleterColumn { source }, typed));
        }
        _ => {}
    }
    // `@source.column(k: v, ⌶`: a column to fix, or the value it is fixed to.
    let fixing = unclosed_paren(&before[..start]).and_then(|open| {
        let column_len = before[..open]
            .iter()
            .rev()
            .take_while(|b| is_word(b))
            .count();
        // `@source.column(` or `@source(`.
        let dot = (open - column_len).checked_sub(1);
        let source_end = match dot {
            Some(dot) if column_len > 0 && before[dot] == b'.' => dot,
            _ => open,
        };
        Some((open, source_before(source_end)?))
    });
    if let Some((open, source)) = fixing {
        let segment = &before[open + 1..start];
        let segment = segment
            .rsplit(|byte| *byte == b',')
            .next()
            .unwrap_or(segment);
        return Some(match segment.iter().position(|byte| *byte == b':') {
            Some(colon) => {
                let key = text(segment[..colon].trim_ascii());
                (SpecPart::CompleterFilterValue { source, key }, typed)
            }
            None => (SpecPart::CompleterFilterKey { source }, typed),
        });
    }
    // After the `:` of a hole or a flag, or in `list<…>`.
    match before[..start].trim_ascii_end().last() {
        Some(b':' | b'<') => Some((SpecPart::TypeName, typed)),
        _ => None,
    }
}

/// Whether `text` ends inside a quoted string.
fn inside_quotes(text: &[u8]) -> bool {
    let mut open: Option<u8> = None;
    let mut escaped = false;
    for &byte in text {
        match open {
            Some(b'"') if escaped => escaped = false,
            Some(b'"') if byte == b'\\' => escaped = true,
            Some(quote) if byte == quote => open = None,
            Some(_) => {}
            None if matches!(byte, b'"' | b'\'' | b'`') => open = Some(byte),
            None => {}
        }
    }
    open.is_some()
}

/// Where the last `(` of `text` that is not closed is, without crossing a bracket or a `|`.
fn unclosed_paren(text: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    for (at, byte) in text.iter().enumerate().rev() {
        match byte {
            b')' => depth += 1,
            b'(' if depth == 0 => return Some(at),
            b'(' => depth -= 1,
            b'[' | b']' | b'|' => return None,
            _ => {}
        }
    }
    None
}

fn site<'a>(at: usize, replace: Span, prefix: String, wants: Wants<'a>) -> CursorSite<'a> {
    CursorSite {
        at,
        replace,
        prefix,
        wants,
        pipeline_element: None,
        frames: Vec::new(),
        condition: None,
    }
}

fn slice_before(working_set: &StateWorkingSet, span: Span, at: usize) -> String {
    let end = at.clamp(span.start, span.end);
    String::from_utf8_lossy(working_set.get_span_contents(Span::new(span.start, end))).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `spec_part` reads at the end of `before`, with the word being typed.
    fn part(before: &str) -> Option<(SpecPart, String)> {
        spec_part(before.as_bytes(), false)
            .map(|(part, typed)| (part, before[before.len() - typed..].to_owned()))
    }

    #[test]
    fn the_parts_of_a_spec_being_written() {
        use SpecPart::*;
        let typed = |part: SpecPart, word: &str| Some((part, word.to_owned()));
        assert_eq!(part("[host: string@ho"), typed(CompleterSource, "ho"));
        assert_eq!(part("[t: string@$mod"), typed(CompleterSource, "$mod"));
        let column = |name: &str| CompleterColumn {
            source: name.into(),
        };
        assert_eq!(
            part("[b: string@git-refs.na"),
            typed(column("git-refs"), "na")
        );
        assert_eq!(part("[b: string@$tbl."), typed(column("$tbl"), ""));
        let key = |name: &str| CompleterFilterKey {
            source: name.into(),
        };
        assert_eq!(
            part("[b: string@git-refs.name("),
            typed(key("git-refs"), "")
        );
        assert_eq!(
            part("[b: string@refs(kind: x, st"),
            typed(key("refs"), "st")
        );
        let value = CompleterFilterValue {
            source: "git-refs".into(),
            key: "kind".into(),
        };
        assert_eq!(
            part("[b: string@git-refs.name(kind: br"),
            typed(value, "br")
        );
        assert_eq!(part("[host: st"), typed(TypeName, "st"));
        assert_eq!(part("[-J: list<"), typed(TypeName, ""));
        assert_eq!(part("[(user: "), typed(TypeName, ""));
        // A literal, a quoted spelling, a short flag, a name: nothing.
        assert_eq!(part(r#"[(user: string "@"#), None);
        assert_eq!(part(r#"["-c:"#), None);
        assert_eq!(part("[--long(-s"), None);
        assert_eq!(part("[ho"), None);
    }

    #[test]
    fn a_route_offers_its_parents_flags() {
        let route = |before: &str| spec_part(before.as_bytes(), true).map(|(part, _)| part);
        let parent = SpecPart::RouteFlag {
            parent: "iptables".into(),
        };
        assert_eq!(route("\"iptables -"), Some(parent.clone()));
        assert_eq!(route("\"iptables -m state --st"), Some(parent));
        assert_eq!(route("\"iptables"), None);
        assert_eq!(route("\"-"), None);
    }
}
