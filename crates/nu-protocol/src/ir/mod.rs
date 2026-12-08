use crate::{
    BlockId, DeclId, Filesize, RegId, ShellError, Span, Value, VarId,
    ast::{CellPath, Operator, Pattern, RangeInclusion},
    engine::{EngineState, ScopeBindings},
};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

mod call;
mod display;
mod parser_info;

pub use call::*;
pub use display::{FmtInstruction, FmtIrBlock};
pub use parser_info::ParserInfo;

/// Instruction-index range where a nested block's local command/module bindings apply.
///
/// Keyword bodies (`if`/`for`/…) are IR-**inlined** into the parent block and never enter
/// `eval_ir_block`. The compiler records these regions so `scope` can resolve locals by
///  comparing the current program counter.
#[derive(Clone, Debug)]
pub struct ScopeRegion {
    /// Inclusive start index into [`IrBlock::instructions`].
    pub start: usize,
    /// Exclusive end index into [`IrBlock::instructions`].
    pub end: usize,
    pub bindings: Arc<ScopeBindings>,
}

impl ScopeRegion {
    pub fn contains(&self, instruction_index: usize) -> bool {
        self.start <= instruction_index && instruction_index < self.end
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct IrBlock {
    pub instructions: Vec<Instruction>,
    pub spans: Vec<Span>,
    #[serde(with = "serde_arc_u8_array")]
    pub data: Arc<[u8]>,
    /// Additional information that can be added to help with debugging
    pub comments: Vec<Box<str>>,
    pub register_count: u32,
    pub file_count: u32,
    /// Local scope regions for inlined nested blocks (see [`ScopeRegion`]).
    /// Not serialized — only meaningful in the process that compiled the block.
    #[serde(skip)]
    pub scope_regions: Vec<ScopeRegion>,
}

impl fmt::Debug for IrBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IrBlock")
            .field("instructions", &self.instructions)
            .field("spans", &self.spans)
            .field("data", &self.data)
            .field("comments", &self.comments)
            .field("register_count", &self.register_count)
            .field("file_count", &self.file_count)
            .field("scope_regions", &self.scope_regions.len())
            .finish()
    }
}

impl IrBlock {
    /// Returns a value that can be formatted with [`Display`](std::fmt::Display) to show a detailed
    /// listing of the instructions contained within this [`IrBlock`].
    pub fn display<'a>(&'a self, engine_state: &'a EngineState) -> FmtIrBlock<'a> {
        FmtIrBlock {
            engine_state,
            ir_block: self,
        }
    }

    /// Check that the instructions use only the registers, data, file slots and list or record
    /// capacity this block has room for, and that each has a span and a comment, so evaluating or
    /// displaying the block can't index out of bounds or allocate more than its size warrants.
    ///
    /// A compiled block always passes. This is for blocks read from outside, like a pickle's.
    /// Branch targets need no check: a branch past the end stops the block with an error.
    pub fn check_bounds(&self) -> Result<(), String> {
        let len = self.instructions.len();
        if self.spans.len() != len || self.comments.len() != len {
            return Err(format!(
                "{len} instructions have {} spans and {} comments",
                self.spans.len(),
                self.comments.len()
            ));
        }
        // The compiler writes every register it allocates and opens every file slot, so neither
        // count can be larger than that.
        if self.register_count as usize > len + 1 || self.file_count as usize > len {
            return Err(format!(
                "{len} instructions can't use {} registers and {} files",
                self.register_count, self.file_count
            ));
        }

        let reg = |reg: &RegId| match reg.get() < self.register_count {
            true => Ok(()),
            false => Err(format!("register {reg} is out of range")),
        };
        let data = |slice: &DataSlice| {
            let end = (slice.start as usize).checked_add(slice.len as usize);
            match end.is_some_and(|end| end <= self.data.len()) {
                true => Ok(()),
                false => Err(format!("data slice {slice:?} is out of range")),
            }
        };
        let file = |file_num: &u32| match *file_num < self.file_count {
            true => Ok(()),
            false => Err(format!("file {file_num} is out of range")),
        };
        // Each item of a list or record literal takes an instruction to add.
        let capacity = |capacity: &usize| match *capacity <= len {
            true => Ok(()),
            false => Err(format!("capacity {capacity} is out of range")),
        };
        let literal = |literal: &Literal| match literal {
            Literal::Binary(slice)
            | Literal::String(slice)
            | Literal::RawString(slice)
            | Literal::Filepath { val: slice, .. }
            | Literal::Directory { val: slice, .. }
            | Literal::GlobPattern { val: slice, .. } => data(slice),
            Literal::Range {
                start, step, end, ..
            } => [start, step, end].into_iter().try_for_each(reg),
            Literal::List { capacity: n } | Literal::Record { capacity: n } => capacity(n),
            Literal::Bool(_)
            | Literal::Int(_)
            | Literal::Float(_)
            | Literal::Filesize(_)
            | Literal::Duration(_)
            | Literal::Block(_)
            | Literal::Closure(_)
            | Literal::RowCondition(_)
            | Literal::CellPath(_)
            | Literal::Date(_)
            | Literal::Nothing
            | Literal::Empty => Ok(()),
        };

        for instruction in &self.instructions {
            match instruction {
                Instruction::Unreachable
                | Instruction::DropVariable { .. }
                | Instruction::Jump { .. }
                | Instruction::UnwindJump { .. }
                | Instruction::OnError { .. }
                | Instruction::PopErrorHandler
                | Instruction::BeginFinally
                | Instruction::EndFinally => Ok(()),
                Instruction::LoadLiteral { dst, lit } => reg(dst).and(literal(lit)),
                Instruction::LoadValue { dst, .. }
                | Instruction::LoadVariable { dst, .. }
                | Instruction::OnErrorInto { dst, .. }
                | Instruction::FinallyInto { dst, .. } => reg(dst),
                Instruction::Collect { src_dst: src }
                | Instruction::TryCollect { src_dst: src }
                | Instruction::Span { src_dst: src }
                | Instruction::Call { src_dst: src, .. }
                | Instruction::GlobFrom { src_dst: src, .. }
                | Instruction::Not { src_dst: src }
                | Instruction::Drop { src }
                | Instruction::Drain { src }
                | Instruction::DrainIfEnd { src }
                | Instruction::StoreVariable { src, .. }
                | Instruction::PushPositional { src }
                | Instruction::AppendRest { src }
                | Instruction::CheckErrRedirected { src }
                | Instruction::BranchIf { cond: src, .. }
                | Instruction::BranchIfEmpty { src, .. }
                | Instruction::Match { src, .. }
                | Instruction::Destructure { src, .. }
                | Instruction::CheckMatchGuard { src }
                | Instruction::ReturnEarly { src }
                | Instruction::Return { src } => reg(src),
                Instruction::Move { dst, src }
                | Instruction::Clone { dst, src }
                | Instruction::StringAppend {
                    src_dst: dst,
                    val: src,
                }
                | Instruction::ListPush {
                    src_dst: dst,
                    item: src,
                }
                | Instruction::ListSpread {
                    src_dst: dst,
                    items: src,
                }
                | Instruction::RecordSpread {
                    src_dst: dst,
                    items: src,
                }
                | Instruction::BinaryOp {
                    lhs_dst: dst,
                    rhs: src,
                    ..
                }
                | Instruction::FollowCellPath {
                    src_dst: dst,
                    path: src,
                }
                | Instruction::UpdateVarCellPath {
                    cell_path: dst,
                    new_value: src,
                    ..
                }
                | Instruction::Iterate {
                    dst, stream: src, ..
                } => [dst, src].into_iter().try_for_each(reg),
                Instruction::RecordInsert { src_dst, key, val } => {
                    [src_dst, key, val].into_iter().try_for_each(reg)
                }
                Instruction::CloneCellPath { dst, src, path } => {
                    [dst, src, path].into_iter().try_for_each(reg)
                }
                Instruction::UpsertCellPath {
                    src_dst,
                    path,
                    new_value,
                } => [src_dst, path, new_value].into_iter().try_for_each(reg),
                Instruction::LoadEnv { dst, key } | Instruction::LoadEnvOpt { dst, key } => {
                    reg(dst).and(data(key))
                }
                Instruction::StoreEnv { key, src }
                | Instruction::PushNamed { name: key, src }
                | Instruction::PushShortNamed { short: key, src } => reg(src).and(data(key)),
                Instruction::PushFlag { name }
                | Instruction::PushShortFlag { short: name }
                | Instruction::PushParserInfo { name, .. } => data(name),
                Instruction::RedirectOut { mode } | Instruction::RedirectErr { mode } => match mode
                {
                    RedirectMode::File { file_num } => file(file_num),
                    RedirectMode::Pipe
                    | RedirectMode::PipeRaw
                    | RedirectMode::PipeSeparate
                    | RedirectMode::Value
                    | RedirectMode::Null
                    | RedirectMode::Inherit
                    | RedirectMode::Print
                    | RedirectMode::Caller => Ok(()),
                },
                Instruction::OpenFile { file_num, path, .. } => file(file_num).and(reg(path)),
                Instruction::WriteFile { file_num, src } => file(file_num).and(reg(src)),
                Instruction::CloseFile { file_num } => file(file_num),
            }?;
        }
        Ok(())
    }
}

/// A slice into the `data` array of a block. This is a compact and cache-friendly way to store
/// string data that a block uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DataSlice {
    pub start: u32,
    pub len: u32,
}

impl DataSlice {
    /// A data slice that contains no data. This slice is always valid.
    pub const fn empty() -> DataSlice {
        DataSlice { start: 0, len: 0 }
    }
}

impl std::ops::Index<DataSlice> for [u8] {
    type Output = [u8];

    fn index(&self, index: DataSlice) -> &Self::Output {
        &self[index.start as usize..(index.start as usize + index.len as usize)]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Instruction {
    /// Unreachable code path (error)
    Unreachable,
    /// Load a literal value into the `dst` register
    LoadLiteral { dst: RegId, lit: Literal },
    /// Load a clone of a boxed value into the `dst` register (e.g. from const evaluation)
    LoadValue { dst: RegId, val: Box<Value> },
    /// Move a register. Value is taken from `src` (used by this instruction).
    Move { dst: RegId, src: RegId },
    /// Copy a register (must be a collected value). Value is still in `src` after this instruction.
    ///
    /// The one exception is an external whose stderr has its own pipe, which `try` passes on
    /// uncollected (see `TryCollect`): `dst` gets the value its stdout collects to, and `src`
    /// keeps the external.
    Clone { dst: RegId, src: RegId },
    /// Collect a stream in a register to a value.
    /// Because it collects to a value, nushell will ignore the errors in the stream.
    /// It's important when the stream is from an external command
    Collect { src_dst: RegId },
    /// Collect a stream in a register to a value.
    /// But it's different from `Collect` in that if there is an error in the stream, it will be
    /// returned as an error instead of being ignored.
    ///
    /// An external whose stderr has its own pipe stays a stream, so the next command still gets
    /// stdout and stderr apart. Its output is read into memory and its exit status checked.
    ///
    /// An error value is raised, so that the `try`'s handlers run: the last call in the block
    /// returns its error as a value when the next command takes errors as values (`complete`,
    /// `ignore`, `save`, `tee`). If only `finally` handles it, `EndFinally` puts it back in this
    /// register as a value.
    TryCollect { src_dst: RegId },
    /// Change the span of the contents of a register to the span of this instruction.
    Span { src_dst: RegId },
    /// Drop the value/stream in a register, without draining
    Drop { src: RegId },
    /// Drain the value/stream in a register and discard (e.g. semicolon).
    ///
    /// If passed a stream from an external command, sets $env.LAST_EXIT_CODE to the resulting exit
    /// code, and invokes any available error handler with Empty, or if not available, returns an
    /// exit-code-only stream, leaving the block.
    Drain { src: RegId },
    /// Drain the value/stream in a register and discard only if this is the last pipeline element.
    ///
    /// Ends a `try` without `catch` or `finally`, so like `TryCollect`, it raises an error value
    /// for the `try` to swallow.
    // TODO: see if it's possible to remove this
    DrainIfEnd { src: RegId },
    /// Load the value of a variable into the `dst` register.
    ///
    /// When `preserve_origin` is false (the default), the value is re-spanned to this
    /// instruction's span so error labels point at the use site. When true, the value keeps
    /// the span from where it was defined (used by `metadata $var`).
    LoadVariable {
        dst: RegId,
        var_id: VarId,
        #[serde(default)]
        preserve_origin: bool,
    },
    /// Store the value of a variable from the `src` register
    StoreVariable { var_id: VarId, src: RegId },
    /// Remove a variable from the stack, freeing up whatever resources were associated with it
    DropVariable { var_id: VarId },
    /// Load the value of an environment variable into the `dst` register
    LoadEnv { dst: RegId, key: DataSlice },
    /// Load the value of an environment variable into the `dst` register, or `Nothing` if it
    /// doesn't exist
    LoadEnvOpt { dst: RegId, key: DataSlice },
    /// Store the value of an environment variable from the `src` register
    StoreEnv { key: DataSlice, src: RegId },
    /// Add a positional arg to the next (internal) call.
    PushPositional { src: RegId },
    /// Add a list of args to the next (internal) call (spread/rest).
    AppendRest { src: RegId },
    /// Add a named arg with no value to the next (internal) call.
    PushFlag { name: DataSlice },
    /// Add a short named arg with no value to the next (internal) call.
    PushShortFlag { short: DataSlice },
    /// Add a named arg with a value to the next (internal) call.
    PushNamed { name: DataSlice, src: RegId },
    /// Add a short named arg with a value to the next (internal) call.
    PushShortNamed { short: DataSlice, src: RegId },
    /// Add parser info to the next (internal) call.
    PushParserInfo {
        name: DataSlice,
        info: Box<ParserInfo>,
    },
    /// Set the redirection for stdout for the next call (only).
    ///
    /// The register for a file redirection is not consumed.
    RedirectOut { mode: RedirectMode },
    /// Set the redirection for stderr for the next call (only).
    ///
    /// The register for a file redirection is not consumed.
    RedirectErr { mode: RedirectMode },
    /// Throw an error if stderr wasn't redirected in the given stream. `src` is preserved.
    CheckErrRedirected { src: RegId },
    /// Open a file for redirection, pushing it onto the file stack.
    OpenFile {
        file_num: u32,
        path: RegId,
        append: bool,
    },
    /// Write data from the register to a file. This is done to finish a file redirection, in case
    /// an internal command or expression was evaluated rather than an external one.
    ///
    /// The register is left empty, except for an external whose stderr has its own pipe (the next
    /// command reads stdout and stderr apart): only its stdout is written, and the register keeps
    /// the external, so the next command still gets its stderr.
    WriteFile { file_num: u32, src: RegId },
    /// Pop a file used for redirection from the file stack.
    CloseFile { file_num: u32 },
    /// Make a call. The input is taken from `src_dst`, and the output is placed in `src_dst`,
    /// overwriting it. The argument stack is used implicitly and cleared when the call ends.
    Call { decl_id: DeclId, src_dst: RegId },
    /// Append a value onto the end of a string. Uses `to_expanded_string(", ", ...)` on the value.
    /// Used for string interpolation literals. Not the same thing as the `++` operator.
    StringAppend { src_dst: RegId, val: RegId },
    /// Convert a string into a glob. Used for glob interpolation and setting glob variables. If the
    /// value is already a glob, it won't be modified (`no_expand` will have no effect).
    GlobFrom { src_dst: RegId, no_expand: bool },
    /// Push a value onto the end of a list. Used to construct list literals.
    ListPush { src_dst: RegId, item: RegId },
    /// Spread a value onto the end of a list. Used to construct list literals.
    ListSpread { src_dst: RegId, items: RegId },
    /// Insert a key-value pair into a record. Used to construct record literals. Raises an error if
    /// the key already existed in the record.
    RecordInsert {
        src_dst: RegId,
        key: RegId,
        val: RegId,
    },
    /// Spread a record onto a record. Used to construct record literals. Any existing value for the
    /// key is overwritten.
    RecordSpread { src_dst: RegId, items: RegId },
    /// Negate a boolean.
    Not { src_dst: RegId },
    /// Do a binary operation on `lhs_dst` (left) and `rhs` (right) and write the result to
    /// `lhs_dst`.
    BinaryOp {
        lhs_dst: RegId,
        op: Operator,
        rhs: RegId,
    },
    /// Follow a cell path on the value in `src_dst`, storing the result back to `src_dst`
    FollowCellPath { src_dst: RegId, path: RegId },
    /// Clone the value at a cell path in `src`, storing the result to `dst`. The original value
    /// remains in `src`. Must be a collected value.
    CloneCellPath { dst: RegId, src: RegId, path: RegId },
    /// Update/insert a cell path to `new_value` on the value in `src_dst`, storing the modified
    /// value back to `src_dst`
    UpsertCellPath {
        src_dst: RegId,
        path: RegId,
        new_value: RegId,
    },
    /// Update/insert a cell path directly on a variable in the stack, without cloning the
    /// variable first. Combines LoadVariable + UpsertCellPath + StoreVariable into a single
    /// in-place mutation. The variable must be mutable.
    UpdateVarCellPath {
        var_id: VarId,
        cell_path: RegId,
        new_value: RegId,
    },
    /// Jump to an offset in this block
    Jump { index: usize },
    /// Branch to an offset in this block if the value of the `cond` register is a true boolean,
    /// otherwise continue execution
    BranchIf { cond: RegId, index: usize },
    /// Branch to an offset in this block if the value of the `src` register is Empty or Nothing,
    /// otherwise continue execution. The original value in `src` is preserved.
    BranchIfEmpty { src: RegId, index: usize },
    /// Match a pattern on `src`. If the pattern matches, branch to `index` after having set any
    /// variables captured by the pattern. If the pattern doesn't match, continue execution. The
    /// original value is preserved in `src` through this instruction.
    Match {
        pattern: Box<Pattern>,
        src: RegId,
        index: usize,
    },
    /// Bind the variables of a destructuring pattern, as in `let {$name} = $record`, from the
    /// collected value in `src`. Raises [`PatternMismatch`](crate::ShellError::PatternMismatch)
    /// if the value doesn't fit. The value is preserved in `src`.
    Destructure { pattern: Box<Pattern>, src: RegId },
    /// Check that a match guard is a boolean, throwing
    /// [`MatchGuardNotBool`](crate::ShellError::MatchGuardNotBool) if it isn't. Preserves `src`.
    CheckMatchGuard { src: RegId },
    /// Iterate on register `stream`, putting the next value in `dst` if present, or jumping to
    /// `end_index` if the iterator is finished
    Iterate {
        dst: RegId,
        stream: RegId,
        end_index: usize,
    },
    /// Jump to an offset in this block, unwinding through `handlers` entries of the `try`
    /// handler stack first. This is how `break` and `continue` leave `try` expressions: any
    /// `finally` block among those handlers runs before the jump completes.
    UnwindJump { index: usize, handlers: usize },
    /// Push a `catch` handler, without capturing the error value
    OnError { index: usize },
    /// Push a `catch` handler, capturing the error value into `dst`. If the error handler is not
    /// called, the register should be freed manually.
    OnErrorInto { index: usize, dst: RegId },
    /// Push a `finally` handler, capturing the error value into `dst`. If the handler is entered
    /// for any other reason than an error, `dst` is set to empty instead.
    FinallyInto { index: usize, dst: RegId },
    /// Pop a `catch` handler. This is not necessary when control flow is directed to the error
    /// handler due to an error.
    PopErrorHandler,
    /// Mark the `finally` handler on top of the handler stack as running, on the way into its
    /// block from the `try`/`catch` fall-through path. The unwinder does this itself when it
    /// enters a `finally` block, so `index` of `finally` points just past this instruction.
    /// A pending interrupt is raised before the marker is set, so it unwinds through the
    /// `finally` block instead of interrupting it.
    BeginFinally,
    /// Leave a `finally` block: pops its running marker and, if the block was entered by
    /// unwinding (an error, `return`, `exit`, `break`, or `continue`), resumes that unwinding.
    /// An error value raised by `TryCollect` doesn't unwind further: it goes back in that
    /// instruction's register as a value.
    EndFinally,
    /// Return early from the block with the value in the register.
    ///
    /// Unlike `return`, this runs pending `finally` handlers first (collecting the value in that
    /// case, like the `try-collect` on the fall-through path), and flags the result as an early
    /// return. Custom command and closure calls clear that flag; only top-level file evaluation
    /// reads it, to skip `main`. A pending interrupt is raised instead of returning, as `return`
    /// does, so it unwinds through those `finally` handlers as an error.
    ReturnEarly { src: RegId },
    /// Return from the block with the value in the register
    Return { src: RegId },
}

impl Instruction {
    /// Returns a value that can be formatted with [`Display`](std::fmt::Display) to show a detailed
    /// listing of the instruction.
    pub fn display<'a>(
        &'a self,
        engine_state: &'a EngineState,
        data: &'a [u8],
    ) -> FmtInstruction<'a> {
        FmtInstruction {
            engine_state,
            instruction: self,
            data,
        }
    }

    /// Get the output register, for instructions that produce some kind of immediate result.
    pub fn output_register(&self) -> Option<RegId> {
        match *self {
            Instruction::Unreachable => None,
            Instruction::LoadLiteral { dst, .. } => Some(dst),
            Instruction::LoadValue { dst, .. } => Some(dst),
            Instruction::Move { dst, .. } => Some(dst),
            Instruction::Clone { dst, .. } => Some(dst),
            Instruction::Collect { src_dst } => Some(src_dst),
            Instruction::TryCollect { src_dst } => Some(src_dst),
            Instruction::Span { src_dst } => Some(src_dst),
            Instruction::Drop { .. } => None,
            Instruction::Drain { .. } => None,
            Instruction::DrainIfEnd { .. } => None,
            Instruction::LoadVariable { dst, .. } => Some(dst),
            Instruction::StoreVariable { .. } => None,
            Instruction::DropVariable { .. } => None,
            Instruction::LoadEnv { dst, .. } => Some(dst),
            Instruction::LoadEnvOpt { dst, .. } => Some(dst),
            Instruction::StoreEnv { .. } => None,
            Instruction::PushPositional { .. } => None,
            Instruction::AppendRest { .. } => None,
            Instruction::PushFlag { .. } => None,
            Instruction::PushShortFlag { .. } => None,
            Instruction::PushNamed { .. } => None,
            Instruction::PushShortNamed { .. } => None,
            Instruction::PushParserInfo { .. } => None,
            Instruction::RedirectOut { .. } => None,
            Instruction::RedirectErr { .. } => None,
            Instruction::CheckErrRedirected { .. } => None,
            Instruction::OpenFile { .. } => None,
            Instruction::WriteFile { .. } => None,
            Instruction::CloseFile { .. } => None,
            Instruction::Call { src_dst, .. } => Some(src_dst),
            Instruction::StringAppend { src_dst, .. } => Some(src_dst),
            Instruction::GlobFrom { src_dst, .. } => Some(src_dst),
            Instruction::ListPush { src_dst, .. } => Some(src_dst),
            Instruction::ListSpread { src_dst, .. } => Some(src_dst),
            Instruction::RecordInsert { src_dst, .. } => Some(src_dst),
            Instruction::RecordSpread { src_dst, .. } => Some(src_dst),
            Instruction::Not { src_dst } => Some(src_dst),
            Instruction::BinaryOp { lhs_dst, .. } => Some(lhs_dst),
            Instruction::FollowCellPath { src_dst, .. } => Some(src_dst),
            Instruction::CloneCellPath { dst, .. } => Some(dst),
            Instruction::UpsertCellPath { src_dst, .. } => Some(src_dst),
            Instruction::UpdateVarCellPath { .. } => None,
            Instruction::Jump { .. } => None,
            Instruction::UnwindJump { .. } => None,
            Instruction::BranchIf { .. } => None,
            Instruction::BranchIfEmpty { .. } => None,
            Instruction::Match { .. } => None,
            Instruction::Destructure { .. } => None,
            Instruction::CheckMatchGuard { .. } => None,
            Instruction::Iterate { dst, .. } => Some(dst),
            Instruction::OnError { .. } => None,
            Instruction::OnErrorInto { .. } => None,
            Instruction::FinallyInto { .. } => None,
            Instruction::PopErrorHandler => None,
            Instruction::BeginFinally => None,
            Instruction::EndFinally => None,
            Instruction::ReturnEarly { .. } => None,
            Instruction::Return { .. } => None,
        }
    }

    /// Returns the branch target index of the instruction if this is a branching instruction.
    pub fn branch_target(&self) -> Option<usize> {
        match self {
            Instruction::Jump { index } => Some(*index),
            Instruction::UnwindJump { index, handlers: _ } => Some(*index),
            Instruction::BranchIf { cond: _, index } => Some(*index),
            Instruction::BranchIfEmpty { src: _, index } => Some(*index),
            Instruction::Match {
                pattern: _,
                src: _,
                index,
            } => Some(*index),

            Instruction::Iterate {
                dst: _,
                stream: _,
                end_index,
            } => Some(*end_index),
            Instruction::OnError { index } => Some(*index),
            Instruction::OnErrorInto { index, dst: _ } => Some(*index),
            Instruction::FinallyInto { index, dst: _ } => Some(*index),
            _ => None,
        }
    }

    /// Sets the branch target of the instruction if this is a branching instruction.
    ///
    /// Returns `Err(target_index)` if it isn't a branching instruction.
    pub fn set_branch_target(&mut self, target_index: usize) -> Result<(), usize> {
        match self {
            Instruction::Jump { index } => *index = target_index,
            Instruction::UnwindJump { index, handlers: _ } => *index = target_index,
            Instruction::BranchIf { cond: _, index } => *index = target_index,
            Instruction::BranchIfEmpty { src: _, index } => *index = target_index,
            Instruction::Match {
                pattern: _,
                src: _,
                index,
            } => *index = target_index,

            Instruction::Iterate {
                dst: _,
                stream: _,
                end_index,
            } => *end_index = target_index,
            Instruction::OnError { index } => *index = target_index,
            Instruction::OnErrorInto { index, dst: _ } => *index = target_index,
            Instruction::FinallyInto { index, dst: _ } => *index = target_index,
            _ => return Err(target_index),
        }
        Ok(())
    }

    /// Check for an interrupt before certain instructions.
    ///
    /// `begin-finally` and `return-early` check before control enters a `finally` block, so an
    /// interrupt that arrived while the `try` body ran (for example, an external command that
    /// handles SIGINT itself and exits 0) unwinds into that `finally` handler as an error: the
    /// `finally` block runs, and the interrupt is raised after it.
    pub fn check_interrupt(
        &self,
        engine_state: &EngineState,
        span: &Span,
    ) -> Result<(), ShellError> {
        match self {
            Instruction::Jump { .. }
            | Instruction::UnwindJump { .. }
            | Instruction::BeginFinally
            | Instruction::ReturnEarly { .. }
            | Instruction::Return { .. } => engine_state.signals().check(span),
            _ => Ok(()),
        }
    }
}

// This is to document/enforce the size of `Instruction` in bytes.
// We should try to avoid increasing the size of `Instruction`,
// and PRs that do so will have to change the number below so that it's noted in review.
const _: () = assert!(std::mem::size_of::<Instruction>() <= 24);

/// A literal value that can be embedded in an instruction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Literal {
    Bool(bool),
    Int(i64),
    Float(f64),
    Filesize(Filesize),
    Duration(i64),
    Binary(DataSlice),
    Block(BlockId),
    Closure(BlockId),
    RowCondition(BlockId),
    Range {
        start: RegId,
        step: RegId,
        end: RegId,
        inclusion: RangeInclusion,
    },
    List {
        capacity: usize,
    },
    Record {
        capacity: usize,
    },
    Filepath {
        val: DataSlice,
        no_expand: bool,
    },
    Directory {
        val: DataSlice,
        no_expand: bool,
    },
    GlobPattern {
        val: DataSlice,
        no_expand: bool,
    },
    String(DataSlice),
    RawString(DataSlice),
    CellPath(Box<CellPath>),
    Date(Box<crate::DateTime>),
    Nothing,
    /// Represents an empty pipeline input (distinct from `Nothing` which is the `null` value).
    /// Used by `load_empty` to initialize registers with no input.
    Empty,
}

/// A redirection mode for the next call. See [`OutDest`](crate::OutDest).
///
/// This is generated by:
///
/// 1. Explicit redirection in a [`PipelineElement`](crate::ast::PipelineElement), or
/// 2. The [`pipe_redirection()`](crate::engine::Command::pipe_redirection) of the command being
///    piped into.
///
/// Not setting it uses the default, determined by [`Stack`](crate::engine::Stack).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum RedirectMode {
    Pipe,
    PipeRaw,
    PipeSeparate,
    Value,
    Null,
    Inherit,
    Print,
    /// Use the given numbered file.
    File {
        file_num: u32,
    },
    /// Use the redirection mode requested by the caller, for a pre-return call.
    Caller,
}

/// Just a hack to allow `Arc<[u8]>` to be serialized and deserialized
mod serde_arc_u8_array {
    use serde::{Deserialize, Serialize};
    use std::sync::Arc;

    pub fn serialize<S>(data: &Arc<[u8]>, ser: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        data.as_ref().serialize(ser)
    }

    pub fn deserialize<'de, D>(de: D) -> Result<Arc<[u8]>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let data: Vec<u8> = Deserialize::deserialize(de)?;
        Ok(data.into())
    }
}
