use super::{BlockBuilder, CompileError, RedirectModes, compile_expression, keyword::*};
use crate::{DEFERRED_ARGUMENTS_PARSER_INFO, HELP_DECL_ID_PARSER_INFO};
use nu_protocol::{
    DeclId, IntoSpanned, RegId, Span, Spanned, Type,
    ast::{Argument, Call, Comparison, Expr, Expression, ExternalArgument, FlagRef, Operator},
    engine::{ENV_VARIABLE_ID, IN_VARIABLE_ID, NU_VARIABLE_ID, StateWorkingSet},
    ir::{DataSlice, Instruction, Literal, ParserInfo},
};

pub(crate) fn compile_call(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    redirect_modes: RedirectModes,
    input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // Handle dynamic percent builtin dispatch: `%($cmd)` or `%$cmd`.
    // The parser stored the head expression in parser_info as a placeholder.
    // Rewrite this call as `run-internal <head-expr> ...args`, mirroring how
    // `compile_external_call` rewrites dynamic external calls to `run-external`. The parser info
    // tells `run-internal` to bind the arguments, which the parser read without a signature.
    if let Some(head_expr) = call.parser_info.get("percent_forced_builtin") {
        let run_internal_id = working_set.find_decl(b"run-internal").ok_or_else(|| {
            CompileError::MissingRequiredDeclaration {
                decl_name: "run-internal".into(),
                span: call.head,
            }
        })?;

        let mut new_call = Call::new(call.head);
        new_call.decl_id = run_internal_id;
        new_call
            .arguments
            .push(Argument::Positional(head_expr.clone()));
        for arg in &call.arguments {
            new_call.arguments.push(arg.clone());
        }
        new_call.set_parser_info(
            DEFERRED_ARGUMENTS_PARSER_INFO.to_string(),
            Expression::new_unknown(Expr::Bool(true), call.head, Type::Bool),
        );

        return compile_call(
            working_set,
            builder,
            &new_call,
            redirect_modes,
            input_reg,
            io_reg,
        );
    }

    let decl = working_set.get_decl(call.decl_id);

    // Check if this call has --help - if so, just redirect to `help`.
    // Known externs are wrappers around another program, so a matching flag belongs to that
    // program; their own documentation is available through `help <name>`.
    // FIXME: This `<cmd> --help` -> `help <name>` rewrite is a historical detour that
    // resolves by name again. A future cleanup could theoretically render docs directly from
    // `call.decl_id` while still preserving custom `help` overrides.
    // An alias that ends in a value flag leaves that value empty when `--help` follows
    // (`fill_alias_flag_value`), so that call shows nushell's help even for a known extern.
    let flag_without_value = || {
        let signature = decl.signature();
        call.named_iter().any(|(long, short, value)| {
            let flag = match short.as_ref().and_then(|short| short.item.chars().next()) {
                Some(short) if long.item.is_empty() => signature.get_short_flag(short),
                _ => signature.get_long_flag(&long.item),
            };
            value.is_none() && flag.is_some_and(|flag| flag.arg.is_some())
        })
    };
    if call.named_iter().any(|(name, _, _)| name.item == "help")
        && (!decl.is_known_external() || flag_without_value())
    {
        let resolved_help_decl = Some(call.decl_id);

        let decl_name = decl.name();
        // A command can be in scope by several names (`use spam; use spam prefix`), so the name
        // it was called by comes first. An alias is called by a name that isn't the command's.
        let name_in_scope = || {
            let called_by = working_set.get_span_contents(call.head);
            let name = if working_set.find_decl(called_by) == Some(call.decl_id) {
                Some(called_by)
            } else {
                working_set.find_decl_name(call.decl_id)
            };
            name.and_then(|name| std::str::from_utf8(name).ok())
                .unwrap_or(decl_name) // fall back to decl's name
        };
        // Prefer the overlay-visible name (e.g. "spam prefix" for module-qualified lookups).
        // However, if the block's own signature name was rewritten (e.g. "main" → "script.nu"
        // for script files), the overlay may contain *multiple* keys for the same DeclId,
        // making `find_decl_name` non-deterministic.  In that case, use the authoritative
        // block signature name instead.
        let name = if let Some(block_id) = decl.block_id() {
            let block_sig_name = working_set.get_block(block_id).signature.name.as_str();
            if block_sig_name != decl_name {
                // Block signature was intentionally rewritten; use the canonical block name.
                block_sig_name
            } else {
                name_in_scope()
            }
        } else {
            name_in_scope()
        };
        return compile_help(
            working_set,
            builder,
            name.into_spanned(call.head),
            resolved_help_decl,
            io_reg,
        );
    }

    // Try to figure out if this is a keyword call like `if`, and handle those specially
    if decl.is_keyword() {
        match decl.name() {
            "if" => {
                return compile_if(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "match" => {
                return compile_match(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "const" | "export const" => {
                // This differs from the behavior of the const command, which adds the const value
                // to the stack. Since `load-variable` also checks `engine_state` for the variable
                // and will get a const value though, is it really necessary to do that?
                return builder.load_empty(io_reg);
            }
            "alias" | "export alias" | "type" | "export type" => {
                // Alias and type alias do nothing at run time
                return builder.load_empty(io_reg);
            }
            "let" | "mut" => {
                return compile_let(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "collect" => {
                return compile_collect(working_set, builder, call, redirect_modes, io_reg);
            }
            "try" => {
                return compile_try(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "loop" => {
                return compile_loop(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "while" => {
                return compile_while(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "for" => {
                return compile_for(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "break" => {
                return compile_break(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "continue" => {
                return compile_continue(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "return" => {
                return compile_return(
                    working_set,
                    builder,
                    call,
                    redirect_modes,
                    input_reg,
                    io_reg,
                );
            }
            "def" | "export def" => {
                return builder.load_empty(io_reg);
            }
            _ => (),
        }
    }

    // Special handling for builtin commands that have direct IR equivalents.
    // `unlet` never goes through `Command::run`; see `compile_unlet`.
    if decl.name() == "unlet" {
        return compile_unlet(working_set, builder, call, io_reg);
    }

    // `metadata $var` needs the variable's definition span, not the use-site span.
    let preserve_var_origin = decl.name() == "metadata";

    // It's important that we evaluate the args first before trying to set up the argument
    // state for the call.
    //
    // We could technically compile anything that isn't another call safely without worrying about
    // the argument state, but we'd have to check all of that first and it just isn't really worth
    // it.
    enum CompiledArg<'a> {
        Positional(RegId, Span),
        Named(FlagRef<'a>, Option<RegId>, Span, bool),
        Spread(RegId, Span),
    }

    let mut compiled_args = vec![];
    // Collect any earlier argument that may still hold a lazy stream or running child process
    // before evaluating a later argument, so call arguments run strictly left-to-right (#17478).
    let last_expr_arg = call.arguments.iter().rposition(|arg| arg.expr().is_some());

    for (idx, arg) in call.arguments.iter().enumerate() {
        let arg_reg = arg
            .expr()
            .map(|expr| {
                let arg_reg = builder.next_register()?;

                // Bare variables for `metadata` load with origin span preserved.
                if preserve_var_origin && let Some(var_id) = expr.as_bare_var() {
                    builder.push(
                        Instruction::LoadVariable {
                            dst: arg_reg,
                            var_id,
                            preserve_origin: true,
                        }
                        .into_spanned(expr.span),
                    )?;
                    return Ok(arg_reg);
                }

                // A bare word such as `($d)/*` that goes to an external command
                if let Expr::GlobInterpolation(exprs, _) = &expr.expr
                    && let [first, rest @ ..] = exprs.as_slice()
                    && working_set.get_span_contents(expr.span).starts_with(b"(")
                    && (decl.name() == "run-external" || decl.signature().allows_unknown_args)
                {
                    compile_external_glob(working_set, builder, first, rest, expr.span, arg_reg)?;
                    return Ok(arg_reg);
                }

                compile_expression(
                    working_set,
                    builder,
                    expr,
                    RedirectModes::value(arg.span()),
                    None,
                    arg_reg,
                )?;

                if last_expr_arg.is_some_and(|last| idx < last) && may_be_lazy_arg(expr) {
                    builder
                        .push(Instruction::Collect { src_dst: arg_reg }.into_spanned(arg.span()))?;
                }

                Ok(arg_reg)
            })
            .transpose()?;

        match arg {
            Argument::Positional(_) | Argument::Unknown(_) => compiled_args.push(
                CompiledArg::Positional(arg_reg.expect("expr() None in non-Named"), arg.span()),
            ),
            Argument::Named((long, short, expr)) => {
                let attached = expr.as_ref().is_some_and(|expr| {
                    working_set.get_span_contents(long.span).starts_with(b"--")
                        && expr.span.start == long.span.end + 1
                        && working_set.get_span_contents(Span::new(long.span.end, expr.span.start))
                            == b"="
                });
                compiled_args.push(CompiledArg::Named(
                    FlagRef::from_named(long, short.as_ref()),
                    arg_reg,
                    arg.span(),
                    attached,
                ));
            }
            Argument::Spread(_) => compiled_args.push(CompiledArg::Spread(
                arg_reg.expect("expr() None in non-Named"),
                arg.span(),
            )),
        }
    }

    // Now that the args are all compiled, set up the call state (argument stack and redirections)
    for arg in compiled_args {
        match arg {
            CompiledArg::Positional(reg, span) => {
                builder.push(Instruction::PushPositional { src: reg }.into_spanned(span))?;
            }
            // The long/short × with-value/bare grid, spelled out once.
            CompiledArg::Named(flag, reg, span, attached) => {
                let instruction = match (flag, reg) {
                    (FlagRef::Long(name), Some(src)) => Instruction::PushNamed {
                        name: builder.data(name)?,
                        src,
                        attached,
                    },
                    (FlagRef::Long(name), None) => Instruction::PushFlag {
                        name: builder.data(name)?,
                    },
                    (FlagRef::Short(short), Some(src)) => Instruction::PushShortNamed {
                        short: builder.data(short)?,
                        src,
                    },
                    (FlagRef::Short(short), None) => Instruction::PushShortFlag {
                        short: builder.data(short)?,
                    },
                };
                builder.push(instruction.into_spanned(span))?;
            }
            CompiledArg::Spread(reg, span) => {
                builder.push(Instruction::AppendRest { src: reg }.into_spanned(span))?;
            }
        }
    }

    // Add any parser info from the call
    for (name, expr) in &call.parser_info {
        let info = ParserInfo::from_expression(name, expr).ok_or_else(|| {
            CompileError::UnexpectedExpression {
                expr_name: format!("parser info `{name}`: {}", expr.expr.description()),
                span: expr.span,
            }
        })?;
        let name = builder.data(name)?;
        let info = Box::new(info);
        builder.push(Instruction::PushParserInfo { name, info }.into_spanned(call.head))?;
    }

    if let Some(mode) = redirect_modes.out {
        builder.push(mode.map(|mode| Instruction::RedirectOut { mode }))?;
    }

    if let Some(mode) = redirect_modes.err {
        builder.push(mode.map(|mode| Instruction::RedirectErr { mode }))?;
    }

    // The state is set up, so we can do the call into io_reg
    if let Some(input_reg) = input_reg
        && input_reg != io_reg
    {
        builder.push(
            Instruction::Move {
                dst: io_reg,
                src: input_reg,
            }
            .into_spanned(call.head),
        )?;
    }
    builder.push(
        Instruction::Call {
            decl_id: call.decl_id,
            src_dst: io_reg,
        }
        .into_spanned(call.head),
    )?;

    Ok(())
}

pub(crate) fn compile_help(
    working_set: &StateWorkingSet<'_>,
    builder: &mut BlockBuilder,
    decl_name: Spanned<&str>,
    resolved_help_decl: Option<DeclId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    let help_command_id =
        working_set
            .find_decl(b"help")
            .ok_or_else(|| CompileError::MissingRequiredDeclaration {
                decl_name: "help".into(),
                span: decl_name.span,
            })?;

    let name_data = builder.data(decl_name.item)?;
    let name_literal = builder.literal(decl_name.map(|_| Literal::String(name_data)))?;

    builder.push(Instruction::PushPositional { src: name_literal }.into_spanned(decl_name.span))?;

    if let Some(resolved_help_decl) = resolved_help_decl {
        let parser_info_name = builder.data(HELP_DECL_ID_PARSER_INFO)?;
        builder.push(
            Instruction::PushParserInfo {
                name: parser_info_name,
                info: Box::new(ParserInfo::DeclId(resolved_help_decl)),
            }
            .into_spanned(decl_name.span),
        )?;
    }

    builder.push(
        Instruction::Call {
            decl_id: help_command_id,
            src_dst: io_reg,
        }
        .into_spanned(decl_name.span),
    )?;

    Ok(())
}

/// Compile an external argument that starts with a subexpression, such as `($d)/*`.
///
/// With an empty or null `$d` that would be the glob `/*`, which expands from the root directory. So
/// the word stays a string when the subexpression at its start gives no text.
pub(crate) fn compile_external_glob(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    first: &Expression,
    rest: &[Expression],
    span: Span,
    out_reg: RegId,
) -> Result<(), CompileError> {
    let rest_reg = builder.next_register()?;
    for (exprs, reg) in [(std::slice::from_ref(first), out_reg), (rest, rest_reg)] {
        let text = Expr::StringInterpolation(exprs.to_vec());
        compile_expression(
            working_set,
            builder,
            &Expression::new_unknown(text, span, Type::String),
            RedirectModes::value(span),
            None,
            reg,
        )?;
    }

    let is_empty = builder.clone_reg(out_reg, span)?;
    let empty = builder.literal(Literal::String(DataSlice::empty()).into_spanned(span))?;
    builder.push(
        Instruction::BinaryOp {
            lhs_dst: is_empty,
            op: Operator::Comparison(Comparison::Equal),
            rhs: empty,
        }
        .into_spanned(span),
    )?;
    builder.push(
        Instruction::StringAppend {
            src_dst: out_reg,
            val: rest_reg,
        }
        .into_spanned(span),
    )?;

    let end = builder.label(None);
    builder.branch_if(is_empty, end, span)?;
    builder.push(
        Instruction::GlobFrom {
            src_dst: out_reg,
            no_expand: false,
        }
        .into_spanned(span),
    )?;
    builder.set_label(end, builder.here())
}

pub(crate) fn compile_external_call(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    head: &Expression,
    args: &[ExternalArgument],
    redirect_modes: RedirectModes,
    input_reg: Option<RegId>,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // A custom `run-external` still wins. An extern of that name calls itself
    // (#11335), so fall back to the built-in, `hide` or not. A hide with no
    // extern still fails.
    let run_external_id = match working_set.find_decl(b"run-external") {
        Some(decl_id) if working_set.get_decl(decl_id).is_known_external() => {
            crate::find_builtin_decl(working_set.permanent_state, "run-external")
        }
        found => found,
    }
    .ok_or(CompileError::RunExternalNotFound { span: head.span })?;

    let mut call = Call::new(head.span);
    call.decl_id = run_external_id;

    call.arguments.push(Argument::Positional(head.clone()));

    for arg in args {
        match arg {
            ExternalArgument::Regular(expr) => {
                call.arguments.push(Argument::Positional(expr.clone()));
            }
            ExternalArgument::Spread(expr) => {
                call.arguments.push(Argument::Spread(expr.clone()));
            }
        }
    }

    compile_call(
        working_set,
        builder,
        &call,
        redirect_modes,
        input_reg,
        io_reg,
    )
}

pub(crate) fn compile_unlet(
    working_set: &StateWorkingSet,
    builder: &mut BlockBuilder,
    call: &Call,
    io_reg: RegId,
) -> Result<(), CompileError> {
    // unlet takes one or more positional arguments which should be variable references
    let mut iter_empty = true;

    // Process each positional argument
    for arg in call.positional_iter() {
        iter_empty = false;

        match arg.as_bare_var() {
            Some(var_id) => {
                let variable = working_set.get_variable(var_id);
                // Prevent deletion of built-in variables that are essential for nushell
                // operation. In a pipeline the parser replaces `$in` with a fresh variable that
                // it names `$in` (see `wrap_expr_with_collect`), which is the built-in too.
                let builtin_name = match var_id {
                    NU_VARIABLE_ID => Some("nu"),
                    ENV_VARIABLE_ID => Some("env"),
                    IN_VARIABLE_ID => Some("in"),
                    nu_protocol::LAST_VARIABLE_ID => Some(nu_protocol::LAST_RESULT_VAR_NAME),
                    _ if variable.name.as_deref() == Some(b"$in") => Some("in"),
                    _ => None,
                };
                if let Some(var_name) = builtin_name {
                    return Err(CompileError::InvalidLiteral {
                        msg: format!("'${var_name}' is a built-in variable and cannot be deleted"),
                        span: arg.span,
                    });
                }

                // The parser already hid a constant for the rest of the block (see
                // `parse_pipeline_element`). A constant isn't on the stack, but dropping it
                // still records the deletion, which `scope variables` reads. nu-cli's cleanup
                // after each source unit skips constants (see `evaluate_parsed_block`).
                builder.push(Instruction::DropVariable { var_id }.into_spanned(call.head))?;
            }
            None => {
                // Argument is not a valid variable reference
                return Err(CompileError::InvalidLiteral {
                    msg: "Argument must be a variable reference like $x".into(),
                    span: arg.span,
                });
            }
        }
    }

    if iter_empty {
        return Err(CompileError::InvalidLiteral {
            msg: "unlet takes at least one argument".into(),
            span: call.head,
        });
    }

    // Load empty value as the result
    builder.load_empty(io_reg)?;
    Ok(())
}

/// Whether evaluating `expr` as a call argument can leave a lazy stream or unwaited child process
/// in its destination register.
fn may_be_lazy_arg(expr: &Expression) -> bool {
    match &expr.expr {
        Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::ValueWithUnit(..)
        | Expr::DateTime(_)
        | Expr::String(_)
        | Expr::RawString(_)
        | Expr::Binary(_)
        | Expr::GlobPattern(..)
        | Expr::Filepath(..)
        | Expr::Directory(..)
        | Expr::Nothing
        | Expr::Closure(_)
        | Expr::Block(_)
        | Expr::Keyword(_)
        | Expr::List(_)
        | Expr::Record(_)
        | Expr::Table(_)
        | Expr::StringInterpolation(_)
        | Expr::GlobInterpolation(..)
        | Expr::CellPath(_) => false,
        // Variables always hold collected values (even `$in` when passed as a call arg).
        _ if expr.as_bare_var().is_some() => false,
        _ => true,
    }
}
