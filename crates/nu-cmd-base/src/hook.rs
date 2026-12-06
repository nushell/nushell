use miette::Result;
use nu_engine::{eval_block, eval_block_with_early_return, redirect_env};
use nu_parser::{parse, parse_fresh};
use nu_protocol::{
    Hooks, PipelineData, PositionalArg, ShellError, Span, Type, Value,
    ast::{Block, Expr, Traverse},
    debugger::WithoutDebug,
    engine::{Closure, CommandType, EngineState, EnvName, Stack, StateWorkingSet},
    report_error::report_parse_error,
    shell_error::generic::GenericError,
};
use std::{collections::HashMap, ops::ControlFlow, sync::Arc};

pub fn eval_env_change_hook(
    env_change_hook: &HashMap<EnvName, Vec<Value>>,
    engine_state: &mut EngineState,
    stack: &mut Stack,
) -> Result<(), ShellError> {
    for (env, hooks) in env_change_hook {
        let before = engine_state.previous_env_vars.get(env);
        let after = stack.get_env_var(engine_state, env.as_str());
        if before != after {
            let before = before.cloned().unwrap_or_default();
            let after = after.cloned().unwrap_or_default();

            let result = eval_event_hooks(
                engine_state,
                stack,
                &[("$before".into(), before), ("$after".into(), after.clone())],
                hooks,
                "env_change",
            );

            // Record the change even when a hook failed, so the failure shows once rather than
            // the hooks running again before every prompt.
            Arc::make_mut(&mut engine_state.previous_env_vars).insert(env.clone(), after);
            result?;
        }
    }

    Ok(())
}

pub fn eval_pre_prompt_hooks(
    engine_state: &mut EngineState,
    stack: &mut Stack,
) -> Result<(), ShellError> {
    let hook = engine_state.get_config().hooks.pre_prompt.clone();
    eval_event_hooks(engine_state, stack, &[], &hook, "pre_prompt")?;

    Ok(())
}

pub fn eval_pre_execution_hooks(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    commandline: impl Into<String>,
) -> Result<(), ShellError> {
    engine_state
        .repl_state
        .lock()
        .expect("repl state mutex")
        .buffer = commandline.into();

    let hook = engine_state.get_config().hooks.pre_execution.clone();
    eval_event_hooks(engine_state, stack, &[], &hook, "pre_execution")?;

    Ok(())
}

pub fn eval_repl_hooks(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    commandline: impl Into<String>,
) -> Result<(), ShellError> {
    engine_state.merge_env(stack)?;

    eval_pre_prompt_hooks(engine_state, stack)?;

    let hook = engine_state.get_config().hooks.env_change.clone();
    eval_env_change_hook(&hook, engine_state, stack)?;

    eval_pre_execution_hooks(engine_state, stack, commandline)
}

/// Run the hooks for a REPL event, whose output nothing reads.
///
/// An external that ends a hook is waited for, so it fails the hook as it would anywhere else in
/// the hook. A failure the hooks don't catch sets `$env.LAST_EXIT_CODE` before it is returned; a
/// failing closure hook's own environment changes, its write of the code among them, are dropped.
fn eval_event_hooks(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    arguments: &[(String, Value)],
    hooks: &[Value],
    hook_name: &str,
) -> Result<(), ShellError> {
    let name = format!("{hook_name} list, recursive");

    hooks
        .iter()
        .try_for_each(
            |hook| match eval_hook(engine_state, stack, None, arguments, hook, &name)? {
                PipelineData::ByteStream(stream, ..) if stream.source().is_external() => {
                    stream.drain()
                }
                _ => Ok(()),
            },
        )
        .inspect_err(|err| stack.set_last_error(err))
}

/// Returns the first non-empty output
pub fn eval_hooks(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    arguments: &[(String, Value)],
    hooks: &[Value],
    hook_name: &str,
) -> Result<PipelineData, ShellError> {
    let name = format!("{hook_name} list, recursive");

    let output = hooks
        .iter()
        .try_fold(None, |prev, hook| -> Result<_, ShellError> {
            let output = eval_hook(engine_state, stack, None, arguments, hook, &name)?;
            let filter = || {
                Some(output).filter(|out| matches!(out, PipelineData::Value(v, _) if !v.is_empty()))
            };
            Ok(prev.or_else(filter))
        })?;

    let ok = output.unwrap_or_else(PipelineData::empty);
    Ok(ok)
}

pub fn eval_hook(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    input: Option<PipelineData>,
    arguments: &[(String, Value)],
    value: &Value,
    hook_name: &str,
) -> Result<PipelineData, ShellError> {
    let span = value.span();
    let output = match value {
        Value::String { val, .. } => {
            eval_string_hook(engine_state, stack, input, arguments, val, span, hook_name)?
        }
        Value::List { vals, .. } => eval_hooks(engine_state, stack, arguments, vals, hook_name)?,
        Value::Record { val, .. } => {
            // Hooks can optionally be a record in this form:
            // {
            //     condition: {|before, after| ... }  # block that evaluates to true/false
            //     code: # block or a string
            // }
            // The condition block will be run to check whether the main hook (in `code`) should be run.
            // If it returns true (the default if a condition block is not specified), the hook should be run.
            let do_run_hook = if let Some(condition) = val.get("condition") {
                let span = condition.span();
                let closure =
                    condition
                        .as_closure()
                        .map_err(|_| ShellError::RuntimeTypeMismatch {
                            expected: Type::Closure,
                            actual: condition.get_type(),
                            span,
                        })?;

                match run_hook(engine_state, stack, closure, None, arguments, span)? {
                    PipelineData::Value(Value::Bool { val, .. }, ..) => val,
                    other => {
                        return Err(ShellError::RuntimeTypeMismatch {
                            expected: Type::Bool,
                            actual: other.get_type(),
                            span: other.span().unwrap_or(span),
                        });
                    }
                }
            } else {
                // always run the hook
                true
            };

            if do_run_hook {
                let Some(follow) = val.get("code") else {
                    return Err(ShellError::CantFindColumn {
                        col_name: "code".into(),
                        span: Some(span),
                        src_span: span,
                    });
                };
                let source_span = follow.span();
                match follow {
                    Value::String { val, .. } => eval_string_hook(
                        engine_state,
                        stack,
                        input,
                        arguments,
                        val,
                        span,
                        hook_name,
                    )?,
                    Value::Closure { val, .. } => {
                        run_hook(engine_state, stack, val, input, arguments, source_span)?
                    }
                    other => {
                        return Err(ShellError::RuntimeTypeMismatch {
                            expected: Type::custom("string or closure"),
                            actual: other.get_type(),
                            span: source_span,
                        });
                    }
                }
            } else {
                PipelineData::empty()
            }
        }
        Value::Closure { val, .. } => run_hook(engine_state, stack, val, input, arguments, span)?,
        other => {
            return Err(ShellError::RuntimeTypeMismatch {
                expected: Type::custom("string, closure, record, or list"),
                actual: other.get_type(),
                span: other.span(),
            });
        }
    };

    engine_state.merge_env(stack)?;

    Ok(output)
}

/// Parses `code` as a hook, binds `arguments` as variables, and evaluates it on `stack`.
fn eval_string_hook(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    input: Option<PipelineData>,
    arguments: &[(String, Value)],
    code: &str,
    span: Span,
    hook_name: &str,
) -> Result<PipelineData, ShellError> {
    let cache_eligible = hook_name == "display_output"
        && arguments.is_empty()
        && code == Hooks::DEFAULT_DISPLAY_OUTPUT;

    if cache_eligible && let Some(cached) = engine_state.display_output_cache() {
        return eval_block::<WithoutDebug>(
            engine_state,
            // Clear pipe redirections, so the hook's output goes where a statement's would.
            &mut stack.push_redirection(None, None),
            cached,
            input.unwrap_or_else(PipelineData::empty),
        )
        .map(|p| p.body);
    }

    let (block, delta, vars, is_stock) = {
        let mut working_set = StateWorkingSet::new(engine_state);

        let vars = arguments
            .iter()
            .map(|(name, val)| {
                let var_id = working_set.add_variable(
                    name.as_bytes().to_vec(),
                    val.span(),
                    Type::Any,
                    false,
                );
                (var_id, val.clone())
            })
            .collect::<Vec<_>>();

        let block = if cache_eligible {
            parse_fresh(
                &mut working_set,
                Some("display_output hook"),
                code.as_bytes(),
                false,
            )
        } else {
            parse(
                &mut working_set,
                Some(&format!("{hook_name} hook")),
                code.as_bytes(),
                false,
            )
        };

        if let Some(err) = working_set.parse_errors.first() {
            report_parse_error(Some(stack), &working_set, err);
            return Err(ShellError::Generic(GenericError::new(
                format!("Failed to run {hook_name} hook"),
                "source code has errors",
                span,
            )));
        }

        let is_stock = cache_eligible && is_stock_display_output(&block, &working_set);
        (block, working_set.render(), vars, is_stock)
    };

    let epoch_before = engine_state.decl_scope_epoch();
    engine_state.merge_delta(delta)?;
    if is_stock && engine_state.decl_scope_epoch() == epoch_before {
        engine_state.set_display_output_cache(Arc::clone(&block));
    }

    let var_ids = vars
        .into_iter()
        .map(|(var_id, val)| {
            stack.add_var(var_id, val);
            var_id
        })
        .collect::<Vec<_>>();

    let result = eval_block::<WithoutDebug>(
        engine_state,
        // Clear pipe redirections, so the hook's output goes where a statement's would.
        &mut stack.push_redirection(None, None),
        &block,
        input.unwrap_or_else(PipelineData::empty),
    )
    .map(|p| p.body);

    for var_id in var_ids {
        stack.remove_var(var_id);
    }

    result
}

/// Returns `true` iff `block` is a clean, capture-free stock parse of
/// [`Hooks::DEFAULT_DISPLAY_OUTPUT`] whose command heads resolve to stock `if`, `term size`,
/// and `table` (with no `table -e` override) and whose AST contains only the expected
/// expression kinds with empty `Call::parser_info`.
fn is_stock_display_output(block: &Block, working_set: &StateWorkingSet) -> bool {
    if !working_set.parse_errors.is_empty()
        || !working_set.compile_errors.is_empty()
        || block.ir_block.is_none()
        || !block.captures.is_empty()
    {
        return false;
    }

    let find_stock_decl = |name: &[u8], expected_type: CommandType, expected_name: &str| {
        let decl_id = working_set.find_decl(name)?;
        let decl = working_set.get_decl(decl_id);
        (decl.command_type() == expected_type && decl.name() == expected_name).then_some(decl_id)
    };

    let Some(if_id) = find_stock_decl(b"if", CommandType::Keyword, "if") else {
        return false;
    };
    let Some(term_size_id) = find_stock_decl(b"term size", CommandType::Builtin, "term size")
    else {
        return false;
    };
    let Some(table_id) = find_stock_decl(b"table", CommandType::Builtin, "table") else {
        return false;
    };
    if working_set.find_decl(b"table -e").is_some() {
        return false;
    }

    block
        .find_map(working_set, &|expr| match &expr.expr {
            Expr::Call(call) => {
                if !call.parser_info.is_empty()
                    || ![if_id, term_size_id, table_id].contains(&call.decl_id)
                {
                    ControlFlow::Break(Some(()))
                } else {
                    ControlFlow::Continue(())
                }
            }
            Expr::Block(_)
            | Expr::Subexpression(_)
            | Expr::Keyword(_)
            | Expr::FullCellPath(_)
            | Expr::BinaryOp(..)
            | Expr::Operator(_)
            | Expr::Int(_) => ControlFlow::Continue(()),
            _ => ControlFlow::Break(Some(())),
        })
        .is_none()
}

fn run_hook(
    engine_state: &EngineState,
    stack: &mut Stack,
    closure: &Closure,
    optional_input: Option<PipelineData>,
    arguments: &[(String, Value)],
    span: Span,
) -> Result<PipelineData, ShellError> {
    let block = engine_state.get_closure_block(closure, span)?;

    let input = optional_input.unwrap_or_else(PipelineData::empty);

    let mut callee_stack = stack
        .captures_to_stack_preserve_out_dest(closure.captures.clone())
        .reset_pipes();

    for (idx, PositionalArg { var_id, .. }) in
        block.signature.required_positional.iter().enumerate()
    {
        if let Some(var_id) = var_id {
            if let Some(arg) = arguments.get(idx) {
                callee_stack.add_var(*var_id, arg.1.clone())
            } else {
                return Err(ShellError::IncompatibleParametersSingle {
                    msg: "This hook block has too many parameters".into(),
                    span,
                });
            }
        }
    }

    let pipeline_data = eval_block_with_early_return::<WithoutDebug>(
        engine_state,
        &mut callee_stack,
        block,
        input,
    )?
    .body;

    if let PipelineData::Value(Value::Error { error, .. }, _) = pipeline_data {
        return Err(*error);
    }

    // If all went fine, preserve the environment of the called block
    redirect_env(engine_state, stack, &callee_stack);

    Ok(pipeline_data)
}
