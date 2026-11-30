//! Static typing of what flows down a pipeline, read off the parse and the commands' signatures.
//!
//! Every rule is a [`Signature`] annotation, never a command name:
//!
//! * [`Signature::flag_outputs`] overrides the output when its flag is given (`ls --long`);
//! * [`Signature::follows`] refines a builtin's output from the type piped in (`where` keeps it,
//!   `select`/`reject`/`get`/`rename` narrow it to literal arguments, `insert`/`upsert` add a
//!   column, `enumerate` wraps rows, `first` takes one);
//! * [`Signature::handed`] says what a closure or condition argument is given (a row of the input
//!   for `each`, `where`, `reduce`, ...);
//! * else `input_output_types` pairs an output with what flows in.
//!
//! A custom command that declares nothing outputs what its body ends in, read [`BODIES`] commands
//! deep; `if`, `match`, `try` and `do` output what all their branches agree on. A variable whose
//! type the parser does not know is asked of [`Flow::with_vars`], which can read its value now.
//! What stays unknown is [`Type::Any`].
//!
//! [`effect_ok`] says whether a pipeline may be run speculatively, from [`Signature::effect`].

use crate::cursor::Frame;
use nu_protocol::{
    CompareTypes, Effect, Follows, Handed, IN_VARIABLE_ID, Signature, Span, Type, Value, VarId,
    ast::{
        Block, Call, Expr, Expression, MatchPattern, Operator, PathMember, PipelineElement,
        PipelineRedirection, RecordItem, Traverse,
    },
    engine::{Command, CommandType, StateWorkingSet},
    record,
};
use std::ops::ControlFlow;

/// How many custom commands (or aliases) deep a body is read.
pub const BODIES: usize = 3;

/// Types a variable expression followed by cell path members, where the parser could not:
/// usually by reading the variable's value now, as [`sampled_type`] reads it.
pub type VarTyper<'a> = &'a dyn Fn(&Expression, &[PathMember]) -> Option<Type>;

/// A pipeline element the cursor is nested in.
#[derive(Debug, Clone)]
pub struct Nest<'a> {
    pub element: &'a Expression,
    /// What flows into it from the elements before it, if any do.
    pub input: Option<Type>,
    /// The span of the elements before it in its pipeline, if there are any: the pipeline that
    /// makes what flows into it.
    pub prior: Option<Span>,
    /// The rows its closures and conditions name, by the variable of their first parameter.
    pub rows: Vec<(VarId, Type)>,
    /// The span of the pipeline whose rows `rows` are: the elements before it, or, for the loop
    /// variable of `for`, what it loops over.
    pub source: Option<Span>,
    /// What `$in` stands for at the start of the block this element is in: the pipeline that
    /// makes what flows into the call that runs the block, if one does.
    pub feed: Option<Span>,
}

/// A pipeline whose data is wanted, and the pipeline that `$in` at its start stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub span: Span,
    pub feed: Option<Span>,
}

/// One row of `ty`: the element of a list, or a table's record.
pub fn row_of(ty: &Type) -> Type {
    match ty {
        Type::List(row) => (**row).clone(),
        Type::Table(columns) => Type::Record(columns.clone()),
        Type::Range => Type::Int,
        _ => Type::Any,
    }
}

/// The type a value stands for in a pipeline: a list is typed by its first row, so a long one is
/// not read through.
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

/// `place.input` of a completer: the type piped into the command under the cursor, and the
/// columns it has, if it has any. A command with nothing piped into it is given `nothing`.
pub fn input_record(piped: Option<&Type>, span: Span) -> Value {
    let ty = piped.unwrap_or(&Type::Nothing);
    let mut input = record! { "type" => Value::string(ty.to_string(), span) };
    let columns = ty.own_columns();
    if !columns.is_empty() {
        let rows = columns.iter().map(|(name, ty)| {
            Value::record(
                record! {
                    "name" => Value::string(name, span),
                    "type" => Value::string(ty.to_string(), span),
                },
                span,
            )
        });
        input.insert("columns", Value::list(rows.collect(), span));
    }
    Value::record(input, span)
}

/// Whether `ty` says nothing worth completing from.
pub fn is_unknown(ty: &Type) -> bool {
    match ty {
        Type::Any => true,
        Type::Table(columns) | Type::Record(columns) => columns.is_empty(),
        Type::List(inner) => is_unknown(inner),
        _ => false,
    }
}

/// Whether `call` is a builtin (or keyword) named one of `names`: a custom command of the same
/// name is not.
fn is_builtin_of(working_set: &StateWorkingSet, call: &Call, names: &[&str]) -> bool {
    let command = working_set.get_decl(call.decl_id);
    matches!(
        command.command_type(),
        CommandType::Builtin | CommandType::Keyword
    ) && names.contains(&command.name())
}

/// Whether `call` is the builtin `let` or `const`, which only bind a variable to a value.
pub fn is_binding(working_set: &StateWorkingSet, call: &Call) -> bool {
    is_builtin_of(working_set, call, &["let", "const"])
}

/// Whether `call` hands each row of its piped input to its closure or condition argument.
fn is_per_row(working_set: &StateWorkingSet, call: &Call) -> bool {
    matches!(
        working_set.get_decl_signature_shared(call.decl_id).handed,
        Handed::Row | Handed::Fold
    )
}

/// What flows into the first element of the block that `element` runs, when `outer` flows into
/// `element`: a row of it where the call runs the block per row.
fn into_block(working_set: &StateWorkingSet, element: &Expression, outer: Type) -> Option<Type> {
    match &element.expr {
        Expr::Call(call) if is_per_row(working_set, call) => Some(row_of(&outer)),
        Expr::Call(_) | Expr::Collect(..) => Some(outer),
        _ => None,
    }
}

/// What flows into the element `nests[at]` stands for: from the elements before it, else, for
/// the first of a block, what flows into the call the block belongs to.
fn flowing(working_set: &StateWorkingSet, nests: &[Nest], at: usize) -> Option<Type> {
    let nest = nests.get(at)?;
    if let Some(input) = &nest.input {
        return Some(input.clone());
    }
    let outer = at.checked_sub(1)?;
    into_block(
        working_set,
        nests[outer].element,
        flowing(working_set, nests, outer)?,
    )
}

/// What flows into the first element of the block the cursor is in, when no element of it is
/// there yet: `nests` ends with the call that runs the block.
pub fn block_input(working_set: &StateWorkingSet, nests: &[Nest]) -> Option<Type> {
    let last = nests.len().checked_sub(1)?;
    into_block(
        working_set,
        nests[last].element,
        flowing(working_set, nests, last)?,
    )
}

/// Where in `nests` the element is that collects `$in` into `var_id`, if one does.
fn collecting(nests: &[Nest], var_id: VarId) -> Option<usize> {
    nests
        .iter()
        .rposition(|nest| matches!(nest.element.expr, Expr::Collect(id, _) if id == var_id))
}

/// What `var_id` stands for where the cursor is nested in `nests`, if it stands for what is
/// piped: `$in`, or the parameter of a closure or condition that runs per row.
pub fn rows_named(working_set: &StateWorkingSet, nests: &[Nest], var_id: VarId) -> Option<Type> {
    if var_id == IN_VARIABLE_ID {
        return flowing(working_set, nests, nests.len().checked_sub(1)?);
    }
    // `$in` of an element that uses it is a variable of its own, which the element collects.
    if let Some(at) = collecting(nests, var_id) {
        return flowing(working_set, nests, at);
    }
    // The cursor may be past the condition that declares it (`where size ⌶`).
    (nests.iter().rev().flat_map(|nest| &nest.rows))
        .find(|(id, _)| *id == var_id)
        .map(|(_, ty)| ty.clone())
}

/// The pipeline whose rows `var_id` stands for where the cursor is nested in `nests`, as
/// [`rows_named`] reads their type: the data to read the values of its columns from.
pub fn rows_source(nests: &[Nest], var_id: VarId) -> Option<Source> {
    if let Some(nest) =
        (nests.iter().rev()).find(|nest| nest.rows.iter().any(|(id, _)| *id == var_id))
    {
        return Some(Source {
            span: nest.source?,
            feed: nest.feed,
        });
    }
    let at = match var_id {
        IN_VARIABLE_ID => nests.len().checked_sub(1)?,
        _ => collecting(nests, var_id)?,
    };
    flowing_from(nests, at)
}

/// The pipeline that makes what flows into `nests[at]`, as [`flowing`] finds its type.
fn flowing_from(nests: &[Nest], at: usize) -> Option<Source> {
    let nest = nests.get(at)?;
    if nest.input.is_some() {
        return Some(Source {
            span: nest.prior?,
            feed: nest.feed,
        });
    }
    let outer = at.checked_sub(1)?;
    match &nests[outer].element.expr {
        Expr::Call(_) | Expr::Collect(..) => flowing_from(nests, outer),
        _ => None,
    }
}

/// What flows through a pipeline, read off the parse and the engine's state.
#[derive(Clone)]
pub struct Flow<'a> {
    working_set: &'a StateWorkingSet<'a>,
    vars: Option<VarTyper<'a>>,
    /// The rows the variables in scope stand for, from the closures and conditions around.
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

    /// This flow, typing the variables the parser could not with `vars`.
    pub fn with_vars(self, vars: VarTyper<'a>) -> Self {
        Self {
            vars: Some(vars),
            ..self
        }
    }

    /// This flow, inside the closures and conditions of `nests`.
    pub fn within_nests(&self, nests: &[Nest]) -> Self {
        Self {
            scope: nests.iter().flat_map(|nest| nest.rows.clone()).collect(),
            ..self.clone()
        }
    }

    /// The nests of `frames`, the pipeline elements the cursor is in, outermost first.
    pub fn nests<'e>(&self, frames: &[Frame<'e>]) -> Vec<Nest<'e>> {
        frames.iter().fold(Vec::new(), |mut nests, frame| {
            let nest = self.nest(frame.element, frame.block, &nests);
            nests.push(nest);
            nests
        })
    }

    /// The nest of `element`, an element of `block`, inside the `outer` nests.
    pub fn nest<'e>(&self, element: &'e Expression, block: &Block, outer: &[Nest]) -> Nest<'e> {
        let flow = self.within_nests(outer);
        let (input, prior) = block
            .pipelines
            .iter()
            .find_map(|pipeline| {
                let at = (pipeline.elements.iter())
                    .position(|candidate| std::ptr::eq(&candidate.expr, element))?;
                let before = &pipeline.elements[..at];
                let prior = Span::merge_many(before.iter().flat_map(element_spans));
                Some((
                    flow.flowing_into(&pipeline.elements, at),
                    (!before.is_empty()).then_some(prior),
                ))
            })
            .unwrap_or_default();
        // What `$in` is at the start of the block the element is in.
        let feed = outer.len().checked_sub(1).and_then(|last| {
            into_block(self.working_set, outer[last].element, Type::Any)?;
            flowing_from(outer, last).map(|source| source.span)
        });
        // A closure or condition of a per-row command is handed a row of what flows in, which
        // for the first element of a block is what flows into the block.
        let row = (input.clone())
            .or_else(|| block_input(self.working_set, outer))
            .map(|flowing| row_of(&flowing));
        let (rows, source) = match (&element.expr, row) {
            (Expr::Call(call), Some(row)) if is_per_row(self.working_set, call) => {
                (self.parameters(call, &row), prior.or(feed))
            }
            (Expr::Call(call), _) if is_builtin_of(self.working_set, call, &["for"]) => flow
                .loop_variable(call)
                .map_or((Vec::new(), None), |(rows, looped)| (rows, Some(looped))),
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

    /// The first parameters of the closures and conditions `call` runs per row, each given `row`.
    fn parameters(&self, call: &Call, row: &Type) -> Vec<(VarId, Type)> {
        call.positional_iter()
            .filter_map(|argument| {
                let (Expr::RowCondition(id) | Expr::Closure(id) | Expr::Block(id)) = argument.expr
                else {
                    return None;
                };
                let block = self.working_set.get_block(id);
                let signature = &block.signature;
                let first = (signature.required_positional.first())
                    .or(signature.optional_positional.first())?
                    .var_id?;
                let mut bound = vec![(first, row.clone())];
                // `{|{$name}| ..}` hands the row to its pattern, which binds the variables.
                if let Some((_, pattern)) =
                    (block.parameter_patterns.iter()).find(|(parameter, _)| *parameter == first)
                {
                    bind_pattern(pattern, row, &mut bound);
                }
                Some(bound)
            })
            .flatten()
            .collect()
    }

    /// `for x in rows { .. }` binds `x` to each of the rows it loops over, read from `rows`.
    fn loop_variable(&self, call: &Call) -> Option<(Vec<(VarId, Type)>, Span)> {
        let looped = call
            .positional_iter()
            .find_map(|argument| match &argument.expr {
                Expr::Keyword(keyword) => Some(&keyword.expr),
                _ => None,
            })?;
        let variable = call
            .positional_iter()
            .find(|argument| matches!(argument.expr, Expr::VarDecl(_) | Expr::Pattern(_)))?;
        let row = row_of(&self.within(looped, None, None, BODIES));
        let mut bound = Vec::new();
        match &variable.expr {
            Expr::VarDecl(id) => bound.push((*id, row)),
            // `for {$name} in rows { .. }` binds the variables of the pattern to each row's parts.
            Expr::Pattern(pattern) => bind_pattern(pattern, &row, &mut bound),
            _ => {}
        }
        Some((bound, looped.span))
    }

    /// What `element` outputs when `input` is piped into it.
    pub fn output(&self, element: &Expression, input: Option<&Type>) -> Type {
        self.within(element, input, None, BODIES)
    }

    /// What the elements of `elements` before the one at `index` leave flowing; nothing before
    /// the first.
    pub fn flowing_into(&self, elements: &[PipelineElement], index: usize) -> Option<Type> {
        self.through(elements.get(..index)?, None, BODIES)
    }

    /// What `elements` leave flowing, given what `input` flows into the first.
    fn through(
        &self,
        elements: &[PipelineElement],
        input: Option<Type>,
        depth: usize,
    ) -> Option<Type> {
        elements.iter().fold(input, |flowing, element| {
            Some(self.within(&element.expr, flowing.as_ref(), None, depth))
        })
    }

    /// What `element` outputs when `input` is piped into it, reading `depth` more custom
    /// commands' bodies. `collected` is what `$in` stands for in `element`, by the variable the
    /// parser bound it to.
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
            Expr::Collect(var_id, inner) => {
                let collected = input.map(|input| (*var_id, input));
                self.within(inner, input, collected, depth)
            }
            Expr::Subexpression(block_id) => self
                .body(self.working_set.get_block(*block_id), input, depth)
                .unwrap_or_else(declared),
            Expr::FullCellPath(path) if is_unknown(&element.ty) => self
                .variable(&path.head, &path.tail, collected, input)
                .unwrap_or_else(declared),
            Expr::Var(_) if is_unknown(&element.ty) => self
                .variable(element, &[], collected, input)
                .unwrap_or_else(declared),
            _ => declared(),
        }
    }

    /// The type of `head` followed by `tail` where `head` is a variable: what `$in` or a row in
    /// scope stands for, else what [`Self::with_vars`] reads of it.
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
        let standing = match collected {
            Some((id, ty)) if id == var_id => Some(ty),
            _ if var_id == IN_VARIABLE_ID => input,
            _ => None,
        };
        let named = self.scope.iter().find(|(id, _)| *id == var_id);
        match standing.or(named.map(|(_, ty)| ty)) {
            Some(ty) => ty.follow_cell_path(tail).map(|ty| ty.into_owned()),
            None => (self.vars?)(head, tail),
        }
    }

    /// The output of `call`, whose declared output is `declared`.
    fn call(&self, call: &Call, declared: Type, input: Option<&Type>, depth: usize) -> Type {
        let command = self.working_set.get_decl(call.decl_id);
        if let Some(output) = self.branches(command.name(), call, input, depth) {
            return output;
        }
        let signature = self.working_set.get_decl_signature_shared(call.decl_id);
        if let Some((_, output)) =
            (signature.flag_outputs.iter()).find(|(flag, _)| call.get_named_arg(flag).is_some())
        {
            return output.clone();
        }
        if matches!(
            command.command_type(),
            CommandType::Builtin | CommandType::Keyword
        ) {
            return input
                .and_then(|input| follows(signature.follows, call, input))
                .unwrap_or_else(|| declared_output(&signature, input, declared));
        }
        // A custom command that declares nothing is what its body ends in.
        match command.block_id() {
            Some(block_id) if is_unknown(&declared) && depth > 0 => self
                .body(self.working_set.get_block(block_id), input, depth - 1)
                .unwrap_or(declared),
            _ => declared,
        }
    }

    /// The output of a command that runs one of its blocks, when every branch it may take agrees:
    /// `if`'s then and else (and `else if`), `match`'s arms, `try` and its `catch`, `do`'s closure.
    /// A branch that says nothing (an arm of unknown type, a `null`) is not counted.
    fn branches(
        &self,
        name: &str,
        call: &Call,
        input: Option<&Type>,
        depth: usize,
    ) -> Option<Type> {
        // The positionals that are branches: after `if`'s condition and `match`'s value, `try`'s
        // body and `catch` (not `finally`), and `do`'s closure (not the values passed to it).
        let (skip, take) = match name {
            "if" | "match" => (1, usize::MAX),
            "try" => (0, 2),
            "do" => (0, 1),
            _ => return None,
        };
        let mut outputs = Vec::new();
        for argument in call.positional_iter().skip(skip).take(take) {
            self.branch(argument, input, depth, &mut outputs);
        }
        let mut known = outputs
            .into_iter()
            .filter(|ty| !is_unknown(ty) && *ty != Type::Nothing);
        let first = known.next()?;
        known.all(|ty| ty == first).then_some(first)
    }

    /// Push the outputs of the branch `expression`, looking through `else`/`catch` and arms.
    fn branch(
        &self,
        expression: &Expression,
        input: Option<&Type>,
        depth: usize,
        outputs: &mut Vec<Type>,
    ) {
        match &expression.expr {
            Expr::Block(id) | Expr::Closure(id) => {
                outputs.extend(self.body(self.working_set.get_block(*id), input, depth));
            }
            Expr::Keyword(keyword) => self.branch(&keyword.expr, input, depth, outputs),
            Expr::MatchBlock(arms) => {
                for arm in arms {
                    self.branch(&arm.body, input, depth, outputs);
                }
            }
            _ => outputs.push(self.within(expression, input, None, depth)),
        }
    }

    /// The output of the last pipeline of `block`, when `input` is piped into it.
    fn body(&self, block: &Block, input: Option<&Type>, depth: usize) -> Option<Type> {
        let last = block.pipelines.last()?;
        let input = input.filter(|_| block.pipelines.len() == 1).cloned();
        self.through(&last.elements, input, depth)
    }
}

/// Push the variables of a destructuring `pattern`, each with the type of the part of a `ty`
/// value it gets.
fn bind_pattern(pattern: &MatchPattern, ty: &Type, bound: &mut Vec<(VarId, Type)>) {
    crate::parse_patterns::visit_binding_types(pattern, ty, &mut |id, ty, _| bound.push((id, ty)));
}

/// The output `signature` pairs with what flows in, when that is known, else `declared`.
fn declared_output(signature: &Signature, input: Option<&Type>, declared: Type) -> Type {
    (signature.input_output_types.iter())
        .find(|(accepts, _)| {
            input.map_or(*accepts == Type::Nothing, |input| {
                input.is_subtype_of(accepts)
            })
        })
        .map_or(declared, |(_, output)| output.clone())
}

/// The output of a builtin whose [`Follows`] rule refines its piped `input` type.
fn follows(follows: Follows, call: &Call, input: &Type) -> Option<Type> {
    fn members(argument: &Expression) -> Option<&[PathMember]> {
        match &argument.expr {
            Expr::CellPath(path) => Some(path.members.as_slice()),
            _ => None,
        }
    }
    let column = |argument: &Expression| match members(argument)?.first()? {
        PathMember::String { val, .. } => Some(val.clone()),
        PathMember::Int { .. } => None,
    };
    let literal_columns =
        || -> Option<Vec<String>> { call.positional_iter().map(column).collect() };
    match follows {
        Follows::Row if call.positional_iter().next().is_none() => Some(row_of(input)),
        Follows::Row | Follows::Input | Follows::Update => Some(input.clone()),
        Follows::Insert | Follows::Upsert if !is_unknown(input) => {
            let path = members(call.positional_iter().next()?)?;
            // A column it has keeps its type; a new one is of a type nothing is known of.
            match input.follow_cell_path(path) {
                Some(_) => Some(input.clone()),
                None => input.with_cell_path(path, Type::Any),
            }
        }
        Follows::Enumerate => Some(Type::Table(
            [("index", Type::Int), ("item", row_of(input))].into(),
        )),
        Follows::Select => with_columns(input, &literal_columns()?, true),
        Follows::Reject => with_columns(input, &literal_columns()?, false),
        Follows::Rename => renamed(input, call),
        Follows::Get => (input.follow_cell_path(members(call.positional_iter().next()?)?))
            .map(|ty| ty.into_owned()),
        Follows::Insert
        | Follows::Upsert
        | Follows::Declared
        | Follows::Merge
        | Follows::Each
        | Follows::Closure => None,
    }
}

/// `ty`, a table or record, with its columns made `columns`.
fn reshaped(ty: &Type, columns: Vec<(String, Type)>) -> Option<Type> {
    match ty {
        Type::Table(_) => Some(Type::Table(columns.into())),
        Type::Record(_) => Some(Type::Record(columns.into())),
        _ => None,
    }
}

/// `ty` with only the columns `names` (`keep`), or without them.
fn with_columns(ty: &Type, names: &[String], keep: bool) -> Option<Type> {
    let columns = ty.own_columns();
    let chosen = if keep {
        let typed = |name: &String| columns.iter().find(|(column, _)| column == name);
        (names.iter())
            .map(|name| {
                (
                    name.clone(),
                    typed(name).map_or(Type::Any, |(_, ty)| ty.clone()),
                )
            })
            .collect()
    } else {
        (columns.into_iter())
            .filter(|(name, _)| !names.contains(name))
            .collect()
    };
    reshaped(ty, chosen)
}

/// The text of a literal string argument.
fn literal_string(argument: &Expression) -> Option<String> {
    match &argument.expr {
        Expr::String(text) | Expr::RawString(text) => Some(text.clone()),
        _ => None,
    }
}

/// `ty` with the columns `rename` renames: those named in `--column {old: new}`, else the first
/// ones, in order, to the names given. `None` where the new names are not literal, as with
/// `--block`, or `ty` has no columns.
fn renamed(ty: &Type, call: &Call) -> Option<Type> {
    if call.get_named_arg("block").is_some() {
        return None;
    }
    let all = ty.own_columns().into_iter();
    let renamed = match call.get_flag_expr("column") {
        Some(pairs) => {
            // A record literal is a cell path with no members.
            let record = match &pairs.expr {
                Expr::FullCellPath(path) if path.tail.is_empty() => &path.head,
                _ => pairs,
            };
            let Expr::Record(items) = &record.expr else {
                return None;
            };
            let pairs: Vec<(String, String)> = (items.iter())
                .map(|item| match item {
                    RecordItem::Pair(old, new) => {
                        Some((literal_string(old)?, literal_string(new)?))
                    }
                    RecordItem::Spread(..) => None,
                })
                .collect::<Option<_>>()?;
            all.map(|(name, ty)| {
                let new = pairs.iter().find(|(old, _)| *old == name);
                (new.map_or(name, |(_, new)| new.clone()), ty)
            })
            .collect()
        }
        None => {
            let new: Vec<String> = call
                .positional_iter()
                .map(literal_string)
                .collect::<Option<_>>()?;
            all.enumerate()
                .map(|(at, (name, ty))| (new.get(at).cloned().unwrap_or(name), ty))
                .collect()
        }
    };
    reshaped(ty, renamed)
}

/// The spans of `element`: its expression, and what it is redirected to.
fn element_spans(element: &PipelineElement) -> impl Iterator<Item = Span> + '_ {
    let targets = match &element.redirection {
        None => [None, None],
        Some(PipelineRedirection::Single { target, .. }) => [Some(target), None],
        Some(PipelineRedirection::Separate { out, err }) => [Some(out), Some(err)],
    };
    let redirected = targets.into_iter().flatten().flat_map(|target| {
        [Some(target.span()), target.expr().map(|expr| expr.span)]
            .into_iter()
            .flatten()
    });
    std::iter::once(element.expr.span).chain(redirected)
}

/// Whether `block` may be run speculatively, as completion and previews run what is typed: one
/// pipeline after the `let`/`const` statements it reads, nothing redirected, assigned, run as a
/// closure or as an external, and every command known to only read ([`Effect::Reads`]). Aliases
/// and custom commands are looked through [`BODIES`] deep; `@non-destructive` vouches for a
/// custom command, and `@interactive` or a changed environment refuses it. `Err` says why not.
pub fn effect_ok(working_set: &StateWorkingSet, block: &Block) -> Result<(), String> {
    effect_ok_with(working_set, block, &|_, _| None)
}

/// [`effect_ok`], with `vet` asked of every builtin call that passes, by its name: why it may not
/// be run after all, such as an `open` of a file too large to read at once.
pub fn effect_ok_with(
    working_set: &StateWorkingSet,
    block: &Block,
    vet: &dyn Fn(&str, &Call) -> Option<String>,
) -> Result<(), String> {
    let declares = |pipeline: &nu_protocol::ast::Pipeline| match pipeline.elements.as_slice() {
        [only] => matches!(&only.expr.expr, Expr::Call(call) if is_binding(working_set, call)),
        _ => false,
    };
    let Some((_, declared)) = block.pipelines.split_last() else {
        return Err("it is empty".into());
    };
    if !declared.iter().all(declares) {
        return Err("it is not one pipeline".into());
    }
    let vetting = Vetting {
        working_set,
        vet,
        depth: 0,
    };
    vetting.body(block).map_or(Ok(()), Err)
}

/// [`effect_ok_with`]'s look at what a pipeline runs, some aliases and custom commands deep.
struct Vetting<'a> {
    working_set: &'a StateWorkingSet<'a>,
    vet: &'a dyn Fn(&str, &Call) -> Option<String>,
    depth: usize,
}

impl Vetting<'_> {
    /// Why `block`, a pipeline or a custom command's body, may not be run.
    fn body(&self, block: &Block) -> Option<String> {
        if redirects(block) {
            return Some("it has a redirection".into());
        }
        block.find_map(self.working_set, &|expression| {
            self.expression(expression)
                .map_or(ControlFlow::Continue(()), |reason| {
                    ControlFlow::Break(Some(reason))
                })
        })
    }

    fn deeper(&self) -> Self {
        Self {
            depth: self.depth + 1,
            ..*self
        }
    }

    /// Why `expression` itself may not be run. What it holds is looked at on its own.
    fn expression(&self, expression: &Expression) -> Option<String> {
        match &expression.expr {
            Expr::BinaryOp(_, operator, _) => {
                matches!(operator.expr, Expr::Operator(Operator::Assignment(_)))
                    .then(|| "it assigns".into())
            }
            // A block runs in place, as the keyword given it chooses (`if`, `match`).
            Expr::Subexpression(id) | Expr::RowCondition(id) | Expr::Block(id) => {
                redirects(self.working_set.get_block(*id)).then(|| "it has a redirection".into())
            }
            Expr::Call(call) => self.call(call),
            Expr::Closure(_) => Some("it runs a closure".into()),
            Expr::ExternalCall(..) => Some("it runs an external command".into()),
            Expr::AttributeBlock(_)
            | Expr::ImportPattern(_)
            | Expr::Overlay(_)
            | Expr::Signature(_)
            | Expr::Garbage => Some(format!("it has {}", expression.expr.description())),
            _ => None,
        }
    }

    /// Why `call` may not be run.
    fn call(&self, call: &Call) -> Option<String> {
        let command = self.working_set.get_decl(call.decl_id);
        let name = command.name();
        if let Some(alias) = command.as_alias() {
            if self.depth >= BODIES {
                return Some("it has aliases of aliases".into());
            }
            // The alias runs the call it wraps, with the arguments given here added to it.
            let deeper = self.deeper();
            return alias.wrapped_call.find_map(self.working_set, &|wrapped| {
                deeper
                    .expression(wrapped)
                    .map_or(ControlFlow::Continue(()), |reason| {
                        ControlFlow::Break(Some(reason))
                    })
            });
        }
        match command.command_type() {
            // `where` is a keyword of the parser, which makes it no less a builtin.
            CommandType::Builtin | CommandType::Keyword => {}
            CommandType::Custom => return self.custom(command),
            other => return Some(format!("`{name}` is not a builtin command ({other:?})")),
        }
        if self
            .working_set
            .get_decl_signature_shared(call.decl_id)
            .effect
            > Effect::Reads
        {
            return Some(format!("`{name}` is not known to only read"));
        }
        if !call.parser_info.is_empty() {
            return Some(format!("`{name}` is called with parser information"));
        }
        if name == "history" && call.get_named_arg("clear").is_some() {
            return Some("`history --clear` writes".into());
        }
        (self.vet)(name, call)
    }

    /// Why a custom command may not be run: its body may not be, it changes the caller's
    /// environment, it is interactive, or it is too many commands deep to look through.
    fn custom(&self, command: &dyn Command) -> Option<String> {
        let name = command.name();
        let Some(block_id) = command.block_id() else {
            return Some(format!("`{name}` is a custom command without a body"));
        };
        if self.depth >= BODIES {
            return Some(format!("`{name}` is too many commands deep"));
        }
        let body = self.working_set.get_block(block_id);
        if body.redirect_env {
            return Some(format!("`{name}` changes the environment"));
        }
        if has_marker(command, "interactive") {
            return Some(format!("`{name}` is interactive"));
        }
        // The author's promise, `@non-destructive`, stands for the look at the body.
        if has_marker(command, "non-destructive") {
            return None;
        }
        (self.deeper().body(body))
            .map(|reason| format!("`{name}` is a custom command, and {reason}"))
    }
}

/// Whether an element of `block` is redirected, which may write a file.
fn redirects(block: &Block) -> bool {
    (block.pipelines.iter())
        .flat_map(|pipeline| &pipeline.elements)
        .any(|element| element.redirection.is_some())
}

/// Whether `command` carries the marker attribute `@marker`, seeing through aliases as execution
/// does.
pub fn has_marker(command: &dyn Command, marker: &str) -> bool {
    command
        .attributes()
        .iter()
        .any(|(name, value)| name == marker && value.as_bool().unwrap_or(false))
        || command
            .as_alias()
            .and_then(|alias| alias.command.as_deref())
            .is_some_and(|wrapped| has_marker(wrapped, marker))
}
