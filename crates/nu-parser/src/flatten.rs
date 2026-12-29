use crate::parse_alias::ALIAS_DECL_ID;
use nu_protocol::{
    DeclId, GetSpan, Span, SyntaxShape, VarId,
    ast::{
        Argument, Block, Expr, Expression, ExternalArgument, ImportPatternMember, ListItem,
        MatchPattern, PathMember, Pattern, Pipeline, PipelineElement, PipelineRedirection,
        RecordItem, RedirectionTarget,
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
    Semicolon,
    Signature,
    String,
    StringInterpolation,
    Table,
    Variable(VarId),
    VarDecl(VarId),
}

impl FlatShape {
    pub fn as_str(&self) -> &str {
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
            FlatShape::Semicolon => "shape_semicolon",
            FlatShape::Signature => "shape_signature",
            FlatShape::String => "shape_string",
            FlatShape::StringInterpolation => "shape_string_interpolation",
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

fn pipeline_span(pipeline: &Pipeline, block_span: Option<Span>) -> Option<Span> {
    let in_block = |span: Span| block_span.is_none_or(|outer| outer.contains_span(span));
    pipeline
        .elements
        .iter()
        .flat_map(|el| {
            let redir_spans = el.redirection.as_ref().into_iter().flat_map(|r| match r {
                PipelineRedirection::Single { target, .. } => [
                    Some(target.span()),
                    target.expr().map(|e| e.span),
                    None,
                    None,
                ],
                PipelineRedirection::Separate { out, err } => [
                    Some(out.span()),
                    out.expr().map(|e| e.span),
                    Some(err.span()),
                    err.expr().map(|e| e.span),
                ],
            });
            [Some(el.expr.span), el.pipe]
                .into_iter()
                .chain(redir_spans)
                .flatten()
        })
        .filter(|&span| in_block(span))
        .reduce(Span::merge)
}

fn flatten_block_into(
    working_set: &StateWorkingSet,
    block: &Block,
    output: &mut Vec<(Span, FlatShape)>,
) {
    if block.semicolons.is_empty() {
        for pipeline in &block.pipelines {
            flatten_pipeline_into(working_set, pipeline, output);
        }
        return;
    }

    let mut semicolons = block.semicolons.iter().copied().peekable();
    let mut emit_semicolons_before = |pos: usize, output: &mut Vec<(Span, FlatShape)>| {
        while let Some(&semi) = semicolons.peek() {
            if semi.end <= pos {
                output.push((semi, FlatShape::Semicolon));
                semicolons.next();
            } else {
                break;
            }
        }
    };

    let mut flat_pipeline = Vec::new();
    for pipeline in &block.pipelines {
        let p_span = pipeline_span(pipeline, block.span);
        if let Some(span) = p_span {
            // Emit semicolons preceding this pipeline before any of its tokens, even if
            // alias expansion placed an earlier span ahead of the pipeline's own tokens.
            emit_semicolons_before(span.start, output);
        }

        flat_pipeline.clear();
        flatten_pipeline_into(working_set, pipeline, &mut flat_pipeline);

        for (span, shape) in flat_pipeline.drain(..) {
            let src = shape.source_span(span);
            if p_span.is_none_or(|outer| outer.contains_span(src)) {
                // Also place semicolons that sit inside one pipeline, such as
                // `@attr; def f [] {}` or malformed `|; ls`.
                emit_semicolons_before(src.start, output);
            }
            output.push((span, shape));
        }
    }

    for semi in semicolons {
        output.push((semi, FlatShape::Semicolon));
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
    match &expr.expr {
        Expr::AttributeBlock(ab) => {
            for attr in &ab.attributes {
                flatten_expression_into(working_set, &attr.expr, output);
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
            let flattened = flatten_block(working_set, block);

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

            let flattened = flatten_block(working_set, working_set.get_block(*block_id));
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
            for arg in &call.arguments {
                match arg {
                    Argument::Positional(positional) => {
                        let positional_arg = positional_args.next();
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
                        output.push((
                            Span::new(expr.span.start - 3, expr.span.start),
                            FlatShape::Operator,
                        ));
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
                        output.push((
                            Span::new(expr.span.start - 3, expr.span.start),
                            FlatShape::Operator,
                        ));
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

pub fn flatten_block(working_set: &StateWorkingSet, block: &Block) -> Vec<(Span, FlatShape)> {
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
