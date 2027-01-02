use nu_protocol::{
    IntoSpanned, RegId, Span, Type, VarId,
    ast::{Block, Call, Expr, Expression},
    engine::StateWorkingSet,
    ir::Instruction,
};

use super::{BlockBuilder, CompileError, RedirectModes, compile_block, compile_expression};

/// Compile a call to `if` as a branch-if
pub(crate) fn compile_if(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    //        %io_reg <- <condition>
    //        collect %io_reg
    //        branch-if %io_reg, TRUE
    //        jump FALSE
    // TRUE:  ...<true_block>...
    //        jump END
    // FALSE: ...<else_expr>... OR drop %io_reg
    // END:
    //
    // Branching on the condition itself, as `while` does, makes a non-bool condition the same
    // "expected bool" type mismatch in both keywords. Collecting it first runs a stream to its
    // end, so a failing command in the condition reports its own error.
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "if".into(),
        span: call.head,
    };

    let (condition, true_block_arg, else_arg) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next()?, iter.next())))
        .ok_or_else(invalid)?;

    let true_block_id = true_block_arg.as_block().ok_or_else(invalid)?;
    let true_block = working_set.get_block(true_block_id);

    let true_label = builder.label(None);
    let false_label = builder.label(None);
    let end_label = builder.label(None);

    // Compile the condition first
    let condition_reg = builder.next_register()?;
    compile_expression(
        working_set,
        builder,
        condition,
        RedirectModes::value(condition.span),
        None,
        condition_reg,
    )?;

    // Branch to the true case, and jump to the false case otherwise.
    builder.push(
        Instruction::Collect {
            src_dst: condition_reg,
        }
        .into_spanned(condition.span),
    )?;
    builder.branch_if(condition_reg, true_label, call.head)?;
    builder.add_comment("if true");
    builder.jump(false_label, call.head)?;
    builder.add_comment("if false");

    // Compile the true case
    builder.set_label(true_label, builder.here())?;
    compile_block(
        working_set,
        builder,
        true_block,
        true,
        redirect_modes.clone(),
        Some(io_reg),
        io_reg,
    )?;

    // Add a jump over the false case
    builder.jump(end_label, else_arg.map(|e| e.span).unwrap_or(call.head))?;
    builder.add_comment("end if");

    // On the else side now, assert that io_reg is still valid
    builder.set_label(false_label, builder.here())?;
    builder.mark_register(io_reg)?;

    if let Some(else_arg) = else_arg {
        let Expression {
            expr: Expr::Keyword(else_keyword),
            ..
        } = else_arg
        else {
            return Err(invalid());
        };

        if else_keyword.keyword.as_ref() != b"else" {
            return Err(invalid());
        }

        let else_expr = &else_keyword.expr;

        match &else_expr.expr {
            Expr::Block(block_id) => {
                let false_block = working_set.get_block(*block_id);
                compile_block(
                    working_set,
                    builder,
                    false_block,
                    true,
                    redirect_modes,
                    Some(io_reg),
                    io_reg,
                )?;
            }
            _ => {
                // The else case supports bare expressions too, not only blocks
                compile_expression(
                    working_set,
                    builder,
                    else_expr,
                    redirect_modes,
                    Some(io_reg),
                    io_reg,
                )?;
            }
        }
    } else {
        // We don't have an else expression/block, so just set io_reg = Empty
        builder.load_empty(io_reg)?;
    }

    // Set the end label
    builder.set_label(end_label, builder.here())?;

    Ok(())
}

/// Compile a call to `match`
pub(crate) fn compile_match(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    //         %match_reg <- <match_expr>
    //         collect %match_reg
    //         match (pat1), %match_reg, PAT1
    // MATCH2: match (pat2), %match_reg, PAT2
    // FAIL:   drop %io_reg
    //         drop %match_reg
    //         jump END
    // PAT1:   %guard_reg <- <guard_expr>
    //         check-match-guard %guard_reg
    //         not %guard_reg
    //         branch-if %guard_reg, MATCH2
    //         drop %match_reg
    //         <...expr...>
    //         jump END
    // PAT2:   drop %match_reg
    //         <...expr...>
    //         jump END
    // END:
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "match".into(),
        span: call.head,
    };

    let (match_expr, match_block_arg) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next()?)))
        .ok_or_else(invalid)?;

    let match_block = match_block_arg.as_match_block().ok_or_else(invalid)?;

    let match_reg = builder.next_register()?;

    // Evaluate the match expression (patterns will be checked against this).
    compile_expression(
        working_set,
        builder,
        match_expr,
        RedirectModes::value(match_expr.span),
        None,
        match_reg,
    )?;

    // Important to collect it first
    builder.push(Instruction::Collect { src_dst: match_reg }.into_spanned(match_expr.span))?;

    // Generate the `match` instructions. Guards are not used at this stage.
    let mut match_labels = Vec::with_capacity(match_block.len());
    let mut next_labels = Vec::with_capacity(match_block.len());
    let end_label = builder.label(None);

    for arm in match_block {
        let match_label = builder.label(None);
        match_labels.push(match_label);
        builder.r#match(
            arm.pattern.pattern.clone(),
            match_reg,
            match_label,
            arm.pattern.span,
        )?;
        // Also add a label for the next match instruction or failure case
        next_labels.push(builder.label(Some(builder.here())));
    }

    // Match fall-through to jump to the end, if no match
    builder.load_empty(io_reg)?;
    builder.drop_reg(match_reg)?;
    builder.jump(end_label, call.head)?;

    // Generate each of the match expressions. Handle guards here, if present.
    for (index, arm) in match_block.iter().enumerate() {
        let match_label = match_labels[index];
        let next_label = next_labels[index];

        // `io_reg` and `match_reg` are still valid at each of these branch targets
        builder.mark_register(io_reg)?;
        builder.mark_register(match_reg)?;

        // Set the original match instruction target here
        builder.set_label(match_label, builder.here())?;

        // Handle guard, if present
        if let Some(guard) = &arm.guard {
            let guard_reg = builder.next_register()?;
            compile_expression(
                working_set,
                builder,
                guard,
                RedirectModes::value(guard.span),
                None,
                guard_reg,
            )?;
            builder
                .push(Instruction::CheckMatchGuard { src: guard_reg }.into_spanned(guard.span))?;
            builder.push(Instruction::Not { src_dst: guard_reg }.into_spanned(guard.span))?;
            // Branch to the next match instruction if the branch fails to match
            builder.branch_if(
                guard_reg,
                next_label,
                // Span the branch with the next pattern, or the head if this is the end
                match_block
                    .get(index + 1)
                    .map(|next| next.pattern.span)
                    .unwrap_or(call.head),
            )?;
            builder.add_comment("if match guard false");
        }

        // match_reg no longer needed, successful match
        builder.drop_reg(match_reg)?;

        // Execute match right hand side expression
        if let Expr::Block(block_id) = arm.body.expr {
            let block = working_set.get_block(block_id);
            compile_block(
                working_set,
                builder,
                block,
                true,
                redirect_modes.clone(),
                Some(io_reg),
                io_reg,
            )?;
        } else {
            compile_expression(
                working_set,
                builder,
                &arm.body,
                redirect_modes.clone(),
                Some(io_reg),
                io_reg,
            )?;
        }

        // Jump to the end after the match logic is done
        builder.jump(end_label, call.head)?;
        builder.add_comment("end match");
    }

    // Set the end destination
    builder.set_label(end_label, builder.here())?;

    Ok(())
}

/// Compile a call to `let` or `mut`.
///
/// This supports two syntax forms:
/// 1. `let var = expr` - Evaluates expr and stores result in variable (no output)
/// 2. `input | let var` - Uses pipeline input as the value (passes value through)
///
/// Output behavior:
/// - `let x = expr`: stores the value and produces **no output** (Empty)
/// - `input | let x`: stores the value and **passes it through** to the next pipeline element
///
/// # Arguments
/// * `working_set` - The current state working set
/// * `builder` - The IR block builder
/// * `call` - The parsed call to `let` or `mut`
/// * `_redirect_modes` - Output redirection modes (unused)
/// * `input_reg` - Optional register containing pipeline input (for `input | let var` form)
/// * `io_reg` - The I/O register for the operation result
pub(crate) fn compile_let(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    // Case 1: `let var = expr` (no output)
    //   %io_reg <- ...<block>...
    //   store-variable $var, %io_reg
    //   load-empty %io_reg
    //
    // Case 2: `input | let var` (pass through)
    //   collect %input_reg
    //   move %io_reg, %input_reg (if different)
    //   store-variable $var, %io_reg
    //   load-variable %io_reg, $var
    //
    // With a pattern, as in `let {$a, $b} = expr` or `input | let [$a, $b]`, the value is
    // collected and the pattern binds its variables from it in place:
    //   collect %io_reg
    //   destructure (pattern), %io_reg
    //   load-empty %io_reg (only for `let pattern = expr`; the pass-through form keeps the value)
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "let".into(),
        span: call.head,
    };

    let (var_decl_arg, block_arg) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next())))
        .ok_or_else(invalid)?;

    // Handle the two syntax forms:
    // 1. `let var = expr`: compile expr and store result
    // 2. `let var` (no =): use input_reg as the value
    match (block_arg, input_reg) {
        (Some(block_arg), _) => {
            let block_id = block_arg.as_block().ok_or_else(invalid)?;
            let block = working_set.get_block(block_id);

            // Pass the input_reg to the block so expressions like `let x = (str length)`
            // can access the pipeline input from the enclosing context
            compile_block(
                working_set,
                builder,
                block,
                true,
                RedirectModes::value(call.head),
                input_reg,
                io_reg,
            )?;
        }
        (None, Some(input_reg)) => {
            // For `let var` without =, assign the input value
            builder.push(Instruction::Collect { src_dst: input_reg }.into_spanned(call.head))?;
            if input_reg != io_reg {
                builder.push(
                    Instruction::Move {
                        dst: io_reg,
                        src: input_reg,
                    }
                    .into_spanned(call.head),
                )?;
            }
        }
        (None, None) => {
            // If no initial_value and no input_reg, io_reg should already be empty (this shouldn't normally occur)
        }
    }

    if let Expr::Pattern(pattern) = &var_decl_arg.expr {
        // The pass-through form collected its input above.
        if block_arg.is_some() {
            builder.push(Instruction::Collect { src_dst: io_reg }.into_spanned(call.head))?;
        }
        builder.push(
            Instruction::Destructure {
                pattern: Box::new(pattern.pattern.clone()),
                src: io_reg,
            }
            .into_spanned(pattern.span),
        )?;
        builder.add_comment("let");
        if block_arg.is_some() {
            builder.load_empty(io_reg)?;
        }
        return Ok(());
    }

    let var_id = var_decl_arg.as_var().ok_or_else(invalid)?;

    // If the variable is annotated with type `glob`, convert the value to
    // a `Glob` (expandable) *before* storing.  We use `GlobFrom { no_expand: false }`
    // so the stored Value::Glob behaves like a glob literal and will expand at
    // runtime (e.g. `let g: glob = "*.toml"; ls $g` should expand).  This
    // mirrors the `into glob` conversion and matches interpreter coercion in
    // `nu-cmd-lang::let` (see tests in `nu-command`).
    if working_set.get_variable(var_id).ty == Type::Glob {
        builder.push(
            Instruction::GlobFrom {
                src_dst: io_reg,
                no_expand: false,
            }
            .into_spanned(call.head),
        )?;
    }

    builder.push(
        Instruction::StoreVariable {
            var_id,
            src: io_reg,
            preserve_metadata: false,
        }
        .into_spanned(call.head),
    )?;
    builder.add_comment("let");

    if block_arg.is_some() {
        // `let var = expr`: suppress output (traditional assignment, no display)
        builder.load_empty(io_reg)?;
    } else {
        // `input | let var`: pass through the assigned value to the next pipeline element
        builder.push(
            Instruction::LoadVariable {
                dst: io_reg,
                var_id,
                preserve_origin: false,
            }
            .into_spanned(call.head),
        )?;
    }

    Ok(())
}

/// Compile a call to `try`, setting an error handler over the evaluated block
pub(crate) fn compile_try(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode (literal block). Instructions marked with a condition are only emitted when
    // the corresponding clause is present. Handlers are pushed outermost first, so that an
    // error in the body reaches `catch` before `finally`:
    //
    //       finally-into  FINALLY, %io_reg          // `finally`
    //       on-error-into ERR, %io_reg              // `catch` (`on-error ERR` when there is neither)
    //       %io_reg <- <...block...> <- %io_reg
    //       try-collect %io_reg                     // `drain-if-end` when there is neither
    //       pop-error-handler                       // `catch`, or neither
    //       begin-finally                           // `finally`
    //       jump FINALLY                            // `catch`, or neither (`jump END` without `finally`)
    // ERR:  clone %err_reg, %io_reg                 // `catch` with a parameter
    //       store-variable $err_var, %err_reg
    //       %io_reg <- <...catch block...> <- %io_reg // set to empty if there is neither
    //       try-collect %io_reg                     // `finally`
    //       begin-finally                           // `finally`
    // FINALLY:                                      // `finally`; unwinding jumps here as well
    //       move %result_reg, %io_reg
    //       clone %io_reg, %result_reg
    //       store-variable $finally_var, %io_reg    // `finally` with a parameter (via a clone)
    //       %io_reg <- <...finally block...> <- %io_reg
    //       drain %io_reg
    //       move %io_reg, %result_reg
    //       end-finally
    // END:
    //
    // with a catch expression that can't be inlined, the ERR section becomes:
    //
    //       push-positional %closure_reg
    //       push-positional %err_reg
    //       call "do", %io_reg
    //
    // where %closure_reg was evaluated before the handlers were pushed.
    //
    // `try-collect` leaves an external whose stderr has its own pipe (the next command is
    // `complete`, `ignore`, `save` or `tee`) as a stream. %result_reg keeps that stream, so the
    // next command still gets its stderr, and `clone` gives `finally` its stdout as a value.
    //
    // A call that returns its error as a value for such a command is still the `try`'s error:
    // `try-collect` and `drain-if-end` raise it, so the handlers run. If only `finally` handles
    // it, `end-finally` puts it back in %io_reg as a value for the next command.
    //
    // At runtime, `begin-finally` swaps the `finally` handler for a "running" marker, and
    // `end-finally` pops that marker. When control unwinds into the `finally` block instead (an
    // error, `return`, `exit`, `break`, or `continue`), the evaluator does the swap itself and
    // resumes the unwinding at `end-finally`.
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "try".into(),
        span: call.head,
    };

    let (try_block, catch_or_finally, finally) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next(), iter.next())))
        .ok_or_else(invalid)?;

    let try_block_id = try_block.as_block().ok_or_else(invalid)?;
    let block = working_set.get_block(try_block_id);

    let (catch_expr, finally_expr) = {
        let catch_or_finally = catch_or_finally
            .map(|expr| expr.as_keyword_with_name().ok_or_else(invalid))
            .transpose()?;

        let finally = finally
            .map(|expr| expr.as_keyword_with_name().ok_or_else(invalid))
            .transpose()?;

        match (catch_or_finally, finally) {
            (None, None) => (None, None),
            (Some((b"catch", catch_expr)), None) => (Some(catch_expr), None),
            (Some((b"finally", finally_expr)), None) => (None, Some(finally_expr)),
            (Some((b"catch", catch_expr)), Some((b"finally", finally_expr))) => {
                (Some(catch_expr), Some(finally_expr))
            }
            _ => {
                // Should be unreachable
                return Err(invalid());
            }
        }
    };

    let catch_span = catch_expr.map(|e| e.span).unwrap_or(call.head);

    let err_label = builder.label(None);
    let finally_label = builder.label(None);
    let end_label = builder.label(None);

    // We have two ways of executing `catch`: if it was provided as a literal, we can inline it.
    // Otherwise, we have to evaluate the expression and keep it as a register, and then call `do`.
    enum CatchType<'a> {
        Block {
            block: &'a Block,
            var_id: Option<VarId>,
        },
        Closure {
            closure_reg: RegId,
        },
    }

    let catch_type = catch_expr
        .map(|catch_expr| match catch_expr.as_block() {
            Some(block_id) => {
                let block = working_set.get_block(block_id);
                let var_id = block.signature.get_positional(0).and_then(|v| v.var_id);
                Ok(CatchType::Block { block, var_id })
            }
            None => {
                // We have to compile the catch_expr and use it as a closure
                let closure_reg = builder.next_register()?;
                compile_expression(
                    working_set,
                    builder,
                    catch_expr,
                    RedirectModes::value(catch_expr.span),
                    None,
                    closure_reg,
                )?;
                Ok(CatchType::Closure { closure_reg })
            }
        })
        .transpose()?;

    struct FinallyInfo<'a> {
        block: &'a Block,
        var_id: Option<VarId>,
    }
    let finally_type = finally_expr
        .map(|finally_expr| match finally_expr.as_block() {
            Some(block_id) => {
                let block = working_set.get_block(block_id);
                let var_id = block.signature.get_positional(0).and_then(|v| v.var_id);
                Ok(FinallyInfo { block, var_id })
            }
            None => Err(invalid()),
        })
        .transpose()?;

    let has_finally = finally_type.is_some();
    // A plain `try { }` still needs an error handler so that `try { 1 / 0 }` swallows the error.
    // `try { } finally { }` does not: the error is meant to propagate after `finally` runs.
    let pushed_error_handler = catch_type.is_some() || !has_finally;

    // Push the handlers. `finally` always captures into `io_reg` so that the register holds a
    // well-defined value (the error, or empty) when unwinding enters the block.
    if has_finally {
        builder.push(
            Instruction::FinallyInto {
                index: finally_label.0,
                dst: io_reg,
            }
            .into_spanned(call.head),
        )?;
        builder.add_comment("try");
    }
    if pushed_error_handler {
        if catch_type.is_some() {
            builder.push(
                Instruction::OnErrorInto {
                    index: err_label.0,
                    dst: io_reg,
                }
                .into_spanned(call.head),
            )?;
        } else {
            builder.push(Instruction::OnError { index: err_label.0 }.into_spanned(call.head))?;
        }
        if !has_finally {
            builder.add_comment("try");
        }
    }

    // Compile the block. Both handlers are live while it runs.
    builder.begin_try(usize::from(has_finally) + usize::from(pushed_error_handler));
    compile_block(
        working_set,
        builder,
        block,
        true,
        redirect_modes.clone(),
        Some(io_reg),
        io_reg,
    )?;

    // Successful case:
    // - pop the error handler
    if has_finally || catch_type.is_some() {
        // For `catch` clause and `finally` clause, we need to know if the `try` block
        // runs successfully first, so we need to collect the output first to check if there
        // is an error.
        builder.push(Instruction::TryCollect { src_dst: io_reg }.into_spanned(call.head))?;
    } else {
        // `DrainIfEnd` needs the output destination to decide whether to drain the stream.
        if let Some(mode) = redirect_modes.out {
            builder.push(mode.map(|mode| Instruction::RedirectOut { mode }))?;
        }

        if let Some(mode) = redirect_modes.err {
            builder.push(mode.map(|mode| Instruction::RedirectErr { mode }))?;
        }

        builder.push(Instruction::DrainIfEnd { src: io_reg }.into_spanned(call.head))?;
    }

    if pushed_error_handler {
        builder.push(Instruction::PopErrorHandler.into_spanned(call.head))?;
    }
    builder.end_try()?;

    if has_finally {
        builder.push(Instruction::BeginFinally.into_spanned(call.head))?;
    }

    if pushed_error_handler {
        // Jump over the error handler
        builder.jump(
            if has_finally {
                finally_label
            } else {
                end_label
            },
            catch_span,
        )?;

        // This is the error handler
        builder.set_label(err_label, builder.here())?;

        // Mark out register as likely not clean - state in error handler is not well defined
        builder.mark_register(io_reg)?;

        // The error handler was popped on the way here, but the `finally` handler still stands.
        builder.begin_try(usize::from(has_finally));
        match catch_type {
            Some(CatchType::Block { block, var_id }) => {
                if let Some(var_id) = var_id {
                    // Take a copy of the error as $err, since it will also be input
                    let err_reg = builder.next_register()?;
                    builder.push(
                        Instruction::Clone {
                            dst: err_reg,
                            src: io_reg,
                        }
                        .into_spanned(catch_span),
                    )?;
                    builder.push(
                        Instruction::StoreVariable {
                            var_id,
                            src: err_reg,
                            preserve_metadata: false,
                        }
                        .into_spanned(catch_span),
                    )?;
                }
                // Compile the block, now that the variable is set
                compile_block(
                    working_set,
                    builder,
                    block,
                    true,
                    redirect_modes,
                    Some(io_reg),
                    io_reg,
                )?;
            }
            Some(CatchType::Closure { closure_reg }) => {
                compile_closure_call(working_set, builder, call, io_reg, closure_reg, catch_span)?
            }
            None => {
                // Just set out to empty.
                builder.load_empty(io_reg)?;
            }
        }
        builder.end_try()?;

        if has_finally {
            // `finally` must not start until the `catch` block has finished producing its output.
            builder.push(Instruction::TryCollect { src_dst: io_reg }.into_spanned(call.head))?;
            builder.push(Instruction::BeginFinally.into_spanned(call.head))?;
        }
    }

    // This is the finally part. Whether we succeeded or not, control ends up here.
    if let Some(finally_part) = finally_type {
        builder.set_label(finally_label, builder.here())?;
        builder.mark_register(io_reg)?;

        // Only the running marker of this `finally` is on the handler stack while it runs.
        builder.begin_try(1);

        // Preserve the value produced by `try`/`catch`: `finally` can observe a copy of it
        // but its own pipeline result should not replace the overall `try` expression result.
        // The original is kept rather than the copy, so a passed-on external keeps its stderr.
        let preserved_result_reg = builder.next_register()?;
        builder.push(
            Instruction::Move {
                dst: preserved_result_reg,
                src: io_reg,
            }
            .into_spanned(call.head),
        )?;
        builder.push(
            Instruction::Clone {
                dst: io_reg,
                src: preserved_result_reg,
            }
            .into_spanned(call.head),
        )?;
        if let Some(var_id) = finally_part.var_id {
            let value_reg = builder.clone_reg(preserved_result_reg, call.head)?;
            builder.push(
                Instruction::StoreVariable {
                    var_id,
                    src: value_reg,
                    preserve_metadata: false,
                }
                .into_spanned(call.head),
            )?;
        }
        compile_block(
            working_set,
            builder,
            finally_part.block,
            true,
            // The next command gets the preserved result, not the output of this block.
            RedirectModes::default(),
            Some(io_reg),
            io_reg,
        )?;
        // Finish the last pipeline and raise its errors, as `;` does for the ones before.
        builder.drain_statement(io_reg, call.head)?;
        builder.push(
            Instruction::Move {
                dst: io_reg,
                src: preserved_result_reg,
            }
            .into_spanned(call.head),
        )?;
        builder.end_try()?;
        builder.push(Instruction::EndFinally.into_spanned(call.head))?;
    }

    builder.set_label(end_label, builder.here())?;

    Ok(())
}

fn compile_closure_call(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    io_reg: RegId,
    closure_reg: RegId,
    span: Span,
) -> Result<(), CompileError> {
    // We should call `do`. Error will be in io_reg
    let do_decl_id =
        working_set
            .find_decl(b"do")
            .ok_or_else(|| CompileError::MissingRequiredDeclaration {
                decl_name: "do".into(),
                span: call.head,
            })?;

    // Take a copy of io_reg, because we pass it both as an argument and input
    builder.mark_register(io_reg)?;
    let arg_reg = builder.next_register()?;
    builder.push(
        Instruction::Clone {
            dst: arg_reg,
            src: io_reg,
        }
        .into_spanned(span),
    )?;

    // Push the closure and the argument
    builder.push(Instruction::PushPositional { src: closure_reg }.into_spanned(span))?;
    builder.push(Instruction::PushPositional { src: arg_reg }.into_spanned(span))?;

    // Call `$err | do $closure $arg`
    builder.push(
        Instruction::Call {
            decl_id: do_decl_id,
            src_dst: io_reg,
        }
        .into_spanned(span),
    )?;

    Ok(())
}

/// Compile a call to `loop` (via `jump`)
pub(crate) fn compile_loop(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    //       drop %io_reg
    // LOOP: %io_reg <- ...<block>...
    //       drain %io_reg          (skipped when the block ends by loading nothing)
    //       jump %LOOP
    // END:  drop %io_reg
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "loop".into(),
        span: call.head,
    };

    let block_id = call
        .positional_iter()
        .next()
        .and_then(Expression::as_block)
        .ok_or_else(invalid)?;
    let block = working_set.get_block(block_id);

    let loop_ = builder.begin_loop();
    builder.load_empty(io_reg)?;

    builder.set_label(loop_.continue_label, builder.here())?;

    compile_block(
        working_set,
        builder,
        block,
        true,
        RedirectModes::default(),
        None,
        io_reg,
    )?;

    // Drain the output, just like for a semicolon
    builder.drain_statement(io_reg, call.head)?;

    builder.jump(loop_.continue_label, call.head)?;
    builder.add_comment("loop");

    builder.set_label(loop_.break_label, builder.here())?;
    builder.end_loop(loop_)?;

    // State of %io_reg is not necessarily well defined here due to control flow, so make sure it's
    // empty.
    builder.mark_register(io_reg)?;
    builder.load_empty(io_reg)?;

    Ok(())
}

/// Compile a call to `while`, via branch instructions
pub(crate) fn compile_while(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    // LOOP:  %io_reg <- <condition>
    //        branch-if %io_reg, TRUE
    //        jump FALSE
    // TRUE:  %io_reg <- ...<block>...
    //        drain %io_reg          (skipped when the block ends by loading nothing)
    //        jump LOOP
    // FALSE: drop %io_reg
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "while".into(),
        span: call.head,
    };

    let (cond_arg, block_arg) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next()?)))
        .ok_or_else(invalid)?;

    let block_id = block_arg.as_block().ok_or_else(invalid)?;
    let block = working_set.get_block(block_id);

    let loop_ = builder.begin_loop();
    builder.set_label(loop_.continue_label, builder.here())?;

    let true_label = builder.label(None);

    compile_expression(
        working_set,
        builder,
        cond_arg,
        RedirectModes::value(call.head),
        None,
        io_reg,
    )?;

    // Collect the condition first, as `if` does, so a failing command in it reports its own error.
    builder.push(Instruction::Collect { src_dst: io_reg }.into_spanned(cond_arg.span))?;
    builder.branch_if(io_reg, true_label, call.head)?;
    builder.add_comment("while");
    builder.jump(loop_.break_label, call.head)?;
    builder.add_comment("end while");

    builder.load_empty(io_reg)?;

    builder.set_label(true_label, builder.here())?;

    compile_block(
        working_set,
        builder,
        block,
        true,
        RedirectModes::default(),
        None,
        io_reg,
    )?;

    // Drain the result, just like for a semicolon
    builder.drain_statement(io_reg, call.head)?;

    builder.jump(loop_.continue_label, call.head)?;
    builder.add_comment("while");

    builder.set_label(loop_.break_label, builder.here())?;
    builder.end_loop(loop_)?;

    // State of %io_reg is not necessarily well defined here due to control flow, so make sure it's
    // empty.
    builder.mark_register(io_reg)?;
    builder.load_empty(io_reg)?;

    Ok(())
}

/// Compile a call to `for` (via `iterate`)
pub(crate) fn compile_for(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    //       %stream_reg <- <in_expr>
    // LOOP: iterate %io_reg, %stream_reg, END
    //       store-variable $var, %io_reg    (`destructure (pattern), %io_reg` for a pattern)
    //       %io_reg <- <...block...>
    //       drain %io_reg          (skipped when the block ends by loading nothing)
    //       jump LOOP
    // END:  drop %io_reg
    let invalid = || CompileError::InvalidKeywordCall {
        keyword: "for".into(),
        span: call.head,
    };

    let (var_decl_arg, in_arg, block_arg) = Some(call.positional_iter())
        .and_then(|mut iter| Some((iter.next()?, iter.next()?, iter.next()?)))
        .ok_or_else(invalid)?;

    // Each value goes into the loop variable, or a pattern, as in `for {$name, $size} in (ls)`,
    // binds its variables from it.
    let bind = match &var_decl_arg.expr {
        Expr::Pattern(pattern) => Instruction::Destructure {
            pattern: Box::new(pattern.pattern.clone()),
            src: io_reg,
        },
        _ => Instruction::StoreVariable {
            var_id: var_decl_arg.as_var().ok_or_else(invalid)?,
            src: io_reg,
            preserve_metadata: false,
        },
    };
    let in_expr = in_arg.as_keyword().ok_or_else(invalid)?;
    let block_id = block_arg.as_block().ok_or_else(invalid)?;
    let block = working_set.get_block(block_id);

    // Ensure io_reg is marked so we don't use it
    builder.load_empty(io_reg)?;

    let stream_reg = builder.next_register()?;

    compile_expression(
        working_set,
        builder,
        in_expr,
        RedirectModes::caller(in_expr.span),
        None,
        stream_reg,
    )?;

    // Set up loop state
    let loop_ = builder.begin_loop();
    builder.set_label(loop_.continue_label, builder.here())?;

    // This gets a value from the stream each time it's executed
    // io_reg basically will act as our scratch register here
    builder.push(
        Instruction::Iterate {
            dst: io_reg,
            stream: stream_reg,
            end_index: loop_.break_label.0,
        }
        .into_spanned(call.head),
    )?;
    builder.add_comment("for");

    builder.push(bind.into_spanned(var_decl_arg.span))?;

    builder.load_empty(io_reg)?;

    // Do the body of the block
    compile_block(
        working_set,
        builder,
        block,
        true,
        RedirectModes::default(),
        None,
        io_reg,
    )?;

    // Drain the output, just like for a semicolon
    builder.drain_statement(io_reg, call.head)?;

    // Loop back to iterate to get the next value
    builder.jump(loop_.continue_label, call.head)?;

    // Set the end of the loop
    builder.set_label(loop_.break_label, builder.here())?;
    builder.end_loop(loop_)?;

    // We don't need stream_reg anymore, after the loop
    // io_reg may or may not be empty, so be sure it is
    builder.free_register(stream_reg)?;
    builder.mark_register(io_reg)?;
    builder.load_empty(io_reg)?;

    Ok(())
}

/// Compile a call to `break`.
pub(crate) fn compile_break(
    _working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    if !builder.is_in_loop() {
        return Err(CompileError::NotInALoop {
            msg: "'break' can only be used inside a loop".to_string(),
            span: Some(call.head),
        });
    }
    builder.load_empty(io_reg)?;
    builder.push_break(call.head)?;
    builder.add_comment("break");
    Ok(())
}

/// Compile a call to `continue`.
pub(crate) fn compile_continue(
    _working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    if !builder.is_in_loop() {
        return Err(CompileError::NotInALoop {
            msg: "'continue' can only be used inside a loop".to_string(),
            span: Some(call.head),
        });
    }
    builder.load_empty(io_reg)?;
    builder.push_continue(call.head)?;
    builder.add_comment("continue");
    Ok(())
}

/// Compile a call to `return` as a `return-early` instruction.
///
/// This is not strictly necessary, but it is more efficient.
pub(crate) fn compile_return(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    _input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode:
    //
    // %io_reg <- <arg_expr>
    // return-early %io_reg
    if let Some(arg_expr) = call.positional_iter().next() {
        compile_expression(
            working_set,
            builder,
            arg_expr,
            RedirectModes::value(arg_expr.span),
            None,
            io_reg,
        )?;
    } else {
        builder.load_empty(io_reg)?;
    }

    // This is distinct from the terminal `return` instruction: it runs pending `finally`
    // handlers, and flags the result as an early return. Custom command and closure calls clear
    // that flag; top-level file evaluation reads it (e.g. so a top-level `return` in a script
    // prevents `main` from running).
    builder.push(Instruction::ReturnEarly { src: io_reg }.into_spanned(call.head))?;

    // io_reg is supposed to remain allocated
    builder.load_empty(io_reg)?;

    Ok(())
}

/// Compile a call to `collect` as a `CheckedCollect` instruction.
///
/// This makes it possible to check pipefail exit status when calling the
/// `collect` command.
pub(crate) fn compile_collect(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    _redirect_modes: RedirectModes,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Pseudocode (no closure argument):
    //
    // checked-collect %io_reg
    //
    // With closure argument:
    //
    // checked-collect %io_reg
    // %closure_reg <- <arg expr>
    // clone %arg_reg, %io_reg
    // push-positional %closure_reg
    // push-positional %arg_reg
    // call "do", %io_reg

    builder.push(Instruction::CheckedCollect { src_dst: io_reg }.into_spanned(call.head))?;

    if let Some(arg_expr) = call.positional_iter().next() {
        // We have to compile the expression into a closure,
        // then compile a closure call
        let closure_reg = builder.next_register()?;
        compile_expression(
            working_set,
            builder,
            arg_expr,
            RedirectModes::value(arg_expr.span),
            None,
            closure_reg,
        )?;
        compile_closure_call(
            working_set,
            builder,
            call,
            io_reg,
            closure_reg,
            arg_expr.span,
        )?;
    }

    Ok(())
}
