use std::{fs::File, sync::Arc};

use nu_path::{dots::expand_ndots_safe, expand_path, expand_path_with, expand_tilde};
#[cfg(feature = "os")]
use nu_protocol::{ByteStreamSource, process::check_exit_status_future};
use nu_protocol::{
    CompareTypes, DeclId, ENV_VARIABLE_ID, Flag, IntoPipelineData, IntoSpanned, LabeledError,
    ListStream, OutDest, PipelineData, PipelineExecutionData, PositionalArg, Range, Record, RegId,
    ShellError, Signals, Signature, Span, Spanned, Type, TypeSet, Value, VarId,
    ast::{Bits, Block, Boolean, CellPath, Comparison, Math, Operator, PathMember},
    combined_type_string,
    debugger::{DebugContext, WithDebug, WithoutDebug},
    engine::{
        Argument, Closure, EngineState, EnvName, ErrorHandler, PatternMismatch, Redirection, Stack,
        StateWorkingSet, TryHandler, env_var_eq,
    },
    ir::{Call, CallBuilder, DataSlice, Instruction, IrBlock, Literal, RedirectMode, VarBinaryOp},
    shell_error::{
        eval_block_with_input::EvalBlockWithInputError, generic::GenericError, io::IoError,
    },
};
use nu_utils::SharedCow;

use crate::env::{convert_env_var, is_automatic_env_var, var};
use crate::{
    convert_env_vars, eval_block_with_early_return,
    named_flags::{check_switch_value, normalize_engine_arguments},
    redirect_env,
};

/// For `def --wrapped` and `known extern` rest params (`SyntaxShape::ExternalArgument`), convert
/// non-glob `Value::Glob` values to `Value::String`, expanding tilde and ndots in the process.
/// This mirrors what `run-external` does in `eval_external_arguments`, so that `$args | to nuon`
/// returns expanded paths instead of the raw `~` / `...` tokens, while also ensuring that plain
/// bare-word strings (e.g. `test`) are reported as strings rather than globs.
fn expand_external_glob_arg(val: Value) -> Value {
    if let Value::Glob {
        val: ref s,
        no_expand,
        internal_span,
        ..
    } = val
        && !no_expand
        && !nu_glob::is_glob(s)
    {
        let expanded = expand_ndots_safe(expand_tilde(s.as_str()));
        return Value::string(expanded.to_string_lossy().into_owned(), internal_span);
    }
    val
}

pub fn eval_ir_block<D: DebugContext>(
    engine_state: &EngineState,
    stack: &mut Stack,
    block: &Block,
    input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    // Rust does not check recursion limits outside of const evaluation.
    // But nu programs run in the same process as the shell.
    // To prevent a stack overflow in user code from crashing the shell,
    // we limit the recursion depth of function calls.
    // Read the stack's config so `$env.config.recursion_limit` set earlier in the same script
    // applies. Borrowing avoids the `Arc` clone `Stack::get_config` does on this hot path.
    let config = stack.config.as_deref().unwrap_or(&engine_state.config);
    let maximum_call_stack_depth: u64 = config.recursion_limit as u64;
    if stack.recursion_count > maximum_call_stack_depth {
        return Err(ShellError::RecursionLimitReached {
            recursion_limit: maximum_call_stack_depth,
            span: block.span,
        });
    }

    // Whole-block locals (closures / custom commands / top-level script).
    let pushed_scope = if let Some(bindings) = &block.scope_bindings {
        stack.push_scope_bindings(bindings.clone());
        true
    } else {
        false
    };

    // Install this IR block's inlined-scope regions; restore any outer IR state on leave
    // so nested `eval_ir_block` (e.g. custom command call) does not clobber the caller.
    let saved_regions = std::mem::take(&mut stack.ir_scope_regions);
    let saved_pc = stack.ir_instruction_index.take();

    let result = eval_ir_block_inner::<D>(engine_state, stack, block, input);

    stack.ir_scope_regions = saved_regions;
    stack.ir_instruction_index = saved_pc;
    if pushed_scope {
        stack.pop_scope_bindings();
    }
    result
}

fn eval_ir_block_inner<D: DebugContext>(
    engine_state: &EngineState,
    stack: &mut Stack,
    block: &Block,
    input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    if let Some(ir_block) = &block.ir_block {
        D::enter_block(engine_state, block);

        stack.ir_scope_regions = ir_block.scope_regions.clone();
        stack.ir_instruction_index = None;

        let args_base = stack.arguments.get_base();
        let error_handler_base = stack.error_handlers.get_base();

        // Allocate and initialize registers. I've found that it's not really worth trying to avoid
        // the heap allocation here by reusing buffers - our allocator is fast enough
        let mut registers = Vec::with_capacity(ir_block.register_count as usize);
        for _ in 0..ir_block.register_count {
            registers.push(PipelineExecutionData::empty());
        }

        // Initialize file storage.
        let mut files = vec![None; ir_block.file_count as usize];

        // Filled in by the first record literal, so blocks without one don't allocate it.
        let mut record_items = Vec::new();

        let result = eval_ir_block_impl::<D>(
            &mut EvalContext {
                engine_state,
                stack,
                data: &ir_block.data,
                block_span: &block.span,
                args_base,
                error_handler_base,
                finally_resumes: vec![],
                redirect_out: None,
                redirect_err: None,
                matches: vec![],
                registers: &mut registers[..],
                files: &mut files[..],
                record_items: &mut record_items,
            },
            ir_block,
            input,
        );

        stack.error_handlers.leave_frame(error_handler_base);
        stack.arguments.leave_frame(args_base);
        stack.ir_instruction_index = None;

        D::leave_block(engine_state, block);

        result
    } else {
        // FIXME blocks having IR should not be optional
        let error = if let Some(span) = block.span {
            ShellError::Generic(
                GenericError::new(
                    "Can't evaluate block in IR mode",
                    "block is missing compiled representation",
                    span,
                )
                .with_help("the IrBlock is probably missing due to a compilation error"),
            )
        } else {
            ShellError::Generic(
                GenericError::new_internal(
                    "Can't evaluate block in IR mode",
                    "block is missing compiled representation",
                )
                .with_help("the IrBlock is probably missing due to a compilation error"),
            )
        };
        Err(error)
    }
}

/// All of the pointers necessary for evaluation
struct EvalContext<'a> {
    engine_state: &'a EngineState,
    stack: &'a mut Stack,
    data: &'a Arc<[u8]>,
    /// The span of the block
    block_span: &'a Option<Span>,
    /// Base index on the argument stack to reset to after a call
    args_base: usize,
    /// Base index on the error handler stack to reset to after a call
    error_handler_base: usize,
    /// One entry per `finally` block that is currently running in this frame (innermost last):
    /// the control flow it interrupted and has to resume at `end-finally`, or `None` if it was
    /// entered by falling through from `try`/`catch`. Mirrors the [`TryHandler::RunningFinally`]
    /// markers on the handler stack.
    finally_resumes: Vec<Option<Unwind>>,
    /// State set by redirect-out
    redirect_out: Option<Redirection>,
    /// State set by redirect-err
    redirect_err: Option<Redirection>,
    /// Scratch space to use for `match`
    matches: Vec<(VarId, Value)>,
    /// Intermediate pipeline data storage used by instructions, indexed by RegId
    registers: &'a mut [PipelineExecutionData],
    /// Holds open files used by redirections
    files: &'a mut [Option<Arc<File>>],
    /// The items added so far to the record literal being built in each register. Used to point
    /// duplicate-key errors at the item that brought the key in. Empty until the first record
    /// literal, then one entry per register.
    record_items: &'a mut Vec<Vec<RecordLiteralItem>>,
}

/// One item of a record literal under construction: a `key: value` pair or a spread.
#[derive(Clone, Copy)]
struct RecordLiteralItem {
    /// Length of the record after this item was added. Records keep insertion order, so this is
    /// enough to tell which item added the key at a given index.
    end: usize,
    /// The source of the item: `key: value`, `...expr`, or a table cell. Used for the
    /// "field first defined here" label.
    span: Span,
    /// Whether the item was a spread. A duplicate of a key it added gets the spread help.
    is_spread: bool,
}

impl<'a> EvalContext<'a> {
    /// Find the item that added `key` to the record literal being built in `reg`.
    fn record_item_of_key(
        &self,
        reg: RegId,
        record: &Record,
        key: &str,
    ) -> Option<RecordLiteralItem> {
        let index = record.index_of(key)?;
        let items = self.record_items.get(reg.get() as usize)?;
        items
            .get(items.partition_point(|item| item.end <= index))
            .copied()
    }

    /// Remember the item that was just added to the record literal being built in `reg`.
    fn push_record_item(&mut self, reg: RegId, end: usize, span: Span, is_spread: bool) {
        if self.record_items.is_empty() {
            self.record_items
                .resize_with(self.registers.len(), Vec::new);
        }
        self.record_items[reg.get() as usize].push(RecordLiteralItem {
            end,
            span,
            is_spread,
        });
    }

    /// Replace the contents of a register with a new value
    #[inline]
    fn put_reg(&mut self, reg_id: RegId, new_value: PipelineExecutionData) {
        // log::trace!("{reg_id} <- {new_value:?}");
        self.registers[reg_id.get() as usize] = new_value;
    }

    /// Replace the contents of a register with a value.
    ///
    /// This is the most common register write, so it updates the register in place instead of
    /// building a new [`PipelineExecutionData`] and dropping the old one.
    #[inline]
    fn put_value(&mut self, reg_id: RegId, value: Value) {
        let reg = &mut self.registers[reg_id.get() as usize];
        reg.body = PipelineData::value(value, None);
        #[cfg(feature = "os")]
        reg.exit.clear();
        reg.early_return = false;
    }

    /// Borrow the contents of a register.
    #[inline]
    fn borrow_reg(&self, reg_id: RegId) -> &PipelineData {
        &self.registers[reg_id.get() as usize]
    }

    /// Borrow the contents of a register mutably.
    #[cfg(feature = "os")]
    #[inline]
    fn borrow_reg_mut(&mut self, reg_id: RegId) -> &mut PipelineData {
        &mut self.registers[reg_id.get() as usize]
    }

    /// Replace the contents of a register with `Empty` and then return the value that it contained
    #[inline]
    fn take_reg(&mut self, reg_id: RegId) -> PipelineExecutionData {
        // log::trace!("<- {reg_id}");
        std::mem::replace(
            &mut self.registers[reg_id.get() as usize],
            PipelineExecutionData::empty(),
        )
    }

    /// Clone data from a register. Must be collected first.
    fn clone_reg(&mut self, reg_id: RegId, error_span: Span) -> Result<PipelineData, ShellError> {
        // NOTE: here just clone the inner PipelineData
        // it's suitable for current usage.
        match &self.registers[reg_id.get() as usize].body {
            PipelineData::Empty => Ok(PipelineData::empty()),
            PipelineData::Value(val, meta) => Ok(PipelineData::value(val.clone(), meta.clone())),
            _ => Err(ShellError::IrEvalError {
                msg: "Must collect to value before using instruction that clones from a register"
                    .into(),
                span: Some(error_span),
            }),
        }
    }

    /// Clone a value from a register. Must be collected first.
    fn clone_reg_value(&mut self, reg_id: RegId, fallback_span: Span) -> Result<Value, ShellError> {
        match self.clone_reg(reg_id, fallback_span)? {
            PipelineData::Empty => Ok(Value::nothing(fallback_span)),
            PipelineData::Value(val, _) => Ok(val),
            _ => unreachable!("clone_reg should never return stream data"),
        }
    }

    /// Take and implicitly collect a register to a value
    ///
    /// It doesn't check exit status when collecting.
    fn collect_reg(&mut self, reg_id: RegId, fallback_span: Span) -> Result<Value, ShellError> {
        // NOTE: collect_reg is used to collect the reg to a variable.
        // So it's good to pick the inner PipelineData directly, and drop the ExitStatus queue.
        // The register is emptied in place rather than replaced, since this runs for most
        // instructions.
        let reg = &mut self.registers[reg_id.get() as usize];
        #[cfg(feature = "os")]
        reg.exit.clear();
        reg.early_return = false;
        let body = std::mem::replace(&mut reg.body, PipelineData::empty());
        let span = body.span().unwrap_or(fallback_span);
        body.into_value(span)
    }

    /// Get a string from data or produce evaluation error if it's invalid UTF-8
    fn get_str(&self, slice: DataSlice, error_span: Span) -> Result<&'a str, ShellError> {
        std::str::from_utf8(&self.data[slice]).map_err(|_| ShellError::IrEvalError {
            msg: format!("data slice does not refer to valid UTF-8: {slice:?}"),
            span: Some(error_span),
        })
    }
}

/// Eval an IR block on the provided slice of registers.
fn eval_ir_block_impl<D: DebugContext>(
    ctx: &mut EvalContext<'_>,
    ir_block: &IrBlock,
    input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    if !ctx.registers.is_empty() {
        ctx.registers[0] = PipelineExecutionData::from(input);
    }

    // Program counter, starts at zero.
    let mut pc = 0;

    while pc < ir_block.instructions.len() {
        let instruction = &ir_block.instructions[pc];
        let span = &ir_block.spans[pc];

        // So `scope` can match inlined keyword-body bindings via ScopeRegion.
        ctx.stack.ir_instruction_index = Some(pc);

        D::enter_instruction(ctx.engine_state, ctx.stack, ir_block, pc, ctx.registers);

        let result = eval_instruction::<D>(ctx, instruction, span);

        D::leave_instruction(
            ctx.engine_state,
            ctx.stack,
            ir_block,
            pc,
            ctx.registers,
            result.as_ref().err(),
        );

        // Control flow that leaves the current `try` body goes through `unwind`, which runs the
        // handlers in order and either lands on one of them or leaves the block.
        let unwind = match result {
            Ok(InstructionResult::Continue) => {
                pc += 1;
                continue;
            }
            Ok(InstructionResult::Branch(next_pc)) => {
                pc = next_pc;
                continue;
            }
            Ok(InstructionResult::Return(reg_id)) => return Ok(ctx.take_reg(reg_id)),
            Ok(InstructionResult::ReturnEarly(reg_id)) => {
                // The data is flagged as an early return. The nearest custom command or closure
                // call clears that flag; top-level file evaluation reads it to skip `main`.
                Unwind::Return(ctx.take_reg(reg_id).with_early_return())
            }
            Ok(InstructionResult::UnwindJump { index, handlers }) => {
                Unwind::Jump { index, handlers }
            }
            Ok(InstructionResult::RaiseErrorValue { error, reg }) => Unwind::ErrorValue {
                error: (*error).into_spanned(*span),
                reg,
            },
            Ok(InstructionResult::EndFinally) => {
                match ctx.stack.error_handlers.pop(ctx.error_handler_base) {
                    Some(TryHandler::RunningFinally) => {}
                    handler => {
                        return Err(ShellError::IrEvalError {
                            msg: format!(
                                "end-finally expected a running finally handler, found {handler:?}"
                            ),
                            span: Some(*span),
                        });
                    }
                }
                match ctx.finally_resumes.pop() {
                    // Entered from `try`/`catch` normally: carry on after the block.
                    Some(None) => {
                        pc += 1;
                        continue;
                    }
                    // An error that reached the end of the `try` as a value goes on as that value
                    // now that `finally` has seen it, as it would without `finally`.
                    Some(Some(Unwind::ErrorValue { error, reg })) => {
                        ctx.put_reg(
                            reg,
                            PipelineExecutionData::from(
                                Value::error(error.item, error.span).into_pipeline_data(),
                            ),
                        );
                        pc += 1;
                        continue;
                    }
                    // Entered by unwinding: pick up where that left off.
                    Some(Some(unwind)) => unwind,
                    None => {
                        return Err(ShellError::IrEvalError {
                            msg: "end-finally without a matching begin-finally".into(),
                            span: Some(*span),
                        });
                    }
                }
            }
            // These block control related errors should be passed through
            Err(err @ (ShellError::Continue { .. } | ShellError::Break { .. })) => {
                return Err(err);
            }
            // `exit --abort` leaves immediately, without running `finally` blocks
            Err(err @ ShellError::Exit { abort: true, .. }) => return Err(err),
            Err(err) => Unwind::Error(err.into_spanned(*span)),
        };

        match unwind_through_handlers(ctx, unwind, *span) {
            Unwound::Branch(next_pc) => pc = next_pc,
            Unwound::Return(result) => return *result,
        }
    }

    // Fell out of the loop, without encountering a Return.
    Err(ShellError::IrEvalError {
        msg: format!(
            "Program counter out of range (pc={pc}, len={len})",
            len = ir_block.instructions.len(),
        ),
        span: *ctx.block_span,
    })
}

/// Control flow that is leaving a `try` body and has to pass through its handlers first.
#[derive(Debug)]
enum Unwind {
    /// An error propagating outward, with the span of the instruction that raised it. This
    /// includes `exit`, which only `finally` handlers get to see.
    Error(Spanned<ShellError>),
    /// An error that reached the end of a `try` body or `catch` block as a value (see
    /// [`raise_error_value`]). Handlers take it like any error, but once a `finally` block is done
    /// with it, `end-finally` puts it back in `reg` as a value instead of unwinding further.
    ErrorValue {
        error: Spanned<ShellError>,
        reg: RegId,
    },
    /// A `return`, carrying its (early-return flagged) value.
    Return(PipelineExecutionData),
    /// A `break` or `continue`: jump to `index` once `handlers` more entries have been unwound.
    Jump { index: usize, handlers: usize },
}

/// Where evaluation continues after [`unwind_through_handlers`].
enum Unwound {
    /// Continue at this instruction: a handler took over, or a jump reached its target.
    Branch(usize),
    /// No handler is left in this frame: leave the block with this result.
    Return(Box<Result<PipelineExecutionData, ShellError>>),
}

/// Pop handlers off the `try` handler stack until one takes over the unwinding control flow,
/// or until there are none left in this frame.
///
/// A `catch` handler takes over errors (but not `exit`). A `finally` handler takes over
/// everything: the pending control flow is stashed in `finally_resumes` and picked up again
/// by `end-finally`. Unwinding out of a `finally` block that is itself running abandons what
/// that block was going to resume, so e.g. `return` inside `finally` wins over the error that
/// led there.
fn unwind_through_handlers(ctx: &mut EvalContext<'_>, mut unwind: Unwind, span: Span) -> Unwound {
    if let Some(exit) = take_exit_of_signal(ctx, span) {
        unwind = exit;
    }

    loop {
        if let Unwind::Jump { index, handlers: 0 } = unwind {
            return Unwound::Branch(index);
        }

        let Some(handler) = ctx.stack.error_handlers.pop(ctx.error_handler_base) else {
            return Unwound::Return(Box::new(match unwind {
                Unwind::Error(err) | Unwind::ErrorValue { error: err, .. }
                    if need_backtrace(ctx.engine_state) =>
                {
                    Err(ShellError::into_chained(err.item, err.span))
                }
                Unwind::Error(err) | Unwind::ErrorValue { error: err, .. } => Err(err.item),
                Unwind::Return(data) => Ok(data),
                Unwind::Jump { .. } => Err(ShellError::IrEvalError {
                    msg: "unwind-jump ran out of handlers before reaching its target".into(),
                    span: Some(span),
                }),
            }));
        };

        if let Unwind::Jump { handlers, .. } = &mut unwind {
            *handlers -= 1;
        }

        match handler {
            TryHandler::Catch(handler) => {
                // A returned stream is read after the `try`, but its errors still belong to it: as
                // at the end of the `try` body, collect the stream for `catch`, and end it at an
                // error if there is no `catch`.
                if let Unwind::Return(data) = unwind {
                    let returned = if handler.error_register.is_some() {
                        collect_returned(ctx, data, span)
                    } else {
                        leave_plain_try(
                            data.body,
                            #[cfg(feature = "os")]
                            data.exit,
                        )
                        .map(|body| PipelineExecutionData::from(body).with_early_return())
                        .map_err(|err| err.into_spanned(span))
                    };
                    unwind = match returned {
                        Ok(data) => Unwind::Return(data),
                        Err(err) => Unwind::Error(err),
                    };
                    if let Some(exit) = take_exit_of_signal(ctx, span) {
                        unwind = exit;
                    }
                }
                match unwind {
                    // `exit` is not something `catch` can handle; only `finally` runs for it.
                    Unwind::Error(err) | Unwind::ErrorValue { error: err, .. }
                        if !matches!(err.item, ShellError::Exit { .. }) =>
                    {
                        reset_signals_if_interrupted(ctx, &err.item);
                        prepare_error_handler(ctx, handler, Some(err));
                        return Unwound::Branch(handler.handler_index);
                    }
                    // Anything else just discards the `catch` handler on its way out.
                    _ => {}
                }
            }
            TryHandler::Finally(handler, waiting) => {
                // `finally` must not start until the value being returned has been fully
                // produced: collect it first, like `try-collect` does on the fall-through path.
                if let Unwind::Return(data) = unwind {
                    unwind = match collect_returned(ctx, data, span) {
                        Ok(data) => Unwind::Return(data),
                        Err(err) => Unwind::Error(err),
                    };
                }
                if let Some(exit) = take_exit_of_signal(ctx, span) {
                    unwind = exit;
                }
                // An external that handles Ctrl-C itself, like `ssh`, can fail because of it
                // while the interrupt is still pending. The interrupt wins over that failure, as
                // it does when such an external exits 0: `finally` runs with it cleared, and it is
                // raised afterwards. Only `finally` does this; `catch` would swallow the Ctrl-C.
                if let Unwind::Error(err) | Unwind::ErrorValue { error: err, .. } = &unwind
                    && !matches!(err.item, ShellError::Exit { .. })
                    && !err.item.is_interrupt()
                    && ctx.engine_state.signals().interrupted()
                {
                    let span = err.span;
                    unwind = Unwind::Error(ShellError::Interrupted { span }.into_spanned(span));
                }
                // The block gets to see the error that led to it (but not `exit`), otherwise
                // its register is set to empty.
                let error = match &unwind {
                    Unwind::Error(err) | Unwind::ErrorValue { error: err, .. }
                        if !matches!(err.item, ShellError::Exit { .. }) =>
                    {
                        reset_signals_if_interrupted(ctx, &err.item);
                        Some(err.clone())
                    }
                    _ => None,
                };
                prepare_error_handler(ctx, handler, error);
                // The signal may have come only now. After this, the block counts as running, and
                // another signal ends it.
                drop(waiting);
                if let Some(exit) = take_exit_of_signal(ctx, span) {
                    unwind = exit;
                }
                ctx.stack.error_handlers.push(TryHandler::RunningFinally);
                ctx.finally_resumes.push(Some(unwind));
                return Unwound::Branch(handler.handler_index);
            }
            TryHandler::RunningFinally => {
                // Leaving a running `finally` block: whatever it was going to resume is replaced
                // by this unwinding, unless it is the exit of a signal.
                if let Some(Some(exit)) = ctx.finally_resumes.pop()
                    && let Unwind::Error(err) = &exit
                    && err.item.is_exit()
                    && nu_protocol::termination_taken()
                {
                    unwind = exit;
                }
            }
        }
    }
}

/// A signal such as SIGTERM ends the script like `exit`: `catch` can't stop it, and the interrupt
/// that came with it must not reach the `finally` blocks.
fn take_exit_of_signal(ctx: &EvalContext<'_>, span: Span) -> Option<Unwind> {
    let code = nu_protocol::take_termination()?;
    ctx.engine_state.signals().reset();
    Some(Unwind::Error(
        ShellError::Exit { code, abort: false }.into_spanned(span),
    ))
}

/// Collect a value that is being returned from a `try`, like `try-collect` does at the end of the
/// `try` body.
fn collect_returned(
    #[cfg_attr(not(feature = "os"), allow(unused_variables))] ctx: &EvalContext<'_>,
    data: PipelineExecutionData,
    span: Span,
) -> Result<PipelineExecutionData, Spanned<ShellError>> {
    #[cfg(feature = "os")]
    let collected = try_collect(data, span, ctx.engine_state, ctx.stack.stderr());
    #[cfg(not(feature = "os"))]
    let collected = collect(data, span);
    match collected {
        Ok(body) => Ok(PipelineExecutionData::from(body).with_early_return()),
        Err(err) => Err(err.into_spanned(span)),
    }
}

/// An interrupt (ctrl-c) that is about to be handled by `catch` or `finally` must not keep
/// interrupting the handler block itself.
///
/// If a signal ends the script, the interrupt stays until the script thread has taken it. A `catch`
/// in a thread of `par-each` would otherwise keep that thread and with it the script running.
fn reset_signals_if_interrupted(ctx: &EvalContext<'_>, err: &ShellError) {
    if err.is_interrupt() && !nu_protocol::termination_pending() {
        ctx.engine_state.signals().reset();
    }
}

/// Prepare the context for an error handler
fn prepare_error_handler(
    ctx: &mut EvalContext<'_>,
    error_handler: ErrorHandler,
    error: Option<Spanned<ShellError>>,
) {
    // A handled failure still sets $env.LAST_EXIT_CODE, also for a `try` without `catch`, which
    // has no register to put the error in.
    if let Some(error) = &error {
        ctx.stack.set_last_error(&error.item);
    }
    if let Some(reg_id) = error_handler.error_register {
        if let Some(error) = error {
            // Create the error value and put it in the register
            ctx.put_reg(
                reg_id,
                PipelineExecutionData::from(
                    error
                        .item
                        .into_full_value(
                            &StateWorkingSet::new(ctx.engine_state),
                            ctx.stack,
                            error.span,
                        )
                        .into_pipeline_data(),
                ),
            );
        } else {
            // Set the register to empty
            ctx.put_reg(reg_id, PipelineExecutionData::empty());
        }
    }
}

/// The result of performing an instruction. Describes what should happen next
#[derive(Debug)]
enum InstructionResult {
    Continue,
    Branch(usize),
    Return(RegId),
    /// Return from the block before reaching the end, carrying the full register contents.
    ///
    /// Unlike `Return`, this runs any pending `finally` handlers before the value leaves the
    /// block, and flags the resulting data as an early return. The flag exists for one consumer:
    /// top-level file evaluation, which reads it to skip `main`. Custom command calls and closure
    /// invocations clear the flag instead, so a `return` in a nested call can't leak out and be
    /// mistaken for a `return` at the current level.
    ReturnEarly(RegId),
    /// Jump to `index` after unwinding `handlers` entries of the `try` handler stack, running
    /// any `finally` blocks among them.
    UnwindJump {
        index: usize,
        handlers: usize,
    },
    /// Leave a `finally` block, resuming whatever control flow led into it.
    EndFinally,
    /// Raise an error that reached the end of a `try` body or `catch` block as a value, from
    /// `reg` (see [`raise_error_value`]).
    RaiseErrorValue {
        error: Box<ShellError>,
        reg: RegId,
    },
}

/// Whether `$env.NU_BACKTRACE` is set, so errors and streams should record their callers.
///
/// It's an environment lookup, so it's only done where the answer is used: every custom command
/// call runs a block, and looking it up per block was a visible part of the call's cost.
fn need_backtrace(engine_state: &EngineState) -> bool {
    engine_state.get_env_var("NU_BACKTRACE").is_some()
}

fn eval_instruction<D: DebugContext>(
    ctx: &mut EvalContext<'_>,
    instruction: &Instruction,
    span: &Span,
) -> Result<InstructionResult, ShellError> {
    use self::InstructionResult::*;

    // Check for interrupt if necessary
    instruction.check_interrupt(ctx.engine_state, span)?;

    // See the docs for `Instruction` for more information on what these instructions are supposed
    // to do.
    match instruction {
        Instruction::Unreachable => Err(ShellError::IrEvalError {
            msg: "Reached unreachable code".into(),
            span: Some(*span),
        }),
        Instruction::LoadLiteral { dst, lit } => load_literal(ctx, *dst, lit, *span),
        Instruction::LoadValue { dst, val } => {
            ctx.put_reg(
                *dst,
                PipelineExecutionData::from(Value::clone(val).into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::Move { dst, src } => {
            let val = ctx.take_reg(*src);
            ctx.put_reg(*dst, val);
            Ok(Continue)
        }
        Instruction::Clone { dst, src } => {
            // `try` passes on an external whose stderr has its own pipe uncollected, and
            // `finally` copies its result. The copy is what the stdout collects to, read from
            // memory, and `src` keeps the external, so the next command still gets its stderr.
            #[cfg(feature = "os")]
            if let PipelineData::ByteStream(stream, metadata) = ctx.borrow_reg_mut(*src)
                && let Some(copy) = stream.copy_stdout()?
            {
                let metadata = metadata.clone().and_then(|m| m.for_collect());
                let value = copy.into_value()?;
                ctx.put_reg(
                    *dst,
                    PipelineExecutionData::from(PipelineData::value(value, metadata)),
                );
                return Ok(Continue);
            }
            let data = ctx.clone_reg(*src, *span)?;
            ctx.put_reg(*dst, PipelineExecutionData::from(data));
            Ok(Continue)
        }
        Instruction::Collect { src_dst } => {
            let data = ctx.take_reg(*src_dst);
            let value = collect(data, *span)?;
            ctx.put_reg(*src_dst, PipelineExecutionData::from(value));
            Ok(Continue)
        }
        Instruction::CheckedCollect { src_dst } => {
            let data = ctx.take_reg(*src_dst);
            #[cfg(feature = "os")]
            let value = checked_collect(data, *span)?;
            #[cfg(not(feature = "os"))]
            let value = collect(data, *span)?;
            ctx.put_reg(*src_dst, PipelineExecutionData::from(value));
            Ok(Continue)
        }
        Instruction::TryCollect { src_dst } => {
            let data = ctx.take_reg(*src_dst);
            #[cfg(feature = "os")]
            let value = try_collect(data, *span, ctx.engine_state, ctx.stack.stderr())?;
            #[cfg(not(feature = "os"))]
            let value = collect(data, *span)?;
            raise_error_value(ctx, *src_dst, value)
        }
        Instruction::Span { src_dst } => {
            let body = &mut ctx.registers[src_dst.get() as usize].body;
            if let PipelineData::Value(value, _) = body {
                value.set_span(*span);
            } else {
                *body = std::mem::replace(body, PipelineData::empty()).with_span(*span);
            }
            Ok(Continue)
        }
        Instruction::Drop { src } => {
            ctx.take_reg(*src);
            Ok(Continue)
        }
        Instruction::Drain { src } => {
            let data = ctx.take_reg(*src);
            drain(ctx, data)
        }
        Instruction::DrainIfEnd { src } => {
            let data = ctx.take_reg(*src);
            let res = drain_if_end(ctx, data)?;
            raise_error_value(ctx, *src, res)
        }
        Instruction::LoadVariable {
            dst,
            var_id,
            preserve_origin,
        } => {
            // Restore pipeline metadata for `$ans` (e.g. ls path_columns / colors on `.last`).
            // Truncation warning is deferred until after print so data is visible first.
            if *var_id == nu_protocol::LAST_VARIABLE_ID {
                ctx.stack.defer_last_result_truncation_warning();
                let data = ctx.stack.last_result_pipeline_data(*span);
                ctx.put_reg(*dst, PipelineExecutionData::from(data));
            } else if *preserve_origin {
                // Keep definition span (e.g. `metadata $x`).
                let value = get_var_with_origin(ctx, *var_id, *span)?;
                ctx.put_value(*dst, value);
            } else {
                let value = get_var(ctx, *var_id, *span)?;
                ctx.put_value(*dst, value);
            }
            Ok(Continue)
        }
        Instruction::TakeVariable { dst, var_id } => {
            // The variables of a custom command or closure are gone once an error leaves it. At the
            // top level they can outlive the error (REPL), and so they can inside `try`. A debugger
            // shows them while the block is running.
            let can_move = ctx.stack.recursion_count > 0
                && ctx.stack.error_handlers.get_base() == 0
                && !ctx.engine_state.is_debugging();
            let value = match ctx.stack.get_var_mut(*var_id) {
                Some(value) if can_move => {
                    std::mem::replace(value, Value::nothing(*span)).with_span(*span)
                }
                _ => get_var(ctx, *var_id, *span)?,
            };
            ctx.put_value(*dst, value);
            Ok(Continue)
        }
        Instruction::StoreVariable { var_id, src } => {
            let value = ctx.collect_reg(*src, *span)?;
            // Perform runtime type checking and conversion for variable assignment
            if nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS.get() {
                let variable = ctx.engine_state.get_var(*var_id);
                let converted_value = check_assignment_type(value, &variable.ty, *span)?;
                ctx.stack.add_var(*var_id, converted_value);
            } else {
                ctx.stack.add_var(*var_id, value);
            }
            Ok(Continue)
        }
        Instruction::DropVariable { var_id } => {
            ctx.stack.remove_var(*var_id);
            Ok(Continue)
        }
        Instruction::LoadEnv { dst, key } => {
            let key = ctx.get_str(*key, *span)?;
            if let Some(value) = get_env_var(ctx, key) {
                let new_value = value.clone().into_pipeline_data();
                ctx.put_reg(*dst, PipelineExecutionData::from(new_value));
                Ok(Continue)
            } else {
                // Display the key name as it would be written in a cell path: "bare" when
                // it starts with a letter or `_` and holds only letters, digits, `_` and `-`
                let bare = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                let member = if bare {
                    key.to_string()
                } else {
                    nu_utils::escape_quote_string(key)
                };
                Err(ShellError::EnvVarNotFoundAtRuntime {
                    envvar_name: key.into(),
                    span: *span,
                    help: Some(format!(
                        "use `$env.{member}?` to get `null` if it isn't set (add `?` after any members that follow it, too), or pipe it to `default <value>`"
                    )),
                })
            }
        }
        Instruction::LoadEnvOpt { dst, key } => {
            let key = ctx.get_str(*key, *span)?;
            let value = get_env_var(ctx, key)
                .cloned()
                .unwrap_or(Value::nothing(*span));
            ctx.put_reg(
                *dst,
                PipelineExecutionData::from(value.into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::StoreEnv { key, src } => {
            let key = ctx.get_str(*key, *span)?;
            let value = ctx.collect_reg(*src, *span)?;

            let key = ctx.stack.get_env_var_name(ctx.engine_state, key);

            if !is_automatic_env_var(&key) {
                let is_config = env_var_eq(&key, var::CONFIG);
                let update_conversions = env_var_eq(&key, var::ENV_CONVERSIONS);
                if env_var_eq(&key, var::LAST_EXIT_CODE) {
                    ctx.stack.last_exit_code_written = true;
                }

                let value = if is_config {
                    value
                } else if update_conversions {
                    // Every later conversion would fail on a non-record, so don't store one.
                    value.as_record()?;
                    value
                } else {
                    convert_env_var(ctx.engine_state, ctx.stack, &key, value)?
                };

                ctx.stack.add_env_var(key.into_owned(), value.clone());

                if is_config {
                    ctx.stack.update_config(ctx.engine_state)?;
                }
                if update_conversions {
                    convert_env_vars(ctx.stack, ctx.engine_state, &value)?;
                }
                Ok(Continue)
            } else {
                Err(ShellError::AutomaticEnvVarSetManually {
                    envvar_name: key.into(),
                    span: *span,
                })
            }
        }
        Instruction::PushPositional { src } => {
            // Keep the value's own span (e.g. definition span from load-variable-origin for
            // `metadata $var`). Argument::span still records where the arg appears in the call.
            let val = ctx.collect_reg(*src, *span)?;
            ctx.stack
                .arguments
                .push(Argument::Positional { span: *span, val });
            Ok(Continue)
        }
        Instruction::AppendRest { src } => {
            let vals = ctx.collect_reg(*src, *span)?;
            ctx.stack
                .arguments
                .push(Argument::Spread { span: *span, vals });
            Ok(Continue)
        }
        Instruction::PushFlag { name } => {
            let data = ctx.data.clone();
            ctx.stack.arguments.push(Argument::Flag {
                data,
                name: *name,
                short: DataSlice::empty(),
                span: *span,
            });
            Ok(Continue)
        }
        Instruction::PushShortFlag { short } => {
            let data = ctx.data.clone();
            ctx.stack.arguments.push(Argument::Flag {
                data,
                name: DataSlice::empty(),
                short: *short,
                span: *span,
            });
            Ok(Continue)
        }
        Instruction::PushNamed {
            name,
            src,
            attached,
        } => {
            // Null may be omitted or passed through depending on the target flag's type;
            // that decision is made in `normalize_call_arguments` once the signature is known.
            let val = ctx.collect_reg(*src, *span)?.with_span(*span);
            let data = ctx.data.clone();
            ctx.stack.arguments.push(Argument::Named {
                data,
                name: *name,
                short: DataSlice::empty(),
                span: *span,
                val,
                attached: *attached,
            });
            Ok(Continue)
        }
        Instruction::PushShortNamed { short, src } => {
            let val = ctx.collect_reg(*src, *span)?.with_span(*span);
            let data = ctx.data.clone();
            ctx.stack.arguments.push(Argument::Named {
                data,
                name: DataSlice::empty(),
                short: *short,
                span: *span,
                val,
                attached: false,
            });
            Ok(Continue)
        }
        Instruction::PushParserInfo { name, info } => {
            let data = ctx.data.clone();
            ctx.stack.arguments.push(Argument::ParserInfo {
                data,
                name: *name,
                info: info.clone(),
            });
            Ok(Continue)
        }
        Instruction::RedirectOut { mode } => {
            ctx.redirect_out = eval_redirection(ctx, mode, *span, RedirectionStream::Out)?;
            Ok(Continue)
        }
        Instruction::RedirectErr { mode } => {
            ctx.redirect_err = eval_redirection(ctx, mode, *span, RedirectionStream::Err)?;
            Ok(Continue)
        }
        Instruction::CheckErrRedirected { src } => match ctx.borrow_reg(*src) {
            #[cfg(feature = "os")]
            PipelineData::ByteStream(stream, _)
                if matches!(stream.source(), nu_protocol::ByteStreamSource::Child(_)) =>
            {
                Ok(Continue)
            }
            _ => Err(ShellError::Generic(GenericError::new(
                "Can't redirect stderr of internal command output",
                "piping stderr only works on external commands",
                *span,
            ))),
        },
        Instruction::OpenFile {
            file_num,
            path,
            append,
        } => {
            let path = ctx.collect_reg(*path, *span)?;
            let file = open_file(ctx, &path, *append)?;
            ctx.files[*file_num as usize] = Some(file);
            Ok(Continue)
        }
        Instruction::WriteFile {
            file_num,
            src: src_reg,
        } => {
            let src = ctx.take_reg(*src_reg);
            let file = ctx
                .files
                .get(*file_num as usize)
                .cloned()
                .flatten()
                .ok_or_else(|| ShellError::IrEvalError {
                    msg: format!("Tried to write to file #{file_num}, but it is not open"),
                    span: Some(*span),
                })?;
            let is_external = if let PipelineData::ByteStream(stream, ..) = &src.body {
                stream.source().is_external()
            } else {
                false
            };
            match src.body.write_stdout_to(file.as_ref()) {
                Ok(rest) => {
                    let rest = PipelineExecutionData {
                        body: rest,
                        // Keep the exit statuses even when nothing is left to pass on, so that
                        // pipefail still checks the externals before this command.
                        #[cfg(feature = "os")]
                        exit: src.exit,
                        early_return: false,
                    };
                    ctx.put_reg(*src_reg, rest);
                    Ok(Continue)
                }
                Err(err) => {
                    if is_external {
                        ctx.stack.set_last_error(&err);
                    }
                    Err(err)?
                }
            }
        }
        Instruction::CloseFile { file_num } => {
            if ctx.files[*file_num as usize].take().is_some() {
                Ok(Continue)
            } else {
                Err(ShellError::IrEvalError {
                    msg: format!("Tried to close file #{file_num}, but it is not open"),
                    span: Some(*span),
                })
            }
        }
        Instruction::Call { decl_id, src_dst } => {
            let input = ctx.take_reg(*src_dst);
            // take out exit status future first.
            let input_data = input.body;
            let mut result = eval_call::<D>(ctx, *decl_id, *span, input_data)?;
            match &mut result.body {
                PipelineData::ByteStream(s, ..) if need_backtrace(ctx.engine_state) => {
                    s.push_caller_span(*span)
                }
                PipelineData::ListStream(s, ..) if need_backtrace(ctx.engine_state) => {
                    s.push_caller_span(*span)
                }
                _ => (),
            }
            // Keep the exit status futures from both the input and the call result so that
            // `pipefail` still sees externals whose output came back through a custom command or a
            // command such as `do`.
            #[cfg(feature = "os")]
            {
                let mut exit = input.exit;
                // `complete` converts external process status into data (`exit_code`).
                // Drop inherited exit futures so downstream collect/print/assignment
                // does not re-raise the same non-zero status via `pipefail`.
                if !exit.is_empty() && ctx.engine_state.get_decl(*decl_id).name() == "complete" {
                    exit.clear();
                }
                exit.append(&mut result.exit);
                result.exit = exit;
            }
            ctx.put_reg(*src_dst, result);
            Ok(Continue)
        }
        Instruction::StringAppend { src_dst, val } => {
            let string_value = ctx.collect_reg(*src_dst, *span)?;
            let operand_value = ctx.collect_reg(*val, *span)?;
            let string_span = string_value.span();

            let mut string = string_value.into_string()?;
            let operand = if let Value::String { val, .. } = operand_value {
                // Small optimization, so we don't have to copy the string *again*
                val
            } else {
                operand_value.to_expanded_string(", ", &ctx.stack.get_config(ctx.engine_state))
            };
            string.push_str(&operand);

            let new_string_value = Value::string(string, string_span);
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(new_string_value.into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::GlobFrom { src_dst, no_expand } => {
            let string_value = ctx.collect_reg(*src_dst, *span)?;
            let glob_value = if let Value::Glob { .. } = string_value {
                // It already is a glob, so don't touch it.
                string_value
            } else {
                // Treat it as a string, then cast
                let string = string_value.into_string()?;
                Value::glob(string, *no_expand, *span)
            };
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(glob_value.into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::ListPush { src_dst, item } => {
            let list_value = ctx.collect_reg(*src_dst, *span)?;
            let item = ctx.collect_reg(*item, *span)?;
            let list_span = list_value.span();
            let mut list = list_value.into_list()?;
            list.push(item);
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(Value::list(list, list_span).into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::ListSpread { src_dst, items } => {
            let list_value = ctx.collect_reg(*src_dst, *span)?;
            let items = ctx
                .collect_reg(*items, *span)?
                .expand_bounded_range(*span)?;
            let list_span = list_value.span();
            let items_span = items.span();
            let items = match items {
                Value::List { vals, .. } => vals.into_owned(),
                Value::Nothing { .. } => Vec::new(),
                _ => return Err(ShellError::CannotSpreadAsList { span: items_span }),
            };
            let mut list = list_value.into_list()?;
            list.extend(items);
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(Value::list(list, list_span).into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::RecordInsert { src_dst, key, val } => {
            let record_value = ctx.collect_reg(*src_dst, *span)?;
            let key = ctx.collect_reg(*key, *span)?;
            let val = ctx.collect_reg(*val, *span)?;
            let record_span = record_value.span();
            let mut record = record_value.into_record()?;

            let key = key.coerce_into_string()?;
            if let Some(old_value) = record.insert(&key, val) {
                let first_item = ctx.record_item_of_key(*src_dst, &record, &key);
                return Err(ShellError::ColumnDefinedTwice {
                    col_name: key,
                    second_use: *span,
                    first_use: first_item.map_or_else(|| old_value.span(), |item| item.span),
                    help: first_item
                        .filter(|item| item.is_spread)
                        .map(|_| ShellError::RECORD_SPREAD_DUPLICATE_HELP.into()),
                });
            }
            ctx.push_record_item(*src_dst, record.len(), *span, false);

            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(
                    Value::record(record, record_span).into_pipeline_data(),
                ),
            );
            Ok(Continue)
        }
        Instruction::RecordSpread { src_dst, items } => {
            let record_value = ctx.collect_reg(*src_dst, *span)?;
            let items = ctx.collect_reg(*items, *span)?;
            let record_span = record_value.span();
            let items_span = items.span();
            let mut record = record_value.into_record()?;
            let items = match items {
                Value::Record { val, .. } => val.into_owned(),
                Value::Nothing { .. } => Record::new(),
                _ => return Err(ShellError::CannotSpreadAsRecord { span: items_span }),
            };
            // Not using .extend() alone because it doesn't handle duplicates.
            // Above 32 keys, check uniqueness with a borrowed HashSet to avoid O(N*M) scans.
            let duplicate = if record.len() + items.len() > 32 {
                let mut seen = std::collections::HashSet::with_capacity(record.len() + items.len());
                seen.extend(record.columns().map(String::as_str));
                items.columns().find(|key| !seen.insert(key.as_str()))
            } else {
                items
                    .columns()
                    .enumerate()
                    .find(|&(i, key)| {
                        record.contains(key) || items.columns().take(i).any(|k| k == key)
                    })
                    .map(|(_, key)| key)
            };
            if let Some(key) = duplicate {
                let first_use = ctx
                    .record_item_of_key(*src_dst, &record, key)
                    .map(|item| item.span)
                    .or_else(|| record.get(key).map(Value::span))
                    .or_else(|| items.iter().find(|(k, _)| *k == key).map(|(_, v)| v.span()))
                    .unwrap_or(*span);
                return Err(ShellError::ColumnDefinedTwice {
                    col_name: key.clone(),
                    second_use: *span,
                    first_use,
                    help: Some(ShellError::RECORD_SPREAD_DUPLICATE_HELP.into()),
                });
            }
            record.extend(items);
            ctx.push_record_item(*src_dst, record.len(), *span, true);
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(
                    Value::record(record, record_span).into_pipeline_data(),
                ),
            );
            Ok(Continue)
        }
        Instruction::Not { src_dst } => {
            let bool = ctx.collect_reg(*src_dst, *span)?;
            let negated = !bool.as_bool()?;
            ctx.put_reg(
                *src_dst,
                PipelineExecutionData::from(Value::bool(negated, bool.span()).into_pipeline_data()),
            );
            Ok(Continue)
        }
        Instruction::BinaryOp { lhs_dst, op, rhs } => binary_op(ctx, *lhs_dst, op, *rhs, *span),
        Instruction::FollowCellPath { src_dst, path } => {
            let data = ctx.take_reg(*src_dst);
            let path = ctx.take_reg(*path);
            if let PipelineData::Value(Value::CellPath { val: path, .. }, _) = path.body {
                // Reattach `$ans` pipeline metadata when following only `.last`, so
                // `$ans.last` keeps ls path_columns / colors like the original payload.
                // Only for pipeline data marked by `last_result_pipeline_data`, not every
                // record field named `last`.
                let from_ans = data.body.metadata_ref().is_some_and(|m| {
                    m.custom
                        .get(nu_protocol::engine::Stack::ANS_LAST_RESULT_METADATA_KEY)
                        .is_some()
                });
                let is_ans_last = from_ans
                    && path.members.len() == 1
                    && matches!(
                        &path.members[0],
                        nu_protocol::ast::PathMember::String { val, .. } if val == "last"
                    );
                let src_meta = data.body.metadata_ref().cloned();
                let value = data.body.follow_cell_path(&path.members, *span)?;
                let metadata = if is_ans_last {
                    // Drop the ans marker; keep path_columns / content_type for display.
                    src_meta.map(|mut m| {
                        m.custom
                            .remove(nu_protocol::engine::Stack::ANS_LAST_RESULT_METADATA_KEY);
                        m
                    })
                } else {
                    None
                };
                ctx.put_reg(
                    *src_dst,
                    PipelineExecutionData::from(PipelineData::value(value, metadata)),
                );
                Ok(Continue)
            } else if let PipelineData::Value(Value::Error { error, .. }, _) = path.body {
                Err(*error)
            } else {
                Err(ShellError::TypeMismatch {
                    err_message: "expected cell path".into(),
                    span: path.span().unwrap_or(*span),
                })
            }
        }
        Instruction::CloneCellPath { dst, src, path } => {
            let value = ctx.clone_reg_value(*src, *span)?;
            let path = ctx.take_reg(*path);
            if let PipelineData::Value(Value::CellPath { val: path, .. }, _) = path.body {
                let value = value.follow_cell_path(&path.members)?;
                ctx.put_reg(
                    *dst,
                    PipelineExecutionData::from(value.into_owned().into_pipeline_data()),
                );
                Ok(Continue)
            } else if let PipelineData::Value(Value::Error { error, .. }, _) = path.body {
                Err(*error)
            } else {
                Err(ShellError::TypeMismatch {
                    err_message: "expected cell path".into(),
                    span: path.span().unwrap_or(*span),
                })
            }
        }
        Instruction::UpsertCellPath {
            src_dst,
            path,
            new_value,
        } => {
            let mut data = ctx.take_reg(*src_dst).body;
            let metadata = data.take_metadata();
            // Change the span because we're modifying it
            let mut value = data.into_value(*span)?;
            let path = ctx.take_reg(*path);
            let new_value = ctx.collect_reg(*new_value, *span)?;
            if let PipelineData::Value(Value::CellPath { val: path, .. }, _) = path.body {
                value.upsert_data_at_cell_path(&path.members, new_value)?;
                ctx.put_reg(
                    *src_dst,
                    PipelineExecutionData::from(value.into_pipeline_data_with_metadata(metadata)),
                );
                Ok(Continue)
            } else if let PipelineData::Value(Value::Error { error, .. }, _) = path.body {
                Err(*error)
            } else {
                Err(ShellError::TypeMismatch {
                    err_message: "expected cell path".into(),
                    span: path.span().unwrap_or(*span),
                })
            }
        }
        Instruction::UpdateVarCellPath {
            var_id,
            cell_path,
            new_value,
        } => {
            let new_val = ctx.collect_reg(*new_value, *span)?;
            let path = ctx.take_reg(*cell_path);
            if let PipelineData::Value(Value::CellPath { val: path, .. }, _) = path.body {
                let new_val = match assignment_expected_type(ctx, *var_id, &path.members, *span) {
                    Some(expected_ty) => check_assignment_type(new_val, &expected_ty, *span)?,
                    None => new_val,
                };
                ctx.stack
                    .upsert_var_cell_path(*var_id, &path.members, new_val, *span)?;
                Ok(Continue)
            } else if let PipelineData::Value(Value::Error { error, .. }, _) = path.body {
                Err(*error)
            } else {
                Err(ShellError::TypeMismatch {
                    err_message: "expected cell path".into(),
                    span: path.span().unwrap_or(*span),
                })
            }
        }
        Instruction::UpdateVarBinaryOp { update, rhs } => {
            update_var_binary_op(ctx, update, *rhs, *span)
        }
        Instruction::Jump { index } => Ok(Branch(*index)),
        Instruction::BranchIf { cond, index } => {
            let data = ctx.take_reg(*cond);
            let data_span = data.span();
            let val = match data.body {
                PipelineData::Value(Value::Bool { val, .. }, _) => val,
                PipelineData::Value(Value::Error { error, .. }, _) => {
                    return Err(*error);
                }
                _ => {
                    return Err(ShellError::TypeMismatch {
                        err_message: "expected bool".into(),
                        span: data_span.unwrap_or(*span),
                    });
                }
            };
            if val {
                Ok(Branch(*index))
            } else {
                Ok(Continue)
            }
        }
        Instruction::BranchIfEmpty { src, index } => {
            let is_empty = matches!(
                ctx.borrow_reg(*src),
                PipelineData::Empty | PipelineData::Value(Value::Nothing { .. }, _)
            );

            if is_empty {
                Ok(Branch(*index))
            } else {
                Ok(Continue)
            }
        }
        Instruction::Match {
            pattern,
            src,
            index,
        } => {
            let value = ctx.clone_reg_value(*src, *span)?;
            ctx.matches.clear();
            if pattern.check(*span, &value, &mut ctx.matches).is_ok() {
                // Match succeeded: set variables and branch
                for (var_id, match_value) in ctx.matches.drain(..) {
                    ctx.stack.add_var(var_id, match_value);
                }
                Ok(Branch(*index))
            } else {
                // Failed to match, put back original value
                ctx.matches.clear();
                Ok(Continue)
            }
        }
        Instruction::Destructure { pattern, src } => {
            // Match against a borrow of the register, so the value stays in `src` for the
            // pass-through form (`$value | let {$a}`) and only the bound parts are cloned.
            let nothing;
            let value = match ctx.borrow_reg(*src) {
                // An error value raises its error, as storing it in a variable does.
                PipelineData::Value(Value::Error { error, .. }, _) => return Err(*error.clone()),
                PipelineData::Value(value, _) => value,
                PipelineData::Empty => {
                    nothing = Value::nothing(*span);
                    &nothing
                }
                _ => {
                    return Err(ShellError::IrEvalError {
                        msg: "Must collect to value before destructuring".into(),
                        span: Some(*span),
                    });
                }
            };
            let mut matches = vec![];
            pattern
                .check(*span, value, &mut matches)
                .map_err(PatternMismatch::into_shell_error)?;
            // Convert and check every value before storing any, so a failure assigns nothing.
            let mut bindings = Vec::with_capacity(matches.len());
            for (var_id, value) in matches {
                let variable_ty = &ctx.engine_state.get_var(var_id).ty;
                // A string bound to a variable typed `glob` becomes a glob, as in `let g: glob`.
                let value = match value {
                    Value::String {
                        val, internal_span, ..
                    } if *variable_ty == Type::Glob => Value::glob(val, false, internal_span),
                    value => value,
                };
                // Check the variable's type, as `store-variable` does.
                let value = if nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS.get() {
                    check_assignment_type(value, variable_ty, *span)?
                } else {
                    value
                };
                bindings.push((var_id, value));
            }
            for (var_id, value) in bindings {
                ctx.stack.add_var(var_id, value);
            }
            Ok(Continue)
        }
        Instruction::CheckMatchGuard { src } => {
            if matches!(
                ctx.borrow_reg(*src),
                PipelineData::Value(Value::Bool { .. }, _)
            ) {
                Ok(Continue)
            } else {
                Err(ShellError::MatchGuardNotBool { span: *span })
            }
        }
        Instruction::Iterate {
            dst,
            stream,
            end_index,
        } => eval_iterate(ctx, *dst, *stream, *end_index, *span),
        Instruction::UnwindJump { index, handlers } => Ok(InstructionResult::UnwindJump {
            index: *index,
            handlers: *handlers,
        }),
        Instruction::OnError { index } => {
            ctx.stack
                .error_handlers
                .push(TryHandler::Catch(ErrorHandler {
                    handler_index: *index,
                    error_register: None,
                }));
            Ok(Continue)
        }
        Instruction::OnErrorInto { index, dst } => {
            ctx.stack
                .error_handlers
                .push(TryHandler::Catch(ErrorHandler {
                    handler_index: *index,
                    error_register: Some(*dst),
                }));
            Ok(Continue)
        }
        Instruction::FinallyInto { index, dst } => {
            ctx.stack.error_handlers.push(TryHandler::Finally(
                ErrorHandler {
                    handler_index: *index,
                    error_register: Some(*dst),
                },
                nu_protocol::WaitingFinally::new(),
            ));
            Ok(Continue)
        }
        Instruction::PopErrorHandler => {
            match ctx.stack.error_handlers.pop(ctx.error_handler_base) {
                Some(TryHandler::Catch(_)) => Ok(Continue),
                handler => Err(ShellError::IrEvalError {
                    msg: format!("pop-error-handler expected a catch handler, found {handler:?}"),
                    span: Some(*span),
                }),
            }
        }
        Instruction::BeginFinally => {
            // Fall-through entry into a `finally` block: swap the handler for a running marker
            // with nothing to resume afterwards, unless a signal has come since the last check.
            // Unwinding entries do this swap themselves.
            match ctx.stack.error_handlers.pop(ctx.error_handler_base) {
                Some(TryHandler::Finally(_, waiting)) => {
                    drop(waiting);
                    ctx.stack.error_handlers.push(TryHandler::RunningFinally);
                    let exit = take_exit_of_signal(ctx, *span);
                    ctx.finally_resumes.push(exit);
                    Ok(Continue)
                }
                handler => Err(ShellError::IrEvalError {
                    msg: format!("begin-finally expected a finally handler, found {handler:?}"),
                    span: Some(*span),
                }),
            }
        }
        Instruction::EndFinally => Ok(InstructionResult::EndFinally),
        Instruction::ReturnEarly { src } => Ok(InstructionResult::ReturnEarly(*src)),
        Instruction::Return { src } => Ok(Return(*src)),
    }
}

/// Load a literal value into a register
fn load_literal(
    ctx: &mut EvalContext<'_>,
    dst: RegId,
    lit: &Literal,
    span: Span,
) -> Result<InstructionResult, ShellError> {
    // `Literal::Empty` represents "no pipeline input" and should produce
    // `PipelineData::Empty`. This is distinct from `Literal::Nothing` which
    // represents the `null` value and should produce `PipelineData::Value(Value::Nothing)`.
    // Some commands (like `metadata`) distinguish between these when deciding
    // whether positional args are allowed.
    // A new record literal starts here: forget the items of an earlier one.
    if matches!(lit, Literal::Record { .. })
        && let Some(items) = ctx.record_items.get_mut(dst.get() as usize)
    {
        items.clear();
    }
    if matches!(lit, Literal::Empty) {
        ctx.put_reg(dst, PipelineExecutionData::empty());
    } else {
        let value = literal_value(ctx, lit, span)?;
        ctx.put_value(dst, value);
    }
    Ok(InstructionResult::Continue)
}

fn literal_value(
    ctx: &mut EvalContext<'_>,
    lit: &Literal,
    span: Span,
) -> Result<Value, ShellError> {
    Ok(match lit {
        Literal::Bool(b) => Value::bool(*b, span),
        Literal::Int(i) => Value::int(*i, span),
        Literal::Float(f) => Value::float(*f, span),
        Literal::Filesize(q) => Value::filesize(*q, span),
        Literal::Duration(q) => Value::duration(*q, span),
        Literal::Binary(bin) => Value::binary(&ctx.data[*bin], span),
        Literal::Block(block_id) | Literal::RowCondition(block_id) | Literal::Closure(block_id) => {
            let block = ctx.engine_state.get_block(*block_id);
            // Captured values keep the span they were defined with, so `metadata $x` inside the
            // closure gives the same span as outside of it.
            let captures = block
                .captures
                .iter()
                .map(|(var_id, span)| {
                    get_var_with_origin(ctx, *var_id, *span).map(|val| (*var_id, val))
                })
                .collect::<Result<Vec<_>, ShellError>>()?;
            Value::closure(
                Closure {
                    block_id: *block_id,
                    captures,
                },
                span,
            )
        }
        Literal::Range {
            start,
            step,
            end,
            inclusion,
        } => {
            let start = ctx.collect_reg(*start, span)?;
            let step = ctx.collect_reg(*step, span)?;
            let end = ctx.collect_reg(*end, span)?;
            let mut range = Value::range(Range::new(start, step, end, *inclusion, span)?, span);
            // Counting through the range later, as a spread, a comparison or a command that takes
            // a list as input does, then stops on Ctrl-C.
            range.inject_signals(ctx.engine_state);
            range
        }
        Literal::List { capacity } => Value::list(Vec::with_capacity(*capacity), span),
        Literal::Record { capacity } => Value::record(Record::with_capacity(*capacity), span),
        Literal::Filepath {
            val: path,
            no_expand,
        } => {
            let path = ctx.get_str(*path, span)?;
            if *no_expand {
                Value::string(path, span)
            } else {
                let path = expand_path(path, true);
                Value::string(path.to_string_lossy(), span)
            }
        }
        Literal::Directory {
            val: path,
            no_expand,
        } => {
            let path = ctx.get_str(*path, span)?;
            if path == "-" {
                Value::string("-", span)
            } else if *no_expand {
                Value::string(path, span)
            } else {
                let path = expand_path(path, true);
                Value::string(path.to_string_lossy(), span)
            }
        }
        Literal::GlobPattern { val, no_expand } => {
            Value::glob(ctx.get_str(*val, span)?, *no_expand, span)
        }
        Literal::String(s) => Value::string(ctx.get_str(*s, span)?, span),
        Literal::RawString(s) => Value::string(ctx.get_str(*s, span)?, span),
        Literal::CellPath(path) => Value::cell_path(CellPath::clone(path), span),
        Literal::Date(dt) => Value::date(**dt, span),
        Literal::Nothing => Value::nothing(span),
        // Empty is handled specially in load_literal and should never reach here
        Literal::Empty => Value::nothing(span),
    })
}

fn binary_op(
    ctx: &mut EvalContext<'_>,
    lhs_dst: RegId,
    op: &Operator,
    rhs: RegId,
    span: Span,
) -> Result<InstructionResult, ShellError> {
    // The operands are almost always values already, so compute from them where they are instead
    // of moving them out of their registers first. An error value has to be moved out to be
    // returned, so that takes the slow path.
    let is_error = |val: &Value| matches!(val, Value::Error { .. });

    // Append to a list, string or binary that nothing else uses instead of making a new one.
    if matches!(op, Operator::Math(Math::Add | Math::Concatenate))
        && let (PipelineData::Value(lhs_val, _), PipelineData::Value(rhs_val, _)) =
            (ctx.borrow_reg(lhs_dst), ctx.borrow_reg(rhs))
        && is_unshared(lhs_val)
        && !is_error(rhs_val)
    {
        let mut lhs_val = ctx.collect_reg(lhs_dst, span)?;
        let rhs_val = ctx.collect_reg(rhs, span)?;
        if let Err(rhs_val) = append_in_place(&mut lhs_val, op, rhs_val, span) {
            lhs_val = eval_binary_op(ctx.engine_state, &lhs_val, op, &rhs_val, span)?;
        }
        ctx.put_value(lhs_dst, lhs_val);
        return Ok(InstructionResult::Continue);
    }

    let in_place = match (ctx.borrow_reg(lhs_dst), ctx.borrow_reg(rhs)) {
        (PipelineData::Value(lhs_val, _), PipelineData::Value(rhs_val, _))
            if !is_error(lhs_val) && !is_error(rhs_val) =>
        {
            Some(eval_binary_op(ctx.engine_state, lhs_val, op, rhs_val, span))
        }
        _ => None,
    };
    let result = if let Some(result) = in_place {
        ctx.take_reg(rhs);
        result?
    } else {
        let lhs_val = ctx.collect_reg(lhs_dst, span)?;
        let rhs_val = ctx.collect_reg(rhs, span)?;

        // Handle binary op errors early
        if let Value::Error { error, .. } = lhs_val {
            return Err(*error);
        }
        if let Value::Error { error, .. } = rhs_val {
            return Err(*error);
        }
        eval_binary_op(ctx.engine_state, &lhs_val, op, &rhs_val, span)?
    };

    ctx.put_value(lhs_dst, result);

    Ok(InstructionResult::Continue)
}

/// Implements [`Instruction::UpdateVarBinaryOp`]
fn update_var_binary_op(
    ctx: &mut EvalContext<'_>,
    update: &VarBinaryOp,
    rhs: RegId,
    span: Span,
) -> Result<InstructionResult, ShellError> {
    let VarBinaryOp {
        var_id,
        var_span,
        ref path,
        ref op,
    } = *update;
    let rhs = ctx.collect_reg(rhs, op.span)?;

    // The type of a field is unknown if the type of the variable doesn't mention it. Computing the
    // type of a field added at runtime walks its whole value, so skip it when the appended items
    // fit an element already in the list: they can't change the list's type.
    let fits_existing = static_assignment_type(ctx, var_id, path).is_none()
        && runtime_assignment_check_applies(ctx, var_id, path)
        && ctx
            .stack
            .get_var_mut(var_id)
            .and_then(|var| existing_value_mut(var, path))
            .is_some_and(|lhs| list_append_fits_existing_elements(lhs, &op.item, &rhs));
    let expected_ty = if fits_existing {
        None
    } else {
        assignment_expected_type(ctx, var_id, path, op.span)
    };

    // Adding items that fit the type of the variable can't make its value stop fitting, unless the
    // type is a union: `[1] ++ ['x']` fits neither side of `oneof<list<int>, list<string>>`.
    // Otherwise the check below reports the error.
    let rhs = if expected_ty
        .as_ref()
        .is_none_or(|ty| !matches!(ty, Type::OneOf(_)) && rhs.is_assignable_to(ty))
        && let Some(var) = ctx.stack.get_var_mut(var_id)
        && let Some(lhs) = existing_value_mut(var, path)
    {
        match append_in_place(lhs, &op.item, rhs, span) {
            Ok(()) => return Ok(InstructionResult::Continue),
            Err(rhs) => rhs,
        }
    } else {
        rhs
    };

    let mut lhs = get_var(ctx, var_id, var_span)?;
    if !path.is_empty() {
        lhs = lhs.follow_cell_path(path)?.into_owned();
    }
    if let Value::Error { error, .. } = lhs {
        return Err(*error);
    }
    if let Value::Error { error, .. } = rhs {
        return Err(*error);
    }
    let mut value =
        eval_binary_op(ctx.engine_state, &lhs, &op.item, &rhs, op.span)?.with_span(span);
    if let Some(ty) = expected_ty {
        value = check_assignment_type(value, &ty, op.span)?;
    }
    if path.is_empty() {
        ctx.stack.add_var(var_id, value);
    } else {
        ctx.stack
            .upsert_var_cell_path(var_id, path, value, op.span)?;
    }

    Ok(InstructionResult::Continue)
}

/// Whether the value is a list, string or binary that isn't shared with another value
fn is_unshared(value: &Value) -> bool {
    match value {
        Value::List { vals, .. } => SharedCow::ref_count(vals) == 1,
        Value::Binary { val, .. } => SharedCow::ref_count(val) == 1,
        Value::String { .. } => true,
        _ => false,
    }
}

/// The value at `path`, if every part of the path exists and leads to exactly one value. A column
/// of a table, for example, has many.
fn existing_value_mut<'a>(value: &'a mut Value, path: &[PathMember]) -> Option<&'a mut Value> {
    path.iter()
        .try_fold(value, |value, member| match (value, member) {
            (
                Value::Record { val, .. },
                PathMember::String {
                    val: name, casing, ..
                },
            ) => val.to_mut().cased_mut(*casing).get_mut(name),
            (Value::List { vals, .. }, PathMember::Int { val: index, .. }) => {
                vals.to_mut().get_mut(*index)
            }
            _ => None,
        })
}

/// Append `rhs` to `lhs` without copying `lhs`, if they are of the same kind and `op` joins them.
/// Gives `rhs` back if not.
fn append_in_place(lhs: &mut Value, op: &Operator, rhs: Value, span: Span) -> Result<(), Value> {
    match (&mut *lhs, op, rhs) {
        (
            Value::List { vals: lhs, .. },
            Operator::Math(Math::Concatenate),
            Value::List { vals: rhs, .. },
        ) => {
            if lhs.is_empty() {
                *lhs = rhs;
            } else {
                match rhs.try_into_owned() {
                    Ok(rhs) => lhs.to_mut().extend(rhs),
                    Err(rhs) => lhs.to_mut().extend_from_slice(&rhs),
                }
            }
        }
        (
            Value::String { val: lhs, .. },
            Operator::Math(Math::Add | Math::Concatenate),
            Value::String { val: rhs, .. },
        ) => lhs.push_str(&rhs),
        (
            Value::Binary { val: lhs, .. },
            Operator::Math(Math::Concatenate),
            Value::Binary { val: rhs, .. },
        ) => lhs.to_mut().extend_from_slice(&rhs),
        (_, _, rhs) => return Err(rhs),
    }
    lhs.set_span(span);
    Ok(())
}

/// Apply a binary operator to two values.
fn eval_binary_op(
    engine_state: &EngineState,
    lhs_val: &Value,
    op: &Operator,
    rhs_val: &Value,
    span: Span,
) -> Result<Value, ShellError> {
    // We only have access to one span here, but the generated code usually adds a `span`
    // instruction to set the output span to the right span.
    let op_span = span;

    let result = match op {
        Operator::Comparison(cmp) => match cmp {
            Comparison::Equal => lhs_val.eq(op_span, rhs_val, span)?,
            Comparison::NotEqual => lhs_val.ne(op_span, rhs_val, span)?,
            Comparison::LessThan => lhs_val.lt(op_span, rhs_val, span)?,
            Comparison::GreaterThan => lhs_val.gt(op_span, rhs_val, span)?,
            Comparison::LessThanOrEqual => lhs_val.lte(op_span, rhs_val, span)?,
            Comparison::GreaterThanOrEqual => lhs_val.gte(op_span, rhs_val, span)?,
            Comparison::RegexMatch => {
                lhs_val.regex_match(engine_state, op_span, rhs_val, false, span)?
            }
            Comparison::NotRegexMatch => {
                lhs_val.regex_match(engine_state, op_span, rhs_val, true, span)?
            }
            Comparison::In => lhs_val.r#in(op_span, rhs_val, span)?,
            Comparison::NotIn => lhs_val.not_in(op_span, rhs_val, span)?,
            Comparison::Has => lhs_val.has(op_span, rhs_val, span)?,
            Comparison::NotHas => lhs_val.not_has(op_span, rhs_val, span)?,
            Comparison::StartsWith => lhs_val.starts_with(op_span, rhs_val, span)?,
            Comparison::NotStartsWith => lhs_val.not_starts_with(op_span, rhs_val, span)?,
            Comparison::EndsWith => lhs_val.ends_with(op_span, rhs_val, span)?,
            Comparison::NotEndsWith => lhs_val.not_ends_with(op_span, rhs_val, span)?,
            Comparison::OlderThan => lhs_val.older_than(op_span, rhs_val, span)?,
            Comparison::NewerThan => lhs_val.newer_than(op_span, rhs_val, span)?,
        },
        Operator::Math(mat) => match mat {
            Math::Add => lhs_val.add(op_span, rhs_val, span)?,
            Math::Subtract => lhs_val.sub(op_span, rhs_val, span)?,
            Math::Multiply => lhs_val.mul(op_span, rhs_val, span)?,
            Math::Divide => lhs_val.div(op_span, rhs_val, span)?,
            Math::FloorDivide => lhs_val.floor_div(op_span, rhs_val, span)?,
            Math::Modulo => lhs_val.modulo(op_span, rhs_val, span)?,
            Math::Pow => lhs_val.pow(op_span, rhs_val, span)?,
            Math::Concatenate => lhs_val.concat(op_span, rhs_val, span)?,
        },
        Operator::Boolean(bl) => match bl {
            Boolean::Or => lhs_val.or(op_span, rhs_val, span)?,
            Boolean::Xor => lhs_val.xor(op_span, rhs_val, span)?,
            Boolean::And => lhs_val.and(op_span, rhs_val, span)?,
        },
        Operator::Bits(bit) => match bit {
            Bits::BitOr => lhs_val.bit_or(op_span, rhs_val, span)?,
            Bits::BitXor => lhs_val.bit_xor(op_span, rhs_val, span)?,
            Bits::BitAnd => lhs_val.bit_and(op_span, rhs_val, span)?,
            Bits::ShiftLeft => lhs_val.bit_shl(op_span, rhs_val, span)?,
            Bits::ShiftRight => lhs_val.bit_shr(op_span, rhs_val, span)?,
        },
        Operator::Assignment(_asg) => {
            return Err(ShellError::IrEvalError {
                msg: "can't eval assignment with the `binary-op` instruction".into(),
                span: Some(span),
            });
        }
    };

    Ok(result)
}

/// Evaluate a call
fn eval_call<D: DebugContext>(
    ctx: &mut EvalContext<'_>,
    decl_id: DeclId,
    head: Span,
    input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    let EvalContext {
        engine_state,
        stack: caller_stack,
        args_base,
        redirect_out,
        redirect_err,
        ..
    } = ctx;

    let args_len = caller_stack.arguments.get_len(*args_base);
    // Commands such as `ignore --stderr` need errors as pipeline values so they can decide
    // whether to suppress or rethrow. A `try` that ends in such a call raises the error value
    // first, so that its handlers still run (see `raise_error_value`).
    let stderr_pipe_separate = matches!(
        redirect_err.as_ref(),
        Some(Redirection::Pipe(OutDest::PipeSeparate))
    );

    // Set up redirect modes
    let mut caller_stack = caller_stack.push_redirection(redirect_out.take(), redirect_err.take());

    let result = eval_call_frame::<D>(
        engine_state,
        &mut caller_stack,
        decl_id,
        head,
        *args_base,
        args_len,
        input,
    );

    drop(caller_stack);

    // Important that this runs, to reset state post-call:
    ctx.stack.arguments.leave_frame(ctx.args_base);
    ctx.redirect_out = None;
    ctx.redirect_err = None;

    match result {
        Err(err) if stderr_pipe_separate => Ok(PipelineExecutionData::from(PipelineData::Value(
            Value::error(err, head),
            None,
        ))),
        result => result,
    }
}

/// Evaluate a call to a command the way compiled code calls it. The call's arguments must be the
/// last ones on `stack`, which is where [`CallBuilder`] puts them.
///
/// The input is type checked and record spreads become flags. A custom command binds its
/// parameters and runs its block; any other command goes through
/// [`Command::run_with_exit_status`](nu_protocol::engine::Command::run_with_exit_status). Use this
/// rather than calling `run` on a command found by name, like a `from <ext>` converter, because it
/// may be a custom command.
///
/// This takes the builder so that a caller can't forget to clean up: the call's arguments are off
/// the stack when this returns, whatever the result. A caller that builds a call and then doesn't
/// run it removes them with [`Call::leave`].
pub fn eval_ir_call(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: CallBuilder,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let call = call.finish();
    let result = eval_finished_call(engine_state, stack, &call, input);
    call.leave(stack);
    result
}

/// The checks and the run of [`eval_ir_call`], which cleans up after any return from here.
fn eval_finished_call(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let Call {
        decl_id,
        head,
        args_base,
        args_len,
        ..
    } = *call;
    engine_state.signals().check(&head)?;
    // Normalizing the arguments re-pushes them at the end of the stack. A call without arguments
    // never set its `args_base`.
    if args_len != 0 && args_base + args_len != stack.arguments.get_base() {
        return Err(ShellError::IrEvalError {
            msg: "the call's arguments must be the last ones on the stack".into(),
            span: Some(head),
        });
    }
    let result = if engine_state.is_debugging() {
        eval_call_frame::<WithDebug>(
            engine_state,
            stack,
            decl_id,
            head,
            args_base,
            args_len,
            input,
        )
    } else {
        eval_call_frame::<WithoutDebug>(
            engine_state,
            stack,
            decl_id,
            head,
            args_base,
            args_len,
            input,
        )
    };
    result.map(|p| p.body)
}

/// Run the command `decl_id` with the `args_len` arguments at `args_base` on `caller_stack`.
/// The caller removes the arguments from the stack afterwards.
fn eval_call_frame<D: DebugContext>(
    engine_state: &EngineState,
    caller_stack: &mut Stack,
    decl_id: DeclId,
    head: Span,
    args_base: usize,
    args_len: usize,
    mut input: PipelineData,
) -> Result<PipelineExecutionData, ShellError> {
    let decl = engine_state.get_decl(decl_id);
    if let Some(block_id) = decl.block_id() {
        // If the decl is a custom command
        let block = engine_state.get_block(block_id);

        // check types after acquiring block to avoid unnecessarily cloning Signature
        input = input.prepare_range_input(&block.signature, engine_state);
        check_input_types(&input, &block.signature, head)?;

        // Expand record spreads into named flags; drop null named values.
        let args_len =
            normalize_call_arguments(&block.signature, caller_stack, args_base, args_len)?;

        // Set up a callee stack with the captures and move arguments from the stack into variables
        let mut callee_stack =
            caller_stack.gather_captures_without_parent(engine_state, &block.captures);

        gather_arguments(
            engine_state,
            block,
            caller_stack,
            &mut callee_stack,
            args_base,
            args_len,
            head,
        )?;

        // Snapshot the call's return destination onto the callee stack. Intermediate
        // expressions in the body may temporarily set OutDest::Value (e.g. `if (…)`);
        // Stack::is_stdout_redirected / `is-redirected` read this frame instead.
        // See Stack::with_invocation_stdout for details.
        let mut callee_stack = callee_stack.with_invocation_stdout(caller_stack.stdout().clone());

        // Add one to the recursion count, so we don't recurse too deep. Stack overflows are not
        // recoverable in Rust.
        callee_stack.recursion_count += 1;

        // The callee keeps the caller as its parent, so `scope variables` can list the caller's
        // variables. Lend them for the call instead of copying them; the guard takes them back
        // when it drops at the end of this block, even if the body panics.
        let result = {
            let mut lent = caller_stack.lend_vars(&mut callee_stack);
            eval_block_with_early_return::<D>(engine_state, lent.callee(), block, input)
        };

        // Move environment variables back into the caller stack scope if requested to do so
        if block.redirect_env {
            redirect_env(engine_state, caller_stack, &callee_stack);
        }

        result
    } else {
        let signature = engine_state.get_signature_cached(decl_id);

        // `ignore` intentionally handles upstream error values at command level.
        // Skip early input-error propagation for the built-in `ignore` command so
        // `run()` can apply `--stderr`/`--show-errors` semantics.
        let allow_error_input = matches!(input, PipelineData::Value(Value::Error { .. }, ..))
            && engine_state
                .find_decl(b"ignore", &[])
                .is_some_and(|ignore_decl_id| ignore_decl_id == decl_id);
        if !allow_error_input {
            input = input.prepare_range_input(&signature, engine_state);
            check_input_types(&input, &signature, head)?;
        }

        // Expand record spreads into named flags; drop null named values.
        let args_len = normalize_call_arguments(&signature, caller_stack, args_base, args_len)?;

        // FIXME: precalculate this and save it somewhere
        let span = Span::merge_many(
            std::iter::once(head).chain(
                caller_stack
                    .arguments
                    .get_args(args_base, args_len)
                    .iter()
                    .flat_map(|arg| arg.span()),
            ),
        );

        let call = Call {
            decl_id,
            head,
            span,
            args_base,
            args_len,
        };

        // Make sure that iterating value itself can be interrupted.
        // e.g: 0..inf | to md
        if let PipelineData::Value(v, ..) = &mut input {
            v.inject_signals(engine_state);
        }
        // Run the call
        decl.run_with_exit_status(engine_state, caller_stack, &call, input)
    }
}

/// Find the flag of a custom command's signature that a named argument sets.
fn find_named_flag<'a>(
    sig: &'a Signature,
    name: &[u8],
    short: &[u8],
    span: Span,
) -> Result<&'a Flag, ShellError> {
    sig.named
        .iter()
        .find(|n| match (n.long_name(), n.short) {
            (Some(long), _) => long.as_bytes() == name,
            // Short-only flag: match on the short character
            (None, Some(s)) => s.encode_utf8(&mut [0; 4]).as_bytes() == short,
            (None, None) => false,
        })
        .ok_or_else(|| ShellError::IrEvalError {
            msg: format!(
                "block does not have an argument named `{}`",
                String::from_utf8_lossy(name)
            ),
            span: Some(span),
        })
}

pub(crate) fn expect_named_var_id(arg: &Flag, span: Span) -> Result<VarId, ShellError> {
    arg.var_id.ok_or_else(|| ShellError::IrEvalError {
        msg: format!(
            "block signature is missing var id for named arg `{}`",
            arg.long
        ),
        span: Some(span),
    })
}

fn expect_positional_var_id(arg: &PositionalArg, span: Span) -> Result<VarId, ShellError> {
    arg.var_id.ok_or_else(|| ShellError::IrEvalError {
        msg: format!(
            "block signature is missing var id for positional arg `{}`",
            arg.name
        ),
        span: Some(span),
    })
}

/// Normalize call arguments: expand record spreads into named flags; drop null
/// named values unless the flag type accepts `nothing`.
///
/// Returns the new argument list length after rewriting the frame starting at `args_base`.
fn normalize_call_arguments(
    signature: &Signature,
    stack: &mut Stack,
    args_base: usize,
    args_len: usize,
) -> Result<usize, ShellError> {
    // Only spreads and null named values are rewritten. Most calls have neither, so leave
    // their arguments in place instead of moving them out and back.
    let needs_rewrite = stack
        .arguments
        .get_args(args_base, args_len)
        .iter()
        .any(|arg| {
            matches!(
                arg,
                Argument::Spread { .. }
                    | Argument::Named {
                        val: Value::Nothing { .. },
                        ..
                    }
            )
        });
    if !needs_rewrite {
        return Ok(args_len);
    }
    let raw: Vec<Argument> = stack.arguments.drain_args(args_base, args_len).collect();
    let expanded = normalize_engine_arguments(signature, raw)?;
    let new_len = expanded.len();
    for arg in expanded {
        stack.arguments.push(arg);
    }
    Ok(new_len)
}

/// Move arguments from the stack into variables for a custom command
fn gather_arguments(
    engine_state: &EngineState,
    block: &Block,
    caller_stack: &mut Stack,
    callee_stack: &mut Stack,
    args_base: usize,
    args_len: usize,
    call_head: Span,
) -> Result<(), ShellError> {
    let mut positional_iter = block
        .signature
        .required_positional
        .iter()
        .map(|p| (p, true))
        .chain(
            block
                .signature
                .optional_positional
                .iter()
                .map(|p| (p, false)),
        );

    // Arguments that didn't get consumed by required/optional
    let mut rest = vec![];
    let mut rest_span: Option<Span> = None;

    // If the rest param uses ExternalArgument shape (untyped `def --wrapped` or `known extern`),
    // tilde and ndots in bare glob values should be expanded, matching `run-external` behavior so
    // that `$args | to nuon` shows expanded paths (e.g. `/home/user`) rather than `~`.
    // We detect this via `allows_unknown_args`, which is set for all `def --wrapped` and
    // `known extern` commands, and only affects `Value::Glob` values (explicit `[...rest: string]`
    // produces `Value::String`, not `Value::Glob`, so those are unaffected).
    let expand_glob_args = block.signature.allows_unknown_args;

    // If we encounter a spread, all further positionals should go to rest
    let mut always_spread = false;
    let mut remaining_required = block.signature.required_positional.len();

    for arg in caller_stack.arguments.drain_args(args_base, args_len) {
        match arg {
            Argument::Positional { span, val, .. } => {
                // Don't check next positional arg if we encountered a spread previously
                let next = (!always_spread).then(|| positional_iter.next()).flatten();
                if let Some((positional_arg, required)) = next {
                    let var_id = expect_positional_var_id(positional_arg, span)?;
                    // By checking the type of the bound variable rather than converting the
                    // SyntaxShape here, we might be able to save some allocations and effort. The
                    // type of an optional parameter without a default value includes `nothing`.
                    let variable = engine_state.get_var(var_id);
                    // As for a flag, null selects the default value, unless the type accepts null.
                    let val = match &positional_arg.default_value {
                        Some(default)
                            if val.is_nothing() && !val.is_assignable_to(&variable.ty) =>
                        {
                            default.clone()
                        }
                        _ => val,
                    };
                    check_type(&val, &variable.ty)?;
                    if required {
                        remaining_required = remaining_required.saturating_sub(1);
                    }
                    callee_stack.add_var(var_id, val);
                } else {
                    // Use the argument's call-site span (not val.span()) so rest spans stay in
                    // source order. Values may keep definition/origin spans (e.g. metadata).
                    rest_span = Some(rest_span.map_or(span, |s| s.append(span)));
                    let val = if expand_glob_args {
                        expand_external_glob_arg(val)
                    } else {
                        val
                    };
                    rest.push(val);
                }
            }
            Argument::Spread {
                vals,
                span: spread_span,
                ..
            } => match vals {
                Value::List { vals, .. } => {
                    // Dual-purpose `...$x`: a list before unfilled required positionals would
                    // leave them unbound (list items go only to rest).
                    if remaining_required > 0 && !always_spread {
                        return Err(crate::named_flags::list_spread_before_required_error(
                            spread_span,
                        ));
                    }
                    rest.extend(vals);
                    rest_span = Some(rest_span.map_or(spread_span, |s| s.append(spread_span)));
                    always_spread = true;
                }
                Value::Nothing { .. } => {
                    // Same rule as list spreads: null rest-mode before required positionals
                    // would leave them unbound.
                    if remaining_required > 0 && !always_spread {
                        return Err(crate::named_flags::list_spread_before_required_error(
                            spread_span,
                        ));
                    }
                    rest_span = Some(rest_span.map_or(spread_span, |s| s.append(spread_span)));
                    always_spread = true;
                }
                // Record spreads should already be expanded by `normalize_call_arguments`.
                Value::Record { .. } => {
                    return Err(ShellError::IrEvalError {
                        msg: "internal error: unexpanded record spread in gather_arguments".into(),
                        span: Some(spread_span),
                    });
                }
                Value::Error { error, .. } => return Err(*error),
                _ => return Err(ShellError::CannotSpreadAsList { span: vals.span() }),
            },
            Argument::Flag {
                data,
                name,
                short,
                span,
            } => {
                let flag = find_named_flag(&block.signature, &data[name], &data[short], span)?;
                callee_stack.add_var(expect_named_var_id(flag, span)?, Value::bool(true, span))
            }
            Argument::Named {
                data,
                name,
                short,
                span,
                val,
                ..
            } => {
                // Null should already have been dropped in `normalize_call_arguments`
                // when the flag type does not accept nothing. Check computed flag values
                // against the declared type because the parser may not know their type.
                let flag = find_named_flag(&block.signature, &data[name], &data[short], span)?;
                if let Some(shape) = &flag.arg {
                    let ty = shape.to_type();
                    // Keep parser-compatible custom values available to the command.
                    if !matches!(&val, Value::Custom { .. })
                        || !val.get_type().is_assignable_to(&ty)
                    {
                        check_type(&val, &ty)?;
                    }
                } else {
                    check_switch_value(flag, &val, span)?;
                }
                callee_stack.add_var(expect_named_var_id(flag, span)?, val)
            }
            Argument::ParserInfo { .. } => (),
        }
    }

    // Add the collected rest of the arguments if a spread argument exists
    if let Some(rest_arg) = &block.signature.rest_positional {
        let rest_span = rest_span.unwrap_or(call_head);
        let var_id = expect_positional_var_id(rest_arg, rest_span)?;
        // The arguments of `def --wrapped` are for an external command, which gets text anyway.
        if !block.signature.allows_unknown_args
            && let Type::List(item_type) = &engine_state.get_var(var_id).ty
            && **item_type != Type::Any
        {
            for val in &rest {
                check_type(val, item_type)?;
            }
        }
        callee_stack.add_var(var_id, Value::list(rest, rest_span));
    }

    // Check for arguments that haven't yet been set and set them to their defaults
    for (positional_arg, _) in positional_iter {
        let var_id = expect_positional_var_id(positional_arg, call_head)?;
        callee_stack.add_var(
            var_id,
            positional_arg
                .default_value
                .clone()
                .unwrap_or(Value::nothing(call_head)),
        );
    }

    // Defaults pushed below never match a later flag, so only the variables bound so far need
    // checking, and each default can be pushed without `add_var`'s scan.
    let bound = callee_stack.vars.len();
    for named_arg in &block.signature.named {
        if let Some(var_id) = named_arg.var_id {
            // For named arguments, we do this check by looking to see if the variable was set yet on
            // the stack. This assumes that the stack's variables was previously empty, but that's a
            // fair assumption for a brand new callee stack.
            if !callee_stack.vars[..bound]
                .iter()
                .any(|(id, _)| *id == var_id)
            {
                let val = if named_arg.arg.is_none() {
                    Value::bool(false, call_head)
                } else if let Some(value) = &named_arg.default_value {
                    value.clone()
                } else {
                    Value::nothing(call_head)
                };
                callee_stack.vars.push((var_id, val));
            }
        }
    }

    Ok(())
}

/// Type check helper. Produces `CantConvert` error if `val` is not compatible with `ty`.
fn check_type(val: &Value, ty: &Type) -> Result<(), ShellError> {
    match val {
        Value::Error { error, .. } => Err(*error.clone()),
        _ if val.is_assignable_to(ty) => Ok(()),
        _ => Err(ShellError::CantConvert {
            to_type: ty.to_string(),
            from_type: val.get_type().to_string(),
            span: val.span(),
            help: val.explain_type_mismatch(ty),
        }),
    }
}

/// Whether appending `rhs` to a list `lhs` can't change the list's type because every appended
/// item fits the type of an element already in `lhs`.
fn list_append_fits_existing_elements(lhs: &Value, op: &Operator, rhs: &Value) -> bool {
    let (
        Operator::Math(Math::Concatenate),
        Value::List { vals: lhs, .. },
        Value::List { vals: rhs, .. },
    ) = (op, lhs, rhs)
    else {
        return false;
    };
    // An item that fits one element fits the list's type. Searching from the end finds it within a
    // few elements when a loop appends a mix of types, such as rows with a `null` cell.
    rhs.iter().all(|item| {
        lhs.iter()
            .rev()
            .any(|el| item.is_assignable_to(&el.get_type()))
    })
}

/// Static type for a cell-path assignment, when the variable's annotation resolves `path`.
fn static_assignment_type(
    ctx: &EvalContext<'_>,
    var_id: VarId,
    path: &[PathMember],
) -> Option<Type> {
    if !nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS.get() {
        return None;
    }
    let variable = ctx.engine_state.get_var(var_id);
    variable.ty.follow_cell_path(path).map(|ty| ty.into_owned())
}

/// Whether a cell-path assignment falls back to checking the runtime value.
///
/// Only concrete aggregate annotations can have members added at runtime; members under `any`
/// stay unchecked.
fn runtime_assignment_check_applies(
    ctx: &EvalContext<'_>,
    var_id: VarId,
    path: &[PathMember],
) -> bool {
    if !nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS.get() {
        return false;
    }
    let variable = ctx.engine_state.get_var(var_id);
    if !matches!(
        variable.ty,
        Type::Record(_) | Type::Table(_) | Type::List(_)
    ) {
        return false;
    }
    // Members under an `any` annotation stay unchecked.
    let under_any =
        (0..path.len()).any(
            |n| match variable.ty.follow_cell_path(&path[..n]).as_deref() {
                Some(Type::Any) => true,
                Some(Type::List(inner)) => {
                    **inner == Type::Any && matches!(&path[n], PathMember::String { .. })
                }
                _ => false,
            },
        );
    !under_any
}

/// Expected type for a cell-path assignment or compound assignment.
///
/// Uses the static variable type when it resolves `path`, otherwise falls back to the current
/// runtime value for concrete aggregate types whose members may have been added at runtime.
fn assignment_expected_type(
    ctx: &EvalContext<'_>,
    var_id: VarId,
    path: &[PathMember],
    span: Span,
) -> Option<Type> {
    if let Some(ty) = static_assignment_type(ctx, var_id, path) {
        return Some(ty);
    }
    if !runtime_assignment_check_applies(ctx, var_id, path) {
        return None;
    }
    let value = ctx.stack.get_var(var_id, span).ok()?;
    runtime_cell_path_type(&value, path)
}

/// Type of the existing runtime cells that a cell-path assignment would overwrite.
///
/// Mirrors `Value::mutate_data_at_cell_path`: missing members yield `None`, table columns are
/// checked per row, and optional flags are ignored so a missing optional member stays unchecked.
fn runtime_cell_path_type(value: &Value, path: &[PathMember]) -> Option<Type> {
    let Some((member, rest)) = path.split_first() else {
        // A `null` placeholder doesn't fix the field's type (#18953).
        return (!value.is_nothing()).then(|| value.get_type());
    };

    match (value, member) {
        (Value::Record { val: record, .. }, PathMember::String { val, casing, .. }) => {
            runtime_cell_path_type(record.cased(*casing).get(val)?, rest)
        }
        (Value::List { vals, .. }, PathMember::String { .. }) => {
            if let Some(path) = Value::try_put_int_path_member_on_top(path) {
                return runtime_cell_path_type(value, &path);
            }
            vals.iter()
                .filter(|row| matches!(row, Value::Record { .. }))
                .filter_map(|row| runtime_cell_path_type(row, path))
                .reduce(|acc, ty| acc.union(ty))
        }
        (Value::List { vals, .. }, PathMember::Int { val: idx, .. }) => {
            runtime_cell_path_type(vals.get(*idx)?, rest)
        }
        _ => None,
    }
}

/// Type check and convert value for assignment.
fn check_assignment_type(
    val: Value,
    target_ty: &Type,
    assignment_span: Span,
) -> Result<Value, ShellError> {
    match val {
        Value::Error { error, .. } => Err(*error),
        _ if val.is_assignable_to(target_ty) => Ok(val), // No conversion needed, but compatible
        _ => {
            let expected = target_ty.to_string();
            let actual = val.get_type().to_string();

            let mut err = LabeledError::new("Type mismatch.");
            err = err.with_code("nu::shell::type_mismatch");

            // Some values, like `$env.CMD_DURATION_MS`, are generated internally and don't have
            // spans that are relevant to users.
            // We avoid incorrect error labels by checking for that here.
            if !(val.span() == Span::unknown() || val.span() == Span::test_data()) {
                err = err.with_label(format!("the value is a {actual}"), val.span());
            }

            err = err.with_label(
                format!("expected {expected}, got {actual}"),
                assignment_span,
            );

            if let Some(help) = val.explain_type_mismatch(target_ty) {
                err = err.with_help(help);
            }

            Err(ShellError::LabeledError(err.into()))
        }
    }
}

/// Type check pipeline input against command's input types
fn check_input_types(
    input: &PipelineData,
    signature: &Signature,
    head: Span,
) -> Result<(), ShellError> {
    let io_types = &signature.input_output_types;
    // Whether the command takes a type matching `pred`, directly or inside a `oneof`.
    let accepts = |pred: fn(&Type) -> bool| {
        io_types.iter().any(|(ty, _)| match ty {
            Type::OneOf(oneof) => oneof.iter().any(pred),
            ty => pred(ty),
        })
    };

    // If a command doesn't have any input/output types, then treat command input type as any
    if io_types.is_empty() {
        return Ok(());
    }

    // If a command only has a nothing input type, then allow any input data
    if io_types.iter().all(|(intype, _)| intype == &Type::Nothing) {
        return Ok(());
    }

    match input {
        // early return error directly if detected
        PipelineData::Value(Value::Error { error, .. }, ..) => return Err(*error.clone()),
        // A custom value may stand in for a list, table or record (it converts to its base value
        // at runtime), so a command taking any of those, directly or inside a `oneof`, is left to
        // decide at runtime, as `Type::is_assignable_to` does. Otherwise the custom value is
        // checked like any other input, so `[nothing -> X, polars_dataframe -> X]` rejects some
        // other plugin's custom value the same way `polars_dataframe -> X` does.
        PipelineData::Value(Value::Custom { .. }, ..)
            if accepts(|ty| matches!(ty, Type::List(_) | Type::Table(_) | Type::Record(_))) =>
        {
            return Ok(());
        }
        _ => (),
    }

    // Check if the input type is compatible with *any* of the command's possible input types
    if io_types
        .iter()
        .any(|(command_type, _)| input.is_assignable_to(command_type))
    {
        return Ok(());
    }

    let input_types: Vec<Type> = io_types.iter().map(|(input, _)| input.clone()).collect();
    let expected_string = combined_type_string(&input_types, "and");

    match (input, expected_string) {
        (PipelineData::Empty, _) => Err(ShellError::PipelineEmpty { dst_span: head }),
        // `null` into a command taking lists but no string or number, for which `""` or `0` could
        // be meant instead: suggest `default []`
        (PipelineData::Value(Value::Nothing { .. }, ..), Some(expected_string))
            if accepts(|ty| matches!(ty, Type::List(_) | Type::Table(_)))
                && !accepts(|ty| {
                    ty.is_numeric() || matches!(ty, Type::String | Type::Duration | Type::Filesize)
                }) =>
        {
            Err(ShellError::NothingInputNotSupported {
                exp_input_type: expected_string,
                dst_span: head,
                src_span: input.span().unwrap_or(head),
            })
        }
        (_, Some(expected_string)) => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: expected_string,
            wrong_type: input.get_type().to_string(),
            dst_span: head,
            src_span: input.span().unwrap_or(head),
        }),
        // expected_string didn't generate properly, so we can't show the proper error
        (_, None) => Err(ShellError::NushellFailed {
            msg: "Command input type strings is empty, despite being non-zero earlier".to_string(),
        }),
    }
}

/// Get a variable with the span it was defined with, for `metadata $x` and closure captures.
///
/// Values with no source location of their own, like `$nu.pid` or `$NU_LIB_DIRS`, take `span`
/// instead, because their placeholder span would point an error label at the host env vars.
fn get_var_with_origin(
    ctx: &EvalContext<'_>,
    var_id: VarId,
    span: Span,
) -> Result<Value, ShellError> {
    let value = ctx.stack.get_var_with_origin(var_id, span).or_else(|err| {
        if var_id == nu_protocol::NU_VARIABLE_ID {
            ctx.engine_state.get_nu_constant(ctx.stack)
        } else {
            ctx.engine_state.get_constant(var_id).cloned()
        }
        .ok_or(err)
    })?;
    let origin = value.span().fallback(span);
    Ok(value.with_span(origin))
}

/// Get variable from [`Stack`] or [`EngineState`]
fn get_var(ctx: &mut EvalContext<'_>, var_id: VarId, span: Span) -> Result<Value, ShellError> {
    match var_id {
        // $nu
        nu_protocol::NU_VARIABLE_ID => ctx
            .engine_state
            .get_nu_constant(ctx.stack)
            .map(|val| val.with_span(span))
            .ok_or(ShellError::VariableNotFoundAtRuntime { span }),
        // $env
        ENV_VARIABLE_ID => {
            let env_vars = ctx.stack.get_env_vars(ctx.engine_state);
            let env_columns = env_vars.keys();
            let env_values = env_vars.values();

            let mut pairs = env_columns
                .map(|x| x.to_string())
                .zip(env_values.cloned())
                .collect::<Vec<(String, Value)>>();

            pairs.sort_by(|a, b| a.0.cmp(&b.0));

            Ok(Value::record(pairs.into_iter().collect(), span))
        }
        id if id == nu_protocol::LAST_VARIABLE_ID => {
            // Truncation warning is deferred until after print (see evaluate_source).
            ctx.stack.defer_last_result_truncation_warning();
            ctx.stack.get_var(var_id, span)
        }
        _ => ctx.stack.get_var(var_id, span).or_else(|err| {
            if let Some(const_val) = ctx.engine_state.get_constant(var_id).cloned() {
                Ok(const_val.with_span(span))
            } else {
                Err(err)
            }
        }),
    }
}

/// Get an environment variable ([`EnvName`] compares names as the platform does)
fn get_env_var<'a>(ctx: &'a mut EvalContext<'_>, key: &str) -> Option<&'a Value> {
    // Read scopes in order
    for overlays in ctx
        .stack
        .env_vars
        .iter()
        .rev()
        .chain(std::iter::once(&ctx.engine_state.env_vars))
    {
        // Read overlays in order
        for overlay_name in ctx.stack.active_overlays.iter().rev() {
            let Some(map) = overlays.get(overlay_name) else {
                // Skip if overlay doesn't exist in this scope
                continue;
            };
            let hidden = ctx.stack.env_hidden.get(overlay_name);
            let is_hidden = |key: &EnvName| hidden.is_some_and(|hidden| hidden.contains(key));

            if let Some(val) = map
                // `EnvName` decides whether case matters
                .get(&EnvName::from(key))
                // Skip when encountering an overlay where the key is hidden
                .filter(|_| !is_hidden(&EnvName::from(key)))
            {
                return Some(val);
            }
        }
    }
    // Not found
    None
}

/// Helper to collect values into [`PipelineData`], preserving original span and metadata
///
/// The metadata is removed if it is the file data source, as that's just meant to mark streams.
///
/// It doesn't check pipefail. See [`checked_collect`] for that.
fn collect(pipe: PipelineExecutionData, fallback_span: Span) -> Result<PipelineData, ShellError> {
    let mut data = pipe.body;
    let span = data.span().unwrap_or(fallback_span);
    let metadata = data.take_metadata().and_then(|m| m.for_collect());
    // A child stream without captured stdout carries no data: the external already wrote
    // its output to the inherited stdout or a redirection target. Collecting it into a
    // value would fabricate an empty string, which prints as a stray blank line when the
    // collected output is displayed (#18765). Wait for the child instead, so a failure
    // still surfaces as an error, and collect to Empty like a drained stream.
    #[cfg(feature = "os")]
    {
        let stdout_uncaptured = matches!(
            &data,
            PipelineData::ByteStream(stream, ..)
                if matches!(stream.source(), ByteStreamSource::Child(child) if child.stdout.is_none())
        );
        if stdout_uncaptured {
            data.drain()?;
            return Ok(PipelineData::empty());
        }
    }
    let value = data.into_value(span)?;
    Ok(PipelineData::value(value, metadata))
}

/// Like [`collect`], but if pipefail is enabled and an external in the pipeline failed, return
/// its error instead of the collected value.
#[cfg(feature = "os")]
fn checked_collect(
    mut pipe: PipelineExecutionData,
    fallback_span: Span,
) -> Result<PipelineData, ShellError> {
    // Read the output before waiting on the externals. One that fills a pipe nobody reads never
    // exits.
    let exit = std::mem::take(&mut pipe.exit);
    let collected = collect(pipe, fallback_span)?;
    if nu_experimental::PIPE_FAIL.get() {
        check_exit_status_future(exit)?;
    }
    Ok(collected)
}

/// When an error takes the place of an external's output, nothing is left to read the stderr it
/// captured for the next command, so write that to `stderr`, where it would have gone
/// uncaptured.
#[cfg(feature = "os")]
fn show_failed_stderr(data: PipelineData, engine_state: &EngineState, stderr: &OutDest) {
    let PipelineData::ByteStream(mut stream, ..) = data else {
        return;
    };
    let signals = stream.signals().clone();
    if let ByteStreamSource::Child(child) = stream.source_mut()
        && let Some(mut pipe) = child.stderr.take()
    {
        let mut bytes = Vec::new();
        // The error is what reaches `catch`, so a failure to show stderr isn't reported.
        if std::io::Read::read_to_end(&mut pipe, &mut bytes).is_ok() {
            let _ = nu_protocol::write_to_out_dest(
                &bytes,
                stderr,
                child.span(),
                false,
                engine_state,
                &signals,
            );
        }
    }
}

/// Put the data at the end of a `try` body or `catch` block back in `reg`, unless it is an error
/// value: raise that instead, so that `catch` and `finally` handle it.
///
/// The error value usually comes from the last call there, which runs with the stderr mode of the
/// command after the `try`. When that command is `complete`, `ignore`, `save` or `tee`, a failing
/// call returns its error as a value for it to handle, and the error would otherwise pass through
/// the `try` without reaching the handlers. If only `finally` handles it, `end-finally` puts it
/// back in `reg` as a value, so the next command still gets it as it would without `finally`.
///
/// `break`, `continue` and `exit` are raised as plain errors: they leave the `try` as usual and
/// never come back as a value.
fn raise_error_value(
    ctx: &mut EvalContext<'_>,
    reg: RegId,
    data: PipelineData,
) -> Result<InstructionResult, ShellError> {
    match data {
        PipelineData::Value(Value::Error { error, .. }, _) => match *error {
            error @ (ShellError::Break { .. }
            | ShellError::Continue { .. }
            | ShellError::Exit { .. }) => Err(error),
            _ => Ok(InstructionResult::RaiseErrorValue { error, reg }),
        },
        data => {
            ctx.put_reg(reg, PipelineExecutionData::from(data));
            Ok(InstructionResult::Continue)
        }
    }
}

/// [`collect`] at the end of a `try` block, so that its errors surface inside the `try`.
///
/// A value can only hold stdout, but the next command may have asked for the external's stderr
/// on its own pipe (`ignore`, `save --stderr`, `complete`, `tee --stderr`). Such a child is
/// buffered instead: both pipes are read to the end, its exit status is checked here, and it is
/// passed on as a finished external that still has its stderr (#19335). If an error takes the
/// place of its output, the stderr it captured goes to `stderr`.
#[cfg(feature = "os")]
fn try_collect(
    mut pipe: PipelineExecutionData,
    fallback_span: Span,
    engine_state: &EngineState,
    stderr: &OutDest,
) -> Result<PipelineData, ShellError> {
    if let PipelineData::ByteStream(stream, ..) = &mut pipe.body
        && let nu_protocol::ByteStreamSource::Child(child) = stream.source_mut()
        && child.stderr.is_some()
    {
        // Read the pipes before waiting on the pipeline's exit statuses: a child that fills a
        // pipe nobody reads never exits.
        let mut checked = child.buffer_output();
        if checked.is_ok() && nu_experimental::PIPE_FAIL.get() {
            checked = check_exit_status_future(pipe.exit);
        }
        if let Err(err) = checked {
            show_failed_stderr(pipe.body, engine_state, stderr);
            return Err(err);
        }
        return Ok(pipe.body);
    }
    checked_collect(pipe, fallback_span)
}

/// Helper for drain behavior.
fn drain(
    ctx: &mut EvalContext<'_>,
    data: PipelineExecutionData,
) -> Result<InstructionResult, ShellError> {
    use self::InstructionResult::*;

    match data.body {
        PipelineData::ByteStream(stream, ..) => {
            let span = stream.span();
            let callback_spans = stream.get_caller_spans().clone();
            if let Err(mut err) = stream.drain() {
                ctx.stack.set_last_error(&err);
                if callback_spans.is_empty() {
                    return Err(err);
                } else {
                    for s in callback_spans {
                        err = EvalBlockWithInputError::wrap(err, s, EvalBlockWithInputError::CALLER)
                    }
                    return Err(err);
                }
            } else {
                ctx.stack.set_last_exit_code(0, span);
            }
        }
        PipelineData::ListStream(stream, ..) => {
            let callback_spans = stream.get_caller_spans().clone();
            if let Err(mut err) = stream.drain() {
                if callback_spans.is_empty() {
                    return Err(err);
                } else {
                    for s in callback_spans {
                        err = EvalBlockWithInputError::wrap(err, s, EvalBlockWithInputError::CALLER)
                    }
                    return Err(err);
                }
            }
        }
        PipelineData::Value(Value::Error { error, .. }, ..) => return Err(*error),
        PipelineData::Value(..) | PipelineData::Empty => {}
    }

    let pipefail = nu_experimental::PIPE_FAIL.get();
    if !pipefail {
        return Ok(Continue);
    }
    #[cfg(feature = "os")]
    {
        check_exit_status_future(data.exit).map(|_| Continue)
    }
    #[cfg(not(feature = "os"))]
    Ok(Continue)
}

/// Helper for drainIfEnd behavior, which only a `try` without `catch` or `finally` uses
fn drain_if_end(
    ctx: &mut EvalContext<'_>,
    data: PipelineExecutionData,
) -> Result<PipelineData, ShellError> {
    // Take the redirection so it doesn't leak to the command after the `try`, even on error.
    let stack = &mut ctx
        .stack
        .push_redirection(ctx.redirect_out.take(), ctx.redirect_err.take());
    let result = data.body.drain_to_out_dests(ctx.engine_state, stack)?;
    leave_plain_try(
        result,
        #[cfg(feature = "os")]
        data.exit,
    )
}

/// Let `data` leave a `try` without `catch` or `finally`, whose errors must not escape it.
///
/// A stream is read after the `try`, so an error in it ends the stream there. Otherwise, an
/// external in `exit` that failed gives an error.
fn leave_plain_try(
    data: PipelineData,
    #[cfg(feature = "os")] exit: Vec<Option<nu_protocol::process::ExitStatusGuard>>,
) -> Result<PipelineData, ShellError> {
    let data = data.end_at_error();

    #[cfg(feature = "os")]
    if nu_experimental::PIPE_FAIL.get() {
        // A stream that goes on to the next command can't wait for its externals to exit: they
        // may only finish once it reads them. Their exit statuses are ignored instead, as without
        // pipefail, so a failure after the `try` doesn't escape it.
        if matches!(
            data,
            PipelineData::ByteStream(..) | PipelineData::ListStream(..)
        ) {
            for guard in exit.into_iter().flatten() {
                *guard
                    .ignore_error
                    .lock()
                    .expect("lock ignore error should success") = true;
            }
        } else {
            check_exit_status_future(exit)?;
        }
    }
    Ok(data)
}

enum RedirectionStream {
    Out,
    Err,
}

/// Open a file for redirection
fn open_file(ctx: &EvalContext<'_>, path: &Value, append: bool) -> Result<Arc<File>, ShellError> {
    let path_expanded =
        expand_path_with(path.as_str()?, ctx.engine_state.cwd(Some(ctx.stack))?, true);
    let mut options = File::options();
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    let file = options
        .create(true)
        .open(&path_expanded)
        .map_err(|err| IoError::new(err, path.span(), path_expanded))?;
    Ok(Arc::new(file))
}

/// Set up a [`Redirection`] from a [`RedirectMode`]
fn eval_redirection(
    ctx: &mut EvalContext<'_>,
    mode: &RedirectMode,
    span: Span,
    which: RedirectionStream,
) -> Result<Option<Redirection>, ShellError> {
    match mode {
        RedirectMode::Pipe => Ok(Some(Redirection::Pipe(OutDest::Pipe))),
        RedirectMode::PipeRaw => Ok(Some(Redirection::Pipe(OutDest::PipeRaw))),
        RedirectMode::PipeSeparate => Ok(Some(Redirection::Pipe(OutDest::PipeSeparate))),
        RedirectMode::Value => Ok(Some(Redirection::Pipe(OutDest::Value))),
        RedirectMode::Null => Ok(Some(Redirection::Pipe(OutDest::Null))),
        RedirectMode::Inherit => Ok(Some(Redirection::Pipe(OutDest::Inherit))),
        RedirectMode::Print => Ok(Some(Redirection::Pipe(OutDest::Print))),
        RedirectMode::File { file_num } => {
            let file = ctx
                .files
                .get(*file_num as usize)
                .cloned()
                .flatten()
                .ok_or_else(|| ShellError::IrEvalError {
                    msg: format!("Tried to redirect to file #{file_num}, but it is not open"),
                    span: Some(span),
                })?;
            Ok(Some(Redirection::File(file)))
        }
        RedirectMode::Caller => Ok(match which {
            RedirectionStream::Out => ctx.stack.pipe_stdout().cloned().map(Redirection::Pipe),
            RedirectionStream::Err => ctx.stack.pipe_stderr().cloned().map(Redirection::Pipe),
        }),
    }
}

/// Do an `iterate` instruction. This can be called repeatedly to get more values from an iterable
fn eval_iterate(
    ctx: &mut EvalContext<'_>,
    dst: RegId,
    stream: RegId,
    end_index: usize,
    span: Span,
) -> Result<InstructionResult, ShellError> {
    let mut data = ctx.take_reg(stream);
    if let PipelineData::ListStream(list_stream, _) = &mut data.body {
        // Modify the stream, taking one value off, and branching if it's empty
        if let Some(val) = list_stream.next_value() {
            ctx.put_reg(dst, PipelineExecutionData::from(val.into_pipeline_data()));
            ctx.put_reg(stream, data); // put the stream back so it can be iterated on again
            Ok(InstructionResult::Continue)
        } else {
            ctx.put_reg(dst, PipelineExecutionData::empty());
            Ok(InstructionResult::Branch(end_index))
        }
    } else {
        // Convert the PipelineData to an iterator, and wrap it in a ListStream so it can be
        // iterated on
        let metadata = data.body.take_metadata();
        let span = data.span().unwrap_or(span);
        ctx.put_reg(
            stream,
            PipelineExecutionData::from(PipelineData::list_stream(
                ListStream::new(data.body.into_iter(), span, Signals::EMPTY),
                metadata,
            )),
        );
        eval_iterate(ctx, dst, stream, end_index, span)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn eval_ir_call_rejects_arguments_below_the_top_of_the_stack() {
        let engine_state = EngineState::new();
        let mut stack = Stack::new();
        let mut call = Call::build(DeclId::new(0), Span::test_data());
        call.add_positional(&mut stack, Span::test_data(), Value::test_int(1));
        // Another call's argument now sits above this call's.
        Call::build(DeclId::new(0), Span::test_data()).add_positional(
            &mut stack,
            Span::test_data(),
            Value::test_int(2),
        );

        let result = eval_ir_call(&engine_state, &mut stack, call, PipelineData::empty());
        assert!(matches!(result, Err(ShellError::IrEvalError { .. })));
    }

    #[test]
    fn eval_ir_call_stops_when_interrupted() {
        let mut engine_state = EngineState::new();
        engine_state.set_signals(Signals::new(Arc::new(AtomicBool::new(true))));

        let result = eval_ir_call(
            &engine_state,
            &mut Stack::new(),
            Call::build(DeclId::new(0), Span::test_data()),
            PipelineData::empty(),
        );
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
    }

    #[test]
    fn eval_ir_call_removes_only_its_own_arguments_when_it_stops_early() {
        let mut engine_state = EngineState::new();
        engine_state.set_signals(Signals::new(Arc::new(AtomicBool::new(true))));
        let mut stack = Stack::new();
        // An argument of a call that's still being built, which has to survive.
        Call::build(DeclId::new(0), Span::test_data()).add_positional(
            &mut stack,
            Span::test_data(),
            Value::test_int(1),
        );
        let mut call = Call::build(DeclId::new(0), Span::test_data());
        call.add_positional(&mut stack, Span::test_data(), Value::test_int(2));

        let result = eval_ir_call(&engine_state, &mut stack, call, PipelineData::empty());

        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(stack.arguments.get_base(), 1);
    }
}
