use nu_protocol::{
    ENV_VARIABLE_ID, IntoSpanned, RegId, Span, Spanned, Value, VarId,
    ast::{
        Assignment, Boolean, CellPath, Expr, Expression, Math, Operator, PathMember, Pattern,
        Traverse,
    },
    engine::StateWorkingSet,
    ir::{Instruction, Literal, VarBinaryOp},
};
use std::ops::ControlFlow;

use crate::env::is_automatic_env_var;

use super::{
    BlockBuilder, CompileError, RedirectModes, compile_expression, expression::is_read_at_most_once,
};

/// Compile a binary operation (arithmetic, comparison, boolean, or assignment).
///
/// # Arguments
/// * `working_set` - The state working set for symbol resolution
/// * `builder` - The IR block builder
/// * `lhs` - Left-hand side expression
/// * `op` - The operator with span information
/// * `rhs` - Right-hand side expression
/// * `span` - Span for the entire binary operation
/// * `in_reg` - Optional input register for `$in` variable access in subexpressions
/// * `out_reg` - Output register for the result
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_binary_op(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    lhs: &Expression,
    op: Spanned<Operator>,
    rhs: &Expression,
    span: Span,
    in_reg: Option<RegId>,
    out_reg: RegId,
) -> Result<(), CompileError> {
    if let Operator::Assignment(assign_op) = op.item {
        if let Some(decomposed_op) = decompose_assignment(assign_op) {
            if let Some((var_id, var_span, path)) = updatable_var(working_set, lhs, rhs) {
                // Apply the operator to the variable where it is, so that adding to a list or
                // string doesn't copy it each time
                compile_expression(
                    working_set,
                    builder,
                    rhs,
                    RedirectModes::value(rhs.span),
                    in_reg.filter(|_| rhs.has_in_variable(working_set)),
                    out_reg,
                )?;
                builder.push(
                    Instruction::UpdateVarBinaryOp {
                        update: Box::new(VarBinaryOp {
                            var_id,
                            var_span,
                            path: path.to_vec(),
                            op: decomposed_op.into_spanned(op.span),
                        }),
                        rhs: out_reg,
                    }
                    .into_spanned(span),
                )?;
                return builder.load_literal(out_reg, Literal::Nothing.into_spanned(op.span));
            }

            // Compiling an assignment that uses a binary op with the existing value
            compile_binary_op(
                working_set,
                builder,
                lhs,
                decomposed_op.into_spanned(op.span),
                rhs,
                span,
                in_reg,
                out_reg,
            )?;
        } else {
            // Compiling a plain assignment, where the current left-hand side value doesn't matter
            let start = builder.here();
            compile_expression(
                working_set,
                builder,
                rhs,
                RedirectModes::value(rhs.span),
                None,
                out_reg,
            )?;
            if let Some(var_id) = lhs.as_bare_var()
                && is_read_at_most_once(working_set, var_id, rhs)
                && !sources_file(working_set, rhs)
            {
                builder.take_variable_since(start, var_id);
            }
        }

        compile_assignment(working_set, builder, lhs, op.span, out_reg)?;

        // Load out_reg with Nothing, as that's the result of an assignment
        builder.load_literal(out_reg, Literal::Nothing.into_spanned(op.span))
    } else {
        // Not an assignment: just do the binary op
        let lhs_reg = out_reg;

        // Pass in_reg to lhs if it uses $in
        let lhs_in_reg = in_reg.filter(|_| lhs.has_in_variable(working_set));

        compile_expression(
            working_set,
            builder,
            lhs,
            RedirectModes::value(lhs.span),
            lhs_in_reg,
            lhs_reg,
        )?;

        match op.item {
            // `and` / `or` are short-circuiting, use `match` to avoid running the RHS if LHS is
            // the correct value. Be careful to support and/or on non-boolean values
            Operator::Boolean(bool_op @ Boolean::And)
            | Operator::Boolean(bool_op @ Boolean::Or) => {
                // `and` short-circuits on false, and `or` short-circuits on true.
                let short_circuit_value = match bool_op {
                    Boolean::And => false,
                    Boolean::Or => true,
                    Boolean::Xor => unreachable!(),
                };

                // Before match against lhs_reg, it's important to collect it first to get a concrete value if there is a subexpression.
                builder.push(Instruction::Collect { src_dst: lhs_reg }.into_spanned(lhs.span))?;
                // Short-circuit to return `lhs_reg`. `match` op does not consume `lhs_reg`.
                let short_circuit_label = builder.label(None);
                builder.r#match(
                    Pattern::Value(Value::bool(short_circuit_value, op.span)),
                    lhs_reg,
                    short_circuit_label,
                    op.span,
                )?;

                // If the match failed then this was not the short-circuit value, so we have to run
                // the RHS expression
                let rhs_reg = builder.next_register()?;

                // Pass in_reg to rhs if it uses $in. But if in_reg aliases lhs_reg (which can
                // happen because lhs_reg == out_reg), the rhs compilation might `drop` it while
                // following a `drop_input` path, which would clobber the live lhs value. Clone it
                // in that case so the rhs gets its own droppable input register.
                let rhs_in_reg = match in_reg {
                    Some(in_reg) if rhs.has_in_variable(working_set) => {
                        if in_reg == lhs_reg {
                            Some(builder.clone_reg(in_reg, rhs.span)?)
                        } else {
                            Some(in_reg)
                        }
                    }
                    _ => None,
                };

                compile_expression(
                    working_set,
                    builder,
                    rhs,
                    RedirectModes::value(rhs.span),
                    rhs_in_reg,
                    rhs_reg,
                )?;

                // It may seem intuitive that we can just return RHS here, but we do have to
                // actually execute the binary-op in case this is not a boolean
                builder.push(
                    Instruction::BinaryOp {
                        lhs_dst: lhs_reg,
                        op: Operator::Boolean(bool_op),
                        rhs: rhs_reg,
                    }
                    .into_spanned(op.span),
                )?;

                // In either the short-circuit case or other case, the result is in lhs_reg =
                // out_reg
                builder.set_label(short_circuit_label, builder.here())?;
            }
            _ => {
                let rhs_reg = builder.next_register()?;

                // Pass in_reg to rhs if it uses $in. See the and/or branch above for why we may
                // need to clone in_reg when it aliases lhs_reg.
                let rhs_in_reg = match in_reg {
                    Some(in_reg) if rhs.has_in_variable(working_set) => {
                        if in_reg == lhs_reg {
                            Some(builder.clone_reg(in_reg, rhs.span)?)
                        } else {
                            Some(in_reg)
                        }
                    }
                    _ => None,
                };

                compile_expression(
                    working_set,
                    builder,
                    rhs,
                    RedirectModes::value(rhs.span),
                    rhs_in_reg,
                    rhs_reg,
                )?;

                builder.push(
                    Instruction::BinaryOp {
                        lhs_dst: lhs_reg,
                        op: op.item,
                        rhs: rhs_reg,
                    }
                    .into_spanned(op.span),
                )?;
            }
        }

        if lhs_reg != out_reg {
            builder.push(
                Instruction::Move {
                    dst: out_reg,
                    src: lhs_reg,
                }
                .into_spanned(op.span),
            )?;
        }

        builder.push(Instruction::Span { src_dst: out_reg }.into_spanned(span))?;

        Ok(())
    }
}

/// The variable a compound assignment can update in place, with its span and the path to update in
/// it, if `lhs` is a mutable variable or a field of one.
///
/// `$x += ($x = 5; 1)` uses the value from before the inner assignment, so the variable has to be
/// loaded first if `rhs` assigns to it as well.
fn updatable_var<'a>(
    working_set: &StateWorkingSet,
    lhs: &'a Expression,
    rhs: &Expression,
) -> Option<(VarId, Span, &'a [PathMember])> {
    let (var, path) = match &lhs.expr {
        Expr::FullCellPath(full_path) => (&full_path.head, full_path.tail.as_slice()),
        _ => (lhs, [].as_slice()),
    };
    let var_id = var.as_bare_var()?;
    if var_id == ENV_VARIABLE_ID
        || !working_set.get_variable(var_id).mutable
        || sources_file(working_set, rhs)
    {
        return None;
    }
    let assigned_in_rhs = rhs.find_map(working_set, &|expr| match &expr.expr {
        Expr::BinaryOp(target, op, _)
            if matches!(op.expr, Expr::Operator(Operator::Assignment(_)))
                && assigns_to(target, var_id) =>
        {
            ControlFlow::Break(Some(()))
        }
        _ => ControlFlow::Continue(()),
    });
    assigned_in_rhs
        .is_none()
        .then_some((var_id, var.span, path))
}

/// Whether assigning to `target` changes the variable, including `$x.field` and `[$x, $y]`
fn assigns_to(target: &Expression, var_id: VarId) -> bool {
    match &target.expr {
        Expr::Var(id) => *id == var_id,
        Expr::FullCellPath(path) => assigns_to(&path.head, var_id),
        Expr::AssignmentPattern(pattern) => pattern.variables().contains(&var_id),
        _ => false,
    }
}

/// Whether `expr` runs a file with `source`. That runs on the same stack, so the file can use the
/// variables here, but its block isn't part of the expression.
pub(crate) fn sources_file(working_set: &StateWorkingSet, expr: &impl Traverse) -> bool {
    expr.find_map(working_set, &|expr| match &expr.expr {
        Expr::Call(call) if call.get_parser_info("block_id").is_some() => {
            ControlFlow::Break(Some(()))
        }
        _ => ControlFlow::Continue(()),
    })
    .is_some()
}

/// The equivalent plain operator to use for an assignment, if any
pub(crate) fn decompose_assignment(assignment: Assignment) -> Option<Operator> {
    match assignment {
        Assignment::Assign => None,
        Assignment::AddAssign => Some(Operator::Math(Math::Add)),
        Assignment::SubtractAssign => Some(Operator::Math(Math::Subtract)),
        Assignment::MultiplyAssign => Some(Operator::Math(Math::Multiply)),
        Assignment::DivideAssign => Some(Operator::Math(Math::Divide)),
        Assignment::ConcatenateAssign => Some(Operator::Math(Math::Concatenate)),
    }
}

/// Compile assignment of the value in a register to a left-hand expression
pub(crate) fn compile_assignment(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    lhs: &Expression,
    assignment_span: Span,
    rhs_reg: RegId,
) -> Result<(), CompileError> {
    match lhs.expr {
        Expr::Var(var_id) => {
            // Double check that the variable is supposed to be mutable
            if !working_set.get_variable(var_id).mutable {
                return Err(CompileError::AssignmentRequiresMutableVar { span: lhs.span });
            }

            builder.push(
                Instruction::StoreVariable {
                    var_id,
                    src: rhs_reg,
                    preserve_metadata: false,
                }
                .into_spanned(assignment_span),
            )?;
            Ok(())
        }
        Expr::FullCellPath(ref path) => match (&path.head, &path.tail) {
            (
                Expression {
                    expr: Expr::Var(var_id),
                    ..
                },
                _,
            ) if *var_id == ENV_VARIABLE_ID => {
                // This will be an assignment to an environment variable.
                let Some(PathMember::String { val: key, .. }) = path.tail.first() else {
                    return Err(CompileError::CannotReplaceEnv { span: lhs.span });
                };

                // Some env vars can't be set by Nushell code.
                if is_automatic_env_var(key) {
                    return Err(CompileError::AutomaticEnvVarSetManually {
                        envvar_name: key.into(),
                        span: lhs.span,
                    });
                }

                let key_data = builder.data(key)?;

                let val_reg = if path.tail.len() > 1 {
                    // Get the current value of the head and first tail of the path, from env
                    let head_reg = builder.next_register()?;

                    // We could use compile_load_env, but this shares the key data...
                    // Always use optional, because it doesn't matter if it's already there
                    builder.push(
                        Instruction::LoadEnvOpt {
                            dst: head_reg,
                            key: key_data,
                        }
                        .into_spanned(lhs.span),
                    )?;

                    // Default to empty record so we can do further upserts
                    let default_label = builder.label(None);
                    let upsert_label = builder.label(None);
                    builder.branch_if_empty(head_reg, default_label, assignment_span)?;
                    builder.jump(upsert_label, assignment_span)?;

                    builder.set_label(default_label, builder.here())?;
                    builder.load_literal(
                        head_reg,
                        Literal::Record { capacity: 0 }.into_spanned(lhs.span),
                    )?;

                    // Do the upsert on the current value to incorporate rhs
                    builder.set_label(upsert_label, builder.here())?;
                    compile_upsert_cell_path(
                        builder,
                        (&path.tail[1..]).into_spanned(lhs.span),
                        head_reg,
                        rhs_reg,
                        assignment_span,
                    )?;

                    head_reg
                } else {
                    // Path has only one tail, so we don't need the current value to do an upsert,
                    // just set it directly to rhs
                    rhs_reg
                };

                // Finally, store the modified env variable
                builder.push(
                    Instruction::StoreEnv {
                        key: key_data,
                        src: val_reg,
                    }
                    .into_spanned(assignment_span),
                )?;
                Ok(())
            }
            (_, tail) if tail.is_empty() => {
                // If the path tail is empty, we can really just treat this as if it were an
                // assignment to the head
                compile_assignment(working_set, builder, &path.head, assignment_span, rhs_reg)
            }
            (
                Expression {
                    expr: Expr::Var(var_id),
                    ..
                },
                _,
            ) => {
                // Assignment to a mutable variable's field - optimize with in-place mutation
                if !working_set.get_variable(*var_id).mutable {
                    return Err(CompileError::AssignmentRequiresMutableVar { span: lhs.span });
                }

                // Load cell path literal
                let cell_path_reg = builder.literal(
                    Literal::CellPath(Box::new(CellPath {
                        members: path.tail.clone(),
                    }))
                    .into_spanned(path.head.span),
                )?;

                // Mutate the variable in-place on the stack
                builder.push(
                    Instruction::UpdateVarCellPath {
                        var_id: *var_id,
                        cell_path: cell_path_reg,
                        new_value: rhs_reg,
                    }
                    .into_spanned(assignment_span),
                )?;

                Ok(())
            }
            _ => {
                // Just a normal assignment to some path
                let head_reg = builder.next_register()?;

                // Compile getting current value of the head expression
                compile_expression(
                    working_set,
                    builder,
                    &path.head,
                    RedirectModes::value(path.head.span),
                    None,
                    head_reg,
                )?;

                // Upsert the tail of the path into the old value of the head expression
                compile_upsert_cell_path(
                    builder,
                    path.tail.as_slice().into_spanned(lhs.span),
                    head_reg,
                    rhs_reg,
                    assignment_span,
                )?;

                // Now compile the assignment of the updated value to the head
                compile_assignment(working_set, builder, &path.head, assignment_span, head_reg)
            }
        },
        // `[$a, $b] = [$b, $a]`: bind the pattern's variables from the collected value.
        Expr::AssignmentPattern(ref pattern) => {
            for var_id in pattern.variables() {
                if !working_set.get_variable(var_id).mutable {
                    return Err(CompileError::AssignmentRequiresMutableVar { span: lhs.span });
                }
            }
            builder
                .push(Instruction::Collect { src_dst: rhs_reg }.into_spanned(assignment_span))?;
            builder.push(
                Instruction::Destructure {
                    pattern: Box::new(pattern.pattern.clone()),
                    src: rhs_reg,
                }
                .into_spanned(pattern.span),
            )?;
            Ok(())
        }
        Expr::Garbage => Err(CompileError::Garbage { span: lhs.span }),
        _ => Err(CompileError::AssignmentRequiresVar { span: lhs.span }),
    }
}

/// Compile an upsert-cell-path instruction, with known literal members
pub(crate) fn compile_upsert_cell_path(
    builder: &mut BlockBuilder,
    members: Spanned<&[PathMember]>,
    src_dst: RegId,
    new_value: RegId,
    span: Span,
) -> Result<(), CompileError> {
    let path_reg = builder.literal(
        Literal::CellPath(
            CellPath {
                members: members.item.to_vec(),
            }
            .into(),
        )
        .into_spanned(members.span),
    )?;
    builder.push(
        Instruction::UpsertCellPath {
            src_dst,
            path: path_reg,
            new_value,
        }
        .into_spanned(span),
    )?;
    Ok(())
}

/// Compile the correct sequence to get an environment variable + follow a path on it
pub(crate) fn compile_load_env(
    builder: &mut BlockBuilder,
    span: Span,
    path: &[PathMember],
    out_reg: RegId,
) -> Result<(), CompileError> {
    match path {
        [] => builder.push(
            Instruction::LoadVariable {
                dst: out_reg,
                var_id: ENV_VARIABLE_ID,
                preserve_origin: false,
            }
            .into_spanned(span),
        )?,
        [PathMember::Int { span, .. }, ..] => {
            return Err(CompileError::AccessEnvByInt { span: *span });
        }
        [
            PathMember::String {
                val: key, optional, ..
            },
            tail @ ..,
        ] => {
            let key = builder.data(key)?;

            builder.push(if *optional {
                Instruction::LoadEnvOpt { dst: out_reg, key }.into_spanned(span)
            } else {
                Instruction::LoadEnv { dst: out_reg, key }.into_spanned(span)
            })?;

            if !tail.is_empty() {
                let path = builder.literal(
                    Literal::CellPath(Box::new(CellPath {
                        members: tail.to_vec(),
                    }))
                    .into_spanned(span),
                )?;
                builder.push(
                    Instruction::FollowCellPath {
                        src_dst: out_reg,
                        path,
                    }
                    .into_spanned(span),
                )?;
            }
        }
    }
    Ok(())
}
