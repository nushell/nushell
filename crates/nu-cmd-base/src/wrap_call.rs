use nu_engine::CallExt;
use nu_protocol::{
    DeclId, FromValue, ShellError, Span,
    engine::{Call, EngineState, Stack, StateWorkingSet},
};

/// A helper utility to aid in implementing commands which have the same behavior for `run` and `run_const`.
///
/// Only supports functions in [`Call`] and [`CallExt`] which have a `const` suffix.
///
/// To use, the actual command logic should be moved to a function. Then, `eval` and `eval_const` can be implemented like this:
/// ```rust
/// # use nu_engine::command_prelude::*;
/// # use nu_cmd_base::WrapCall;
/// # fn do_command_logic(call: WrapCall) -> Result<PipelineData, ShellError> { Ok(PipelineData::empty()) }
///
/// # struct Command {}
/// # impl Command {
/// fn run(&self, engine_state: &EngineState, stack: &mut Stack, call: &Call) -> Result<PipelineData, ShellError> {
///     let call = WrapCall::Eval(engine_state, stack, call);
///     do_command_logic(call)
/// }
///
/// fn run_const(&self, working_set: &StateWorkingSet, stack: &mut Stack, call: &Call) -> Result<PipelineData, ShellError> {
///     let call = WrapCall::ConstEval(working_set, stack, call);
///     do_command_logic(call)
/// }
/// # }
/// ```
///
/// Then, the typical [`Call`] and [`CallExt`] operations can be called using destructuring:
///
/// ```rust
/// # use nu_engine::command_prelude::*;
/// # use nu_cmd_base::WrapCall;
/// # let ir_call = nu_protocol::ir::Call::build(nu_protocol::DeclId::new(0), Span::unknown()).finish();
/// # let call = WrapCall::Eval(&EngineState::new(), &mut Stack::new(), &ir_call);
/// # fn do_command_logic(call: WrapCall) -> Result<(), ShellError> {
/// let (call, required): (_, String) = call.req(0)?;
/// let (call, flag): (_, Option<i64>) = call.get_flag("number")?;
/// # Ok(())
/// # }
/// ```
///
/// A new `WrapCall` instance has to be returned after each function to ensure
/// that there is only ever one copy of mutable [`Stack`] reference.
pub enum WrapCall<'a> {
    Eval(&'a EngineState, &'a mut Stack, &'a Call),
    ConstEval(&'a StateWorkingSet<'a>, &'a mut Stack, &'a Call),
}

impl WrapCall<'_> {
    pub fn head(&self) -> Span {
        match self {
            WrapCall::Eval(_, _, call) => call.head,
            WrapCall::ConstEval(_, _, call) => call.head,
        }
    }

    pub fn decl_id(&self) -> DeclId {
        match self {
            WrapCall::Eval(_, _, call) => call.decl_id,
            WrapCall::ConstEval(_, _, call) => call.decl_id,
        }
    }

    pub fn has_flag<T: FromValue>(self, flag_name: &str) -> Result<(Self, bool), ShellError> {
        match self {
            WrapCall::Eval(engine_state, stack, call) => {
                let val = call.has_flag(engine_state, stack, flag_name)?;
                Ok((WrapCall::Eval(engine_state, stack, call), val))
            }
            WrapCall::ConstEval(working_set, stack, call) => {
                let val = call.has_flag_const(working_set, stack, flag_name)?;
                Ok((WrapCall::ConstEval(working_set, stack, call), val))
            }
        }
    }

    pub fn get_flag<T: FromValue>(self, name: &str) -> Result<(Self, Option<T>), ShellError> {
        match self {
            WrapCall::Eval(engine_state, stack, call) => {
                let val = call.get_flag(engine_state, stack, name)?;
                Ok((WrapCall::Eval(engine_state, stack, call), val))
            }
            WrapCall::ConstEval(working_set, stack, call) => {
                let val = call.get_flag_const(stack, name)?;
                Ok((WrapCall::ConstEval(working_set, stack, call), val))
            }
        }
    }

    pub fn req<T: FromValue>(self, pos: usize) -> Result<(Self, T), ShellError> {
        match self {
            WrapCall::Eval(engine_state, stack, call) => {
                let val = call.req(engine_state, stack, pos)?;
                Ok((WrapCall::Eval(engine_state, stack, call), val))
            }
            WrapCall::ConstEval(working_set, stack, call) => {
                let val = call.req_const(stack, pos)?;
                Ok((WrapCall::ConstEval(working_set, stack, call), val))
            }
        }
    }

    pub fn rest<T: FromValue>(self, pos: usize) -> Result<(Self, Vec<T>), ShellError> {
        match self {
            WrapCall::Eval(engine_state, stack, call) => {
                let val = call.rest(engine_state, stack, pos)?;
                Ok((WrapCall::Eval(engine_state, stack, call), val))
            }
            WrapCall::ConstEval(working_set, stack, call) => {
                let val = call.rest_const(stack, pos)?;
                Ok((WrapCall::ConstEval(working_set, stack, call), val))
            }
        }
    }

    pub fn opt<T: FromValue>(self, pos: usize) -> Result<(Self, Option<T>), ShellError> {
        match self {
            WrapCall::Eval(engine_state, stack, call) => {
                let val = call.opt(engine_state, stack, pos)?;
                Ok((WrapCall::Eval(engine_state, stack, call), val))
            }
            WrapCall::ConstEval(working_set, stack, call) => {
                let val = call.opt_const(stack, pos)?;
                Ok((WrapCall::ConstEval(working_set, stack, call), val))
            }
        }
    }
}
