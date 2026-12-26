use log::trace;
use nu_protocol::{
    ParseError, ParseWarning, Span, SyntaxShape, Type, ast::*, engine::StateWorkingSet,
};
use std::sync::Arc;

use crate::{
    Token,
    lite_parser::{
        ChainOperator, LiteCommand, LitePipeline, LiteRedirection, LiteRedirectionTarget,
        lite_parse,
    },
    parse_expressions::{is_env_variable_name, operator_from_bytes},
    parse_helpers::PERCENT_FORCED_BUILTIN_PARSER_INFO,
    parse_keywords::parse_def_predecl,
    parser::{
        parse_builtin_commands, parse_expression, parse_value, wrap_element_with_collect,
        wrap_expr_with_collect,
    },
    type_check,
};

fn parse_redirection_target(
    working_set: &mut StateWorkingSet,
    target: &LiteRedirectionTarget,
) -> RedirectionTarget {
    match target {
        LiteRedirectionTarget::File {
            connector,
            file,
            append,
        } => RedirectionTarget::File {
            expr: parse_value(working_set, *file, &SyntaxShape::Any, None),
            append: *append,
            span: *connector,
        },
        LiteRedirectionTarget::Pipe { connector } => RedirectionTarget::Pipe { span: *connector },
        LiteRedirectionTarget::Incomplete { connector } => {
            RedirectionTarget::Incomplete { span: *connector }
        }
    }
}

pub(crate) fn parse_redirection(
    working_set: &mut StateWorkingSet,
    target: &LiteRedirection,
) -> PipelineRedirection {
    match target {
        LiteRedirection::Single { source, target } => PipelineRedirection::Single {
            source: *source,
            target: parse_redirection_target(working_set, target),
        },
        LiteRedirection::Separate { out, err } => PipelineRedirection::Separate {
            out: parse_redirection_target(working_set, out),
            err: parse_redirection_target(working_set, err),
        },
    }
}

pub(crate) fn parse_pipeline_element(
    working_set: &mut StateWorkingSet,
    command: &LiteCommand,
    input_type: &Type,
) -> PipelineElement {
    trace!("parsing: pipeline element");

    let expr = parse_expression(working_set, &command.parts, Some(input_type));

    let redirection = command
        .redirection
        .as_ref()
        .map(|r| parse_redirection(working_set, r));

    // `unlet` on a constant takes effect while parsing, as `hide` does for a command: the parser
    // reads a constant's value wherever it evaluates constants, so the constant is hidden for
    // the rest of the current block, like any other definition made there. The redirection is
    // parsed first because its target is evaluated before the command runs. A call with
    // `--help` only shows help (see `compile_call`), and a dynamic percent dispatch call has
    // only a placeholder declaration until the IR compiler rewrites it.
    if let Expr::Call(call) = &expr.expr
        && !call
            .parser_info
            .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO)
        && working_set.get_decl(call.decl_id).name() == "unlet"
        && call.get_named_arg("help").is_none()
    {
        for arg in call.positional_iter() {
            if let Some(var_id) = arg.as_bare_var()
                && working_set.get_variable(var_id).const_val.is_some()
            {
                working_set.hide_variable(var_id);
            }
        }
    }

    PipelineElement {
        pipe: command.pipe,
        expr,
        redirection,
    }
}

pub(crate) fn redirecting_builtin_error(
    name: &'static str,
    redirection: &LiteRedirection,
) -> ParseError {
    match redirection {
        LiteRedirection::Single { target, .. } => {
            ParseError::RedirectingBuiltinCommand(name, target.connector(), None)
        }
        LiteRedirection::Separate { out, err } => ParseError::RedirectingBuiltinCommand(
            name,
            out.connector().min(err.connector()),
            Some(out.connector().max(err.connector())),
        ),
    }
}

pub fn parse_pipeline(
    working_set: &mut StateWorkingSet,
    pipeline: &LitePipeline,
    input_type: Option<&Type>,
) -> Pipeline {
    match pipeline.commands.as_slice() {
        [] => unreachable!("at this point the pipeline must have at least one element"),
        [single] => parse_builtin_commands(working_set, single, input_type),
        [first, rest @ ..] => {
            // Loops are statements without output, so like `for` (rejected in
            // `parse_expression`), `while` and `loop` can't be part of a pipeline. The head is
            // the first part after any `NAME=value` environment shorthands, as there.
            for command in &pipeline.commands {
                let is_env_shorthand = |part: &&Span| {
                    let bytes = working_set.get_span_contents(**part);
                    bytes
                        .iter()
                        .position(|&b| b == b'=')
                        .is_some_and(|equals| is_env_variable_name(&bytes[..equals]))
                };
                if let Some(&head) = command.parts.iter().find(|part| !is_env_shorthand(part))
                    && let keyword @ (b"while" | b"loop") = working_set.get_span_contents(head)
                {
                    let keyword = String::from_utf8_lossy(keyword).into_owned();
                    working_set.error(ParseError::BuiltinCommandInPipeline(keyword, head));
                }
            }

            let mut current_pipeline_type = input_type.cloned().unwrap_or(Type::Any);

            let mut elements = Vec::new();
            elements.push({
                let element = parse_pipeline_element(working_set, first, &current_pipeline_type);
                // the output becomes the input for the next pipeline element
                current_pipeline_type = element.expr.ty.clone();

                element
            });

            // Parse a normal multi command pipeline
            let rest_elements = rest.iter().map(|element| {
                let input_clone = current_pipeline_type.clone();
                let element = parse_pipeline_element(working_set, element, &current_pipeline_type);
                // the output becomes the input for the next pipeline element
                current_pipeline_type = element.expr.ty.clone();

                // Handle $in for pipeline elements beyond the first one
                if element.has_in_variable(working_set) {
                    wrap_element_with_collect(working_set, element, Some(&input_clone))
                } else {
                    warn_if_input_is_ignored(working_set, &element.expr, &input_clone);
                    element
                }
            });

            elements.extend(rest_elements);

            Pipeline::from_elements(elements)
        }
    }
}

/// Warn if `expr`, which comes after a pipe and doesn't use `$in`, drops its input.
fn warn_if_input_is_ignored(
    working_set: &mut StateWorkingSet,
    expr: &Expression,
    input_type: &Type,
) {
    // Nothing is lost.
    if *input_type == Type::Nothing {
        return;
    }

    let (label, help) = match &expr.expr {
        // The command's signature says that it takes no input. If the type of the input is known,
        // that's already an error (see `check_pipeline_type`).
        Expr::Call(call) => {
            // A dynamic percent dispatch (`%$cmd`) has only a placeholder declaration until the
            // IR compiler turns it into a `run-internal` call, which gets the input.
            if call
                .parser_info
                .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO)
            {
                return;
            }
            let decl = working_set.get_decl(call.decl_id);
            let types = decl.signature().input_output_types;
            if types.is_empty()
                || types.iter().any(|(input, _)| *input != Type::Nothing)
                || working_set
                    .decl_output_type(call.decl_id, Some(input_type))
                    .is_none()
            {
                return;
            }
            (
                format!("`{}` doesn't take input from a pipe", decl.name()),
                "Pass the values as arguments, or run the commands one after the other with `;`."
                    .to_string(),
            )
        }
        Expr::UnaryNot(_) => (
            "`not` doesn't use the input from the pipe".to_string(),
            "To negate the result of a command, use `not $in` after it, for example \
             `... | str contains foo | not $in`."
                .to_string(),
        ),
        expr if ignores_input(expr) => (
            "this doesn't use the input from the pipe".to_string(),
            "Use `$in` for the input, or `ignore` to discard it.".to_string(),
        ),
        _ => return,
    };

    working_set.warning(ParseWarning::IgnoredPipelineInput {
        span: expr.span,
        label,
        help,
    });
}

/// Whether this kind of expression never gets the input of its pipeline element. `null` is left
/// out, because `... | null` is a known way to discard the input.
fn ignores_input(expr: &Expr) -> bool {
    match expr {
        // The first command in a subexpression gets the input.
        Expr::FullCellPath(path) => ignores_input(&path.head.expr),
        Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Binary(_)
        | Expr::Range(_)
        | Expr::Var(_)
        | Expr::BinaryOp(..)
        | Expr::UnaryNot(_)
        | Expr::UnaryMinus(_)
        | Expr::Closure(_)
        | Expr::List(_)
        | Expr::Table(_)
        | Expr::Record(_)
        | Expr::ValueWithUnit(_)
        | Expr::DateTime(_)
        | Expr::Filepath(..)
        | Expr::Directory(..)
        | Expr::GlobPattern(..)
        | Expr::String(_)
        | Expr::RawString(_)
        | Expr::CellPath(_)
        | Expr::StringInterpolation(_)
        | Expr::GlobInterpolation(..) => true,
        _ => false,
    }
}

/// Whether an operator between `left` and `right` cuts a condition in two, as in
/// `if $a && $b { ... }` or `where a == 1 && b == 2`. The pieces make no sense on their own.
fn is_cut_condition(
    working_set: &StateWorkingSet,
    left: &LitePipeline,
    lite_right: &LitePipeline,
    right: &Pipeline,
) -> bool {
    let Some([head, .., last]) = left.commands.last().map(|command| command.command_parts()) else {
        return false;
    };
    match working_set.get_span_contents(*head) {
        // The block comes after the condition.
        b"if" | b"while" | b"match" => !working_set.get_span_contents(*last).starts_with(b"{"),
        b"where" => {
            let right_parts = lite_right.commands.first().map(|c| c.command_parts());
            let part = |n: usize| {
                let part = right_parts.and_then(|parts| parts.get(n));
                part.map(|part| working_set.get_span_contents(*part))
            };
            // `name == x` alone would call a command `name`.
            let is_comparison = part(1)
                .and_then(operator_from_bytes)
                .is_some_and(|operator| matches!(operator, Operator::Comparison(_)));
            // `$b` has no type if it's a parameter, like in `def f [b] { ... }`.
            let is_bool = right.elements.first().is_some_and(|element| {
                let is_variable = match &element.expr.expr {
                    Expr::FullCellPath(path) => matches!(path.head.expr, Expr::Var(_)),
                    expr => matches!(expr, Expr::Var(_)),
                };
                element.expr.ty == Type::Bool || (is_variable && element.expr.ty == Type::Any)
            });
            is_comparison || is_bool || part(0).is_some_and(|part| part.starts_with(b"$it"))
        }
        _ => false,
    }
}

/// Report operands of `&&` and `||` that are conditions. The operators look at whether a command
/// failed, and a value like `false` is no failure, so `$a && $b` would give `$b`.
fn check_chained_pipelines(
    working_set: &mut StateWorkingSet,
    left: &[Pipeline],
    operator: ChainOperator,
    operator_span: Span,
    right: &Pipeline,
) {
    fn is_condition(expr: &Expression, is_left: bool) -> bool {
        match &expr.expr {
            // An assignment or a calculation on the right side is fine.
            Expr::BinaryOp(..) | Expr::UnaryNot(_) => is_left || expr.ty == Type::Bool,
            Expr::ExternalCall(..) | Expr::Garbage => false,
            Expr::Call(_) | Expr::Collect(..) => is_left && expr.ty == Type::Bool,
            Expr::FullCellPath(path)
                if path.tail.is_empty() && matches!(path.head.expr, Expr::Subexpression(_)) =>
            {
                is_left && expr.ty == Type::Bool
            }
            // The right side can be a value: `open x.json || {}`
            _ => is_left,
        }
    }

    let last_expr = |pipeline: &Pipeline| pipeline.elements.last().map(|e| e.expr.clone());
    // In `a && 'b' || 'c'`, it's `a` that can fail.
    let left = match left {
        [only] => last_expr(only).filter(|e| is_condition(e, true)),
        _ => None,
    };
    let right = last_expr(right).filter(|e| is_condition(e, false));
    let Some(operand) = left.or(right) else {
        return;
    };
    let span = if operand.span.is_empty() {
        operator_span
    } else {
        operand.span
    };
    working_set.error(operator.connects_commands(span));
}

/// `left || right` runs like `try { left } catch { right }`.
fn or_pipeline(
    working_set: &mut StateWorkingSet,
    left: Vec<Pipeline>,
    operator_span: Span,
    right: Pipeline,
) -> Pipeline {
    let mut add_block = |pipelines: Vec<Pipeline>| {
        let span = Span::merge_many(
            pipelines
                .iter()
                .flat_map(|pipeline| &pipeline.elements)
                .map(|element| element.expr.span),
        );
        let mut block = Block::new();
        block.pipelines = pipelines;
        block.span = Some(span);
        let ty = block.output_type();
        let block_id = working_set.add_block(Arc::new(block));
        Expression::new(working_set, Expr::Block(block_id), span, ty)
    };
    let left = add_block(left);
    let right = add_block(vec![right]);
    let span = left.span.merge(right.span);
    let ty = Type::one_of([left.ty.clone(), right.ty.clone()]);

    let Some(decl_id) = working_set
        .find_decl(b"try")
        .filter(|id| working_set.get_decl(*id).is_keyword())
    else {
        working_set.error(ChainOperator::Or.not_supported(operator_span));
        return Pipeline::from_vec(vec![Expression::garbage(working_set, span)]);
    };

    let catch = Keyword {
        keyword: Box::from(b"catch".as_slice()),
        span: operator_span,
        expr: right,
    };
    let catch_span = catch.expr.span;
    let catch = Expression::new(
        working_set,
        Expr::Keyword(Box::new(catch)),
        catch_span,
        Type::Any,
    );
    let mut call = Call::new(operator_span);
    call.decl_id = decl_id;
    call.add_positional(left);
    call.add_positional(catch);
    call.set_parser_info(
        OR_OPERATOR_PARSER_INFO.to_string(),
        Expression::new(working_set, Expr::Nothing, operator_span, Type::Nothing),
    );
    Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(Box::new(call)),
        span,
        ty,
    )])
}

/// Parse the pipelines of a block that uses `&&` or `||`.
///
/// This isn't a part of [`parse_block`], so that nested blocks don't need more stack for it.
#[inline(never)]
fn parse_chained_pipelines(
    working_set: &mut StateWorkingSet,
    lite_pipelines: &[LitePipeline],
    input_type: Option<&Type>,
) -> Vec<Pipeline> {
    let mut pipelines = vec![];
    // The pipelines of the current statement. There can be more than one with `&&`.
    let mut statement = vec![];
    let mut starting_error_count = working_set.parse_errors.len();

    for (idx, lite_pipeline) in lite_pipelines.iter().enumerate() {
        // Only the first pipeline receives the block's input.
        let input_type = input_type.filter(|_| idx == 0);
        let Some((operator, operator_span)) = lite_pipeline.chained_with.filter(|_| idx > 0) else {
            pipelines.append(&mut statement);
            starting_error_count = working_set.parse_errors.len();
            statement.push(parse_pipeline(working_set, lite_pipeline, input_type));
            continue;
        };
        let mut pipeline = parse_pipeline(working_set, lite_pipeline, None);
        let left = &lite_pipelines[idx - 1];
        if is_cut_condition(working_set, left, lite_pipeline, &pipeline) {
            working_set.parse_errors.truncate(starting_error_count);
            working_set.error(operator.connects_commands(operator_span));
        } else if working_set.parse_errors.len() == starting_error_count {
            check_chained_pipelines(working_set, &statement, operator, operator_span, &pipeline);
        }
        match operator {
            ChainOperator::And => {
                pipeline.and = Some(operator_span);
                statement.push(pipeline)
            }
            ChainOperator::Or => {
                statement = vec![or_pipeline(working_set, statement, operator_span, pipeline)]
            }
        }
    }
    pipelines.append(&mut statement);
    pipelines
}

pub fn parse_block(
    working_set: &mut StateWorkingSet,
    tokens: &[Token],
    span: Span,
    scoped: bool,
    is_subexpression: bool,
    input_type: Option<&Type>,
) -> Block {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        let mut block = Block::new();
        block.span = Some(span);
        return block;
    };
    let (lite_block, err) = lite_parse(tokens, working_set);
    if let Some(err) = err {
        working_set.error(err);
    }

    trace!("parsing block: {lite_block:?}");

    if scoped {
        working_set.enter_scope();
    }

    // Pre-declare any definition so that definitions
    // that share the same block can see each other
    for pipeline in &lite_block.block {
        if let [lite_command] = pipeline.commands.as_slice() {
            parse_def_predecl(working_set, lite_command.command_parts());
        }
    }

    let mut block = Block::new_with_capacity(lite_block.block.len());
    block.span = Some(span);
    block.parsed_scoped = scoped;

    if lite_block.block.iter().any(|p| p.chained_with.is_some()) {
        block.pipelines = parse_chained_pipelines(working_set, &lite_block.block, input_type);
    } else if let [first, rest @ ..] = lite_block.block.as_slice() {
        // only the first pipeline receives the block's pipeline input. In a block that uses
        // `$in`, the compiler gives it to the first pipeline that uses `$in` instead, and `$in`
        // carries the input's type.
        let pipeline = parse_pipeline(working_set, first, input_type);
        block.pipelines.push(pipeline);

        for lite_pipeline in rest {
            let pipeline = parse_pipeline(working_set, lite_pipeline, None);
            block.pipelines.push(pipeline);
        }
    }

    // If this is not a subexpression and there are any pipelines where the first element has $in,
    // we can wrap the whole block in collect so that they all reference the same $in
    if !is_subexpression
        && block
            .pipelines
            .iter()
            .flat_map(|pipeline| pipeline.elements.first())
            .any(|element| element.has_in_variable(working_set))
    {
        // Move the block out to prepare it to become a subexpression
        let inner_block = std::mem::take(&mut block);
        block.span = inner_block.span;
        block.parsed_scoped = scoped;
        let ty = inner_block.output_type();
        let block_id = working_set.add_block(Arc::new(inner_block));

        // Now wrap it in a Collect expression, and put it in the block as the only pipeline
        let subexpression = Expression::new(working_set, Expr::Subexpression(block_id), span, ty);
        let collect = wrap_expr_with_collect(working_set, subexpression, input_type);

        block
            .pipelines
            .push(Pipeline::from_elements(vec![PipelineElement {
                pipe: None,
                expr: collect,
                redirection: None,
            }]));
    }

    if scoped {
        block.scope_bindings = working_set.snapshot_scope_bindings(span);
        working_set.exit_scope();
    }

    let errors = type_check::check_block_input_output(working_set, &block);
    working_set.parse_errors.extend(errors);

    block
}
