//! A fast lane for instructions that only work with integers, floats and booleans.
//!
//! The general evaluator moves every intermediate result in and out of a register that can also
//! hold streams, metadata and exit statuses. That costs far more than adding two numbers. As long
//! as a block only calculates, [`run`] evaluates it with a [`Scalar`] per register instead. At the
//! first instruction it doesn't know, or whose result could be an error, it writes the scalars back
//! and the general evaluator goes on from there. So it never has to raise an error itself.

use std::{cmp::Ordering, sync::Arc};

use nu_protocol::{
    ENV_VARIABLE_ID, IN_VARIABLE_ID, IntoPipelineData, LAST_VARIABLE_ID, NU_VARIABLE_ID,
    PipelineData, PipelineExecutionData, Range, RegId, Span, Type, Value, VarId,
    ast::{Boolean, Comparison, Math, Operator, PathMember, Pattern},
    casing::Casing,
    compare_floats,
    engine::{Argument, EngineState, Stack},
    ir::{Instruction, IrBlock, Literal},
};

/// Registers from this number on are left to the general evaluator. Few blocks use more, and every
/// call of a custom command has to set the scalars up.
pub(crate) const REGISTERS: usize = 16;

#[derive(Clone, Copy, Debug)]
enum Number {
    Int(i64),
    Float(f64),
    Bool(bool),
}

#[derive(Clone, Copy)]
struct Scalar {
    number: Number,
    span: Span,
}

impl Scalar {
    #[inline]
    fn from_value(value: &Value) -> Option<Self> {
        let (number, span) = match *value {
            Value::Int {
                val, internal_span, ..
            } => (Number::Int(val), internal_span),
            Value::Float {
                val, internal_span, ..
            } => (Number::Float(val), internal_span),
            Value::Bool {
                val, internal_span, ..
            } => (Number::Bool(val), internal_span),
            _ => return None,
        };
        Some(Self { number, span })
    }

    #[inline]
    fn into_value(self) -> Value {
        match self.number {
            Number::Int(val) => Value::int(val, self.span),
            Number::Float(val) => Value::float(val, self.span),
            Number::Bool(val) => Value::bool(val, self.span),
        }
    }
}

/// The result of `lhs op rhs`, or `None` if it isn't a scalar or the rules for it are not here.
#[inline]
fn calculate(lhs: Number, op: &Operator, rhs: Number) -> Option<Number> {
    use Number::*;
    Some(match (lhs, rhs) {
        (Int(lhs), Int(rhs)) => match op {
            Operator::Math(Math::Add) => Int(lhs.checked_add(rhs)?),
            Operator::Math(Math::Subtract) => Int(lhs.checked_sub(rhs)?),
            Operator::Math(Math::Multiply) => Int(lhs.checked_mul(rhs)?),
            Operator::Math(Math::Modulo) if rhs > 0 => Int(lhs.rem_euclid(rhs)),
            Operator::Comparison(Comparison::Equal) => Bool(lhs == rhs),
            Operator::Comparison(Comparison::NotEqual) => Bool(lhs != rhs),
            Operator::Comparison(Comparison::LessThan) => Bool(lhs < rhs),
            Operator::Comparison(Comparison::LessThanOrEqual) => Bool(lhs <= rhs),
            Operator::Comparison(Comparison::GreaterThan) => Bool(lhs > rhs),
            Operator::Comparison(Comparison::GreaterThanOrEqual) => Bool(lhs >= rhs),
            _ => return None,
        },
        (Bool(lhs), Bool(rhs)) => match op {
            Operator::Boolean(Boolean::And) => Bool(lhs && rhs),
            Operator::Boolean(Boolean::Or) => Bool(lhs || rhs),
            Operator::Boolean(Boolean::Xor) => Bool(lhs ^ rhs),
            _ => return None,
        },
        (Bool(_), _) | (_, Bool(_)) => return None,
        (lhs, rhs) => {
            let float = |number| match number {
                Int(val) => val as f64,
                Float(val) => val,
                Bool(_) => f64::NAN,
            };
            let (lhs, rhs) = (float(lhs), float(rhs));
            let order = || compare_floats(lhs, rhs);
            match op {
                Operator::Math(Math::Add) => Float(lhs + rhs),
                Operator::Math(Math::Subtract) => Float(lhs - rhs),
                Operator::Math(Math::Multiply) => Float(lhs * rhs),
                Operator::Comparison(Comparison::Equal) => Bool(order() == Some(Ordering::Equal)),
                Operator::Comparison(Comparison::NotEqual) => {
                    Bool(order() != Some(Ordering::Equal))
                }
                Operator::Comparison(Comparison::LessThan) => Bool(order() == Some(Ordering::Less)),
                Operator::Comparison(Comparison::LessThanOrEqual) => {
                    Bool(matches!(order(), Some(Ordering::Less | Ordering::Equal)))
                }
                Operator::Comparison(Comparison::GreaterThan) => {
                    Bool(order() == Some(Ordering::Greater))
                }
                Operator::Comparison(Comparison::GreaterThanOrEqual) => {
                    Bool(matches!(order(), Some(Ordering::Greater | Ordering::Equal)))
                }
                _ => return None,
            }
        }
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Float,
    Bool,
}

/// The scalars of a block, which take the place of the registers they are for.
///
/// The parts of a scalar are in arrays of their own. A processor has to wait if it reads something
/// in one go that was just written in parts, and the lane does little else than writing and reading.
pub(crate) struct Lane {
    kinds: [Kind; REGISTERS],
    bits: [u64; REGISTERS],
    spans: [Span; REGISTERS],
    /// The registers whose contents are in here, one bit for each.
    live: u16,
}

#[inline]
fn index(reg: RegId) -> usize {
    // Only blocks with fewer registers get here. This tells the compiler.
    reg.get() as usize % REGISTERS
}

impl Lane {
    pub(crate) fn new() -> Self {
        Self {
            kinds: [Kind::Bool; REGISTERS],
            bits: [0; REGISTERS],
            spans: [Span::unknown(); REGISTERS],
            live: 0,
        }
    }

    #[inline]
    fn put(&mut self, reg: RegId, scalar: Scalar) {
        let reg = index(reg);
        let (kind, bits) = match scalar.number {
            Number::Int(val) => (Kind::Int, val as u64),
            Number::Float(val) => (Kind::Float, val.to_bits()),
            Number::Bool(val) => (Kind::Bool, u64::from(val)),
        };
        self.kinds[reg] = kind;
        self.bits[reg] = bits;
        self.spans[reg] = scalar.span;
        self.live |= 1 << reg;
    }

    #[inline]
    fn is_live(&self, reg: RegId) -> bool {
        self.live & (1 << index(reg)) != 0
    }

    #[inline]
    fn scalar(&self, reg: usize) -> Scalar {
        let bits = self.bits[reg];
        Scalar {
            number: match self.kinds[reg] {
                Kind::Int => Number::Int(bits as i64),
                Kind::Float => Number::Float(f64::from_bits(bits)),
                Kind::Bool => Number::Bool(bits != 0),
            },
            span: self.spans[reg],
        }
    }

    /// The scalar in `reg`, also if the general evaluator left it there.
    #[inline]
    fn get(&self, registers: &[PipelineExecutionData], reg: RegId) -> Option<Scalar> {
        if self.is_live(reg) {
            return Some(self.scalar(index(reg)));
        }
        match registers.get(index(reg)).map(|reg| &reg.body) {
            Some(PipelineData::Value(value, _)) => Scalar::from_value(value),
            _ => None,
        }
    }

    /// Forget the contents of `reg`.
    #[inline]
    fn clear(&mut self, registers: &mut [PipelineExecutionData], reg: RegId) {
        self.live &= !(1 << index(reg));
        if let Some(reg) = registers.get_mut(index(reg))
            && !matches!(reg.body, PipelineData::Empty)
        {
            *reg = PipelineExecutionData::empty();
        }
    }

    /// Forget the scalar in `reg` after its use. What the general evaluator had there before is
    /// never read again.
    #[inline]
    fn consume(&mut self, registers: &mut [PipelineExecutionData], reg: RegId) {
        if self.is_live(reg) {
            self.live &= !(1 << index(reg));
        } else {
            self.clear(registers, reg);
        }
    }

    /// Write the scalars to the registers they are for.
    #[inline]
    fn write_back(&mut self, registers: &mut [PipelineExecutionData]) {
        while self.live != 0 {
            let reg = self.live.trailing_zeros() as usize;
            self.live &= self.live - 1;
            registers[reg] = self.scalar(reg).into_value().into_pipeline_data().into();
        }
    }
}

/// Where an operation takes a number from.
#[derive(Clone, Copy, Debug)]
enum Operand {
    /// The register it is in.
    Register,
    /// A variable. The value gets the span of the place that loads it.
    Variable(VarId, Span),
    Literal(Number, Span),
}

/// The variable types that matter to the lane.
#[derive(Clone, Copy, Debug)]
enum Accepts {
    Any,
    Int,
    Float,
    Number,
    Bool,
    /// The general evaluator checks the type.
    Other,
}

impl Accepts {
    fn new(ty: &Type) -> Self {
        match ty {
            _ if !nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS.get() => Accepts::Any,
            Type::Any => Accepts::Any,
            Type::Int => Accepts::Int,
            Type::Float => Accepts::Float,
            Type::Number => Accepts::Number,
            Type::Bool => Accepts::Bool,
            _ => Accepts::Other,
        }
    }

    #[inline]
    fn accepts(self, number: Number) -> bool {
        matches!(
            (self, number),
            (Accepts::Any, _)
                | (Accepts::Int | Accepts::Number, Number::Int(_))
                | (Accepts::Float | Accepts::Number, Number::Float(_))
                | (Accepts::Bool, Number::Bool(_))
        )
    }
}

/// One step of a [`Program`]. Operands come with the register that the instruction takes them from.
#[derive(Clone, Debug)]
enum Op {
    Load {
        dst: RegId,
        from: Operand,
    },
    LoadField {
        dst: RegId,
        var_id: VarId,
        path: Box<[String]>,
    },
    /// Empty, or `null` with a span.
    Clear {
        dst: RegId,
        nothing: Option<Span>,
    },
    Binary {
        lhs: (RegId, Operand),
        op: Operator,
        rhs: (RegId, Operand),
        span: Span,
    },
    Not {
        src_dst: (RegId, Operand),
    },
    SetSpan {
        src_dst: RegId,
        span: Span,
    },
    /// Nothing to do for a scalar.
    Keep {
        src_dst: RegId,
    },
    Store {
        var_id: VarId,
        accepts: Accepts,
        src: (RegId, Operand),
        /// Only these can have metadata.
        is_in: bool,
    },
    Update {
        var_id: VarId,
        accepts: Accepts,
        op: Operator,
        rhs: (RegId, Operand),
        span: Span,
    },
    Push {
        src: (RegId, Operand),
        span: Span,
    },
    Iterate {
        dst: RegId,
        stream: RegId,
        end: usize,
    },
    Drain {
        src: RegId,
    },
    Match {
        src: RegId,
        expected: bool,
        target: usize,
    },
    Jump {
        target: usize,
    },
    BranchIf {
        cond: (RegId, Operand),
        target: usize,
    },
    /// Leave the lane.
    Exit,
}

/// An operation, and where the general evaluator takes over if the lane can't do it: it starts at
/// `resume` and has to get past `last` before the lane is worth another try.
#[derive(Debug)]
struct Step {
    op: Op,
    resume: usize,
    last: usize,
}

/// The instructions of a block for the lane. Loading variables and literals is a part of the
/// operations that use them here, which leaves about a third of the steps.
///
/// When such a load is put off and then turns out to be impossible, because the variable holds a
/// list for example, the general evaluator starts over at the first load that was put off. So
/// nothing that can't be repeated may happen in between, see [`Compiler::before_change`].
#[derive(Debug)]
pub struct Program {
    steps: Vec<Step>,
    /// The step to start with for each instruction, or [`NO_STEP`] if the lane can't.
    starts: Vec<usize>,
    /// Whether the lane can start anywhere.
    is_useful: bool,
}

const NO_STEP: usize = usize::MAX;

#[derive(Default)]
struct Compiler {
    steps: Vec<Step>,
    /// The loads that are put off, by their register.
    pending: [Option<Operand>; REGISTERS],
    /// The first instruction that is not done for good, because its load is put off.
    region: Option<usize>,
    /// The registers that got their contents since then. Starting over gives the same.
    fresh: u16,
    /// The registers that hold a scalar for sure.
    scalar: u16,
}

impl Compiler {
    fn push(&mut self, op: Op, pc: usize) {
        self.steps.push(Step {
            op,
            resume: self.region.unwrap_or(pc),
            last: pc,
        });
    }

    fn put_off(&mut self, reg: RegId, from: Operand, pc: usize) {
        self.pending[reg.get() as usize] = Some(from);
        self.region.get_or_insert(pc);
    }

    /// The operand in `reg`, with its load if that is put off.
    fn take(&mut self, reg: RegId) -> (RegId, Operand) {
        let from = self.pending[reg.get() as usize].take();
        (reg, from.unwrap_or(Operand::Register))
    }

    fn is_fresh(&self, operand: (RegId, Operand)) -> bool {
        !matches!(operand.1, Operand::Register) || self.fresh & (1 << operand.0.get()) != 0
    }

    /// Do all loads that are put off. `last` is the last instruction that is a part of it.
    fn load_pending(&mut self, last: usize) {
        for reg in 0..REGISTERS {
            if let Some(from) = self.pending[reg].take() {
                let dst = RegId::new(reg as u32);
                self.push(Op::Load { dst, from }, last);
                self.fresh |= 1 << reg;
                self.scalar |= 1 << reg;
            }
        }
    }

    /// Call this before an operation that can't be repeated, when its operands are taken.
    fn before_change(&mut self, pc: usize) {
        self.load_pending(pc);
    }

    /// Call this after it. Everything up to here is done for good.
    fn after_change(&mut self) {
        self.region = None;
        self.fresh = 0;
    }

    fn wrote(&mut self, reg: RegId) {
        self.fresh |= 1 << reg.get();
        if self.pending.iter().all(Option::is_none) {
            self.after_change();
        }
    }

    fn set_scalar(&mut self, reg: RegId, is_scalar: bool) {
        self.scalar &= !(1 << reg.get());
        self.scalar |= u16::from(is_scalar) << reg.get();
    }

    fn is_scalar(&self, reg: RegId) -> bool {
        self.scalar & (1 << reg.get()) != 0
    }
}

impl Program {
    pub(crate) fn new(engine_state: &EngineState, ir_block: &IrBlock) -> Self {
        let instructions = &ir_block.instructions;
        let mut is_target = vec![false; instructions.len() + 1];
        for target in instructions.iter().filter_map(Instruction::branch_target) {
            is_target[target] = true;
        }

        let mut compiler = Compiler::default();
        let mut starts = vec![NO_STEP; instructions.len()];
        let mut pc = 0;
        while pc < instructions.len() {
            let c = &mut compiler;
            let span = ir_block.spans[pc];
            if is_target[pc] {
                c.load_pending(pc.saturating_sub(1));
                c.after_change();
                c.scalar = 0;
            }
            if c.region.is_none() {
                starts[pc] = c.steps.len();
            }
            let mut next = pc + 1;
            match &instructions[pc] {
                Instruction::LoadLiteral { dst, lit } => {
                    c.take(*dst);
                    let number = match lit {
                        Literal::Int(val) => Some(Number::Int(*val)),
                        Literal::Float(val) => Some(Number::Float(*val)),
                        Literal::Bool(val) => Some(Number::Bool(*val)),
                        _ => None,
                    };
                    let nothing = match lit {
                        Literal::Nothing => Some(span),
                        _ => None,
                    };
                    if let Some(number) = number {
                        c.put_off(*dst, Operand::Literal(number, span), pc);
                    } else if matches!(lit, Literal::Empty | Literal::Nothing) {
                        c.push(Op::Clear { dst: *dst, nothing }, pc);
                        c.wrote(*dst);
                        c.set_scalar(*dst, false);
                    } else {
                        c.before_change(pc);
                        c.push(Op::Exit, pc);
                        c.after_change();
                        c.scalar = 0;
                    }
                }
                Instruction::LoadVariable {
                    dst,
                    var_id,
                    preserve_origin: false,
                }
                | Instruction::TakeVariable { dst, var_id }
                    if !matches!(*var_id, NU_VARIABLE_ID | ENV_VARIABLE_ID | LAST_VARIABLE_ID) =>
                {
                    c.take(*dst);
                    if let Some(path) = field_path(ir_block, pc, *dst)
                        && !is_target[pc + 1]
                        && !is_target[pc + 2]
                    {
                        next = pc + 3;
                        let op = Op::LoadField {
                            dst: *dst,
                            var_id: *var_id,
                            path,
                        };
                        let resume = c.region.unwrap_or(pc);
                        c.steps.push(Step {
                            op,
                            resume,
                            last: pc + 2,
                        });
                        c.wrote(*dst);
                        c.set_scalar(*dst, true);
                    } else {
                        c.put_off(*dst, Operand::Variable(*var_id, span), pc);
                    }
                }
                Instruction::BinaryOp { lhs_dst, op, rhs } => {
                    let (lhs, rhs) = (c.take(*lhs_dst), c.take(*rhs));
                    // The result gets its span right here.
                    let span = match instructions.get(pc + 1) {
                        Some(Instruction::Span { src_dst })
                            if src_dst == lhs_dst && !is_target[pc + 1] =>
                        {
                            next = pc + 2;
                            ir_block.spans[pc + 1]
                        }
                        _ => span,
                    };
                    let can_repeat = c.is_fresh(lhs) && c.is_fresh(rhs);
                    if !can_repeat {
                        c.before_change(pc);
                    }
                    let resume = c.region.unwrap_or(pc);
                    c.steps.push(Step {
                        op: Op::Binary {
                            lhs,
                            op: *op,
                            rhs,
                            span,
                        },
                        resume,
                        last: next - 1,
                    });
                    c.set_scalar(rhs.0, false);
                    c.set_scalar(lhs.0, true);
                    if can_repeat {
                        c.wrote(lhs.0);
                    } else {
                        c.after_change();
                    }
                }
                Instruction::Span { src_dst } => match &mut c.pending[src_dst.get() as usize] {
                    Some(Operand::Variable(_, old) | Operand::Literal(_, old)) => *old = span,
                    _ => c.push(
                        Op::SetSpan {
                            src_dst: *src_dst,
                            span,
                        },
                        pc,
                    ),
                },
                // A scalar is a value already.
                Instruction::Collect { src_dst } | Instruction::CheckedCollect { src_dst } => {
                    if c.pending[src_dst.get() as usize].is_none() && !c.is_scalar(*src_dst) {
                        c.push(Op::Keep { src_dst: *src_dst }, pc);
                    }
                }
                other => {
                    let mut scalars = 0;
                    let op = match other {
                        Instruction::Not { src_dst } => {
                            scalars = 1 << src_dst.get();
                            Op::Not {
                                src_dst: c.take(*src_dst),
                            }
                        }
                        Instruction::StoreVariable {
                            var_id,
                            src,
                            preserve_metadata,
                        } => Op::Store {
                            is_in: *preserve_metadata || *var_id == IN_VARIABLE_ID,
                            var_id: *var_id,
                            accepts: Accepts::new(&engine_state.get_var(*var_id).ty),
                            src: c.take(*src),
                        },
                        Instruction::UpdateVarBinaryOp { update, rhs }
                            if update.path.is_empty() =>
                        {
                            Op::Update {
                                var_id: update.var_id,
                                accepts: Accepts::new(&engine_state.get_var(update.var_id).ty),
                                op: update.op.item,
                                rhs: c.take(*rhs),
                                span,
                            }
                        }
                        Instruction::PushPositional { src } => Op::Push {
                            src: c.take(*src),
                            span,
                        },
                        Instruction::Iterate {
                            dst,
                            stream,
                            end_index,
                        } => Op::Iterate {
                            dst: *dst,
                            stream: *stream,
                            end: *end_index,
                        },
                        Instruction::Drain { src } => Op::Drain { src: *src },
                        Instruction::Jump { index } => Op::Jump { target: *index },
                        Instruction::BranchIf { cond, index } => Op::BranchIf {
                            cond: c.take(*cond),
                            target: *index,
                        },
                        Instruction::Match {
                            pattern,
                            src,
                            index,
                        } if let Pattern::Value(Value::Bool { val, .. }) = &**pattern => {
                            scalars = c.scalar & (1 << src.get());
                            Op::Match {
                                src: *src,
                                expected: *val,
                                target: *index,
                            }
                        }
                        _ => Op::Exit,
                    };
                    c.before_change(pc);
                    c.push(op, pc);
                    c.after_change();
                    // `Match` leaves the other registers alone as well, but that's not needed.
                    c.scalar = scalars;
                }
            }
            pc = next;
        }
        compiler.load_pending(pc.saturating_sub(1));
        compiler.after_change();
        compiler.push(Op::Exit, pc);
        let steps = compiler.steps;
        // It makes no sense to start where the lane ends, or only loads what the general evaluator
        // loads again.
        for start in &mut starts {
            if *start != NO_STEP
                && steps[*start..]
                    .iter()
                    .find(|step| !matches!(step.op, Op::Load { .. }))
                    .is_some_and(|step| matches!(step.op, Op::Exit))
            {
                *start = NO_STEP;
            }
        }
        Self {
            is_useful: starts.iter().any(|start| *start != NO_STEP),
            steps,
            starts,
        }
    }

    /// Whether the lane can do anything in the block.
    #[inline]
    pub(crate) fn is_useful(&self) -> bool {
        self.is_useful
    }

    /// Whether the lane can go on from the instruction at `pc`.
    #[inline]
    pub(crate) fn can_start(&self, pc: usize) -> bool {
        self.starts[pc] != NO_STEP
    }
}

/// The names in `path` if the instruction at `pc` loads `$variable` into `reg` and the next two
/// follow the cell path `path` from there.
fn field_path(ir_block: &IrBlock, pc: usize, reg: RegId) -> Option<Box<[String]>> {
    let (
        Instruction::LoadLiteral {
            dst,
            lit: Literal::CellPath(cell_path),
        },
        Instruction::FollowCellPath { src_dst, path },
    ) = (
        ir_block.instructions.get(pc + 1)?,
        ir_block.instructions.get(pc + 2)?,
    )
    else {
        return None;
    };
    if *src_dst != reg || path != dst || *dst == reg {
        return None;
    }
    cell_path
        .members
        .iter()
        .map(|member| match member {
            PathMember::String {
                val,
                casing: Casing::Sensitive,
                ..
            } => Some(val.clone()),
            _ => None,
        })
        .collect()
}

#[inline]
fn variable(stack: &Stack, var_id: VarId) -> Option<&Value> {
    stack
        .vars
        .iter()
        .find(|(id, _)| *id == var_id)
        .map(|(_, value)| value)
}

/// Whether the variable is an `$in` that remembers the metadata of its pipeline.
#[inline]
fn has_metadata(stack: &Stack, var_id: VarId) -> bool {
    stack.get_var_metadata(var_id).is_some()
}

/// Assign to a variable. `false` if that needs a type check that isn't here.
#[inline]
fn assign(stack: &mut Stack, var_id: VarId, accepts: Accepts, scalar: Scalar) -> bool {
    if !accepts.accepts(scalar.number) {
        return false;
    }
    match stack.vars.iter_mut().find(|(id, _)| *id == var_id) {
        Some((_, value)) => match (value, scalar.number) {
            (
                Value::Int {
                    val, internal_span, ..
                },
                Number::Int(new),
            ) => {
                *val = new;
                *internal_span = scalar.span;
            }
            (
                Value::Float {
                    val, internal_span, ..
                },
                Number::Float(new),
            ) => {
                *val = new;
                *internal_span = scalar.span;
            }
            (value, _) => *value = scalar.into_value(),
        },
        None => stack.vars.push((var_id, scalar.into_value())),
    }
    true
}

/// Evaluate the instructions from `pc` on for as long as they only work with scalars. Returns the
/// instruction where the general evaluator goes on, and the last one that is its job for sure.
pub(crate) fn run(
    lane: &mut Lane,
    program: &Program,
    engine_state: &EngineState,
    stack: &mut Stack,
    registers: &mut [PipelineExecutionData],
    pc: usize,
) -> (usize, usize) {
    let mut at = program.starts[pc];
    let left = loop {
        let step = &program.steps[at];
        let stop = (step.resume, step.last);
        macro_rules! get {
            ($operand:expr) => {
                match $operand.1 {
                    Operand::Register => lane.get(registers, $operand.0),
                    Operand::Variable(var_id, span) => variable(stack, var_id)
                        .and_then(Scalar::from_value)
                        .map(|scalar| Scalar { span, ..scalar }),
                    Operand::Literal(number, span) => Some(Scalar { number, span }),
                }
            };
        }
        match &step.op {
            Op::Load { dst, from } => match get!((*dst, *from)) {
                // The value could leave the block, and has to take its metadata along.
                Some(_) if matches!(from, Operand::Variable(id, _) if has_metadata(stack, *id)) => {
                    break stop;
                }
                Some(scalar) => lane.put(*dst, scalar),
                None => break stop,
            },
            Op::LoadField { dst, var_id, path } => {
                let value = variable(stack, *var_id).and_then(|value| {
                    path.iter().try_fold(value, |value, name| match value {
                        Value::Record { val, .. } => val.get(name),
                        _ => None,
                    })
                });
                match value.and_then(Scalar::from_value) {
                    Some(scalar) => lane.put(*dst, scalar),
                    None => break stop,
                }
            }
            Op::Clear { dst, nothing } => {
                lane.clear(registers, *dst);
                if let Some(span) = nothing {
                    registers[dst.get() as usize].body =
                        PipelineData::value(Value::nothing(*span), None);
                }
            }
            Op::Binary { lhs, op, rhs, span } => {
                let (Some(left), Some(right)) = (get!(*lhs), get!(*rhs)) else {
                    break stop;
                };
                let Some(number) = calculate(left.number, op, right.number) else {
                    break stop;
                };
                if let Operand::Register = rhs.1 {
                    lane.consume(registers, rhs.0);
                }
                lane.put(
                    lhs.0,
                    Scalar {
                        number,
                        span: *span,
                    },
                );
            }
            Op::Not { src_dst } => match get!(*src_dst) {
                Some(Scalar {
                    number: Number::Bool(val),
                    span,
                }) => {
                    let number = Number::Bool(!val);
                    lane.put(src_dst.0, Scalar { number, span });
                }
                _ => break stop,
            },
            Op::SetSpan { src_dst, span } => {
                if !lane.is_live(*src_dst) {
                    break stop;
                }
                lane.spans[index(*src_dst)] = *span;
            }
            Op::Keep { src_dst } => {
                if !lane.is_live(*src_dst) {
                    break stop;
                }
            }
            Op::Store {
                var_id,
                accepts,
                src,
                is_in,
            } => {
                let reg = registers.get(index(src.0));
                if *is_in
                    && (has_metadata(stack, *var_id)
                        || !lane.is_live(src.0)
                            && reg.is_some_and(|reg| reg.body.metadata_ref().is_some()))
                {
                    break stop;
                }
                let Some(scalar) = get!(*src) else {
                    break stop;
                };
                if !assign(stack, *var_id, *accepts, scalar) {
                    break stop;
                }
                if let Operand::Register = src.1 {
                    lane.consume(registers, src.0);
                }
            }
            Op::Update {
                var_id,
                accepts,
                op,
                rhs,
                span,
            } => {
                let number = get!(*rhs).and_then(|right| {
                    let left = variable(stack, *var_id).and_then(Scalar::from_value)?;
                    calculate(left.number, op, right.number)
                });
                let Some(number) = number else {
                    break stop;
                };
                let scalar = Scalar {
                    number,
                    span: *span,
                };
                if !assign(stack, *var_id, *accepts, scalar) {
                    break stop;
                }
                if let Operand::Register = rhs.1 {
                    lane.consume(registers, rhs.0);
                }
            }
            Op::Push { src, span } => {
                let Some(scalar) = get!(*src) else {
                    break stop;
                };
                if let Operand::Register = src.1 {
                    lane.consume(registers, src.0);
                }
                stack.arguments.push(Argument::Positional {
                    span: *span,
                    val: scalar.into_value(),
                });
            }
            Op::Iterate { dst, stream, end } => {
                // A number loaded for the loop is only in the lane, and the register can still
                // hold the stream of a loop that was left with `break`.
                if lane.is_live(*stream) {
                    break stop;
                }
                let item = match &mut registers[stream.get() as usize].body {
                    PipelineData::ListStream(list_stream, _) => list_stream.next_value(),
                    PipelineData::Value(
                        Value::Range {
                            val, internal_span, ..
                        },
                        _,
                    ) => match &mut **val {
                        Range::IntRange(range) => {
                            range.next_item().map(|val| Value::int(val, *internal_span))
                        }
                        Range::FloatRange(_) => break stop,
                    },
                    _ => break stop,
                };
                match item {
                    Some(value) => match Scalar::from_value(&value) {
                        Some(scalar) => lane.put(*dst, scalar),
                        None => {
                            lane.clear(registers, *dst);
                            registers[dst.get() as usize] = value.into_pipeline_data().into();
                        }
                    },
                    None => {
                        lane.clear(registers, *stream);
                        lane.clear(registers, *dst);
                        at = program.starts[*end];
                        if at == NO_STEP {
                            break (*end, *end);
                        }
                        continue;
                    }
                }
            }
            Op::Drain { src } => {
                let reg = &registers[src.get() as usize];
                #[cfg(feature = "os")]
                let has_exit = !reg.exit.is_empty();
                #[cfg(not(feature = "os"))]
                let has_exit = false;
                if !lane.is_live(*src)
                    && !(matches!(
                        reg.body,
                        PipelineData::Empty | PipelineData::Value(Value::Nothing { .. }, _)
                    ) && !has_exit)
                {
                    break stop;
                }
                lane.clear(registers, *src);
            }
            // The value stays in its register, whether it matches or not.
            Op::Match {
                src,
                expected,
                target,
            } => match lane.get(registers, *src) {
                Some(Scalar {
                    number: Number::Bool(val),
                    ..
                }) => {
                    if val == *expected {
                        at = program.starts[*target];
                        if at == NO_STEP {
                            break (*target, *target);
                        }
                        continue;
                    }
                }
                _ => break stop,
            },
            Op::Jump { target } => {
                if is_interrupted(engine_state) {
                    break stop;
                }
                at = program.starts[*target];
                if at == NO_STEP {
                    break (*target, *target);
                }
                continue;
            }
            Op::BranchIf { cond, target } => match get!(*cond) {
                Some(Scalar {
                    number: Number::Bool(val),
                    ..
                }) => {
                    if let Operand::Register = cond.1 {
                        lane.consume(registers, cond.0);
                    }
                    if val {
                        at = program.starts[*target];
                        if at == NO_STEP {
                            break (*target, *target);
                        }
                        continue;
                    }
                }
                _ => break stop,
            },
            Op::Exit => break stop,
        }
        at += 1;
    };
    lane.write_back(registers);
    left
}

#[inline]
fn is_interrupted(engine_state: &EngineState) -> bool {
    engine_state.signals().interrupted() || nu_protocol::termination_requested()
}

/// Whether a block with this many registers can use the lane.
pub(crate) fn can_run(registers: &[PipelineExecutionData]) -> bool {
    registers.len() <= REGISTERS
}

/// The program of a block, which is made when it runs for the first time.
pub(crate) fn program<'a>(engine_state: &EngineState, ir_block: &'a IrBlock) -> &'a Program {
    ir_block
        .lane
        .get_or_init(|| Arc::new(Program::new(engine_state, ir_block)))
        .downcast_ref()
        .expect("only this function sets it")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::ShellError;
    use rstest::rstest;

    type Rule = fn(&Value, Span, &Value, Span) -> Result<Value, ShellError>;

    /// The lane has its own rules for numbers, which have to be the ones of [`Value`].
    #[rstest]
    #[case::add(Operator::Math(Math::Add), Value::add)]
    #[case::subtract(Operator::Math(Math::Subtract), Value::sub)]
    #[case::multiply(Operator::Math(Math::Multiply), Value::mul)]
    #[case::modulo(Operator::Math(Math::Modulo), Value::modulo)]
    #[case::equal(Operator::Comparison(Comparison::Equal), Value::eq)]
    #[case::not_equal(Operator::Comparison(Comparison::NotEqual), Value::ne)]
    #[case::less(Operator::Comparison(Comparison::LessThan), Value::lt)]
    #[case::less_or_equal(Operator::Comparison(Comparison::LessThanOrEqual), Value::lte)]
    #[case::greater(Operator::Comparison(Comparison::GreaterThan), Value::gt)]
    #[case::greater_or_equal(Operator::Comparison(Comparison::GreaterThanOrEqual), Value::gte)]
    #[case::and(Operator::Boolean(Boolean::And), Value::and)]
    #[case::or(Operator::Boolean(Boolean::Or), Value::or)]
    #[case::xor(Operator::Boolean(Boolean::Xor), Value::xor)]
    fn calculates_like_values(#[case] op: Operator, #[case] rule: Rule) {
        use Number::*;
        let numbers = [
            Int(i64::MIN),
            Int(-7),
            Int(-1),
            Int(0),
            Int(1),
            Int(2),
            Int(7),
            Int(1 << 53),
            Int(i64::MAX),
            Float(f64::NEG_INFINITY),
            Float(-2.5),
            Float(-0.0),
            Float(0.0),
            Float(0.1 + 0.2),
            Float(0.3),
            Float(1.0),
            Float(7.0),
            Float(1e300),
            Float(f64::INFINITY),
            Float(f64::NAN),
            Bool(true),
            Bool(false),
        ];
        let span = Span::test_data();
        let value = |number| Scalar { number, span }.into_value();
        let mut calculated = 0;
        for lhs in numbers {
            for rhs in numbers {
                // What the lane leaves to the general evaluator can't be wrong.
                let Some(number) = calculate(lhs, &op, rhs) else {
                    continue;
                };
                calculated += 1;
                let expected = rule(&value(lhs), span, &value(rhs), span);
                // The debug format also tells the types, NaN and the zeros apart.
                assert_eq!(
                    format!("{:?}", value(number)),
                    format!("{:?}", expected.expect("the lane has a result")),
                    "{lhs:?} {op:?} {rhs:?}"
                );
            }
        }
        assert_ne!(calculated, 0);
    }
}
