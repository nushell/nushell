use nu_protocol::{
    CompileError, IntoSpanned, RegId, Span, Spanned, VarId,
    ast::Pattern,
    ir::{DataSlice, Instruction, IrBlock, Literal, ScopeRegion},
};

/// A label identifier. Only exists while building code. Replaced with the actual target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LabelId(pub usize);

/// Builds [`IrBlock`]s progressively by consuming instructions and handles register allocation.
#[derive(Debug)]
pub(crate) struct BlockBuilder {
    pub(crate) block_span: Option<Span>,
    pub(crate) instructions: Vec<Instruction>,
    pub(crate) spans: Vec<Span>,
    /// The actual instruction index that a label refers to. While building IR, branch targets are
    /// specified as indices into this array rather than the true instruction index. This makes it
    /// easier to make modifications to code, as just this array needs to be changed, and it's also
    /// less error prone as during `finish()` we check to make sure all of the used labels have had
    /// an index actually set.
    pub(crate) labels: Vec<Option<usize>>,
    /// The highest instruction index any label targets. Labels are only ever pointed at
    /// [`here()`](Self::here), so no label targets past the end, and comparing against this tells
    /// [`drain_statement()`](Self::drain_statement) whether a jump can land at the end without
    /// scanning `labels`.
    pub(crate) max_label_target: Option<usize>,
    pub(crate) data: Vec<u8>,
    /// The comments of the instructions that have one, as (instruction index, comment) pairs.
    /// Only the last instruction pushed ever gets one, so the indices increase. Few instructions
    /// have one, so this is only expanded to one entry per instruction by [`finish()`].
    ///
    /// [`finish()`]: Self::finish
    pub(crate) comments: Vec<(usize, String)>,
    pub(crate) register_allocation_state: Vec<bool>,
    pub(crate) file_count: u32,
    pub(crate) context_stack: ContextStack,
    /// Nested inlined-block scope regions (see [`ScopeRegion`]).
    pub(crate) scope_regions: Vec<ScopeRegion>,
    /// The `$in` variables of the `Collect` expressions being compiled that pass their input
    /// through instead of collecting it. Reading one of them moves the input along as it is.
    pub(crate) stream_input_vars: Vec<VarId>,
    /// Registers holding the collected input (value + `for_collect()` metadata) for `Collect`
    /// expressions that cannot skip collection. Reading `$in` clones from this register instead of
    /// reloading the bare value from the variable stack.
    pub(crate) collected_input_vars: Vec<(VarId, RegId)>,
}

impl BlockBuilder {
    /// Starts a new block, with the first register (`%0`) allocated as input.
    pub(crate) fn new(block_span: Option<Span>) -> Self {
        BlockBuilder {
            block_span,
            instructions: vec![],
            spans: vec![],
            labels: vec![],
            max_label_target: None,
            data: vec![],
            comments: vec![],
            register_allocation_state: vec![true],
            file_count: 0,
            context_stack: ContextStack::new(),
            scope_regions: vec![],
            stream_input_vars: vec![],
            collected_input_vars: vec![],
        }
    }

    /// Get the next unused register for code generation.
    pub(crate) fn next_register(&mut self) -> Result<RegId, CompileError> {
        if let Some(index) = self
            .register_allocation_state
            .iter_mut()
            .position(|is_allocated| {
                if !*is_allocated {
                    *is_allocated = true;
                    true
                } else {
                    false
                }
            })
        {
            Ok(RegId::new(index as u32))
        } else if self.register_allocation_state.len() < (u32::MAX as usize - 2) {
            let reg_id = RegId::new(self.register_allocation_state.len() as u32);
            self.register_allocation_state.push(true);
            Ok(reg_id)
        } else {
            Err(CompileError::RegisterOverflow {
                block_span: self.block_span,
            })
        }
    }

    /// Check if a register is initialized with a value.
    pub(crate) fn is_allocated(&self, reg_id: RegId) -> bool {
        self.register_allocation_state
            .get(reg_id.get() as usize)
            .is_some_and(|state| *state)
    }

    /// Mark a register as initialized.
    pub(crate) fn mark_register(&mut self, reg_id: RegId) -> Result<(), CompileError> {
        if let Some(is_allocated) = self
            .register_allocation_state
            .get_mut(reg_id.get() as usize)
        {
            *is_allocated = true;
            Ok(())
        } else {
            Err(CompileError::RegisterOverflow {
                block_span: self.block_span,
            })
        }
    }

    /// Mark a register as empty, so that it can be used again by something else.
    #[track_caller]
    pub(crate) fn free_register(&mut self, reg_id: RegId) -> Result<(), CompileError> {
        let index = reg_id.get() as usize;

        if self
            .register_allocation_state
            .get(index)
            .is_some_and(|is_allocated| *is_allocated)
        {
            self.register_allocation_state[index] = false;
            Ok(())
        } else {
            log::warn!("register {reg_id} uninitialized, builder = {self:#?}");
            Err(CompileError::RegisterUninitialized {
                reg_id,
                caller: std::panic::Location::caller().to_string(),
            })
        }
    }

    /// Define a label, which can be used by branch instructions. The target can optionally be
    /// specified now.
    pub(crate) fn label(&mut self, target_index: Option<usize>) -> LabelId {
        let label_id = self.labels.len();
        self.labels.push(target_index);
        self.max_label_target = self.max_label_target.max(target_index);
        LabelId(label_id)
    }

    /// Change the target of a label.
    pub(crate) fn set_label(
        &mut self,
        label_id: LabelId,
        target_index: usize,
    ) -> Result<(), CompileError> {
        *self
            .labels
            .get_mut(label_id.0)
            .ok_or(CompileError::UndefinedLabel {
                label_id: label_id.0,
                span: None,
            })? = Some(target_index);
        self.max_label_target = self.max_label_target.max(Some(target_index));
        Ok(())
    }

    /// Insert an instruction into the block, automatically marking any registers populated by
    /// the instruction, and freeing any registers consumed by the instruction.
    #[track_caller]
    pub(crate) fn push(&mut self, instruction: Spanned<Instruction>) -> Result<(), CompileError> {
        // Free read registers, and mark write registers.
        //
        // If a register is both read and written, it should be on both sides, so that we can verify
        // that the register was in the right state beforehand.
        let mut allocate = |read: &[RegId], write: &[RegId]| -> Result<(), CompileError> {
            for reg in read {
                self.free_register(*reg)?;
            }
            for reg in write {
                self.mark_register(*reg)?;
            }
            Ok(())
        };

        let allocate_result = match &instruction.item {
            Instruction::Unreachable => Ok(()),
            Instruction::LoadLiteral { dst, lit } => {
                allocate(&[], &[*dst]).and(
                    // Free any registers on the literal
                    match lit {
                        Literal::Range {
                            start,
                            step,
                            end,
                            inclusion: _,
                        } => allocate(&[*start, *step, *end], &[]),
                        Literal::Bool(_)
                        | Literal::Int(_)
                        | Literal::Float(_)
                        | Literal::Filesize(_)
                        | Literal::Duration(_)
                        | Literal::Binary(_)
                        | Literal::Block(_)
                        | Literal::Closure(_)
                        | Literal::RowCondition(_)
                        | Literal::List { capacity: _ }
                        | Literal::Record { capacity: _ }
                        | Literal::Filepath {
                            val: _,
                            no_expand: _,
                        }
                        | Literal::Directory {
                            val: _,
                            no_expand: _,
                        }
                        | Literal::GlobPattern {
                            val: _,
                            no_expand: _,
                        }
                        | Literal::String(_)
                        | Literal::RawString(_)
                        | Literal::CellPath(_)
                        | Literal::Date(_)
                        | Literal::Nothing
                        | Literal::Empty => Ok(()),
                    },
                )
            }
            Instruction::LoadValue { dst, val: _ } => allocate(&[], &[*dst]),
            Instruction::Move { dst, src } => allocate(&[*src], &[*dst]),
            Instruction::Clone { dst, src } => allocate(&[*src], &[*dst, *src]),
            Instruction::Collect { src_dst } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::CheckedCollect { src_dst } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::TryCollect { src_dst } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::Span { src_dst } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::Drop { src } => allocate(&[*src], &[]),
            Instruction::Drain { src } => allocate(&[*src], &[]),
            Instruction::DrainIfEnd { src } => allocate(&[*src], &[]),
            Instruction::LoadVariable {
                dst,
                var_id: _,
                preserve_origin: _,
            } => allocate(&[], &[*dst]),
            Instruction::TakeVariable { dst, var_id: _ } => allocate(&[], &[*dst]),
            Instruction::StoreVariable { var_id: _, src } => allocate(&[*src], &[*src]),
            Instruction::DropVariable { var_id: _ } => Ok(()),
            Instruction::LoadEnv { dst, key: _ } => allocate(&[], &[*dst]),
            Instruction::LoadEnvOpt { dst, key: _ } => allocate(&[], &[*dst]),
            Instruction::StoreEnv { key: _, src } => allocate(&[*src], &[]),
            Instruction::PushPositional { src } => allocate(&[*src], &[]),
            Instruction::AppendRest { src } => allocate(&[*src], &[]),
            Instruction::PushFlag { name: _ } => Ok(()),
            Instruction::PushShortFlag { short: _ } => Ok(()),
            Instruction::PushNamed { name: _, src, .. } => allocate(&[*src], &[]),
            Instruction::PushShortNamed { short: _, src } => allocate(&[*src], &[]),
            Instruction::PushParserInfo { name: _, info: _ } => Ok(()),
            Instruction::RedirectOut { mode: _ } => Ok(()),
            Instruction::RedirectErr { mode: _ } => Ok(()),
            Instruction::CheckErrRedirected { src } => allocate(&[*src], &[*src]),
            Instruction::OpenFile {
                file_num: _,
                path,
                append: _,
            } => allocate(&[*path], &[]),
            Instruction::WriteFile { file_num: _, src } => allocate(&[*src], &[*src]),
            Instruction::CloseFile { file_num: _ } => Ok(()),
            Instruction::Call {
                decl_id: _,
                src_dst,
            } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::StringAppend { src_dst, val } => allocate(&[*src_dst, *val], &[*src_dst]),
            Instruction::GlobFrom {
                src_dst,
                no_expand: _,
            } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::ListPush { src_dst, item } => allocate(&[*src_dst, *item], &[*src_dst]),
            Instruction::ListSpread { src_dst, items } => {
                allocate(&[*src_dst, *items], &[*src_dst])
            }
            Instruction::RecordInsert { src_dst, key, val } => {
                allocate(&[*src_dst, *key, *val], &[*src_dst])
            }
            Instruction::RecordSpread { src_dst, items } => {
                allocate(&[*src_dst, *items], &[*src_dst])
            }
            Instruction::Not { src_dst } => allocate(&[*src_dst], &[*src_dst]),
            Instruction::BinaryOp {
                lhs_dst,
                op: _,
                rhs,
            } => allocate(&[*lhs_dst, *rhs], &[*lhs_dst]),
            Instruction::FollowCellPath { src_dst, path } => {
                allocate(&[*src_dst, *path], &[*src_dst])
            }
            Instruction::CloneCellPath { dst, src, path } => {
                allocate(&[*src, *path], &[*src, *dst])
            }
            Instruction::UpsertCellPath {
                src_dst,
                path,
                new_value,
            } => allocate(&[*src_dst, *path, *new_value], &[*src_dst]),
            Instruction::UpdateVarCellPath {
                cell_path,
                new_value,
                ..
            } => allocate(&[*cell_path, *new_value], &[]),
            Instruction::UpdateVarBinaryOp { update: _, rhs } => allocate(&[*rhs], &[]),
            Instruction::Jump { index: _ } => Ok(()),
            Instruction::UnwindJump {
                index: _,
                handlers: _,
            } => Ok(()),
            Instruction::BranchIf { cond, index: _ } => allocate(&[*cond], &[]),
            Instruction::BranchIfEmpty { src, index: _ } => allocate(&[*src], &[*src]),
            Instruction::Match {
                pattern: _,
                src,
                index: _,
            } => allocate(&[*src], &[*src]),
            Instruction::Destructure { pattern: _, src } => allocate(&[*src], &[*src]),
            Instruction::CheckMatchGuard { src } => allocate(&[*src], &[*src]),
            Instruction::Iterate {
                dst,
                stream,
                end_index: _,
            } => allocate(&[*stream], &[*dst, *stream]),
            Instruction::OnError { index: _ } => Ok(()),
            Instruction::OnErrorInto { index: _, dst } => allocate(&[], &[*dst]),
            Instruction::FinallyInto { index: _, dst } => allocate(&[], &[*dst]),
            Instruction::PopErrorHandler => Ok(()),
            Instruction::BeginFinally => Ok(()),
            Instruction::EndFinally => Ok(()),
            Instruction::ReturnEarly { src } => allocate(&[*src], &[]),
            Instruction::Return { src } => allocate(&[*src], &[]),
        };

        // Add more context to the error
        match allocate_result {
            Ok(()) => (),
            Err(CompileError::RegisterUninitialized { reg_id, caller }) => {
                return Err(CompileError::RegisterUninitializedWhilePushingInstruction {
                    reg_id,
                    caller,
                    instruction: format!("{:?}", instruction.item),
                    span: instruction.span,
                });
            }
            Err(err) => return Err(err),
        }

        self.instructions.push(instruction.item);
        self.spans.push(instruction.span);
        Ok(())
    }

    /// The index of the last instruction.
    fn last_index(&self) -> usize {
        self.instructions
            .len()
            .checked_sub(1)
            .expect("no last instruction")
    }

    /// In the code for `$x = …` that begins at `start`, move the variable out where it's loaded
    /// instead of copying it, because it's overwritten next anyway. The code must mention the
    /// variable only once.
    ///
    /// A jump could load the variable again or skip the store, so code with any kind of jump in it
    /// is left alone.
    pub(crate) fn take_variable_since(&mut self, start: usize, var_id: VarId) {
        let code = &mut self.instructions[start..];
        if code.iter().any(|instr| instr.branch_target().is_some()) {
            return;
        }
        for instr in code {
            if let Instruction::LoadVariable {
                dst,
                var_id: id,
                preserve_origin: false,
            } = *instr
                && id == var_id
            {
                *instr = Instruction::TakeVariable { dst, var_id };
            }
        }
    }

    /// Add a comment to the last instruction.
    pub(crate) fn add_comment(&mut self, comment: &str) {
        let index = self.last_index();
        // An entry for the last instruction can only be the last entry.
        match self.comments.last_mut() {
            Some((last, text)) if *last == index => add_comment(text, comment, None, ""),
            _ => self.comments.push((index, comment.to_string())),
        }
    }

    /// Load a register with a literal.
    pub(crate) fn load_literal(
        &mut self,
        reg_id: RegId,
        literal: Spanned<Literal>,
    ) -> Result<(), CompileError> {
        self.push(
            Instruction::LoadLiteral {
                dst: reg_id,
                lit: literal.item,
            }
            .into_spanned(literal.span),
        )?;
        Ok(())
    }

    /// Allocate a new register and load a literal into it.
    pub(crate) fn literal(&mut self, literal: Spanned<Literal>) -> Result<RegId, CompileError> {
        let reg_id = self.next_register()?;
        self.load_literal(reg_id, literal)?;
        Ok(reg_id)
    }

    /// Deallocate a register and set it to `Empty`, if it is allocated
    pub(crate) fn drop_reg(&mut self, reg_id: RegId) -> Result<(), CompileError> {
        if self.is_allocated(reg_id) {
            // try using the block Span if available, since that's slightly more helpful than Span::unknown
            let span = self.block_span.unwrap_or(Span::unknown());
            self.push(Instruction::Drop { src: reg_id }.into_spanned(span))?;
        }
        Ok(())
    }

    /// Set a register to `Empty`, but mark it as in-use, e.g. for input
    pub(crate) fn load_empty(&mut self, reg_id: RegId) -> Result<(), CompileError> {
        self.push(
            Instruction::LoadLiteral {
                dst: reg_id,
                lit: Literal::Empty,
            }
            .into_spanned(self.block_span.unwrap_or(Span::unknown())),
        )?;
        Ok(())
    }

    /// Drain the stream in a register (fully consuming it)
    pub(crate) fn drain(&mut self, src: RegId, span: Span) -> Result<(), CompileError> {
        self.push(Instruction::Drain { src }.into_spanned(span))
    }

    /// Drain the result of a statement, the way a semicolon does.
    ///
    /// A statement that ends by loading `nothing` or empty into `src`, like every assignment and
    /// `let`, leaves nothing to drain, so no drain is emitted. That needs every path to the drain
    /// to run that load: a value that jumps straight to the drain from another branch still has
    /// to be drained there (an error value fails, an external's stream is waited on). The load
    /// itself is removed too, unless a jump lands on it, it has a comment, or a scope region ends
    /// on it.
    pub(crate) fn drain_statement(&mut self, src: RegId, span: Span) -> Result<(), CompileError> {
        let len = self.instructions.len();
        let loads_nothing = matches!(
            self.instructions.last(),
            Some(Instruction::LoadLiteral {
                dst,
                lit: Literal::Nothing | Literal::Empty,
            }) if *dst == src
        );
        // No label targets past `len` (see `max_label_target`), so this is exact for `len`, and
        // for `len - 1` once `len` is known not to be a target. Erring high only keeps a drain.
        let is_target = |index: usize| self.max_label_target.is_some_and(|max| max >= index);
        if !loads_nothing || is_target(len) {
            return self.drain(src, span);
        }
        let load = len - 1;
        let load_removable = !is_target(load)
            && self.comments.last().is_none_or(|(index, _)| *index < load)
            && self.scope_regions.iter().all(|region| region.end <= load);
        if load_removable {
            self.instructions.pop();
            self.spans.pop();
        }
        self.free_register(src)
    }

    /// Add data to the `data` array and return a [`DataSlice`] referencing it.
    pub(crate) fn data(&mut self, data: impl AsRef<[u8]>) -> Result<DataSlice, CompileError> {
        let data = data.as_ref();
        let start = self.data.len();
        if data.is_empty() {
            Ok(DataSlice::empty())
        } else if start + data.len() < u32::MAX as usize {
            let slice = DataSlice {
                start: start as u32,
                len: data.len() as u32,
            };
            self.data.extend_from_slice(data);
            Ok(slice)
        } else {
            Err(CompileError::DataOverflow {
                block_span: self.block_span,
            })
        }
    }

    /// Clone a register with a `clone` instruction.
    pub(crate) fn clone_reg(&mut self, src: RegId, span: Span) -> Result<RegId, CompileError> {
        let dst = self.next_register()?;
        self.push(Instruction::Clone { dst, src }.into_spanned(span))?;
        Ok(dst)
    }

    /// Add a `branch-if` instruction
    pub(crate) fn branch_if(
        &mut self,
        cond: RegId,
        label_id: LabelId,
        span: Span,
    ) -> Result<(), CompileError> {
        self.push(
            Instruction::BranchIf {
                cond,
                index: label_id.0,
            }
            .into_spanned(span),
        )
    }

    /// Add a `branch-if-empty` instruction
    pub(crate) fn branch_if_empty(
        &mut self,
        src: RegId,
        label_id: LabelId,
        span: Span,
    ) -> Result<(), CompileError> {
        self.push(
            Instruction::BranchIfEmpty {
                src,
                index: label_id.0,
            }
            .into_spanned(span),
        )
    }

    /// Add a `jump` instruction
    pub(crate) fn jump(&mut self, label_id: LabelId, span: Span) -> Result<(), CompileError> {
        self.push(Instruction::Jump { index: label_id.0 }.into_spanned(span))
    }

    /// Add a `match` instruction
    pub(crate) fn r#match(
        &mut self,
        pattern: Pattern,
        src: RegId,
        label_id: LabelId,
        span: Span,
    ) -> Result<(), CompileError> {
        self.push(
            Instruction::Match {
                pattern: Box::new(pattern),
                src,
                index: label_id.0,
            }
            .into_spanned(span),
        )
    }

    /// The index that the next instruction [`.push()`](Self::push)ed will have.
    pub(crate) fn here(&self) -> usize {
        self.instructions.len()
    }

    /// Allocate a new file number, for redirection.
    pub(crate) fn next_file_num(&mut self) -> Result<u32, CompileError> {
        let next = self.file_count;
        self.file_count = self
            .file_count
            .checked_add(1)
            .ok_or(CompileError::FileOverflow {
                block_span: self.block_span,
            })?;
        Ok(next)
    }

    /// Push a new loop state onto the builder. Creates new labels that must be set.
    pub(crate) fn begin_loop(&mut self) -> Loop {
        let loop_ = Loop {
            break_label: self.label(None),
            continue_label: self.label(None),
        };
        self.context_stack.push_loop(loop_);
        loop_
    }

    /// True if we are currently in a loop.
    pub(crate) fn is_in_loop(&self) -> bool {
        self.context_stack.is_in_loop()
    }

    /// Add a loop breaking jump instruction.
    pub(crate) fn push_break(&mut self, span: Span) -> Result<(), CompileError> {
        let loop_ = self
            .context_stack
            .current_loop()
            .ok_or_else(|| CompileError::NotInALoop {
                msg: "`break` called from outside of a loop".into(),
                span: Some(span),
            })?;
        self.jump_out_of_loop(loop_.break_label, span)
    }

    /// Add a loop continuing jump instruction.
    pub(crate) fn push_continue(&mut self, span: Span) -> Result<(), CompileError> {
        let loop_ = self
            .context_stack
            .current_loop()
            .ok_or_else(|| CompileError::NotInALoop {
                msg: "`continue` called from outside of a loop".into(),
                span: Some(span),
            })?;
        self.jump_out_of_loop(loop_.continue_label, span)
    }

    /// Jump to a label of the innermost loop. If the jump leaves any `try` expressions, it has
    /// to unwind their handlers on the way, so that `finally` blocks run and no stale handler
    /// is left behind for the rest of the loop or block.
    fn jump_out_of_loop(&mut self, label_id: LabelId, span: Span) -> Result<(), CompileError> {
        match self.context_stack.handlers_to_unwind_for_loop() {
            0 => self.jump(label_id, span),
            handlers => self.push(
                Instruction::UnwindJump {
                    index: label_id.0,
                    handlers,
                }
                .into_spanned(span),
            ),
        }
    }

    /// Pop the loop state. Checks that the loop being ended is the same one that was expected.
    pub(crate) fn end_loop(&mut self, loop_: Loop) -> Result<(), CompileError> {
        let context_block = self
            .context_stack
            .pop()
            .ok_or_else(|| CompileError::NotInALoop {
                msg: "end_loop() called outside of a loop".into(),
                span: None,
            })?;

        match context_block {
            ContextBlock::Loop(ended_loop) if ended_loop == loop_ => Ok(()),
            _ => Err(CompileError::IncoherentLoopState {
                block_span: self.block_span,
            }),
        }
    }

    /// Mark an unreachable code path. Produces an error at runtime if executed.
    #[allow(dead_code)] // currently unused, but might be used in the future.
    pub(crate) fn unreachable(&mut self, span: Span) -> Result<(), CompileError> {
        self.push(Instruction::Unreachable.into_spanned(span))
    }

    /// Consume the builder and produce the final [`IrBlock`].
    pub(crate) fn finish(mut self) -> Result<IrBlock, CompileError> {
        // One comment per instruction (empty for most). The comments added while building come
        // first, then the label and branch comments below.
        let mut comments = vec![String::new(); self.instructions.len()];
        for (index, comment) in self.comments {
            comments[index] = comment;
        }

        // Add comments to label targets
        for (index, label_target) in self.labels.iter().enumerate() {
            if let Some(label_target) = label_target {
                add_comment(&mut comments[*label_target], "label(", Some(index), ")");
            }
        }

        // Populate the actual target indices of labels into the instructions
        for ((index, instruction), span) in
            self.instructions.iter_mut().enumerate().zip(&self.spans)
        {
            if let Some(label_id) = instruction.branch_target() {
                let target_index = self.labels.get(label_id).cloned().flatten().ok_or(
                    CompileError::UndefinedLabel {
                        label_id,
                        span: Some(*span),
                    },
                )?;
                // Add a comment to the target index that we come from here
                add_comment(&mut comments[target_index], "from(", Some(index), ":)");
                instruction.set_branch_target(target_index).map_err(|_| {
                    CompileError::SetBranchTargetOfNonBranchInstruction {
                        instruction: format!("{instruction:?}"),
                        span: *span,
                    }
                })?;
            }
        }

        Ok(IrBlock {
            instructions: self.instructions,
            spans: self.spans,
            data: self.data.into(),
            comments: comments.into_iter().map(String::into_boxed_str).collect(),
            register_count: self
                .register_allocation_state
                .len()
                .try_into()
                .expect("register count overflowed in finish() despite previous checks"),
            file_count: self.file_count,
            scope_regions: self.scope_regions,
        })
    }

    /// Enter a region of a `try` expression (its body, `catch` block, or `finally` block) that
    /// keeps `handlers` entries on the runtime handler stack while it runs. Must be paired with
    /// [`end_try()`](Self::end_try).
    pub(crate) fn begin_try(&mut self, handlers: usize) {
        self.context_stack.push_try(handlers);
    }

    pub(crate) fn end_try(&mut self) -> Result<(), CompileError> {
        match self.context_stack.pop() {
            Some(ContextBlock::Try { .. }) => Ok(()),
            _ => Err(CompileError::NotInATry {
                msg: "end_try() called outside of a try block".into(),
                span: None,
            }),
        }
    }
}

/// Keeps track of the `break` and `continue` target labels for a loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Loop {
    pub(crate) break_label: LabelId,
    pub(crate) continue_label: LabelId,
}

/// Blocks that modify/define behavior for the instructions they contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextBlock {
    Loop(Loop),
    /// A region of a `try` expression, with the number of entries it keeps on the runtime
    /// handler stack while the region runs.
    Try {
        handlers: usize,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ContextStack(Vec<ContextBlock>);

impl ContextStack {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn push_loop(&mut self, r#loop: Loop) {
        self.0.push(ContextBlock::Loop(r#loop));
    }

    pub fn push_try(&mut self, handlers: usize) {
        self.0.push(ContextBlock::Try { handlers });
    }

    pub fn pop(&mut self) -> Option<ContextBlock> {
        self.0.pop()
    }

    pub fn current_loop(&self) -> Option<&Loop> {
        self.0.iter().rev().find_map(|cb| match cb {
            ContextBlock::Loop(r#loop) => Some(r#loop),
            _ => None,
        })
    }

    /// The number of runtime handler stack entries that a jump to the innermost loop's labels
    /// has to unwind through, i.e. the handlers of every `try` region between here and the loop.
    pub fn handlers_to_unwind_for_loop(&self) -> usize {
        self.0
            .iter()
            .rev()
            .map_while(|cb| match cb {
                ContextBlock::Try { handlers } => Some(*handlers),
                ContextBlock::Loop(_) => None,
            })
            .sum()
    }

    pub fn is_in_loop(&self) -> bool {
        self.current_loop().is_some()
    }
}

/// Add a new comment to an existing one, separated by `, `: `prefix`, then `number` in decimal if
/// there is one, then `suffix`. Builds the text directly rather than through `core::fmt`, as this
/// runs for every label and branch of every compiled block.
fn add_comment(comment: &mut String, prefix: &str, number: Option<usize>, suffix: &str) {
    // The decimal digits of `number`, right-aligned in `digits`.
    let mut digits = [0; 20];
    let mut start = digits.len();
    if let Some(mut number) = number {
        loop {
            start -= 1;
            digits[start] = b'0' + (number % 10) as u8;
            number /= 10;
            if number == 0 {
                break;
            }
        }
    }
    let digits = &digits[start..];

    let separator = if comment.is_empty() { "" } else { ", " };
    comment.reserve_exact(separator.len() + prefix.len() + digits.len() + suffix.len());
    comment.push_str(separator);
    comment.push_str(prefix);
    comment.extend(digits.iter().map(|&digit| char::from(digit)));
    comment.push_str(suffix);
}

#[cfg(test)]
mod tests {
    use super::add_comment;

    #[test]
    fn add_comment_writes_what_format_writes() {
        for number in [0, 7, 9, 10, 99, 100, 12345, usize::MAX] {
            let mut comment = String::new();
            add_comment(&mut comment, "label(", Some(number), ")");
            add_comment(&mut comment, "from(", Some(number), ":)");
            add_comment(&mut comment, "end if", None, "");
            assert_eq!(comment, format!("label({number}), from({number}:), end if"));
        }
    }
}
