//! Static typing of pipeline data flow, and whether reading a line would run something
//! ([`runs_something`]).
//!
//! Output types derive from [`Signature`] facts (`columns`, `follows`, `hands_rows`,
//! `input_output_types`), custom command bodies up to [`BODIES`] deep, and branch agreement across
//! `if`, `match`, `try`, and `do`.

use crate::cursor::Frame;
use nu_protocol::{
    CompareTypes, Follows, IN_VARIABLE_ID, Signature, Span, Type, TypeSet, Value, VarId,
    ast::{
        Argument, Block, Call, Expr, Expression, MatchPattern, Operator, PathMember, Pipeline,
        PipelineElement, PipelineRedirection, RecordItem, Traverse,
    },
    casing::Casing,
    engine::{CommandType, StateWorkingSet},
};
use std::{cell::RefCell, collections::HashMap, ops::ControlFlow, rc::Rc};

/// Maximum call depth inspected through custom command bodies and aliases.
pub const BODIES: usize = 3;

/// Callback resolving variable types not statically known by the parser.
pub type VarTyper<'a> = &'a dyn Fn(&Expression, &[PathMember]) -> Option<Type>;

/// A pipeline element the cursor is nested in, with its piped input and bound row variables.
#[derive(Debug, Clone)]
pub struct Nest<'a> {
    pub element: &'a Expression,
    pub input: Option<Type>,
    pub prior: Option<Span>,
    pub rows: Vec<(VarId, Type)>,
    pub source: Option<Span>,
    pub feed: Option<Span>,
    /// The pipelines before its own in its block, for what their `let`s hold.
    before: &'a [Pipeline],
}

/// A pipeline span whose runtime value is needed, plus any outer `$in` feed span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub span: Span,
    pub feed: Option<Span>,
}

/// Element type of a single row of `ty` (list element, table record, or `int` for a range).
pub fn row_of(ty: &Type) -> Type {
    match ty {
        Type::List(row) => (**row).clone(),
        Type::Table(columns) => Type::Record(columns.clone()),
        Type::Range => Type::Int,
        _ => Type::Any,
    }
}

/// Sampled pipeline type of `value` (typing a list by its first element in $O(1)$).
pub fn sampled_type(value: &Value) -> Type {
    match value {
        Value::List { vals, .. } => match vals.first().map(Value::get_type) {
            Some(Type::Record(columns)) => Type::Table(columns),
            Some(row) => Type::list(row),
            None => Type::list(Type::Any),
        },
        value => value.get_type(),
    }
}

/// Whether `ty` carries no actionable structural or scalar type information.
pub fn is_unknown(ty: &Type) -> bool {
    match ty {
        Type::Any => true,
        Type::Table(cols) | Type::Record(cols) => cols.is_empty(),
        Type::List(inner) => is_unknown(inner),
        _ => false,
    }
}

fn is_builtin_of(ws: &StateWorkingSet, call: &Call, names: &[&str]) -> bool {
    let cmd = ws.get_decl(call.decl_id);
    matches!(
        cmd.command_type(),
        CommandType::Builtin | CommandType::Keyword
    ) && names.contains(&cmd.name())
}

/// Whether `call` is the builtin `let` or `const` variable binding statement.
pub fn is_binding(working_set: &StateWorkingSet, call: &Call) -> bool {
    is_builtin_of(working_set, call, &["let", "const"])
}

/// The words that a command run in `source` says the column `column` of its rows holds, the body
/// of a custom command being read as its call is, up to [`BODIES`] deep.
pub fn words_of_column(
    working_set: &StateWorkingSet,
    block: &Block,
    source: Span,
    column: &str,
) -> Option<Vec<String>> {
    fn search(
        ws: &StateWorkingSet,
        block: &Block,
        source: Option<Span>,
        column: &str,
        depth: usize,
    ) -> Option<Vec<String>> {
        block.find_map(ws, &|expr| {
            let Expr::Call(call) = &expr.expr else {
                return ControlFlow::Continue(());
            };
            if source.is_some_and(|source| !source.contains_span(expr.span)) {
                return ControlFlow::Continue(());
            }
            let words = match ws.get_decl(call.decl_id).block_id() {
                Some(id) if depth > 0 => search(ws, ws.get_block(id), None, column, depth - 1),
                _ => (ws.get_decl_signature_shared(call.decl_id).columns.iter())
                    .find(|declared| declared.name == column && !declared.values.is_empty())
                    .map(|declared| declared.values.clone()),
            };
            words.map_or(ControlFlow::Continue(()), |words| {
                ControlFlow::Break(Some(words))
            })
        })
    }
    search(working_set, block, Some(source), column, BODIES)
}

fn is_per_row(ws: &StateWorkingSet, call: &Call) -> bool {
    ws.get_decl_signature_shared(call.decl_id).hands_rows
}

fn into_block(ws: &StateWorkingSet, element: &Expression, outer: Type) -> Option<Type> {
    match &element.expr {
        Expr::Call(call) if is_per_row(ws, call) => Some(row_of(&outer)),
        Expr::Call(_) | Expr::Collect(..) => Some(outer),
        _ => None,
    }
}

fn flowing_origin<'a>(nests: &'a [Nest<'a>], mut at: usize) -> Option<(usize, &'a Type)> {
    loop {
        if let Some(inp) = &nests.get(at)?.input {
            return Some((at, inp));
        }
        at = at.checked_sub(1)?;
        if !matches!(nests[at].element.expr, Expr::Call(_) | Expr::Collect(..)) {
            return None;
        }
    }
}

fn flowing(ws: &StateWorkingSet, nests: &[Nest], at: usize) -> Option<Type> {
    let (orig, inp) = flowing_origin(nests, at)?;
    (orig..at).try_fold(inp.clone(), |ty, k| into_block(ws, nests[k].element, ty))
}

fn flowing_from(nests: &[Nest], at: usize) -> Option<Source> {
    let (orig, _) = flowing_origin(nests, at)?;
    Some(Source {
        span: nests[orig].prior?,
        feed: nests[orig].feed,
    })
}

/// Input type flowing into the start of the innermost block in `nests`.
pub fn block_input(working_set: &StateWorkingSet, nests: &[Nest]) -> Option<Type> {
    let last = nests.len().checked_sub(1)?;
    into_block(
        working_set,
        nests[last].element,
        flowing(working_set, nests, last)?,
    )
}

fn target_nest(nests: &[Nest], var_id: VarId) -> Option<usize> {
    if var_id == IN_VARIABLE_ID {
        nests.len().checked_sub(1)
    } else {
        nests
            .iter()
            .rposition(|n| matches!(n.element.expr, Expr::Collect(id, _) if id == var_id))
    }
}

/// Type of `var_id` (`$in`, collected `$in`, or per-row closure/condition parameter) in `nests`.
pub fn rows_named(working_set: &StateWorkingSet, nests: &[Nest], var_id: VarId) -> Option<Type> {
    if let Some(at) = target_nest(nests, var_id) {
        return flowing(working_set, nests, at);
    }
    nests
        .iter()
        .rev()
        .flat_map(|n| &n.rows)
        .find(|(id, _)| *id == var_id)
        .map(|(_, t)| t.clone())
}

/// Source pipeline producing the rows bound to `var_id` in `nests`.
pub fn rows_source(nests: &[Nest], var_id: VarId) -> Option<Source> {
    if let Some(nest) = nests
        .iter()
        .rev()
        .find(|n| n.rows.iter().any(|(id, _)| *id == var_id))
    {
        return Some(Source {
            span: nest.source?,
            feed: nest.feed,
        });
    }
    flowing_from(nests, target_nest(nests, var_id)?)
}

/// Static pipeline data-flow analyzer over a [`StateWorkingSet`].
#[derive(Clone)]
pub struct Flow<'a> {
    working_set: &'a StateWorkingSet<'a>,
    vars: Option<VarTyper<'a>>,
    scope: Vec<(VarId, Type)>,
    /// The pipelines run before the one that is typed, those of the innermost block last.
    before: Vec<&'a [Pipeline]>,
    /// What the `let`s read so far hold, shared by the flows made from this one.
    held: Rc<RefCell<HashMap<VarId, Option<Type>>>>,
}

impl<'a> Flow<'a> {
    pub fn new(working_set: &'a StateWorkingSet<'a>) -> Self {
        Self {
            working_set,
            vars: None,
            scope: Vec::new(),
            before: Vec::new(),
            held: Rc::default(),
        }
    }

    pub fn with_vars(self, vars: VarTyper<'a>) -> Self {
        Self {
            vars: Some(vars),
            ..self
        }
    }

    /// This flow where the innermost of `nests` is.
    pub fn within_nests(&self, nests: &[Nest<'a>]) -> Self {
        Self {
            scope: nests.iter().flat_map(|n| n.rows.clone()).collect(),
            before: nests.iter().map(|n| n.before).collect(),
            ..self.clone()
        }
    }

    /// This flow after `before` ran in a block of its own.
    fn after(&self, before: &'a [Pipeline]) -> Self {
        let mut flow = self.clone();
        flow.before.push(before);
        flow
    }

    pub fn nests<'e: 'a>(&self, frames: &[Frame<'e>]) -> Vec<Nest<'e>> {
        frames.iter().fold(Vec::new(), |mut nests, frame| {
            let nest = self.nest(frame.element, frame.block, &nests);
            nests.push(nest);
            nests
        })
    }

    fn nest<'e: 'a>(
        &self,
        element: &'e Expression,
        block: &'e Block,
        outer: &[Nest<'e>],
    ) -> Nest<'e> {
        let flow = self.within_nests(outer);
        let (input, prior, pipelines) = block
            .pipelines
            .iter()
            .enumerate()
            .find_map(|(i, p)| {
                let at = p
                    .elements
                    .iter()
                    .position(|c| std::ptr::eq(&c.expr, element))?;
                let before = &p.elements[..at];
                let prior = Span::merge_many(before.iter().flat_map(element_spans));
                Some((
                    flow.flowing_into(&block.pipelines[..=i], at),
                    (!before.is_empty()).then_some(prior),
                    &block.pipelines[..i],
                ))
            })
            .unwrap_or_default();
        let feed = outer.len().checked_sub(1).and_then(|last| {
            into_block(self.working_set, outer[last].element, Type::Any)?;
            flowing_from(outer, last).map(|s| s.span)
        });
        let row = input
            .clone()
            .or_else(|| block_input(self.working_set, outer))
            .map(|f| row_of(&f));
        let (rows, source) = match (&element.expr, row) {
            (Expr::Call(call), Some(row)) if is_per_row(self.working_set, call) => {
                (self.parameters(call, &row), prior.or(feed))
            }
            (Expr::Call(call), _) if is_builtin_of(self.working_set, call, &["for"]) => flow
                .loop_variable(call)
                .map_or((Vec::new(), None), |(r, looped)| (r, Some(looped))),
            _ => (Vec::new(), None),
        };
        Nest {
            element,
            input,
            prior,
            rows,
            source,
            feed,
            before: pipelines,
        }
    }

    fn parameters(&self, call: &Call, row: &Type) -> Vec<(VarId, Type)> {
        let mut bound = Vec::new();
        for arg in call.positional_iter() {
            let (Expr::RowCondition(id) | Expr::Closure(id) | Expr::Block(id)) = arg.expr else {
                continue;
            };
            let blk = self.working_set.get_block(id);
            let sig = &blk.signature;
            let first = sig
                .required_positional
                .first()
                .or(sig.optional_positional.first());
            let Some(var_id) = first.and_then(|p| p.var_id) else {
                continue;
            };
            bound.push((var_id, row.clone()));
            if let Some((_, pat)) = blk.parameter_patterns.iter().find(|(p, _)| *p == var_id) {
                bind_pattern(pat, row, &mut bound);
            }
        }
        bound
    }

    fn loop_variable(&self, call: &Call) -> Option<(Vec<(VarId, Type)>, Span)> {
        let looped = call.positional_iter().find_map(|a| match &a.expr {
            Expr::Keyword(kw) => Some(&kw.expr),
            _ => None,
        })?;
        let var = call
            .positional_iter()
            .find(|a| matches!(a.expr, Expr::VarDecl(_) | Expr::Pattern(_)))?;
        let row = row_of(&self.within(looped, None, None, BODIES));
        let mut bound = Vec::new();
        match &var.expr {
            Expr::VarDecl(id) => bound.push((*id, row)),
            Expr::Pattern(pat) => bind_pattern(pat, &row, &mut bound),
            _ => {}
        }
        Some((bound, looped.span))
    }

    /// What the first `index` elements of the last of `pipelines` give, the others being what its
    /// block runs before it.
    pub fn flowing_into(&self, pipelines: &'a [Pipeline], index: usize) -> Option<Type> {
        let (last, before) = pipelines.split_last()?;
        self.after(before)
            .through(last.elements.get(..index)?, None, BODIES)
    }

    /// The type of what the `let` of `var_id` holds, where the parser's own for it says little.
    /// The `let`s before it in its block are read first, in order, so that what each holds is read
    /// once, and a chain of them one after another rather than one inside another.
    pub fn held(&self, var_id: VarId, depth: usize) -> Option<Type> {
        if let Some(held) = self.held.borrow().get(&var_id) {
            return held.clone();
        }
        let (outer, at) = (self.before.iter().enumerate().rev()).find_map(|(n, before)| {
            let at = before
                .iter()
                .position(|p| self.binds(p).is_some_and(|(id, _)| id == var_id));
            Some((n, at?))
        })?;
        let pipelines = self.before[outer];
        for (at, pipeline) in pipelines[..=at].iter().enumerate() {
            let Some((id, value)) = self.binds(pipeline) else {
                continue;
            };
            if self.held.borrow().contains_key(&id) {
                continue;
            }
            let mut flow = self.clone();
            flow.before.truncate(outer + 1);
            flow.before[outer] = &pipelines[..at];
            let held = match value.expr {
                Expr::Block(id) => flow.body(self.working_set.get_block(id), None, depth),
                _ => Some(flow.within(value, None, None, depth)),
            };
            self.held.borrow_mut().insert(id, held);
        }
        self.held.borrow().get(&var_id).cloned().flatten()
    }

    /// The variable `pipeline` binds with a `let`, and what it binds it to.
    fn binds(&self, pipeline: &'a Pipeline) -> Option<(VarId, &'a Expression)> {
        let Expr::Call(call) = &pipeline.elements.first()?.expr.expr else {
            return None;
        };
        let mut args = call.positional_iter();
        let var_id = args.next()?.as_var()?;
        is_builtin_of(self.working_set, call, &["let"]).then_some((var_id, args.next()?))
    }

    fn through(
        &self,
        elements: &[PipelineElement],
        input: Option<Type>,
        depth: usize,
    ) -> Option<Type> {
        elements.iter().fold(input, |f, el| {
            Some(self.within(&el.expr, f.as_ref(), None, depth))
        })
    }

    fn within(
        &self,
        element: &Expression,
        input: Option<&Type>,
        collected: Option<(VarId, &Type)>,
        depth: usize,
    ) -> Type {
        let declared = || element.ty.clone();
        match &element.expr {
            Expr::Call(call) => self.call(call, declared(), input, depth),
            Expr::Collect(id, inner) => self.within(inner, input, input.map(|i| (*id, i)), depth),
            Expr::Subexpression(id) => self
                .body(self.working_set.get_block(*id), input, depth)
                .unwrap_or_else(declared),
            Expr::FullCellPath(p) if is_unknown(&element.ty) => self
                .path(&p.head, &p.tail, collected, input, depth)
                .unwrap_or_else(declared),
            Expr::Var(_) if is_unknown(&element.ty) => self
                .path(element, &[], collected, input, depth)
                .unwrap_or_else(declared),
            _ => declared(),
        }
    }

    /// What is at `tail` of `head`, a variable or what is run in parentheses.
    fn path(
        &self,
        head: &Expression,
        tail: &[PathMember],
        collected: Option<(VarId, &Type)>,
        input: Option<&Type>,
        depth: usize,
    ) -> Option<Type> {
        let at_tail = |ty: Type| ty.follow_cell_path(tail).map(|t| t.into_owned());
        let Expr::Var(var_id) = head.expr else {
            return at_tail(self.within(head, input, collected, depth));
        };
        let standing = collected
            .filter(|(id, _)| *id == var_id)
            .map(|(_, ty)| ty)
            .or_else(|| (var_id == IN_VARIABLE_ID).then_some(input).flatten());
        let named = self
            .scope
            .iter()
            .find(|(id, _)| *id == var_id)
            .map(|(_, ty)| ty);
        let held = || self.held(var_id, depth);
        match standing.or(named).cloned().or_else(held) {
            Some(ty) => at_tail(ty),
            None => (self.vars?)(head, tail),
        }
    }

    fn call(&self, call: &Call, declared: Type, input: Option<&Type>, depth: usize) -> Type {
        let cmd = self.working_set.get_decl(call.decl_id);
        if let Some(out) = self.branches(cmd.name(), call, input, depth) {
            return out;
        }
        let sig = self.working_set.get_decl_signature_shared(call.decl_id);
        if let CommandType::Builtin | CommandType::Keyword = cmd.command_type() {
            match switched_columns(&sig, call) {
                None => return declared,
                Some(columns) if !columns.is_empty() => {
                    return match declared {
                        Type::Record(_) => Type::Record(columns.into()),
                        _ => Type::Table(columns.into()),
                    };
                }
                Some(_) => {}
            }
            let declared = declared_output(&sig, input).unwrap_or(declared);
            return input
                .and_then(|inp| {
                    let of = |arg: &Expression| self.within(arg, None, None, depth);
                    follows(sig.follows, call, inp, &declared, of)
                })
                .unwrap_or(declared);
        }
        match cmd.block_id() {
            Some(id) if is_unknown(&declared) && depth > 0 => self
                .body(self.working_set.get_block(id), input, depth - 1)
                .unwrap_or(declared),
            _ => declared,
        }
    }

    fn branches(
        &self,
        name: &str,
        call: &Call,
        input: Option<&Type>,
        depth: usize,
    ) -> Option<Type> {
        // A closure is a value to `if` and `match`, and is run by the others.
        let (skip, take, runs) = match name {
            "if" | "match" => (1, usize::MAX, false),
            "try" => (0, 2, true),
            "do" => (0, 1, true),
            _ => return None,
        };
        let mut outputs = Vec::new();
        for arg in call.positional_iter().skip(skip).take(take) {
            self.branch(arg, runs, input, depth, &mut outputs);
        }
        // A branch whose type is not known agrees with any: what the branches that are known
        // give is what completion offers for.
        let mut known = outputs
            .into_iter()
            .filter(|t| !is_unknown(t) && *t != Type::Nothing);
        let first = known.next()?;
        known.all(|t| t == first).then_some(first)
    }

    fn branch(
        &self,
        expr: &Expression,
        runs: bool,
        input: Option<&Type>,
        depth: usize,
        out: &mut Vec<Type>,
    ) {
        match &expr.expr {
            Expr::Block(id) => {
                out.extend(self.body(self.working_set.get_block(*id), input, depth));
            }
            Expr::Closure(id) if runs => {
                out.extend(self.body(self.working_set.get_block(*id), input, depth));
            }
            Expr::Keyword(kw) => self.branch(&kw.expr, runs, input, depth, out),
            Expr::MatchBlock(arms) => {
                arms.iter()
                    .for_each(|a| self.branch(&a.body, runs, input, depth, out));
            }
            // What a closure held elsewhere gives is not known.
            _ if runs => {}
            _ => out.push(self.within(expr, input, None, depth)),
        }
    }

    fn body(&self, block: &'a Block, input: Option<&Type>, depth: usize) -> Option<Type> {
        let (last, before) = block.pipelines.split_last()?;
        let input = input.filter(|_| before.is_empty()).cloned();
        self.after(before).through(&last.elements, input, depth)
    }
}

fn bind_pattern(pattern: &MatchPattern, ty: &Type, bound: &mut Vec<(VarId, Type)>) {
    crate::parse_patterns::visit_binding_types(pattern, ty, &mut |id, t, _| bound.push((id, t)));
}

/// The columns `sig` says the output of `call` has: those always there, and those its switches add.
/// `None` where a switch is given a value (`--long=$long`) that a line being typed doesn't tell.
fn switched_columns(sig: &Signature, call: &Call) -> Option<Vec<(String, Type)>> {
    let switched = |flag: &str| {
        let given = call.named_iter().rev().find(|(name, ..)| name.item == flag);
        match given.map(|(.., value)| value.as_ref().map(|value| &value.expr)) {
            None => Some(false),
            Some(None) => Some(true),
            Some(Some(Expr::Bool(on))) => Some(*on),
            Some(Some(_)) => None,
        }
    };
    let mut columns = Vec::new();
    for column in &sig.columns {
        if column.flag.as_deref().map_or(Some(true), switched)? {
            columns.push((column.name.clone(), column.ty.clone()));
        }
    }
    Some(columns)
}

/// What `input_output_types` gives for `input`: the output of the narrowest type it goes for, so that
/// an `any` beside it doesn't decide, or either one where that type has several.
fn declared_output(sig: &Signature, input: Option<&Type>) -> Option<Type> {
    let takes = |ty: &Type| input.map_or(*ty == Type::Nothing, |input| input.is_subtype_of(ty));
    let variants = || sig.input_output_types.iter().filter(|(ty, _)| takes(ty));
    let narrower = |a: &Type, b: &Type| a.is_subtype_of(b) && !b.is_subtype_of(a);
    variants()
        .filter(|(ty, _)| !variants().any(|(other, _)| narrower(other, ty)))
        .map(|(_, output)| output.clone())
        .reduce(Type::union)
}

/// What `rule` makes of `input` for `call`. `declared` is what `input_output_types` gives for it.
/// `of` gives the type of an argument. `None` where the input or the arguments don't tell.
fn follows(
    rule: Follows,
    call: &Call,
    input: &Type,
    declared: &Type,
    of: impl Fn(&Expression) -> Type,
) -> Option<Type> {
    let args: Vec<&Expression> = call
        .arguments
        .iter()
        .filter_map(|arg| match arg {
            Argument::Named(_) => None,
            Argument::Positional(arg) | Argument::Unknown(arg) => Some(Some(arg)),
            Argument::Spread(_) => Some(None),
        })
        .collect::<Option<_>>()?;
    fn members(arg: &Expression) -> Option<&[PathMember]> {
        match &arg.expr {
            Expr::CellPath(p) => Some(p.members.as_slice()),
            _ => None,
        }
    }
    let given = |flag: &str| call.named_iter().any(|(name, ..)| name.item == flag);
    // The columns the arguments name. One that ignores case may be of a column written otherwise.
    let columns = || {
        if given("ignore-case") {
            return None;
        }
        args.iter()
            .map(|arg| match members(arg)? {
                [
                    PathMember::String {
                        val,
                        casing: Casing::Sensitive,
                        ..
                    },
                ] => Some(val.clone()),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()
    };
    match rule {
        Follows::Declared => None,
        Follows::Input => {
            (*input != Type::Nothing && input.is_subtype_of(declared)).then(|| input.clone())
        }
        Follows::Row if args.is_empty() => Some(row_of(input)),
        // Parts of the items, which are text.
        Follows::Items if given("only-matching") => None,
        Follows::Row | Follows::Items => {
            matches!(input, Type::List(_) | Type::Table(_)).then(|| input.clone())
        }
        Follows::Set if is_unknown(input) => None,
        Follows::Set => {
            let [path, value] = args[..] else {
                return None;
            };
            // A value is the type it is written as; what a closure gives is not known.
            let value = match value.expr {
                Expr::Closure(_) | Expr::Block(_) => Type::Any,
                _ => value.ty.clone(),
            };
            input.with_cell_path(members(path)?, value)
        }
        // Null is replaced.
        Follows::Fill if *input == Type::Nothing => None,
        Follows::Fill => args.iter().skip(1).try_fold(input.clone(), |ty, path| {
            let path = members(path)?;
            match ty.follow_cell_path(path).is_some() {
                true => Some(ty),
                // Rows that have the column already keep what is in it.
                false => ty.with_cell_path(path, Type::Any),
            }
        }),
        Follows::Enumerate => Some(Type::Table(
            [("index", Type::Int), ("item", row_of(input))].into(),
        )),
        Follows::Merge | Follows::MergeDeep | Follows::Join if is_unknown(input) => None,
        Follows::Join if given("anti") => Some(input.clone()),
        Follows::Merge | Follows::MergeDeep | Follows::Join => {
            let (first, keys) = args.split_first()?;
            let given = Some(of(first)).filter(|given| !is_unknown(given))?;
            match rule {
                Follows::Join => joined(input, &given, keys, call),
                _ => merged(input, &given, rule == Follows::MergeDeep),
            }
        }
        Follows::Select | Follows::Reject => {
            with_columns(input, &columns()?, rule == Follows::Select)
        }
        Follows::Rename => renamed(input, call),
        Follows::Get => {
            let [path] = args[..] else { return None };
            Some(input.follow_cell_path(members(path)?)?.into_owned())
        }
    }
}

fn reshaped(ty: &Type, columns: Vec<(String, Type)>) -> Option<Type> {
    match ty {
        Type::Table(_) => Some(Type::Table(columns.into())),
        Type::Record(_) => Some(Type::Record(columns.into())),
        _ => None,
    }
}

/// The columns of `ty` and of `given`, whose type a column in both has, but for a record that is
/// merged in its turn where the merge is `deep`. What that makes of a list is not followed.
fn merged(ty: &Type, given: &Type, deep: bool) -> Option<Type> {
    let mut columns = ty.own_columns();
    for (name, new) in given.own_columns() {
        match columns.iter_mut().find(|(known, _)| *known == name) {
            None => columns.push((name, new)),
            Some((_, old)) => {
                *old = match (&*old, &new) {
                    (Type::Record(_), Type::Record(_)) if deep => merged(old, &new, deep)?,
                    (_, Type::List(_) | Type::Table(_)) if deep => Type::Any,
                    _ => new,
                }
            }
        }
    }
    reshaped(ty, columns)
}

/// The columns of `ty` and of `given`, named as `join` names them: a key they share is there once.
fn joined(ty: &Type, given: &Type, keys: &[&Expression], call: &Call) -> Option<Type> {
    let shared = match keys {
        [key] => Some(literal_string(key)?),
        [left, right] => {
            let (left, right) = (literal_string(left)?, literal_string(right)?);
            (left == right).then_some(left)
        }
        _ => return None,
    };
    let affix = |flag| match flag_value(call, flag) {
        Some(affix) => literal_string(affix),
        None => Some(String::new()),
    };
    let (prefix, suffix) = (affix("prefix")?, affix("suffix")?);
    let mut columns = ty.own_columns();
    for (name, new) in given.own_columns() {
        let taken = |name: &String| columns.iter().any(|(known, _)| known == name);
        if shared.as_ref() == Some(&name) && taken(&name) {
            continue;
        }
        let mut name = format!("{prefix}{name}{suffix}");
        while taken(&name) {
            name.push('_');
        }
        columns.push((name, new));
    }
    reshaped(ty, columns)
}

/// What was given to `flag`, the last time it was.
fn flag_value<'c>(call: &'c Call, flag: &str) -> Option<&'c Expression> {
    call.named_iter()
        .rev()
        .find(|(name, ..)| name.item == flag)
        .and_then(|(_, _, value)| value.as_ref())
}

fn with_columns(ty: &Type, names: &[String], keep: bool) -> Option<Type> {
    let cols = ty.own_columns();
    let chosen = if keep {
        names
            .iter()
            .map(|n| {
                let col_ty = cols
                    .iter()
                    .find(|(c, _)| c == n)
                    .map_or(Type::Any, |(_, t)| t.clone());
                (n.clone(), col_ty)
            })
            .collect()
    } else {
        cols.into_iter()
            .filter(|(n, _)| !names.contains(n))
            .collect()
    };
    reshaped(ty, chosen)
}

fn literal_string(arg: &Expression) -> Option<String> {
    match &arg.expr {
        Expr::String(s) | Expr::RawString(s) => Some(s.clone()),
        _ => None,
    }
}

fn renamed(ty: &Type, call: &Call) -> Option<Type> {
    if call.get_named_arg("block").is_some() {
        return None;
    }
    let all = ty.own_columns().into_iter();
    let cols = match flag_value(call, "column") {
        Some(pairs) => {
            let record = match &pairs.expr {
                Expr::FullCellPath(p) if p.tail.is_empty() => &p.head,
                _ => pairs,
            };
            let Expr::Record(items) = &record.expr else {
                return None;
            };
            let map: Vec<(String, String)> = items
                .iter()
                .map(|it| match it {
                    RecordItem::Pair(k, v) => Some((literal_string(k)?, literal_string(v)?)),
                    RecordItem::Spread(..) => None,
                })
                .collect::<Option<_>>()?;
            all.map(|(n, t)| {
                let new_name = map
                    .iter()
                    .find(|(old, _)| *old == n)
                    .map(|(_, new)| new.clone());
                (new_name.unwrap_or(n), t)
            })
            .collect()
        }
        None => {
            let names: Vec<String> = call
                .positional_iter()
                .map(literal_string)
                .collect::<Option<_>>()?;
            all.enumerate()
                .map(|(i, (n, t))| (names.get(i).cloned().unwrap_or(n), t))
                .collect()
        }
    };
    reshaped(ty, cols)
}

fn element_spans(element: &PipelineElement) -> impl Iterator<Item = Span> + '_ {
    let targets = match &element.redirection {
        None => [None, None],
        Some(PipelineRedirection::Single { target, .. }) => [Some(target), None],
        Some(PipelineRedirection::Separate { out, err }) => [Some(out), Some(err)],
    };
    let redirected = targets.into_iter().flatten().flat_map(|t| {
        [Some(t.span()), t.expr().map(|e| e.span)]
            .into_iter()
            .flatten()
    });
    std::iter::once(element.expr.span).chain(redirected)
}

/// Why reading the values of `block` would run something: a command or a program, an assignment,
/// or a redirection. Completion reads what a line already holds (its literals, its variables and
/// their cell paths, the closures it writes) and never runs it. `let` and `const` bind what they
/// are given, which is read in turn.
pub fn runs_something(working_set: &StateWorkingSet, block: &Block) -> Option<String> {
    if redirects(block) {
        return Some("it has a redirection".into());
    }
    find_issue(working_set, block, |expr| match &expr.expr {
        Expr::Call(call) if is_binding(working_set, call) => None,
        Expr::Call(call) => Some(format!(
            "it runs `{}`",
            working_set.get_decl(call.decl_id).name()
        )),
        Expr::ExternalCall(..) => Some("it runs a program".into()),
        Expr::BinaryOp(_, op, _) if matches!(op.expr, Expr::Operator(Operator::Assignment(_))) => {
            Some("it assigns".into())
        }
        Expr::Subexpression(id) | Expr::RowCondition(id) | Expr::Block(id)
            if redirects(working_set.get_block(*id)) =>
        {
            Some("it has a redirection".into())
        }
        _ => None,
    })
}

fn redirects(block: &Block) -> bool {
    block
        .pipelines
        .iter()
        .flat_map(|p| &p.elements)
        .any(|e| e.redirection.is_some())
}

fn find_issue<T: Traverse>(
    ws: &StateWorkingSet,
    node: &T,
    f: impl Fn(&Expression) -> Option<String>,
) -> Option<String> {
    node.find_map(ws, &|e| {
        f(e).map_or(ControlFlow::Continue(()), |r| ControlFlow::Break(Some(r)))
    })
}
