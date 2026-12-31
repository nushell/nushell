use log::trace;
use nu_protocol::{
    BlockId, Category, ParseError, ParseWarning, Span, SyntaxShape, Type, ast::*,
    engine::StateWorkingSet,
};
use std::sync::Arc;

use crate::{
    Token,
    lite_parser::{LiteCommand, LitePipeline, LiteRedirection, LiteRedirectionTarget, lite_parse},
    parse_expressions::is_env_variable_name,
    parse_helpers::PERCENT_FORCED_BUILTIN_PARSER_INFO,
    parse_keywords::parse_def_predecl,
    parser::{
        parse_builtin_commands, parse_expression, parse_value, unbind_in_variable_of_nested_blocks,
        withdraw_input_warnings_of_nested_blocks, wrap_element_with_collect,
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
            // Recorded here so an earlier lite-parse error cannot hide it.
            let err = ParseError::Expected("redirection target", *connector);
            if !working_set.parse_errors.contains(&err) {
                working_set.error(err);
            }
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
                unbind_in_variable_of_nested_blocks(working_set, &element.expr, true);

                // Handle $in for pipeline elements beyond the first one
                if element.has_in_variable(working_set) {
                    wrap_element_with_collect(working_set, element, Some(&input_clone))
                } else {
                    warn_if_input_is_ignored(working_set, &element.expr, &input_clone);
                    element
                }
            });

            elements.extend(rest_elements);

            Pipeline { elements }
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

/// Whether the block has to bind `$in`, because the first element of a pipeline uses it.
///
/// This also counts the blocks of `if`, `for` and so on that don't get the input of this block. See
/// [`unbind_in_variable_of_nested_blocks`].
fn bind_in_variable_here(working_set: &mut StateWorkingSet, block: &Block) -> bool {
    let first_elements = || block.pipelines.iter().flat_map(|p| p.elements.first());

    for element in first_elements().skip(1) {
        unbind_in_variable_of_nested_blocks(working_set, &element.expr, false);
    }
    // Only the first pipeline gets the input, and only as long as `$in` doesn't take it.
    let uses_in = first_elements().any(|element| element.has_in_variable(working_set));
    if let Some(element) = first_elements().next() {
        unbind_in_variable_of_nested_blocks(working_set, &element.expr, !uses_in);
    }
    uses_in || first_elements().any(|element| element.has_in_variable(working_set))
}

/// Warn if the first command of a block needs the input that `$in` takes in a later statement.
fn warn_if_in_takes_the_input(working_set: &mut StateWorkingSet, block: &Block) {
    let first = block.pipelines.first().and_then(|p| p.elements.first());
    let Some(element) = first.filter(|element| !element.has_in_variable(working_set)) else {
        return;
    };
    let Some(call) = first_command(working_set, &element.expr) else {
        return;
    };
    // A dynamic percent dispatch (`%$cmd`) has only a placeholder declaration here.
    if call
        .parser_info
        .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO)
    {
        return;
    }
    let decl = working_set.get_decl(call.decl_id);
    let signature = decl.signature();
    // Of the commands that take any input, only these kinds are of no use without it. Others, like
    // `print`, often run without.
    let needs_any_input = matches!(
        signature.category,
        Category::Conversions
            | Category::Filters
            | Category::Formats
            | Category::Hash
            | Category::Math
            | Category::Strings
    );
    // `where` is a keyword
    let needs_input = (decl.is_builtin() || decl.is_keyword())
        && !signature.input_output_types.is_empty()
        && signature
            .input_output_types
            .iter()
            .all(|(input, _)| match input {
                Type::Nothing => false,
                Type::Any => needs_any_input,
                _ => true,
            });
    if needs_input {
        // As written, since it can be an alias.
        let name = String::from_utf8_lossy(working_set.get_span_contents(call.head)).into_owned();
        let help = format!("Write `$in | {name}` to give it the input as well.");
        working_set.warning(ParseWarning::InputTakenByIn {
            span: call.head,
            name,
            help,
        });
    }
}

/// Take back the warning of [`warn_if_in_takes_the_input`] for a block that turns out to get no input,
/// like the body of a loop. Its first command gets none with or without `$in`.
pub(crate) fn withdraw_input_warning(working_set: &mut StateWorkingSet, block: &Block) {
    let first = block.pipelines.first().and_then(|p| p.elements.first());
    let Some(call) = first.and_then(|element| first_command(working_set, &element.expr)) else {
        return;
    };
    let head = call.head;
    working_set.parse_warnings.retain(
        |warning| !matches!(warning, ParseWarning::InputTakenByIn { span, .. } if *span == head),
    );
}

/// The command in `expr` that would get its input.
fn first_command<'a>(working_set: &'a StateWorkingSet, expr: &'a Expression) -> Option<&'a Call> {
    let first_of_block = |block_id: BlockId| {
        let block = working_set.get_block(block_id);
        let element = block.pipelines.first()?.elements.first()?;
        first_command(working_set, &element.expr)
    };
    match &expr.expr {
        Expr::Call(call) if matches!(working_set.get_decl(call.decl_id).name(), "let" | "mut") => {
            let value = call.positional_iter().nth(1)?;
            first_of_block(value.as_keyword().unwrap_or(value).as_block()?)
        }
        Expr::Call(call) => Some(call),
        Expr::Subexpression(block_id) => first_of_block(*block_id),
        Expr::FullCellPath(path) => first_command(working_set, &path.head),
        _ => None,
    }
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
    block.semicolons = lite_block.semicolons;

    if let [first, rest @ ..] = lite_block.block.as_slice() {
        // only the first pipeline receives the block's pipeline input. In a block that uses
        // `$in`, the compiler gives it to the first pipeline that uses `$in` instead, and `$in`
        // carries the input's type.
        let pipeline = parse_pipeline(working_set, first, input_type);
        block.pipelines.push(pipeline);

        for lite_pipeline in rest {
            let pipeline = parse_pipeline(working_set, lite_pipeline, None);
            // Nothing unbinds the `$in` of the blocks in a later statement of a subexpression.
            if is_subexpression && let Some(element) = pipeline.elements.first() {
                withdraw_input_warnings_of_nested_blocks(working_set, &element.expr);
            }
            block.pipelines.push(pipeline);
        }
    }

    // If this is not a subexpression and there are any pipelines where the first element has $in,
    // we can wrap the whole block in collect so that they all reference the same $in
    if !is_subexpression && bind_in_variable_here(working_set, &block) {
        if input_type != Some(&Type::Nothing) {
            warn_if_in_takes_the_input(working_set, &block);
        }
        // Move the block out to prepare it to become a subexpression
        let inner_block = std::mem::take(&mut block);
        block.span = inner_block.span;
        block.parsed_scoped = scoped;
        let ty = inner_block.output_type();
        let block_id = working_set.add_block(Arc::new(inner_block));

        // Now wrap it in a Collect expression, and put it in the block as the only pipeline
        let subexpression = Expression::new(working_set, Expr::Subexpression(block_id), span, ty);
        let collect = wrap_expr_with_collect(working_set, subexpression, input_type);

        block.pipelines.push(Pipeline {
            elements: vec![PipelineElement {
                pipe: None,
                expr: collect,
                redirection: None,
            }],
        });
    }

    if scoped {
        block.scope_bindings = working_set.snapshot_scope_bindings(span);
        working_set.exit_scope();
    }

    let errors = type_check::check_block_input_output(working_set, &block);
    working_set.parse_errors.extend(errors);

    block
}
