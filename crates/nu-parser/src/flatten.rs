use crate::parse_alias::ALIAS_DECL_ID;
use crate::{cursor, parse_sequence::WorkingSetCatalog};
use nu_completion::{Highlights, Role, highlight::Value as HighlightValue};
use nu_protocol::{
    AttachedCompletion, Completion, DeclId, Element, ElementKind, ExternDecl, FlagSpec, GetSpan,
    GlobalFlags, Hole, RoutePart, Sequence, SourceToken, Span, SpellingPart, SyntaxShape, TableRef,
    VarId,
    ast::{
        Argument, Block, Call, Expr, Expression, ExternalArgument, ImportPatternMember, ListItem,
        MatchPattern, PathMember, Pattern, Pipeline, PipelineElement, PipelineRedirection,
        RecordItem, RedirectionTarget, Traverse,
    },
    engine::StateWorkingSet,
};
use std::fmt::{Display, Formatter, Result};

#[derive(Debug, Eq, PartialEq, Ord, Clone, PartialOrd)]
pub enum FlatShape {
    Binary,
    Block,
    Bool,
    Closure,
    Custom(DeclId),
    DateTime,
    Directory,
    // The stored span contains the call's head if this call is through an alias:
    // This is only different from the name of the called external command,
    // and is only useful for its location (not its contents).
    External(Box<Span>),
    ExternalArg,
    ExternalResolved,
    Filepath,
    Flag,
    Float,
    Garbage,
    GlobInterpolation,
    GlobPattern,
    Int,
    InternalCall(DeclId),
    Keyword,
    List,
    Literal,
    MatchPattern,
    Nothing,
    Operator,
    Pipe,
    Range,
    RawString,
    Record,
    Redirection,
    Signature,
    String,
    StringInterpolation,
    /// A subcommand word inside a declared external call (e.g. `checkout` in `git checkout`),
    /// styled like an external command without resolving it on `PATH`.
    Subcommand,
    Table,
    Variable(VarId),
    VarDecl(VarId),
}

impl FlatShape {
    pub fn as_str(&self) -> &'static str {
        match self {
            FlatShape::Binary => "shape_binary",
            FlatShape::Block => "shape_block",
            FlatShape::Bool => "shape_bool",
            FlatShape::Closure => "shape_closure",
            FlatShape::Custom(_) => "shape_custom",
            FlatShape::DateTime => "shape_datetime",
            FlatShape::Directory => "shape_directory",
            FlatShape::External(_) => "shape_external",
            FlatShape::ExternalArg => "shape_externalarg",
            FlatShape::ExternalResolved => "shape_external_resolved",
            FlatShape::Filepath => "shape_filepath",
            FlatShape::Flag => "shape_flag",
            FlatShape::Float => "shape_float",
            FlatShape::Garbage => "shape_garbage",
            FlatShape::GlobInterpolation => "shape_glob_interpolation",
            FlatShape::GlobPattern => "shape_globpattern",
            FlatShape::Int => "shape_int",
            FlatShape::InternalCall(_) => "shape_internalcall",
            FlatShape::Keyword => "shape_keyword",
            FlatShape::List => "shape_list",
            FlatShape::Literal => "shape_literal",
            FlatShape::MatchPattern => "shape_match_pattern",
            FlatShape::Nothing => "shape_nothing",
            FlatShape::Operator => "shape_operator",
            FlatShape::Pipe => "shape_pipe",
            FlatShape::Range => "shape_range",
            FlatShape::RawString => "shape_raw_string",
            FlatShape::Record => "shape_record",
            FlatShape::Redirection => "shape_redirection",
            FlatShape::Signature => "shape_signature",
            FlatShape::String => "shape_string",
            FlatShape::StringInterpolation => "shape_string_interpolation",
            FlatShape::Subcommand => "shape_external",
            FlatShape::Table => "shape_table",
            FlatShape::Variable(_) => "shape_variable",
            FlatShape::VarDecl(_) => "shape_vardecl",
        }
    }

    /// The span where a token with this shape and the flattened `span` was written.
    ///
    /// For the head of an external call through an alias, `span` is the aliased command's
    /// name in the alias definition, and the shape carries the alias name's span: that is
    /// where the call sits. Every other token was written at `span`.
    pub fn source_span(&self, span: Span) -> Span {
        match self {
            FlatShape::External(alias_span) => **alias_span,
            _ => span,
        }
    }
}

/// The span from the start of the first to the end of the last token of `flattened` that
/// was written inside `outer`, or `None` if no token was.
///
/// The tokens an alias expands to keep the spans of the alias definition, so they can lie
/// outside the expression the alias is used in, in any order: they don't count.
fn inner_extent(flattened: &[(Span, FlatShape)], outer: Span) -> Option<Span> {
    flattened
        .iter()
        .map(|(span, shape)| shape.source_span(*span))
        .filter(|span| outer.contains_span(*span))
        .reduce(Span::merge)
}

impl Display for FlatShape {
    fn fmt(&self, f: &mut Formatter) -> Result {
        f.write_str(self.as_str())
    }
}

/*
The `_into` functions below (e.g., `flatten_block_into`) take an existing `output` `Vec`
and append more data to it. This is to reduce the number of intermediate `Vec`s.
The non-`into` functions (e.g., `flatten_block`) are part of the crate's public API
and return a new `Vec` instead of modifying an existing one.
*/

fn flatten_block_into(
    working_set: &StateWorkingSet,
    block: &Block,
    output: &mut Vec<(Span, FlatShape)>,
) {
    for pipeline in &block.pipelines {
        flatten_pipeline_into(working_set, pipeline, output);
    }
}

fn flatten_pipeline_into(
    working_set: &StateWorkingSet,
    pipeline: &Pipeline,
    output: &mut Vec<(Span, FlatShape)>,
) {
    for expr in &pipeline.elements {
        flatten_pipeline_element_into(working_set, expr, output)
    }
}

fn flatten_pipeline_element_into(
    working_set: &StateWorkingSet,
    pipeline_element: &PipelineElement,
    output: &mut Vec<(Span, FlatShape)>,
) {
    // HACK: `| ls` is considered as valid code,
    // we should put the pipe in front of the element expression in that case
    if let Some(span) = pipeline_element.pipe
        && span.end <= pipeline_element.expr.span.start
    {
        output.push((span, FlatShape::Garbage));
    }

    flatten_expression_into(working_set, &pipeline_element.expr, output);

    if let Some(redirection) = pipeline_element.redirection.as_ref() {
        let flatten_redirection_target = |target: &RedirectionTarget| {
            let span = target.span();
            // HACK: `2>` should be marked as garbage,
            // yet extra structure for such marginal case seems not worthy.
            if working_set.get_span_contents(span) == b"2>" {
                (span, FlatShape::Garbage)
            } else {
                (span, FlatShape::Redirection)
            }
        };
        match redirection {
            PipelineRedirection::Single { target, .. } => {
                output.push(flatten_redirection_target(target));
                if let Some(expr) = target.expr() {
                    flatten_expression_into(working_set, expr, output);
                }
            }
            PipelineRedirection::Separate { out, err } => {
                let (out, err) = if out.span() <= err.span() {
                    (out, err)
                } else {
                    (err, out)
                };

                output.push(flatten_redirection_target(out));
                if let Some(expr) = out.expr() {
                    flatten_expression_into(working_set, expr, output);
                }
                output.push(flatten_redirection_target(err));
                if let Some(expr) = err.expr() {
                    flatten_expression_into(working_set, expr, output);
                }
            }
        }
    }

    // Pipe token should come after redirection
    if let Some(span) = pipeline_element.pipe
        && span.end > pipeline_element.expr.span.start
    {
        // NOTE: redirection pipes, e.g. `err>|`/`o+e>|` are parsed as both pipe and redirection,
        // we split each of them into 2 shapes here.
        if let Some((last_span, _)) = output.last_mut()
            && span == *last_span
        {
            last_span.end = last_span.end.saturating_sub(1);
            output.push((
                Span::new(span.end.saturating_sub(1), span.end),
                FlatShape::Pipe,
            ));
        } else {
            // HACK: `out>|`/`o>|` should be marked as garbage,
            // but not done in up-level procedures.
            let shape = if span.len() > 1 {
                FlatShape::Garbage
            } else {
                FlatShape::Pipe
            };
            output.push((span, shape));
        }
    }
}

fn flatten_positional_arg_into(
    working_set: &StateWorkingSet,
    positional: &Expression,
    shape: &SyntaxShape,
    output: &mut Vec<(Span, FlatShape)>,
) {
    // `if else` has no cond and no then block. The parser gives each a garbage placeholder with
    // the same span, so skip a placeholder that repeats the entry just before it.
    if matches!(positional.expr, Expr::Garbage)
        && output.last() == Some(&(positional.span, FlatShape::Garbage))
    {
        return;
    }

    if matches!(shape, SyntaxShape::ExternalArgument)
        && matches!(positional.expr, Expr::String(..) | Expr::GlobPattern(..))
    {
        // Make known external arguments look more like external arguments
        output.push((positional.span, FlatShape::ExternalArg));
    } else {
        flatten_expression_into(working_set, positional, output)
    }
}

fn flatten_expression_into(
    working_set: &StateWorkingSet,
    expr: &Expression,
    output: &mut Vec<(Span, FlatShape)>,
) {
    // Reading an expression takes more stack than parsing some that nest (`not not ...`) does.
    stacker::maybe_grow(256 * 1024, 1024 * 1024, || {
        flatten_expression_into_inner(working_set, expr, output)
    })
}

fn flatten_expression_into_inner(
    working_set: &StateWorkingSet,
    expr: &Expression,
    output: &mut Vec<(Span, FlatShape)>,
) {
    match &expr.expr {
        Expr::AttributeBlock(ab) => {
            let start = output.len();
            for attr in &ab.attributes {
                flatten_expression_into(working_set, &attr.expr, output);
            }
            // The completion language's attributes name the extern's flags and providers.
            if let Expr::Call(call) = &ab.item.expr
                && let Some(decl) = extern_decl(call)
            {
                recolor_extern_attributes(decl, &mut output[start..]);
            }
            flatten_expression_into(working_set, &ab.item, output);
        }
        Expr::BinaryOp(lhs, op, rhs) => {
            flatten_expression_into(working_set, lhs, output);
            flatten_expression_into(working_set, op, output);
            flatten_expression_into(working_set, rhs, output);
        }
        Expr::UnaryNot(not) => {
            output.push((
                Span::new(expr.span.start, expr.span.start + 3),
                FlatShape::Operator,
            ));
            flatten_expression_into(working_set, not, output);
        }
        Expr::UnaryMinus(operand) => {
            output.push((
                Span::new(expr.span.start, expr.span.start + 1),
                FlatShape::Operator,
            ));
            flatten_expression_into(working_set, operand, output);
        }
        Expr::Collect(_, expr) => {
            flatten_expression_into(working_set, expr, output);
        }
        Expr::Closure(block_id) => {
            let outer_span = expr.span;

            let block = working_set.get_block(*block_id);
            let flattened = flatten_block_plain(working_set, block);

            if let Some(inner) = inner_extent(&flattened, outer_span) {
                if inner.start > outer_span.start {
                    output.push((Span::new(outer_span.start, inner.start), FlatShape::Closure));
                }
                output.extend(flattened);
                if inner.end < outer_span.end {
                    output.push((Span::new(inner.end, outer_span.end), FlatShape::Closure));
                }
            } else {
                // for empty closures
                output.extend(flattened);
                output.push((outer_span, FlatShape::Closure));
            }
        }
        Expr::Block(block_id) | Expr::RowCondition(block_id) | Expr::Subexpression(block_id) => {
            let outer_span = expr.span;

            let flattened = flatten_block_plain(working_set, working_set.get_block(*block_id));
            let inner = inner_extent(&flattened, outer_span);

            if let Some(inner) = inner
                && inner.start > outer_span.start
            {
                output.push((Span::new(outer_span.start, inner.start), FlatShape::Block));
            }
            output.extend(flattened);
            if let Some(inner) = inner
                && inner.end < outer_span.end
            {
                output.push((Span::new(inner.end, outer_span.end), FlatShape::Block));
            }
        }
        Expr::Call(call) => {
            let decl = working_set.get_decl(call.decl_id);

            if call.head.end != 0 {
                // Make sure we don't push synthetic calls
                output.push((call.head, FlatShape::InternalCall(call.decl_id)));
            }

            // Follow positional arguments from the signature.
            let signature = decl.signature();
            let mut positional_args = signature
                .required_positional
                .iter()
                .chain(&signature.optional_positional);

            let arg_start = output.len();
            let extern_decl = extern_decl(call);
            for arg in &call.arguments {
                match arg {
                    Argument::Positional(positional) => {
                        let positional_arg = positional_args.next();
                        // An extern's name written in the completion language is a route.
                        if let Some(decl) = extern_decl
                            && let Expr::String(_) = positional.expr
                            && is_route_of(decl, positional.span)
                        {
                            output.extend(flatten_route(decl, positional.span));
                            continue;
                        }
                        // An alias can wrap a different call than the expression after
                        // `=` suggests, e.g. a command named `E=ENV`.
                        if let Expr::Keyword(kw) = &positional.expr
                            && let Some(Expr::Int(id)) =
                                call.get_parser_info(ALIAS_DECL_ID).map(|info| &info.expr)
                            && let Some(alias) =
                                working_set.get_decl(DeclId::new(*id as usize)).as_alias()
                        {
                            output.push((kw.span, FlatShape::Keyword));
                            flatten_expression_into(working_set, &alias.wrapped_call, output);
                            continue;
                        }

                        let shape = positional_arg
                            .or(signature.rest_positional.as_ref())
                            .map(|arg| &arg.shape)
                            .unwrap_or(&SyntaxShape::Any);

                        flatten_positional_arg_into(working_set, positional, shape, output)
                    }
                    Argument::Unknown(positional) => {
                        let shape = signature
                            .rest_positional
                            .as_ref()
                            .map(|arg| &arg.shape)
                            .unwrap_or(&SyntaxShape::Any);

                        flatten_positional_arg_into(working_set, positional, shape, output)
                    }
                    Argument::Named(named) => {
                        if !named.0.span.is_empty() {
                            // Ignore flags with no text: synthetic ones, and a flag an alias
                            // ends with, whose value was filled in where the alias is used
                            output.push((named.0.span, FlatShape::Flag));
                        }
                        if let Some(expr) = &named.2 {
                            flatten_expression_into(working_set, expr, output);
                        }
                    }
                    Argument::Spread(expr) => {
                        output.extend(spread_operator(expr.span.start));
                        flatten_expression_into(working_set, expr, output);
                    }
                }
            }
            // sort these since flags and positional args can be intermixed, by where each token
            // was written: an external alias head in a subexpression sorts at the alias name
            output[arg_start..].sort_by(|a, b| {
                let source_span = |(span, shape): &(Span, FlatShape)| shape.source_span(*span);
                source_span(a).cmp(&source_span(b)).then_with(|| a.cmp(b))
            });
        }
        Expr::ExternalCall(head, args) => {
            if let Expr::String(..) | Expr::GlobPattern(..) = &head.expr {
                // If this external call is through an alias, then head.span contains the
                // name of the alias (needed to highlight the right thing), but we also need
                // the name of the aliased command (to decide *how* to highlight the call).
                // The parser actually created this head by cloning from the alias's definition
                // and then just overwriting the `span` field - but `span_id` still points to
                // the original span, so we can recover it from there.
                let span = working_set.get_span(head.span_id);
                output.push((span, FlatShape::External(Box::new(head.span))));
            } else {
                flatten_expression_into(working_set, head, output);
            }

            for arg in args.as_ref() {
                match arg {
                    ExternalArgument::Regular(expr) => {
                        if let Expr::String(..) | Expr::GlobPattern(..) = &expr.expr {
                            output.push((expr.span, FlatShape::ExternalArg));
                        } else {
                            flatten_expression_into(working_set, expr, output);
                        }
                    }
                    ExternalArgument::Spread(expr) => {
                        output.extend(spread_operator(expr.span.start));
                        flatten_expression_into(working_set, expr, output);
                    }
                }
            }
        }
        Expr::Garbage => output.push((expr.span, FlatShape::Garbage)),
        Expr::Nothing => output.push((expr.span, FlatShape::Nothing)),
        Expr::DateTime(_) => output.push((expr.span, FlatShape::DateTime)),
        Expr::Binary(_) => output.push((expr.span, FlatShape::Binary)),
        Expr::Int(_) => output.push((expr.span, FlatShape::Int)),
        Expr::Float(_) => output.push((expr.span, FlatShape::Float)),
        Expr::MatchBlock(arms) => {
            let outer_span = expr.span;
            let mut last_end = outer_span.start;

            let mut push_segment = |flattened: Vec<(Span, FlatShape)>| {
                if let Some(inner) = inner_extent(&flattened, outer_span) {
                    if inner.start > last_end {
                        output.push((Span::new(last_end, inner.start), FlatShape::Block));
                    }
                    if inner.end > last_end {
                        last_end = inner.end;
                    }
                }
                output.extend(flattened);
            };

            for arm in arms {
                let mut flattened_pattern = Vec::new();
                flatten_pattern_into(&arm.pattern, &mut flattened_pattern);
                push_segment(flattened_pattern);

                if let Some(guard) = &arm.guard {
                    // The guard's `if` is a keyword, like `else` and `catch`.
                    if arm.pattern.span.end < guard.span.start {
                        let between = Span::new(arm.pattern.span.end, guard.span.start);
                        let contents = working_set.get_span_contents(between);
                        let (tokens, _) = crate::lex(contents, between.start, b"\n\r,|", &[], true);
                        if let Some(token) = tokens
                            .iter()
                            .find(|token| working_set.get_span_contents(token.span) == b"if")
                        {
                            push_segment(vec![(token.span, FlatShape::Keyword)]);
                        }
                    }
                    push_segment(flatten_expression(working_set, guard));
                }

                push_segment(flatten_expression(working_set, &arm.body));
            }

            // The parser leaves a half-typed last arm (`1 =>` before its body) out of `arms`.
            let bytes = working_set.get_span_contents(outer_span);
            let close = outer_span.end - usize::from(bytes.ends_with(b"}"));
            let start = arms
                .last()
                .map_or(outer_span.start + 1, |arm| arm.body.span.end);
            let rest = Span::new(start.min(close), close);
            let rest_bytes = working_set.get_span_contents(rest);
            let (dropped, _) = crate::lex(rest_bytes, rest.start, b"\n\r,|", &[], true);
            if let (Some(first), Some(last)) = (dropped.first(), dropped.last()) {
                let span = Span::new(first.span.start, last.span.end);
                push_segment(vec![(span, FlatShape::Garbage)]);
            }

            if last_end < outer_span.end {
                output.push((Span::new(last_end, outer_span.end), FlatShape::Block));
            }
        }
        Expr::ValueWithUnit(value) => {
            // The parser stores durations and filesizes as integer nanoseconds and bytes.
            // Use the number's spelling to highlight decimals and scientific notation.
            let number = working_set.get_span_contents(value.expr.span);
            if memchr::memchr3(b'.', b'e', b'E', number).is_some() {
                output.push((value.expr.span, FlatShape::Float));
            } else {
                flatten_expression_into(working_set, &value.expr, output);
            }
            output.push((value.unit.span, FlatShape::String));
        }
        Expr::CellPath(cell_path) => {
            output.extend(cell_path.members.iter().map(|member| match *member {
                PathMember::String { span, .. } => (span, FlatShape::String),
                PathMember::Int { span, .. } => (span, FlatShape::Int),
            }));
        }
        Expr::FullCellPath(cell_path) => {
            flatten_expression_into(working_set, &cell_path.head, output);
            output.extend(cell_path.tail.iter().map(|member| match *member {
                PathMember::String { span, .. } => (span, FlatShape::String),
                PathMember::Int { span, .. } => (span, FlatShape::Int),
            }));
        }
        Expr::ImportPattern(import_pattern) => {
            output.push((import_pattern.head.span, FlatShape::String));

            for member in &import_pattern.members {
                match member {
                    ImportPatternMember::Glob { span } => output.push((*span, FlatShape::String)),
                    ImportPatternMember::Name { span, .. } => {
                        output.push((*span, FlatShape::String))
                    }
                    ImportPatternMember::List { names } => {
                        output.extend(names.iter().map(|&(_, span)| (span, FlatShape::String)))
                    }
                }
            }
        }
        Expr::Overlay(_) => output.push((expr.span, FlatShape::String)),
        Expr::Range(range) => {
            if let Some(f) = &range.from {
                flatten_expression_into(working_set, f, output);
            }
            if let Some(s) = &range.next {
                output.push((range.operator.next_op_span, FlatShape::Operator));
                flatten_expression_into(working_set, s, output);
            }
            output.push((range.operator.span, FlatShape::Operator));
            if let Some(t) = &range.to {
                flatten_expression_into(working_set, t, output);
            }
        }
        Expr::Bool(_) => output.push((expr.span, FlatShape::Bool)),
        Expr::Filepath(_, _) => output.push((expr.span, FlatShape::Filepath)),
        Expr::Directory(_, _) => output.push((expr.span, FlatShape::Directory)),
        Expr::GlobPattern(_, _) => output.push((expr.span, FlatShape::GlobPattern)),
        Expr::List(list) => {
            let outer_span = expr.span;
            let mut last_end = outer_span.start;

            for item in list {
                match item {
                    ListItem::Item(expr) => {
                        let flattened = flatten_expression(working_set, expr);

                        if let Some(first) = flattened.first()
                            && first.0.start > last_end
                        {
                            output.push((Span::new(last_end, first.0.start), FlatShape::List));
                        }

                        if let Some(last) = flattened.last() {
                            last_end = last.0.end;
                        }

                        output.extend(flattened);
                    }
                    ListItem::Spread(op_span, expr) => {
                        if op_span.start > last_end {
                            output.push((Span::new(last_end, op_span.start), FlatShape::List));
                        }
                        output.push((*op_span, FlatShape::Operator));
                        last_end = op_span.end;

                        let flattened_inner = flatten_expression(working_set, expr);
                        if let Some(first) = flattened_inner.first()
                            && first.0.start > last_end
                        {
                            output.push((Span::new(last_end, first.0.start), FlatShape::List));
                        }
                        if let Some(last) = flattened_inner.last() {
                            last_end = last.0.end;
                        }
                        output.extend(flattened_inner);
                    }
                }
            }

            if last_end < outer_span.end {
                output.push((Span::new(last_end, outer_span.end), FlatShape::List));
            }
        }
        Expr::StringInterpolation(exprs) | Expr::GlobInterpolation(exprs, _) => {
            // The glob flag is `no_expand`, which is false for `$"..."` too, so find the quotes
            // the same way for both.
            let shape = match expr.expr {
                Expr::GlobInterpolation(..) => FlatShape::GlobInterpolation,
                _ => FlatShape::StringInterpolation,
            };
            // An empty subexpression such as `()` produces no shapes of its own, so give it a
            // block shape to keep the interpolation's shapes contiguous.
            let mut flattened = vec![];
            for inner in exprs {
                let start = flattened.len();
                flatten_expression_into(working_set, inner, &mut flattened);
                if flattened.len() == start && !inner.span.is_empty() {
                    flattened.push((inner.span, FlatShape::Block));
                }
            }

            if let Some(first) = flattened.first() {
                if first.0.start != expr.span.start {
                    // If we aren't a bare word interpolation, also highlight the outer quotes
                    output.push((
                        Span::new(expr.span.start, expr.span.start + 2),
                        shape.clone(),
                    ));
                    if flattened
                        .last()
                        .is_some_and(|last| last.0.end < expr.span.end)
                    {
                        flattened.push((Span::new(expr.span.end - 1, expr.span.end), shape));
                    }
                }
            } else {
                // An empty interpolation like `$""` has no inner expressions to flatten, so
                // highlight the whole token instead of leaving it without any shape.
                output.push((expr.span, shape));
            }
            output.extend(flattened);
        }
        Expr::Record(list) => {
            let outer_span = expr.span;
            let mut last_end = outer_span.start;

            for l in list {
                match l {
                    RecordItem::Pair(key, val) => {
                        let flattened_lhs = flatten_expression(working_set, key);
                        let flattened_rhs = flatten_expression(working_set, val);

                        if let Some(first) = flattened_lhs.first()
                            && first.0.start > last_end
                        {
                            output.push((Span::new(last_end, first.0.start), FlatShape::Record));
                        }
                        if let Some(last) = flattened_lhs.last() {
                            last_end = last.0.end;
                        }
                        output.extend(flattened_lhs);

                        if let Some(first) = flattened_rhs.first()
                            && first.0.start > last_end
                        {
                            output.push((Span::new(last_end, first.0.start), FlatShape::Record));
                        }
                        if let Some(last) = flattened_rhs.last() {
                            last_end = last.0.end;
                        }

                        output.extend(flattened_rhs);
                    }
                    RecordItem::Spread(op_span, record) => {
                        if op_span.start > last_end {
                            output.push((Span::new(last_end, op_span.start), FlatShape::Record));
                        }
                        output.push((*op_span, FlatShape::Operator));
                        last_end = op_span.end;

                        let flattened = flatten_expression(working_set, record);
                        if let Some(first) = flattened.first()
                            && first.0.start > last_end
                        {
                            output.push((Span::new(last_end, first.0.start), FlatShape::Record));
                        }
                        if let Some(last) = flattened.last() {
                            last_end = last.0.end;
                        }
                        output.extend(flattened);
                    }
                }
            }
            if last_end < outer_span.end {
                output.push((Span::new(last_end, outer_span.end), FlatShape::Record));
            }
        }
        Expr::Keyword(kw) => {
            if working_set.get_span_contents(kw.span) != kw.keyword.as_ref() {
                // A word that isn't the keyword (`try {} 1 {}`): the parser only guessed this
                // clause, so the word and its argument are garbage.
                output.push((kw.span, FlatShape::Garbage));
                if kw.expr.span != kw.span {
                    output.push((kw.expr.span, FlatShape::Garbage));
                }
            } else {
                // A keyword with no argument (`if 1 {} else`) gets a placeholder garbage
                // expression that reuses the keyword's span. Flatten that span once, as garbage,
                // so the highlighter still marks the incomplete call.
                if !(matches!(kw.expr.expr, Expr::Garbage) && kw.expr.span == kw.span) {
                    output.push((kw.span, FlatShape::Keyword));
                }
                flatten_expression_into(working_set, &kw.expr, output);
            }
        }
        Expr::Operator(_) => output.push((expr.span, FlatShape::Operator)),
        Expr::Signature(_) => output.push((expr.span, FlatShape::Signature)),
        Expr::ExternSignature(decl) => {
            output.extend(flatten_extern_body(decl, expr.span));
        }
        Expr::TypeAlias(id) => {
            let shape = &working_set.get_type_alias(*id).shape;
            if shape.has_completion_syntax() {
                output.extend(flatten_type_definition(shape, expr.span));
            } else if !expr.span.is_empty() {
                output.push((expr.span, FlatShape::String));
            }
        }
        Expr::String(_) => output.push((expr.span, FlatShape::String)),
        Expr::RawString(_) => output.push((expr.span, FlatShape::RawString)),
        Expr::Table(table) => {
            let outer_span = expr.span;
            let mut last_end = outer_span.start;

            for col in table.columns.as_ref() {
                let flattened = flatten_expression(working_set, col);
                if let Some(first) = flattened.first()
                    && first.0.start > last_end
                {
                    output.push((Span::new(last_end, first.0.start), FlatShape::Table));
                }

                if let Some(last) = flattened.last() {
                    last_end = last.0.end;
                }

                output.extend(flattened);
            }
            for row in table.rows.as_ref() {
                for expr in row.as_ref() {
                    let flattened = flatten_expression(working_set, expr);
                    if let Some(first) = flattened.first()
                        && first.0.start > last_end
                    {
                        output.push((Span::new(last_end, first.0.start), FlatShape::Table));
                    }

                    if let Some(last) = flattened.last() {
                        last_end = last.0.end;
                    }

                    output.extend(flattened);
                }
            }

            if last_end < outer_span.end {
                output.push((Span::new(last_end, outer_span.end), FlatShape::Table));
            }
        }
        Expr::Var(var_id) => output.push((expr.span, FlatShape::Variable(*var_id))),
        Expr::VarDecl(var_id) => output.push((expr.span, FlatShape::VarDecl(*var_id))),
        Expr::Pattern(pattern) => flatten_pattern_into(pattern, output),
        // The variables already exist, so they are uses here.
        Expr::AssignmentPattern(pattern) => {
            let start = output.len();
            flatten_pattern_into(pattern, output);
            for (_, shape) in &mut output[start..] {
                if let FlatShape::VarDecl(var_id) = *shape {
                    *shape = FlatShape::Variable(var_id);
                }
            }
        }
    }
}

/// The completion language's parts of the extern `call` declares, if it declares one.
fn extern_decl(call: &Call) -> Option<&ExternDecl> {
    call.positional_iter()
        .find_map(|positional| match &positional.expr {
            Expr::ExternSignature(decl) => Some(decl.as_ref()),
            _ => None,
        })
}

fn flatten_pattern_into(match_pattern: &MatchPattern, output: &mut Vec<(Span, FlatShape)>) {
    match &match_pattern.pattern {
        Pattern::Garbage => output.push((match_pattern.span, FlatShape::Garbage)),
        Pattern::IgnoreValue => output.push((match_pattern.span, FlatShape::Nothing)),
        Pattern::IgnoreRest => output.push((match_pattern.span, FlatShape::Nothing)),
        Pattern::List(items) => {
            if let Some(first) = items.first() {
                if let Some(last) = items.last() {
                    output.push((
                        Span::new(match_pattern.span.start, first.span.start),
                        FlatShape::MatchPattern,
                    ));
                    for item in items {
                        flatten_pattern_into(item, output);
                    }
                    output.push((
                        Span::new(last.span.end, match_pattern.span.end),
                        FlatShape::MatchPattern,
                    ))
                }
            } else {
                output.push((match_pattern.span, FlatShape::MatchPattern));
            }
        }
        Pattern::Record(items) => {
            if let Some(first) = items.first() {
                if let Some(last) = items.last() {
                    output.push((
                        Span::new(match_pattern.span.start, first.1.span.start),
                        FlatShape::MatchPattern,
                    ));
                    for (_, pattern) in items {
                        flatten_pattern_into(pattern, output);
                    }
                    output.push((
                        Span::new(last.1.span.end, match_pattern.span.end),
                        FlatShape::MatchPattern,
                    ))
                }
            } else {
                output.push((match_pattern.span, FlatShape::MatchPattern));
            }
        }
        Pattern::Value(_) | Pattern::Range(_) => {
            output.push((match_pattern.span, FlatShape::MatchPattern))
        }
        Pattern::Variable(var_id) => output.push((match_pattern.span, FlatShape::VarDecl(*var_id))),
        Pattern::Rest(var_id) => output.push((match_pattern.span, FlatShape::VarDecl(*var_id))),
        Pattern::Optional { pattern, .. } => {
            flatten_pattern_into(pattern, output);
            // The `?`, or the `= default`
            output.push((
                Span::new(pattern.span.end, match_pattern.span.end),
                FlatShape::MatchPattern,
            ));
        }
        Pattern::Or(patterns) => {
            for pattern in patterns {
                flatten_pattern_into(pattern, output);
            }
        }
    }
}

/// Flatten `block`, with the arguments of calls to declared `extern` commands cut into the pieces
/// [`flatten_block_with_externs`] finds, as the editor colors them.
pub fn flatten_block(working_set: &StateWorkingSet, block: &Block) -> Vec<(Span, FlatShape)> {
    flatten_block_with_externs(working_set, block).shapes
}

/// Flatten `block` by its expressions alone: a nested block, which the block it is in refines as
/// a whole.
fn flatten_block_plain(working_set: &StateWorkingSet, block: &Block) -> Vec<(Span, FlatShape)> {
    let mut output = Vec::new();
    flatten_block_into(working_set, block, &mut output);
    output
}

pub fn flatten_pipeline(
    working_set: &StateWorkingSet,
    pipeline: &Pipeline,
) -> Vec<(Span, FlatShape)> {
    let mut output = Vec::new();
    flatten_pipeline_into(working_set, pipeline, &mut output);
    output
}

pub fn flatten_pipeline_element(
    working_set: &StateWorkingSet,
    pipeline_element: &PipelineElement,
) -> Vec<(Span, FlatShape)> {
    let mut output = Vec::new();
    flatten_pipeline_element_into(working_set, pipeline_element, &mut output);
    output
}

pub fn flatten_expression(
    working_set: &StateWorkingSet,
    expr: &Expression,
) -> Vec<(Span, FlatShape)> {
    let mut output = Vec::new();
    flatten_expression_into(working_set, expr, &mut output);
    output
}

/// The result of flattening a block with declared-extern call highlighting applied.
#[derive(Debug, Default)]
pub struct FlattenedBlock {
    /// Flattened spans and shapes in source order, with declared extern call arguments cut into
    /// their flag, subcommand, operator, keyword, and typed value pieces.
    pub shapes: Vec<(Span, FlatShape)>,
    /// Pieces emitted specifically by completion-language highlighting of declared extern call
    /// arguments (in source order), for consumers such as the LSP that layer semantic tokens on
    /// top of a base grammar.
    pub extern_shapes: Vec<(Span, FlatShape)>,
    /// Paired bracket byte offsets (as working-set byte offsets) inside declared extern call
    /// arguments (e.g., `#{…}` or `'(' … ')'`).
    pub brackets: Vec<(usize, usize)>,
}

/// Flatten `block` and refine arguments of calls to declared `extern` commands (including shipped
/// wrappers) using `nu-completion`'s syntax-only highlighter.
///
/// No provider runs, and a call that takes too long to read at each key press is left plain.
pub fn flatten_block_with_externs(working_set: &StateWorkingSet, block: &Block) -> FlattenedBlock {
    let raw_shapes = flatten_block_plain(working_set, block);
    let declared = highlight_declared_calls(working_set, block);
    if declared.spans.is_empty() && declared.brackets.is_empty() {
        return FlattenedBlock {
            shapes: raw_shapes,
            extern_shapes: Vec::new(),
            brackets: Vec::new(),
        };
    }

    let (shapes, extern_shapes) = merge_declared_shapes(raw_shapes, &declared);
    FlattenedBlock {
        shapes,
        extern_shapes,
        brackets: declared.brackets,
    }
}

/// Collect syntax-only completion-language highlights for every declared extern call in `block`.
fn highlight_declared_calls(working_set: &StateWorkingSet, block: &Block) -> Highlights {
    let catalog = WorkingSetCatalog(working_set);
    let of_call = |expression: &Expression| -> Vec<Highlights> {
        let atoms = match &expression.expr {
            Expr::ExternalCall(head, args) => cursor::external_words(working_set, head, args, 0),
            Expr::Call(call) if working_set.get_decl(call.decl_id).is_known_external() => {
                cursor::native_words(working_set, call, 0)
            }
            _ => return Vec::new(),
        };
        let Some(head) = atoms.first().and_then(|head| head.text) else {
            return Vec::new();
        };
        if !catalog.has_family(head) {
            return Vec::new();
        }
        nu_completion::highlight(&catalog, &atoms)
            .into_iter()
            .collect()
    };
    let mut found = Vec::new();
    block.flat_map(working_set, &of_call, &mut found);
    let mut all = Highlights::default();
    for highlights in found {
        all.spans.extend(highlights.spans);
        all.brackets.extend(highlights.brackets);
    }
    all.spans.sort_by_key(|h| h.span.start);
    let mut non_overlapping = Vec::with_capacity(all.spans.len());
    for piece in all.spans {
        if non_overlapping
            .last()
            .is_none_or(|prev: &nu_completion::Highlight| prev.span.end <= piece.span.start)
        {
            non_overlapping.push(piece);
        }
    }
    all.spans = non_overlapping;
    all.brackets.sort_unstable();
    all.brackets.dedup();
    all
}

/// Whether `shape` is a plain word token whose text may be cut finer by declared-extern
/// highlighting (keeping quotes and non-plain Nu expressions untouched).
fn is_plain_arg_shape(shape: &FlatShape) -> bool {
    matches!(
        shape,
        FlatShape::ExternalArg
            | FlatShape::String
            | FlatShape::RawString
            | FlatShape::Filepath
            | FlatShape::Directory
            | FlatShape::GlobPattern
            | FlatShape::Flag
            | FlatShape::Int
            | FlatShape::Float
            | FlatShape::Bool
    )
}

/// Map a declared-call piece's [`Role`] to its [`FlatShape`].
fn flat_shape_of_role(role: Role, span: Span) -> FlatShape {
    match role {
        Role::Command => FlatShape::External(Box::new(span)),
        // Nothing here says whether it is there.
        Role::CommandElsewhere => FlatShape::ExternalResolved,
        Role::Subcommand => FlatShape::Subcommand,
        Role::Flag => FlatShape::Flag,
        Role::Keyword => FlatShape::Keyword,
        Role::Operator => FlatShape::Operator,
        Role::Value(HighlightValue::String) => FlatShape::String,
        Role::Value(HighlightValue::Int) => FlatShape::Int,
        Role::Value(HighlightValue::Bool) => FlatShape::Bool,
        Role::Value(HighlightValue::Path) => FlatShape::Filepath,
        Role::Value(HighlightValue::Directory) => FlatShape::Directory,
    }
}

type SpannedShapes = Vec<(Span, FlatShape)>;

/// Cut plain argument spans in `shapes` by the refined pieces in `declared`, returning both the
/// merged shape stream and the subset of refined declared-call pieces.
fn merge_declared_shapes(
    shapes: SpannedShapes,
    declared: &Highlights,
) -> (SpannedShapes, SpannedShapes) {
    let mut out = Vec::with_capacity(shapes.len() + declared.spans.len() * 2);
    let mut extern_shapes = Vec::with_capacity(declared.spans.len());
    let mut pieces = declared.spans.iter().peekable();

    for (span, shape) in shapes {
        if !is_plain_arg_shape(&shape) {
            out.push((span, shape));
            continue;
        }
        while pieces
            .next_if(|piece| piece.span.end <= span.start)
            .is_some()
        {}
        let mut at = span.start;
        while let Some(piece) = pieces.next_if(|piece| piece.span.start < span.end) {
            if piece.span.start < at || piece.span.end > span.end {
                continue;
            }
            if piece.span.start > at {
                out.push((Span::new(at, piece.span.start), shape.clone()));
            }
            let piece_span = Span::new(piece.span.start, piece.span.end);
            let piece_shape = flat_shape_of_role(piece.role, piece_span);
            out.push((piece_span, piece_shape.clone()));
            extern_shapes.push((piece_span, piece_shape));
            at = piece.span.end;
        }
        if at < span.end {
            out.push((Span::new(at, span.end), shape));
        }
    }
    (out, extern_shapes)
}

// ---------------------------------------------------------------------------------------------
// Completion-language declaration flattening (`extern` names, bodies, attributes, `type`s).
// ---------------------------------------------------------------------------------------------

/// Flatten an `extern`'s body at `span` directly from its parsed [`ExternDecl`] spans.
fn flatten_extern_body(decl: &ExternDecl, span: Span) -> Vec<(Span, FlatShape)> {
    let mut parts = CompletionParts::new();
    if let Some(reading) = decl.readings.first() {
        for element in &reading.elements {
            parts.element(element);
        }
    }
    parts.covering(span, FlatShape::Signature)
}

/// Flatten the right-hand side of a completion-language `type` alias at `span`.
fn flatten_type_definition(shape: &SyntaxShape, span: Span) -> Vec<(Span, FlatShape)> {
    let mut parts = CompletionParts::new();
    parts.shape(shape);
    parts.covering(span, FlatShape::Signature)
}

/// Flatten an `extern`'s declared route string at `span` (words, flags, holes, `--`).
fn flatten_route(decl: &ExternDecl, span: Span) -> Vec<(Span, FlatShape)> {
    let mut parts = CompletionParts::new();
    for part in &decl.route {
        match part {
            RoutePart::Word(_) => {}
            RoutePart::Flag { flag, value } => {
                parts.push(flag.span, FlatShape::Flag);
                if let Some(value) = value {
                    parts.push(value.span, FlatShape::String);
                }
            }
        }
    }
    parts.covering(span, FlatShape::String)
}

/// Whether the string at `span` is the name `decl`'s route was read from.
fn is_route_of(decl: &ExternDecl, span: Span) -> bool {
    decl.route.first().is_some_and(|part| {
        let start = match part {
            RoutePart::Word(word) => word.span.start,
            RoutePart::Flag { flag, .. } => flag.span.start,
        };
        span.start <= start && start < span.end
    })
}

/// The `...` written before a spread argument whose value starts at `start`.
fn spread_operator(start: usize) -> Option<(Span, FlatShape)> {
    let op = start.checked_sub(3)?;
    Some((Span::new(op, start), FlatShape::Operator))
}

/// Recolor the flattened arguments of an extern's attributes: the flags `@at-most-one`,
/// `@requires` and `@global [...]` name are flags, and the provider `@expand`
/// names is a call.
fn recolor_extern_attributes(decl: &ExternDecl, flattened: &mut [(Span, FlatShape)]) {
    let reading = decl.readings.first();
    let names_flag = |span: Span| {
        reading.is_some_and(|reading| {
            reading
                .rules
                .iter()
                .any(|rule| rule.span.contains_span(span))
        }) || reading.is_some_and(|reading| {
            matches!(
                &reading.global,
                GlobalFlags::Flags(flags) if flags.iter().any(|flag| flag.span == span)
            )
        })
    };
    for (span, shape) in flattened {
        match shape {
            FlatShape::String if names_flag(*span) => *shape = FlatShape::Flag,
            FlatShape::String if decl.expand.as_ref().is_some_and(|e| e.span == *span) => {
                if let Some(expand) = &decl.expand {
                    *shape = FlatShape::InternalCall(expand.item);
                }
            }
            _ => {}
        }
    }
}

/// Spans collected from completion-language AST nodes before filling gaps with a background shape.
struct CompletionParts {
    found: Vec<(Span, FlatShape)>,
}

impl CompletionParts {
    fn new() -> Self {
        Self { found: Vec::new() }
    }

    fn push(&mut self, span: Span, shape: FlatShape) {
        if span.start < span.end {
            self.found.push((span, shape));
        }
    }

    /// Sort collected spans and fill gaps inside `span` with `fill`.
    fn covering(mut self, span: Span, fill: FlatShape) -> Vec<(Span, FlatShape)> {
        self.found.sort_by_key(|(span, _)| (span.start, span.end));
        let mut out = Vec::with_capacity(self.found.len() * 2 + 1);
        let mut at = span.start;
        for (part, shape) in self.found {
            if part.start < at || part.end > span.end {
                continue;
            }
            if part.start > at {
                out.push((Span::new(at, part.start), fill.clone()));
            }
            out.push((part, shape));
            at = part.end;
        }
        if at < span.end {
            out.push((Span::new(at, span.end), fill));
        }
        out
    }

    fn sequence(&mut self, sequence: &Sequence) {
        for &pipe in &sequence.pipes {
            self.push(pipe, FlatShape::Pipe);
        }
        for branch in &sequence.branches {
            for element in &branch.elements {
                self.element(element);
            }
        }
    }

    fn element(&mut self, element: &Element) {
        match &element.kind {
            ElementKind::Literal(_) => self.push(element.span, FlatShape::String),
            ElementKind::Hole(hole) => self.hole(hole),
            ElementKind::Flag(flag) => self.flag(flag),
            ElementKind::Group(group) => {
                self.sequence(&group.body);
                if let Some(repeat) = group.repeat_span {
                    self.push(repeat, FlatShape::Operator);
                }
            }
            ElementKind::Spread(spread) => {
                if spread.span.end >= spread.span.start + 3 {
                    self.push(
                        Span::new(spread.span.start, spread.span.start + 3),
                        FlatShape::Operator,
                    );
                    if spread.span.end > spread.span.start + 3 {
                        self.push(
                            Span::new(spread.span.start + 3, spread.span.end),
                            FlatShape::Keyword,
                        );
                    }
                }
            }
            ElementKind::Terminator => self.push(element.span, FlatShape::Flag),
        }
    }

    fn hole(&mut self, hole: &Hole) {
        self.shape(&hole.shape);
    }

    fn flag(&mut self, flag: &FlagSpec) {
        if flag.quoted && flag.span.end >= flag.span.start + 2 {
            let (open, close) = (flag.span.start, flag.span.end - 1);
            self.push(Span::new(open, open + 1), FlatShape::Flag);
            self.push(Span::new(close, close + 1), FlatShape::Flag);
        }
        for part in &flag.spelling {
            match part {
                SpellingPart::Text(text) => self.push(text.span, FlatShape::Flag),
                SpellingPart::Hole(hole) => self.hole(hole),
            }
        }
        for marker in [
            flag.negation.as_ref().map(|n| n.span),
            flag.optional.map(|o| o.span),
            flag.repeatable,
        ]
        .into_iter()
        .flatten()
        {
            self.push(marker, FlatShape::Operator);
        }
        if let Some(short) = &flag.short {
            let dash = short.span.start.saturating_sub(1);
            self.push(Span::new(dash, short.span.end), FlatShape::Flag);
        }
        if let nu_protocol::FlagValue::Words(holes) = &flag.value {
            holes.iter().for_each(|h| self.hole(h));
        }
        if let Some(s) = flag.direct_shape() {
            self.shape(s);
        }
    }

    fn shape(&mut self, shape: &SyntaxShape) {
        match shape {
            SyntaxShape::Sequence(sequence) => self.sequence(sequence),
            SyntaxShape::WithCompletion(inner, completion) => {
                self.shape(inner);
                self.source(completion);
            }
            other => other.visit_children(|child| self.shape(child)),
        }
    }

    fn source(&mut self, completion: &AttachedCompletion) {
        let span = completion.span;
        if span.is_empty() {
            return;
        }
        let at = Span::new(span.start, span.start + 1);
        self.push(at, FlatShape::Operator);
        let rest = Span::new(at.end, span.end);
        match &completion.item {
            Completion::Table(table) => {
                let shape = match &table.table {
                    TableRef::Provider(decl_id) => FlatShape::InternalCall(*decl_id),
                    TableRef::Const(_) => {
                        table.var_id.map_or(FlatShape::String, FlatShape::Variable)
                    }
                    TableRef::Builtin(_) => FlatShape::Keyword,
                };
                self.push(table.table_span, shape);
                if let Some(column) = &table.column {
                    self.push(column.span, FlatShape::String);
                }
                for fixed in &table.fixed {
                    self.push(fixed.column.span, FlatShape::String);
                    self.push(fixed.value.span, FlatShape::String);
                }
            }
            Completion::Command(decl_id) => self.push(rest, FlatShape::InternalCall(*decl_id)),
            Completion::Builtin(_) => self.push(rest, FlatShape::Keyword),
            Completion::List(_) | Completion::Delegation(_) => {
                if !completion.tokens.is_empty() {
                    for &(tok_span, kind) in &completion.tokens {
                        let shape = match kind {
                            SourceToken::Keyword => FlatShape::Keyword,
                            SourceToken::Flag => FlatShape::Flag,
                            SourceToken::String => FlatShape::String,
                            SourceToken::List => FlatShape::List,
                            SourceToken::Variable(var_id) => FlatShape::Variable(var_id),
                        };
                        self.push(tok_span, shape);
                    }
                } else if matches!(completion.item, Completion::Delegation(_)) {
                    self.push(rest, FlatShape::Keyword);
                }
            }
        }
    }
}
