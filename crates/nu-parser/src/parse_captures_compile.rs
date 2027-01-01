use crate::{
    lex_once::lex_file,
    parse_helpers::PERCENT_FORCED_BUILTIN_PARSER_INFO,
    parse_pipelines::{parse_block, withdraw_input_warning},
};
use log::trace;
use nu_protocol::{
    BlockId, IN_VARIABLE_ID, LAST_VARIABLE_ID, ModuleId, ParseError, Span, Type, VarId, ast::*,
    engine::StateWorkingSet,
};
use rustc_hash::FxBuildHasher;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    sync::Arc,
};

pub fn compile_block(working_set: &mut StateWorkingSet<'_>, block: &mut Block) {
    if !working_set.parse_errors.is_empty() {
        // This means there might be a bug in the parser, since calling this function while parse
        // errors are present is a logic error. However, it's not fatal and it's best to continue
        // without doing anything.
        log::error!("compile_block called with parse errors");
        return;
    }

    match nu_engine::compile(working_set, block) {
        Ok(ir_block) => {
            block.ir_block = Some(ir_block);
        }
        Err(err) => working_set.compile_errors.push(err),
    }
}

pub fn compile_block_with_id(working_set: &mut StateWorkingSet<'_>, block_id: BlockId) {
    if !working_set.parse_errors.is_empty() {
        // This means there might be a bug in the parser, since calling this function while parse
        // errors are present is a logic error. However, it's not fatal and it's best to continue
        // without doing anything.
        log::error!("compile_block_with_id called with parse errors");
        return;
    }

    match nu_engine::compile(working_set, working_set.get_block(block_id)) {
        Ok(ir_block) => {
            working_set.get_block_mut(block_id).ir_block = Some(ir_block);
        }
        Err(err) => {
            working_set.compile_errors.push(err);
        }
    };
}

/// The variables declared in the block being walked, which uses of them there are not captures of.
///
/// Every variable use checks it, and a block can declare many variables (the walk of a module's
/// definitions shares one), so it answers from a set once it holds more than a few dozen; small
/// ones, which most closures and blocks have, stay a plain list. The set hashes the ids with the
/// Fx hash. They are small integers the parser assigns, so SipHash's resistance to chosen keys
/// would only cost time.
#[derive(Default)]
pub(crate) struct SeenVars {
    vars: Vec<VarId>,
    set: HashSet<VarId, FxBuildHasher>,
}

impl SeenVars {
    /// Up to this many variables are kept in a list and searched linearly.
    const LIST_LEN: usize = 32;

    fn push(&mut self, var_id: VarId) {
        if self.set.is_empty() {
            self.vars.push(var_id);
            if self.vars.len() > Self::LIST_LEN {
                self.set.extend(self.vars.drain(..));
            }
        } else {
            self.set.insert(var_id);
        }
    }

    fn contains(&self, var_id: &VarId) -> bool {
        if self.set.is_empty() {
            self.vars.contains(var_id)
        } else {
            self.set.contains(var_id)
        }
    }
}

/// Ordered list of unique captured variables for a block, keeping the first span for each.
#[derive(Default)]
pub(crate) struct CaptureList {
    captures: Vec<(VarId, Span)>,
    seen: SeenVars,
}

impl CaptureList {
    fn push(&mut self, capture: (VarId, Span)) {
        if !self.seen.contains(&capture.0) {
            self.seen.push(capture.0);
            self.captures.push(capture);
        }
    }
}

pub fn discover_captures_in_closure(
    working_set: &StateWorkingSet,
    block: &Block,
    seen: &mut SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    for flag in &block.signature.named {
        if let Some(var_id) = flag.var_id {
            seen.push(var_id);
        }
    }
    for (_, pattern) in &block.parameter_patterns {
        discover_captures_in_pattern(pattern, seen);
    }

    for positional in &block.signature.required_positional {
        if let Some(var_id) = positional.var_id {
            seen.push(var_id);
        }
    }
    for positional in &block.signature.optional_positional {
        if let Some(var_id) = positional.var_id {
            seen.push(var_id);
        }
    }
    if let Some(positional) = &block.signature.rest_positional
        && let Some(var_id) = positional.var_id
    {
        seen.push(var_id);
    }

    for pipeline in &block.pipelines {
        discover_captures_in_pipeline(working_set, pipeline, seen, seen_blocks, output)?;
    }

    Ok(())
}

/// Finds the variables that a closure's block captures from around it. A closure runs on copies
/// of what it captures, so an assignment to a captured `mut` variable would be lost, and
/// capturing one is an error.
pub(crate) fn discover_closure_captures(
    working_set: &StateWorkingSet,
    block: &Block,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
) -> Result<Vec<(VarId, Span)>, ParseError> {
    let mut seen = SeenVars::default();
    let mut results = CaptureList::default();
    discover_captures_in_closure(working_set, block, &mut seen, seen_blocks, &mut results)?;

    for (var_id, span) in &results.captures {
        if !seen.contains(var_id)
            && let Some(variable) = working_set.get_variable_if_possible(*var_id)
            && variable.mutable
        {
            return Err(ParseError::CaptureOfMutableVar(*span));
        }
    }

    Ok(results.captures)
}

fn parser_info_block_id(call: &Call) -> Option<BlockId> {
    match &call.get_parser_info("block_id")?.expr {
        Expr::Int(id) if *id >= 0 => Some(BlockId::new(*id as usize)),
        _ => None,
    }
}

/// Mark the variables a sourced file declares at its top level as seen.
///
/// `source` parses a file without a scope of its own, so its top-level `let`, `mut` and `const`
/// are variables of the block around the `source` call, set when the file runs there. They aren't
/// captures: `do { source x.nu; $x }` would otherwise look for `$x` outside the closure when the
/// closure is made, and fail. A nested `source` in the file declares into the same block. Blocks
/// parsed in a scope of their own (`source-env`, `run`) declare nothing outside, so they're skipped.
fn see_sourced_variables(
    working_set: &StateWorkingSet,
    block_id: BlockId,
    seen: &mut SeenVars,
    visited: &mut HashSet<BlockId>,
) {
    let block = working_set.get_block(block_id);
    if block.parsed_scoped || !visited.insert(block_id) {
        return;
    }
    for element in block
        .pipelines
        .iter()
        .flat_map(|pipeline| &pipeline.elements)
    {
        let Expr::Call(call) = &element.expr.expr else {
            continue;
        };
        for arg in call.positional_iter() {
            match &arg.expr {
                Expr::VarDecl(var_id) => seen.push(*var_id),
                Expr::Pattern(pattern) => discover_captures_in_pattern(pattern, seen),
                _ => {}
            }
        }
        if let Some(nested) = parser_info_block_id(call) {
            see_sourced_variables(working_set, nested, seen, visited);
        }
    }
}

fn bubble_captures_from_block_id(
    working_set: &StateWorkingSet,
    block_id: BlockId,
    seen: &SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    match seen_blocks.get(&block_id) {
        Some(capture_list) => {
            for capture in capture_list {
                if !seen.contains(&capture.0) {
                    output.push(*capture);
                }
            }
            Ok(())
        }
        None => {
            let block = working_set.get_block(block_id);
            if !block.captures.is_empty() {
                for (capture, span) in &block.captures {
                    if !seen.contains(capture) {
                        output.push((*capture, *span));
                    }
                }
                Ok(())
            } else {
                let result = {
                    let mut inner_seen = SeenVars::default();
                    seen_blocks.insert(block_id, vec![]);

                    let mut result = CaptureList::default();
                    discover_captures_in_closure(
                        working_set,
                        block,
                        &mut inner_seen,
                        seen_blocks,
                        &mut result,
                    )?;

                    result.captures
                };
                for capture in &result {
                    if !seen.contains(&capture.0) {
                        output.push(*capture);
                    }
                }
                seen_blocks.insert(block_id, result);
                Ok(())
            }
        }
    }
}

fn discover_captures_in_pipeline(
    working_set: &StateWorkingSet,
    pipeline: &Pipeline,
    seen: &mut SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    for element in &pipeline.elements {
        discover_captures_in_pipeline_element(working_set, element, seen, seen_blocks, output)?;
    }

    Ok(())
}

pub fn discover_captures_in_pipeline_element(
    working_set: &StateWorkingSet,
    element: &PipelineElement,
    seen: &mut SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    discover_captures_in_expr(working_set, &element.expr, seen, seen_blocks, output)?;

    if let Some(redirection) = element.redirection.as_ref() {
        match redirection {
            PipelineRedirection::Single { target, .. } => {
                if let Some(expr) = target.expr() {
                    discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
                }
            }
            PipelineRedirection::Separate { out, err } => {
                if let Some(expr) = out.expr() {
                    discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
                }
                if let Some(expr) = err.expr() {
                    discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
                }
            }
        }
    }

    Ok(())
}

pub fn discover_captures_in_pattern(pattern: &MatchPattern, seen: &mut SeenVars) {
    match &pattern.pattern {
        Pattern::Variable(var_id) => seen.push(*var_id),
        Pattern::List(items) => {
            for item in items {
                discover_captures_in_pattern(item, seen)
            }
        }
        Pattern::Record(items) => {
            for item in items {
                discover_captures_in_pattern(&item.1, seen)
            }
        }
        Pattern::Or(patterns) => {
            for pattern in patterns {
                discover_captures_in_pattern(pattern, seen)
            }
        }
        Pattern::Rest(var_id) => seen.push(*var_id),
        Pattern::Optional { pattern, .. } => discover_captures_in_pattern(pattern, seen),
        Pattern::Value(_)
        | Pattern::Range(_)
        | Pattern::IgnoreValue
        | Pattern::IgnoreRest
        | Pattern::Garbage => {}
    }
}

/// The span of the target of an assignment in `block` (`$x = …`, `$x.a += …`) to a `mut`
/// variable among `captures`.
fn assigned_mutable_capture(
    working_set: &StateWorkingSet,
    block: &Block,
    captures: &[(VarId, Span)],
) -> Option<Span> {
    // Most `where` conditions capture only immutable variables, so skip walking the AST.
    if !captures
        .iter()
        .any(|(var_id, _)| working_set.get_variable(*var_id).mutable)
    {
        return None;
    }

    let is_mutable_capture = |var_id: VarId| {
        captures.iter().any(|(captured, _)| *captured == var_id)
            && working_set.get_variable(var_id).mutable
    };

    block.find_map(working_set, &|expr: &Expression| {
        let Expr::BinaryOp(lhs, op, _) = &expr.expr else {
            return ControlFlow::Continue(());
        };
        if !matches!(op.expr, Expr::Operator(Operator::Assignment(_))) {
            return ControlFlow::Continue(());
        }
        let assigns_capture = match &lhs.expr {
            Expr::Var(var_id) => is_mutable_capture(*var_id),
            Expr::FullCellPath(path) => match path.head.expr {
                Expr::Var(var_id) => is_mutable_capture(var_id),
                _ => false,
            },
            Expr::AssignmentPattern(pattern) => {
                pattern.variables().into_iter().any(is_mutable_capture)
            }
            _ => false,
        };
        if assigns_capture {
            ControlFlow::Break(Some(lhs.span))
        } else {
            ControlFlow::Continue(())
        }
    })
}

pub fn discover_captures_in_expr(
    working_set: &StateWorkingSet,
    expr: &Expression,
    seen: &mut SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    // Capture discovery walks the parsed AST recursively with large debug frames
    // (~35 KiB each), so deep lists/expressions that parsed within the stack red
    // zone can still overflow here on smaller stacks without growing.
    stacker::maybe_grow(256 * 1024, 1024 * 1024, || {
        discover_captures_in_expr_inner(working_set, expr, seen, seen_blocks, output)
    })
}

fn discover_captures_in_expr_inner(
    working_set: &StateWorkingSet,
    expr: &Expression,
    seen: &mut SeenVars,
    seen_blocks: &mut HashMap<BlockId, Vec<(VarId, Span)>>,
    output: &mut CaptureList,
) -> Result<(), ParseError> {
    match &expr.expr {
        Expr::AttributeBlock(ab) => {
            discover_captures_in_expr(working_set, &ab.item, seen, seen_blocks, output)?;
        }
        Expr::BinaryOp(lhs, _, rhs) => {
            discover_captures_in_expr(working_set, lhs, seen, seen_blocks, output)?;
            discover_captures_in_expr(working_set, rhs, seen, seen_blocks, output)?;
        }
        Expr::UnaryNot(expr) | Expr::UnaryMinus(expr) => {
            discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
        }
        Expr::Closure(block_id) => {
            let block = working_set.get_block(*block_id);
            let results = discover_closure_captures(working_set, block, seen_blocks)?;
            for &(var_id, span) in &results {
                if !seen.contains(&var_id) {
                    output.push((var_id, span))
                }
            }
            seen_blocks.insert(*block_id, results);
        }
        Expr::Block(block_id) => {
            let block = working_set.get_block(*block_id);
            // FIXME: is this correct?
            let results = {
                let mut seen = SeenVars::default();
                let mut results = CaptureList::default();
                discover_captures_in_closure(
                    working_set,
                    block,
                    &mut seen,
                    seen_blocks,
                    &mut results,
                )?;
                results.captures
            };

            for &(var_id, span) in &results {
                if !seen.contains(&var_id) {
                    output.push((var_id, span))
                }
            }
            seen_blocks.insert(*block_id, results);
        }
        Expr::Binary(_) => {}
        Expr::Bool(_) => {}
        Expr::Call(call) => {
            if let Some(head_expr) = call.parser_info.get(PERCENT_FORCED_BUILTIN_PARSER_INFO) {
                discover_captures_in_expr(working_set, head_expr, seen, seen_blocks, output)?;
            } else {
                let decl = working_set.get_decl(call.decl_id);
                if let Some(block_id) = decl.block_id() {
                    bubble_captures_from_block_id(
                        working_set,
                        block_id,
                        seen,
                        seen_blocks,
                        output,
                    )?;
                }
                // `source` / `source-env` store the sourced file as parser_info
                // `block_id` (Expr::Int), not as decl.block_id() or a call argument.
                if let Some(block_id) = parser_info_block_id(call) {
                    bubble_captures_from_block_id(
                        working_set,
                        block_id,
                        seen,
                        seen_blocks,
                        output,
                    )?;
                    see_sourced_variables(working_set, block_id, seen, &mut HashSet::new());
                }
            }

            for arg in &call.arguments {
                match arg {
                    Argument::Named(named) => {
                        if let Some(arg) = &named.2 {
                            discover_captures_in_expr(working_set, arg, seen, seen_blocks, output)?;
                        }
                    }
                    Argument::Positional(expr)
                    | Argument::Unknown(expr)
                    | Argument::Spread(expr) => {
                        discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
                    }
                }
            }
        }
        Expr::CellPath(_) => {}
        Expr::DateTime(_) => {}
        Expr::ExternalCall(head, args) => {
            discover_captures_in_expr(working_set, head, seen, seen_blocks, output)?;

            for ExternalArgument::Regular(expr) | ExternalArgument::Spread(expr) in args.as_ref() {
                discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
            }
        }
        Expr::Filepath(_, _) => {}
        Expr::Directory(_, _) => {}
        Expr::Float(_) => {}
        Expr::FullCellPath(cell_path) => {
            discover_captures_in_expr(working_set, &cell_path.head, seen, seen_blocks, output)?;
        }
        Expr::ImportPattern(_) => {}
        Expr::Overlay(_) => {}
        Expr::Garbage => {}
        Expr::Nothing => {}
        Expr::GlobPattern(_, _) => {}
        Expr::Int(_) => {}
        Expr::Keyword(kw) => {
            discover_captures_in_expr(working_set, &kw.expr, seen, seen_blocks, output)?;
        }
        Expr::List(list) => {
            for item in list {
                discover_captures_in_expr(working_set, item.expr(), seen, seen_blocks, output)?;
            }
        }
        Expr::Operator(_) => {}
        Expr::Range(range) => {
            if let Some(from) = &range.from {
                discover_captures_in_expr(working_set, from, seen, seen_blocks, output)?;
            }
            if let Some(next) = &range.next {
                discover_captures_in_expr(working_set, next, seen, seen_blocks, output)?;
            }
            if let Some(to) = &range.to {
                discover_captures_in_expr(working_set, to, seen, seen_blocks, output)?;
            }
        }
        Expr::Record(items) => {
            for item in items {
                match item {
                    RecordItem::Pair(field_name, field_value) => {
                        discover_captures_in_expr(
                            working_set,
                            field_name,
                            seen,
                            seen_blocks,
                            output,
                        )?;
                        discover_captures_in_expr(
                            working_set,
                            field_value,
                            seen,
                            seen_blocks,
                            output,
                        )?;
                    }
                    RecordItem::Spread(_, record) => {
                        discover_captures_in_expr(working_set, record, seen, seen_blocks, output)?;
                    }
                }
            }
        }
        Expr::Signature(sig) => {
            // Something with a declaration, similar to a var decl, will introduce more VarIds into the stack at eval
            for pos in &sig.required_positional {
                if let Some(var_id) = pos.var_id {
                    seen.push(var_id);
                }
            }
            for pos in &sig.optional_positional {
                if let Some(var_id) = pos.var_id {
                    seen.push(var_id);
                }
            }
            if let Some(rest) = &sig.rest_positional
                && let Some(var_id) = rest.var_id
            {
                seen.push(var_id);
            }
            for named in &sig.named {
                if let Some(var_id) = named.var_id {
                    seen.push(var_id);
                }
            }
        }
        Expr::String(_) => {}
        Expr::RawString(_) => {}
        Expr::StringInterpolation(exprs) | Expr::GlobInterpolation(exprs, _) => {
            for expr in exprs {
                discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?;
            }
        }
        Expr::MatchBlock(arms) => {
            for arm in arms {
                // The pattern binds its variables before the guard and the body read them.
                discover_captures_in_pattern(&arm.pattern, seen);
                if let Some(guard) = &arm.guard {
                    discover_captures_in_expr(working_set, guard, seen, seen_blocks, output)?;
                }
                discover_captures_in_expr(working_set, &arm.body, seen, seen_blocks, output)?;
            }
        }
        Expr::Collect(var_id, expr) => {
            seen.push(*var_id);
            discover_captures_in_expr(working_set, expr, seen, seen_blocks, output)?
        }
        Expr::RowCondition(block_id) | Expr::Subexpression(block_id) => {
            let block = working_set.get_block(*block_id);

            let results = {
                let mut results = CaptureList::default();
                let mut seen = SeenVars::default();
                discover_captures_in_closure(
                    working_set,
                    block,
                    &mut seen,
                    seen_blocks,
                    &mut results,
                )?;
                results.captures
            };

            // A row condition (`where {|v| ...}` included) runs as a closure over copies of what
            // it captures. Reading a `mut` variable there is fine (`where size > $limit`), but an
            // assignment would only change the copy, so it is the same error as in a closure.
            if matches!(expr.expr, Expr::RowCondition(_))
                && let Some(span) = assigned_mutable_capture(working_set, block, &results)
            {
                return Err(ParseError::CaptureOfMutableVar(span));
            }

            for &(var_id, span) in &results {
                if !seen.contains(&var_id) {
                    output.push((var_id, span))
                }
            }
            seen_blocks.insert(*block_id, results);
        }
        Expr::Table(table) => {
            for header in table.columns.as_ref() {
                discover_captures_in_expr(working_set, header, seen, seen_blocks, output)?;
            }
            for row in table.rows.as_ref() {
                for cell in row.as_ref() {
                    discover_captures_in_expr(working_set, cell, seen, seen_blocks, output)?;
                }
            }
        }
        Expr::ValueWithUnit(value) => {
            discover_captures_in_expr(working_set, &value.expr, seen, seen_blocks, output)?;
        }
        Expr::Var(var_id) => {
            // Capture user locals only. Specials `$nu` / `$env` / `$ans` resolve from
            // engine/stack state (not stack vars); `$in` is the exception and is captured.
            // Threshold is the last special id (`LAST_VARIABLE_ID`); keep in sync with
            // engine_state specials when adding more.
            if (*var_id > LAST_VARIABLE_ID || *var_id == IN_VARIABLE_ID) && !seen.contains(var_id) {
                output.push((*var_id, expr.span));
            }
        }
        Expr::VarDecl(var_id) => {
            seen.push(*var_id);
        }
        Expr::Pattern(pattern) => discover_captures_in_pattern(pattern, seen),
        // An assignment uses the variables it assigns, like `$x = ...`.
        Expr::AssignmentPattern(pattern) => {
            for var_id in pattern.variables() {
                if var_id > LAST_VARIABLE_ID && !seen.contains(&var_id) {
                    output.push((var_id, expr.span));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn wrap_redirection_with_collect(
    working_set: &mut StateWorkingSet,
    target: RedirectionTarget,
) -> RedirectionTarget {
    match target {
        RedirectionTarget::File { expr, append, span } => RedirectionTarget::File {
            expr: wrap_expr_with_collect(working_set, expr, None),
            span,
            append,
        },
        RedirectionTarget::Pipe { span } => RedirectionTarget::Pipe { span },
        RedirectionTarget::Incomplete { span } => RedirectionTarget::Incomplete { span },
    }
}

pub(crate) fn wrap_element_with_collect(
    working_set: &mut StateWorkingSet,
    element: PipelineElement,
    input_type: Option<&Type>,
) -> PipelineElement {
    PipelineElement {
        pipe: element.pipe,
        expr: wrap_expr_with_collect(working_set, element.expr, input_type),
        redirection: element.redirection.map(|r| match r {
            PipelineRedirection::Single { source, target } => PipelineRedirection::Single {
                source,
                target: wrap_redirection_with_collect(working_set, target),
            },
            PipelineRedirection::Separate { out, err } => PipelineRedirection::Separate {
                out: wrap_redirection_with_collect(working_set, out),
                err: wrap_redirection_with_collect(working_set, err),
            },
        }),
    }
}

/// Let `$in` in the blocks of `if`, `match`, `try` and loops inside `expr` be the `$in` of the
/// block that `expr` is in.
///
/// Each of these blocks has bound its `$in` to its own input when it was parsed. That input is only
/// the one of the surrounding block if nothing comes before the statement, and never in a loop or
/// in an argument. So the binding is removed here, and the surrounding block binds `$in` instead.
///
/// With `gets_input`, `expr` receives the input of the surrounding block. Blocks that it passes the
/// input on to are left alone then, so that the input can still be streamed.
pub(crate) fn unbind_in_variable_of_nested_blocks(
    working_set: &mut StateWorkingSet,
    expr: &Expression,
    gets_input: bool,
) {
    let mut blocks = Vec::new();
    BlocksWithoutInput {
        working_set,
        found: &mut blocks,
    }
    .visit(expr, gets_input);

    // The blocks of an alias keep their own `$in`.
    blocks.retain(|block| !working_set.is_shared_block(block.block_id));

    for block in blocks {
        let mut contents = Block::clone(working_set.get_block(block.contents));
        withdraw_input_warning(working_set, &contents);
        contents.replace_variable(working_set, block.var_id, IN_VARIABLE_ID);
        let target = working_set.get_block_mut(block.block_id);
        target.pipelines = contents.pipelines;
        target.semicolons = contents.semicolons;
    }
}

/// Call [`withdraw_input_warning`] for the blocks in `expr` that get no input, without unbinding
/// their `$in`.
pub(crate) fn withdraw_input_warnings_of_nested_blocks(
    working_set: &mut StateWorkingSet,
    expr: &Expression,
) {
    let mut blocks = Vec::new();
    BlocksWithoutInput {
        working_set,
        found: &mut blocks,
    }
    .visit(expr, false);
    for block in blocks {
        let contents = Arc::clone(working_set.get_block(block.contents));
        withdraw_input_warning(working_set, &contents);
    }
}

/// A block whose whole contents are in an [`Expr::Collect`] that binds `$in` as `var_id`
struct BindsInVariable {
    block_id: BlockId,
    var_id: VarId,
    contents: BlockId,
}

/// Finds the blocks of control flow keywords that bind `$in`, but don't get the input of the
/// surrounding block.
struct BlocksWithoutInput<'a> {
    working_set: &'a StateWorkingSet<'a>,
    found: &'a mut Vec<BindsInVariable>,
}

impl BlocksWithoutInput<'_> {
    fn visit(&mut self, expr: &Expression, gets_input: bool) {
        match &expr.expr {
            // These have their own `$in`. A block that isn't visited by `visit_call` is the body of
            // a definition or a module.
            Expr::Closure(_) | Expr::RowCondition(_) | Expr::Collect(..) | Expr::Block(_) => {}
            Expr::Subexpression(block_id) => self.visit_first_element(*block_id, gets_input),
            Expr::FullCellPath(path) => self.visit(&path.head, gets_input),
            Expr::Call(call) => self.visit_call(call, gets_input),
            Expr::MatchBlock(arms) => {
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.visit(guard, false);
                    }
                    self.visit_body(&arm.body, gets_input);
                }
            }
            // Nothing else passes its input on.
            _ => {
                let working_set = self.working_set;
                let this = RefCell::new(self);
                expr.find_map(working_set, &|nested| match &nested.expr {
                    Expr::Closure(_)
                    | Expr::RowCondition(_)
                    | Expr::Collect(..)
                    | Expr::Block(_)
                    | Expr::Subexpression(_)
                    | Expr::FullCellPath(_)
                    | Expr::Call(_)
                    | Expr::MatchBlock(_) => {
                        this.borrow_mut().visit(nested, false);
                        ControlFlow::<Option<()>>::Break(None)
                    }
                    _ => ControlFlow::Continue(()),
                });
            }
        }
    }

    fn visit_call(&mut self, call: &Call, gets_input: bool) {
        let args = call.arguments.iter().filter_map(|arg| arg.expr());
        let args = args.map(|arg| arg.as_keyword().unwrap_or(arg));
        // A dynamic percent dispatch (`%$cmd`) has only a placeholder declaration here.
        let is_dynamic = call
            .parser_info
            .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO);
        let name = if is_dynamic {
            ""
        } else {
            self.working_set.get_decl(call.decl_id).name()
        };
        match name {
            "if" | "match" => {
                for (i, arg) in args.enumerate() {
                    // The first one is the condition or the value to match.
                    self.visit_body(arg, gets_input && i > 0);
                }
            }
            "try" => args.for_each(|arg| self.visit_body(arg, gets_input)),
            "for" | "while" | "loop" => args.for_each(|arg| self.visit_body(arg, false)),
            "let" | "mut" | "const" => {
                for arg in args {
                    match arg.expr {
                        Expr::Block(block_id) => self.visit_first_element(block_id, gets_input),
                        _ => self.visit(arg, gets_input),
                    }
                }
            }
            _ => args.for_each(|arg| self.visit(arg, false)),
        }
    }

    /// Visit an argument of a control flow keyword, which may be one of its blocks.
    fn visit_body(&mut self, expr: &Expression, gets_input: bool) {
        let Expr::Block(block_id) = expr.expr else {
            return self.visit(expr, gets_input);
        };
        match self.in_variable_of(block_id) {
            Some(_) if gets_input => {}
            Some(block) => self.found.push(block),
            None => self.visit_first_element(block_id, gets_input),
        }
    }

    /// The other pipelines were already handled when the block was parsed, and the other elements
    /// of a pipeline have their own input.
    fn visit_first_element(&mut self, block_id: BlockId, gets_input: bool) {
        let block = self.working_set.get_block(block_id);
        if let Some(element) = block.pipelines.first().and_then(|p| p.elements.first()) {
            self.visit(&element.expr, gets_input);
        }
    }

    fn in_variable_of(&self, block_id: BlockId) -> Option<BindsInVariable> {
        let [pipeline] = self.working_set.get_block(block_id).pipelines.as_slice() else {
            return None;
        };
        let [element] = pipeline.elements.as_slice() else {
            return None;
        };
        let Expr::Collect(var_id, contents) = &element.expr.expr else {
            return None;
        };
        let Expr::Subexpression(contents) = contents.expr else {
            return None;
        };
        Some(BindsInVariable {
            block_id,
            var_id: *var_id,
            contents,
        })
    }
}

pub(crate) fn wrap_expr_with_collect(
    working_set: &mut StateWorkingSet,
    mut expr: Expression,
    input_type: Option<&Type>,
) -> Expression {
    let span = expr.span;

    // IN_VARIABLE_ID should get replaced with a unique variable, so that we don't have to
    // execute as a closure
    let var_id = working_set.add_variable(
        b"$in".into(),
        Span::new(span.start, span.start),
        input_type.cloned().unwrap_or(Type::Any),
        false,
    );
    expr.replace_variable(working_set, IN_VARIABLE_ID, var_id);

    // Bind the custom `$in` variable for that particular expression
    let ty = expr.ty.clone();
    Expression::new(
        working_set,
        Expr::Collect(var_id, Box::new(expr)),
        span,
        // We can expect it to have the same result type
        ty,
    )
}

pub fn parse(
    working_set: &mut StateWorkingSet,
    fname: Option<&str>,
    contents: &[u8],
    scoped: bool,
) -> Arc<Block> {
    parse_with_block_cache(working_set, fname, contents, scoped, true)
}

/// Like [`parse`], but never returns a span-matched cached block.
///
/// `source` / `source-env` use [`parse`], which reuses a cached block only when
/// every free-variable capture still resolves to the current `VarId`. Use this
/// when a caller must re-lex and re-bind regardless.
pub fn parse_fresh(
    working_set: &mut StateWorkingSet,
    fname: Option<&str>,
    contents: &[u8],
    scoped: bool,
) -> Arc<Block> {
    parse_with_block_cache(working_set, fname, contents, scoped, false)
}

/// Whether a cached parse of the same file can stand in for parsing it again here.
///
/// An unscoped parse declares the file's names in the caller's scope frame. Reusing its block
/// declares nothing by itself, so the block needs a record of the names it bound, for the caller to
/// bind them again (see [`BoundNames`](nu_protocol::engine::BoundNames)). A parse that changed the
/// frame in other ways, such as activating an overlay or hiding a name, has no record and isn't
/// reused.
fn cached_block_reusable(working_set: &StateWorkingSet, block: &Block, scoped: bool) -> bool {
    block.parsed_scoped == scoped
        && block.module_file == working_set.module_file()
        && (scoped || block.bound_names.is_some())
        && cached_block_captures_still_valid(working_set, block)
}

/// Child sourced blocks can hold captures that are not on this block yet.
fn cached_block_captures_still_valid(working_set: &StateWorkingSet, block: &Block) -> bool {
    if !block
        .captures
        .iter()
        .all(|(var_id, span)| capture_binding_is_current(working_set, *var_id, *span))
    {
        return false;
    }
    nested_source_blocks_still_valid(working_set, block, &mut HashSet::new(), &mut HashSet::new())
}

/// Whether a nested block's source file still has the contents it was parsed from.
///
/// A cached block for an unchanged wrapper file can contain calls to blocks parsed from
/// files it sourced. If one of those files changed on disk, reusing the wrapper would keep
/// running the old definition, so treat the wrapper as stale and parse it again.
fn block_source_matches_disk(working_set: &StateWorkingSet, block: &Block) -> bool {
    let Some(span) = block.span else {
        return true;
    };
    // Match the file's span exactly. Empty files have zero-width spans, and empty files added
    // back to back share one, so check every file with this span.
    working_set
        .files()
        .filter(|file| file.covered_span == span)
        .filter(|file| !working_set.skips_file(file.name.as_ref().as_ref()))
        .all(|file| match std::fs::read(file.name.as_ref()) {
            Ok(contents) => contents == *file.content,
            // Virtual files and already-removed files aren't on disk to compare; leave those to
            // their normal handling.
            Err(_) => true,
        })
}

fn parser_info_import_module_id(call: &Call) -> Option<ModuleId> {
    match &call.get_parser_info("import_pattern")?.expr {
        Expr::ImportPattern(import_pattern) => import_pattern.head.id,
        _ => None,
    }
}

fn module_source_matches_disk(
    working_set: &StateWorkingSet,
    module_id: ModuleId,
    visited: &mut HashSet<ModuleId>,
) -> bool {
    if !visited.insert(module_id) {
        return true;
    }
    let module = working_set.get_module(module_id);
    if let Some((path, file_id)) = &module.file
        && let Some(cached) = working_set.get_contents_of_file(*file_id)
        && let Some(contents) = path.read(working_set)
        && contents != cached
    {
        return false;
    }
    module
        .submodules
        .values()
        .chain(module.imported_modules.iter())
        .all(|id| module_source_matches_disk(working_set, *id, visited))
}

fn nested_source_blocks_still_valid(
    working_set: &StateWorkingSet,
    block: &Block,
    visited: &mut HashSet<BlockId>,
    visited_modules: &mut HashSet<ModuleId>,
) -> bool {
    for pipeline in &block.pipelines {
        for element in &pipeline.elements {
            if !expr_nested_source_blocks_still_valid(
                working_set,
                &element.expr,
                visited,
                visited_modules,
            ) {
                return false;
            }
        }
    }
    true
}

fn expr_nested_source_blocks_still_valid(
    working_set: &StateWorkingSet,
    expr: &Expression,
    visited: &mut HashSet<BlockId>,
    visited_modules: &mut HashSet<ModuleId>,
) -> bool {
    match &expr.expr {
        Expr::Call(call) => {
            if let Some(module_id) = parser_info_import_module_id(call)
                && !module_source_matches_disk(working_set, module_id, visited_modules)
            {
                return false;
            }
            if let Some(block_id) = parser_info_block_id(call)
                && visited.insert(block_id)
            {
                let nested = working_set.get_block(block_id);
                if !block_source_matches_disk(working_set, nested) {
                    return false;
                }
                if !nested
                    .captures
                    .iter()
                    .all(|(var_id, span)| capture_binding_is_current(working_set, *var_id, *span))
                {
                    return false;
                }
                if !nested_source_blocks_still_valid(working_set, nested, visited, visited_modules)
                {
                    return false;
                }
            }
            for arg in &call.arguments {
                let inner = match arg {
                    Argument::Named(named) => named.2.as_ref(),
                    Argument::Positional(expr)
                    | Argument::Unknown(expr)
                    | Argument::Spread(expr) => Some(expr),
                };
                if let Some(inner) = inner
                    && !expr_nested_source_blocks_still_valid(
                        working_set,
                        inner,
                        visited,
                        visited_modules,
                    )
                {
                    return false;
                }
            }
            true
        }
        Expr::Closure(block_id)
        | Expr::Block(block_id)
        | Expr::Subexpression(block_id)
        | Expr::RowCondition(block_id) => {
            if visited.insert(*block_id) {
                nested_source_blocks_still_valid(
                    working_set,
                    working_set.get_block(*block_id),
                    visited,
                    visited_modules,
                )
            } else {
                true
            }
        }
        Expr::AttributeBlock(ab) => {
            expr_nested_source_blocks_still_valid(working_set, &ab.item, visited, visited_modules)
        }
        Expr::Collect(_, inner) => {
            expr_nested_source_blocks_still_valid(working_set, inner, visited, visited_modules)
        }
        _ => true,
    }
}

fn capture_binding_is_current(working_set: &StateWorkingSet, var_id: VarId, span: Span) -> bool {
    // Specials (`$nu`, `$env`, `$in`, …) are not rebound by `let`/`mut`.
    if var_id <= LAST_VARIABLE_ID {
        return true;
    }

    let from_var = working_set
        .get_variable_if_possible(var_id)
        .and_then(|variable| variable.name.as_deref());
    let name = match from_var {
        Some(name) if !name.is_empty() => name,
        _ => working_set.get_span_contents(span),
    };
    if name.is_empty() {
        return false;
    }
    working_set.find_variable(name) == Some(var_id)
}

fn parse_with_block_cache(
    working_set: &mut StateWorkingSet,
    fname: Option<&str>,
    contents: &[u8],
    scoped: bool,
    use_block_cache: bool,
) -> Arc<Block> {
    crate::parse_helpers::with_parse_stack(|| {
        parse_with_block_cache_inner(working_set, fname, contents, scoped, use_block_cache)
    })
}

fn parse_with_block_cache_inner(
    working_set: &mut StateWorkingSet,
    fname: Option<&str>,
    contents: &[u8],
    scoped: bool,
    use_block_cache: bool,
) -> Arc<Block> {
    trace!("parse");

    let file_id = {
        let fname = fname.map(nu_path::expand_to_real_path);
        let fname = fname.as_deref().map(|p| p.to_string_lossy());
        let name = fname.as_deref().unwrap_or("source");
        working_set.add_file(name, contents)
    };

    let new_span = working_set.get_span_for_file(file_id);

    // Reuse when scoped-ness matches and free vars still bind to these VarIds. An unscoped block's
    // names are bound again where they're missing, as in `do { source x.nu }; source x.nu`.
    if use_block_cache {
        for cached in working_set.blocks_with_span_newest_first(new_span) {
            if cached_block_reusable(working_set, &cached, scoped) {
                if let Some(names) = &cached.bound_names {
                    working_set.bind_names(names);
                }
                return cached;
            }
        }
    }

    // Only blocks created by this parse. Older delta entries already have captures.
    let first_new_delta_block = working_set.delta.blocks.len();
    // A bracket table recorded for the file serves only this parse (see `lex_file`).
    let bracket_tables = working_set.bracket_tables.len();

    // An unscoped parse declares the file's names in the current scope frame; what it bound there
    // decides where the block can be reused (see `cached_block_reusable`).
    let frame_before = (!scoped).then(|| working_set.delta.last_scope_frame().clone());

    let mut output = {
        let (output, err) = lex_file(working_set, new_span, &[], &[], false);
        if let Some(err) = err {
            working_set.error(err)
        }

        let mut block = parse_block(working_set, &output, new_span, scoped, false, None);
        block.module_file = working_set.module_file();
        if let Some(frame_before) = &frame_before {
            block.bound_names = working_set.names_bound_since(frame_before).map(Arc::new);
        }
        Arc::new(block)
    };
    working_set.bracket_tables.truncate(bracket_tables);

    // Top level `Block`s are compiled eagerly, as they don't have a parent which would cause them
    // to be compiled later.
    if working_set.parse_errors.is_empty() {
        compile_block(working_set, Arc::make_mut(&mut output));
    }

    let mut seen = SeenVars::default();
    // Every block this parse created is walked at most once.
    let mut seen_blocks = HashMap::with_capacity(
        working_set
            .delta
            .blocks
            .len()
            .saturating_sub(first_new_delta_block),
    );

    let mut captures = CaptureList::default();
    match discover_captures_in_closure(
        working_set,
        &output,
        &mut seen,
        &mut seen_blocks,
        &mut captures,
    ) {
        Ok(_) => {
            Arc::make_mut(&mut output).captures = captures.captures;
        }
        Err(err) => working_set.error(err),
    }

    // Also check other blocks that might have been imported during this parse
    let mut errors = vec![];
    let permanent_blocks = working_set.permanent_state.num_blocks();
    for block_idx in first_new_delta_block..working_set.delta.blocks.len() {
        let block_id = BlockId::new(permanent_blocks + block_idx);

        if !seen_blocks.contains_key(&block_id) {
            let mut captures = CaptureList::default();
            let block = &working_set.delta.blocks[block_idx];

            match discover_captures_in_closure(
                working_set,
                block,
                &mut seen,
                &mut seen_blocks,
                &mut captures,
            ) {
                Ok(_) => {
                    seen_blocks.insert(block_id, captures.captures);
                }
                Err(err) => {
                    errors.push(err);
                }
            }
        }
    }
    for err in errors {
        working_set.error(err)
    }

    for (block_id, captures) in seen_blocks.into_iter() {
        // In theory, we should only be updating captures where we have new information
        // the only place where this is possible would be blocks that are newly created
        // by our working set delta. If we ever tried to modify the permanent state, we'd
        // panic (again, in theory, this shouldn't be possible)
        let block = working_set.get_block(block_id);
        let block_captures_empty = block.captures.is_empty();
        // need to check block_id >= working_set.permanent_state.num_blocks()
        // to avoid mutate a block that is in the permanent state.
        // this can happened if user defines a function with recursive call
        // and pipe a variable to the command, e.g:
        // def px [] { if true { 42 } else { px } };    # the block px is saved in permanent state.
        // let x = 3
        // $x | px
        // If we don't guard for `block_id`, it will change captures of `px`, which is
        // already saved in permanent state
        if !captures.is_empty()
            && block_captures_empty
            && block_id.get() >= working_set.permanent_state.num_blocks()
        {
            let block = working_set.get_block_mut(block_id);
            block.captures = captures;
        }
    }

    output
}
