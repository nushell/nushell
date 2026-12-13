//! Static typing of pipeline data flow and speculative execution purity (`purity_ok`).
//!
//! Output types derive from [`Signature`] annotations (`flag_outputs`, `follows`, `handed`,
//! `input_output_types`), custom command bodies up to [`BODIES`] deep, and branch agreement across
//! `if`, `match`, `try`, and `do`.

use crate::cursor::Frame;
use nu_protocol::{
    CompareTypes, Follows, Handed, IN_VARIABLE_ID, Span, Type, Value, VarId,
    ast::{
        Block, Call, Expr, Expression, MatchPattern, Operator, PathMember, PipelineElement,
        PipelineRedirection, RecordItem, Traverse,
    },
    engine::{Command, CommandType, StateWorkingSet},
    record,
};
use std::ops::ControlFlow;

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

/// Build the `place.input` metadata record (`{type, columns?}`) passed to custom completers.
pub fn input_record(piped: Option<&Type>, span: Span) -> Value {
    let ty = piped.unwrap_or(&Type::Nothing);
    let mut input = record! { "type" => Value::string(ty.to_string(), span) };
    let cols = ty.own_columns();
    if !cols.is_empty() {
        let rows = cols.iter().map(|(n, t)| {
            Value::record(
                record! { "name" => Value::string(n, span), "type" => Value::string(t.to_string(), span) },
                span,
            )
        });
        input.insert("columns", Value::list(rows.collect(), span));
    }
    Value::record(input, span)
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

fn is_per_row(ws: &StateWorkingSet, call: &Call) -> bool {
    matches!(
        ws.get_decl_signature_shared(call.decl_id).handed,
        Handed::Row | Handed::Fold
    )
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
}

impl<'a> Flow<'a> {
    pub fn new(working_set: &'a StateWorkingSet<'a>) -> Self {
        Self {
            working_set,
            vars: None,
            scope: Vec::new(),
        }
    }

    pub fn with_vars(self, vars: VarTyper<'a>) -> Self {
        Self {
            vars: Some(vars),
            ..self
        }
    }

    pub fn within_nests(&self, nests: &[Nest]) -> Self {
        Self {
            scope: nests.iter().flat_map(|n| n.rows.clone()).collect(),
            ..self.clone()
        }
    }

    pub fn nests<'e>(&self, frames: &[Frame<'e>]) -> Vec<Nest<'e>> {
        frames.iter().fold(Vec::new(), |mut nests, frame| {
            let nest = self.nest(frame.element, frame.block, &nests);
            nests.push(nest);
            nests
        })
    }

    pub fn nest<'e>(&self, element: &'e Expression, block: &Block, outer: &[Nest]) -> Nest<'e> {
        let flow = self.within_nests(outer);
        let (input, prior) = block
            .pipelines
            .iter()
            .find_map(|p| {
                let at = p
                    .elements
                    .iter()
                    .position(|c| std::ptr::eq(&c.expr, element))?;
                let before = &p.elements[..at];
                let prior = Span::merge_many(before.iter().flat_map(element_spans));
                Some((
                    flow.flowing_into(&p.elements, at),
                    (!before.is_empty()).then_some(prior),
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

    pub fn flowing_into(&self, elements: &[PipelineElement], index: usize) -> Option<Type> {
        self.through(elements.get(..index)?, None, BODIES)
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
                .variable(&p.head, &p.tail, collected, input)
                .unwrap_or_else(declared),
            Expr::Var(_) if is_unknown(&element.ty) => self
                .variable(element, &[], collected, input)
                .unwrap_or_else(declared),
            _ => declared(),
        }
    }

    fn variable(
        &self,
        head: &Expression,
        tail: &[PathMember],
        collected: Option<(VarId, &Type)>,
        input: Option<&Type>,
    ) -> Option<Type> {
        let Expr::Var(var_id) = head.expr else {
            return None;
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
        match standing.or(named) {
            Some(ty) => ty.follow_cell_path(tail).map(|t| t.into_owned()),
            None => (self.vars?)(head, tail),
        }
    }

    fn call(&self, call: &Call, declared: Type, input: Option<&Type>, depth: usize) -> Type {
        let cmd = self.working_set.get_decl(call.decl_id);
        if let Some(out) = self.branches(cmd.name(), call, input, depth) {
            return out;
        }
        let sig = self.working_set.get_decl_signature_shared(call.decl_id);
        if let Some((_, out)) = sig
            .flag_outputs
            .iter()
            .find(|(flag, _)| call.get_named_arg(flag).is_some())
        {
            return out.clone();
        }
        if let CommandType::Builtin | CommandType::Keyword = cmd.command_type() {
            return input
                .and_then(|inp| follows(sig.follows, call, inp))
                .unwrap_or_else(|| {
                    sig.input_output_types
                        .iter()
                        .find(|(acc, _)| {
                            input.map_or(*acc == Type::Nothing, |i| i.is_subtype_of(acc))
                        })
                        .map_or(declared, |(_, out)| out.clone())
                });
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
        let (skip, take) = match name {
            "if" | "match" => (1, usize::MAX),
            "try" => (0, 2),
            "do" => (0, 1),
            _ => return None,
        };
        let mut outputs = Vec::new();
        for arg in call.positional_iter().skip(skip).take(take) {
            self.branch(arg, input, depth, &mut outputs);
        }
        // A branch whose type is not known agrees with any: what the branches that are known
        // give is what completion offers for.
        let mut known = outputs
            .into_iter()
            .filter(|t| !is_unknown(t) && *t != Type::Nothing);
        let first = known.next()?;
        known.all(|t| t == first).then_some(first)
    }

    fn branch(&self, expr: &Expression, input: Option<&Type>, depth: usize, out: &mut Vec<Type>) {
        match &expr.expr {
            Expr::Block(id) | Expr::Closure(id) => {
                out.extend(self.body(self.working_set.get_block(*id), input, depth));
            }
            Expr::Keyword(kw) => self.branch(&kw.expr, input, depth, out),
            Expr::MatchBlock(arms) => {
                arms.iter()
                    .for_each(|a| self.branch(&a.body, input, depth, out));
            }
            _ => out.push(self.within(expr, input, None, depth)),
        }
    }

    fn body(&self, block: &Block, input: Option<&Type>, depth: usize) -> Option<Type> {
        let last = block.pipelines.last()?;
        let input = input.filter(|_| block.pipelines.len() == 1).cloned();
        self.through(&last.elements, input, depth)
    }
}

fn bind_pattern(pattern: &MatchPattern, ty: &Type, bound: &mut Vec<(VarId, Type)>) {
    crate::parse_patterns::visit_binding_types(pattern, ty, &mut |id, t, _| bound.push((id, t)));
}

fn follows(rule: Follows, call: &Call, input: &Type) -> Option<Type> {
    fn members(arg: &Expression) -> Option<&[PathMember]> {
        match &arg.expr {
            Expr::CellPath(p) => Some(p.members.as_slice()),
            _ => None,
        }
    }
    let column = |arg: &Expression| match members(arg)?.first()? {
        PathMember::String { val, .. } => Some(val.clone()),
        PathMember::Int { .. } => None,
    };
    match rule {
        Follows::Row if call.positional_iter().next().is_none() => Some(row_of(input)),
        Follows::Row | Follows::Input | Follows::Update => Some(input.clone()),
        Follows::Insert | Follows::Upsert if !is_unknown(input) => {
            let mut positionals = call.positional_iter();
            let path = members(positionals.next()?)?;
            // A value is the type it is written as; what a closure gives is not known.
            let value = positionals
                .next()
                .filter(|v| !matches!(v.expr, Expr::Closure(_) | Expr::Block(_)))
                .map_or(Type::Any, |v| v.ty.clone());
            match input.follow_cell_path(path) {
                Some(_) => Some(input.clone()),
                None => input.with_cell_path(path, value),
            }
        }
        Follows::Enumerate => Some(Type::Table(
            [("index", Type::Int), ("item", row_of(input))].into(),
        )),
        Follows::Select | Follows::Reject => {
            let names: Vec<String> = call.positional_iter().map(column).collect::<Option<_>>()?;
            with_columns(input, &names, matches!(rule, Follows::Select))
        }
        Follows::Rename => renamed(input, call),
        Follows::Get => input
            .follow_cell_path(members(call.positional_iter().next()?)?)
            .map(|t| t.into_owned()),
        _ => None,
    }
}

fn reshaped(ty: &Type, columns: Vec<(String, Type)>) -> Option<Type> {
    match ty {
        Type::Table(_) => Some(Type::Table(columns.into())),
        Type::Record(_) => Some(Type::Record(columns.into())),
        _ => None,
    }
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
    let column_flag = call
        .named_iter()
        .rev()
        .find(|(name, _, _)| name.item == "column")
        .and_then(|(_, _, value)| value.as_ref());
    let cols = match column_flag {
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

/// Whether `command` (or an aliased target command) carries a boolean `@marker` attribute.
pub fn has_marker(command: &dyn Command, marker: &str) -> bool {
    command
        .attributes()
        .iter()
        .any(|(name, val)| name == marker && val.as_bool().unwrap_or(false))
        || command
            .as_alias()
            .and_then(|alias| alias.command.as_deref())
            .is_some_and(|wrapped| has_marker(wrapped, marker))
}
