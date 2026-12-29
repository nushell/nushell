//! Checking a declaration as a whole.

use super::{check_extern_positionals, type_spread_only, word_shape};
use crate::{
    cursor::{call_words, command_words},
    known_external::KnownExternal,
    parse_shape_specs::{resolves_to_sequence, source_name, table_columns},
};
use nu_completion::{Atom, Declarations};
use nu_protocol::{
    CompareTypes, Completion, DeclId, Delegation, Element, ElementKind, ExternDecl, Flag, FlagSpec,
    FlagValue, Hole, ParseError, RouteAlias, RoutePart, Sequence, Span, Spanned, Spreads,
    SyntaxShape, TableRef, TableSource, Type, TypeAliasId, TypeReference, TypeUse,
    ast::Call,
    engine::{Command, Declared, NamesInSight, Pending, PendingCall, StateWorkingSet},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Classification of a route flag against its parent declaration in [`StateWorkingSet`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ParentFlagKind {
    Switch,
    TakesValue,
    NotDeclared,
}

/// Resolve `id` to its underlying [`Sequence`] if it is a sequence `type` (unwrapping any
/// `@source` attachment and following `TypeRef` alias chains with a cycle guard).
pub(crate) fn sequence_of_type_alias<'a>(
    working_set: &'a StateWorkingSet,
    id: TypeAliasId,
) -> Option<&'a Sequence> {
    match sequence_alias(working_set, id)
        .map(|id| working_set.get_type_alias(id).shape.strip_completion())?
    {
        SyntaxShape::Sequence(seq) => Some(seq),
        _ => None,
    }
}

/// The `type` `id`, and those it is an alias of in turn, each once.
fn alias_chain(
    working_set: &StateWorkingSet,
    id: TypeAliasId,
) -> impl Iterator<Item = TypeAliasId> {
    let mut seen = vec![id];
    std::iter::successors(Some(id), move |id| {
        let SyntaxShape::TypeRef(next) = working_set.get_type_alias(*id).shape.strip_completion()
        else {
            return None;
        };
        (!seen.contains(next)).then(|| seen.push(*next))?;
        Some(*next)
    })
}

/// The sequence `type` that `id` is, or stands for through the `type`s it is an alias of.
fn sequence_alias(working_set: &StateWorkingSet, id: TypeAliasId) -> Option<TypeAliasId> {
    alias_chain(working_set, id).find(|id| {
        let shape = working_set.get_type_alias(*id).shape.strip_completion();
        matches!(shape, SyntaxShape::Sequence(_))
    })
}

/// Whether a block has still to parse the `type` `id`.
fn is_unread(working_set: &StateWorkingSet, id: TypeAliasId) -> bool {
    working_set.frame_expecting(Declared::Type(id)).is_some()
}

/// Whether a block has still to parse the `type` `id`, or a `type` it is an alias of, so that it
/// may stand for a sequence yet.
pub(super) fn stands_for_unread(working_set: &StateWorkingSet, id: TypeAliasId) -> bool {
    alias_chain(working_set, id).any(|id| is_unread(working_set, id))
}

/// Build the standard parse error when `...name` targets a non-sequence `type`.
fn non_sequence_spread_error(name: &str, span: Span) -> ParseError {
    ParseError::InvalidSequence(
        format!("Cannot spread non-sequence type `{name}`"),
        span,
        "not a sequence `type`".into(),
        Some(
            "a list of parameters, `type name = ( … )`, or a word's shape, `type name = [ … ]`, \
             is spread with `...name`"
                .into(),
        ),
    )
}

/// The error of a spread `...name` where the `type` is of the other kind: parameters spread
/// inside a word, or a word's shape among parameters (`words` says which the spread is among).
fn spread_kind_error(name: &str, span: Span, words: bool) -> ParseError {
    if words {
        ParseError::InvalidSequence(
            format!("The shape of a word spread among parameters: `{name}`"),
            span,
            format!("`{name}` is written `[ … ]`, the shape of one word"),
            Some(format!(
                "a list of parameters is written in parentheses: `type {name} = ( … )`"
            )),
        )
    } else {
        ParseError::InvalidSequence(
            format!("Parameters spread inside a word: `{name}`"),
            span,
            format!("`{name}` is written `( … )`, a list of parameters"),
            Some("the parts of a word are written in brackets: `type name = [ … ]`".into()),
        )
    }
}

/// The error of a part of a word whose type lists parameters, at `span`, the type.
fn parameters_in_word(span: Span) -> ParseError {
    ParseError::InvalidSequence(
        "Parameters inside a word".into(),
        span,
        "this type lists parameters, words of their own".into(),
        Some(
            "a word's parts are written `[ … ]`; parameters go among the parameters, as \
             `name: TYPE` or `...name`"
                .into(),
        ),
    )
}

/// Whether a hole of `shape` reads words of its own: its type, or a type it is a choice of,
/// lists parameters, `( … )`. A `type` still to be declared lists none yet.
fn lists_parameters(working_set: &StateWorkingSet, shape: &SyntaxShape) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![shape];
    while let Some(shape) = pending.pop() {
        match shape {
            SyntaxShape::WithCompletion(inner, _) => pending.push(inner),
            SyntaxShape::TypeRef(id) if seen.insert(*id) && !is_unread(working_set, *id) => {
                pending.push(&working_set.get_type_alias(*id).shape);
            }
            SyntaxShape::Sequence(sequence) if sequence.words => return true,
            SyntaxShape::OneOf(shapes) => pending.extend(shapes),
            _ => {}
        }
    }
    false
}

fn classify_flag_specs<'a>(
    specs: impl IntoIterator<Item = &'a FlagSpec>,
    flag: &str,
) -> Option<ParentFlagKind> {
    let mut found = false;
    let mut takes_value = false;
    for spec in specs {
        if spec.canonical_spelling(flag).is_some() {
            found = true;
            let is_negated = spec.negated().as_deref() == Some(flag);
            if !is_negated && !matches!(spec.value, FlagValue::Switch) {
                takes_value = true;
            }
        }
    }
    found.then_some(if takes_value {
        ParentFlagKind::TakesValue
    } else {
        ParentFlagKind::Switch
    })
}

fn classify_decl_flag(
    working_set: &StateWorkingSet,
    decl: &dyn Command,
    flag: &str,
    only_global: bool,
) -> Option<ParentFlagKind> {
    let resolve = |spread_id| sequence_of_type_alias(working_set, spread_id);
    if let Some(ext) = decl.as_extern() {
        if only_global && !ext.has_global() {
            return None;
        }
        let specs = ext.readings.iter().flat_map(|reading| {
            let spreads = &mut Spreads::new(&resolve);
            match only_global {
                true => reading.global_flags_with(spreads),
                false => reading.flags_with(spreads),
            }
        });
        return classify_flag_specs(specs, flag);
    }
    if only_global {
        return None;
    }
    let sig = decl.signature();
    let matched: Vec<&Flag> = sig
        .named
        .iter()
        .filter(|named| {
            flag.strip_prefix("--") == Some(named.long.as_str())
                || named.short.is_some_and(|short| {
                    flag.strip_prefix('-') == Some(short.encode_utf8(&mut [0; 4]))
                })
        })
        .collect();
    (!matched.is_empty()).then(|| {
        if matched.iter().any(|named| named.arg.is_some()) {
            ParentFlagKind::TakesValue
        } else {
            ParentFlagKind::Switch
        }
    })
}

/// Classify `flag` on the parent named by `parent_words` (including `@global` flags inherited
/// from ancestor commands). Returns `None` when the parent itself is undeclared.
pub(super) fn classify_parent_route_flag(
    working_set: &StateWorkingSet,
    parent_words: &[&str],
    flag: &str,
) -> Option<ParentFlagKind> {
    let parent = parent_words.join(" ");
    let direct = (!parent_words.is_empty())
        .then(|| working_set.find_decl(parent.as_bytes()))
        .flatten();
    if let Some(decl_id) = direct
        && let Some(kind) =
            classify_decl_flag(working_set, working_set.get_decl(decl_id), flag, false)
    {
        return Some(kind);
    }
    for len in (1..parent_words.len()).rev() {
        let ancestor = parent_words[..len].join(" ");
        if let Some(ancestor_id) = working_set.find_decl(ancestor.as_bytes())
            && let Some(kind) =
                classify_decl_flag(working_set, working_set.get_decl(ancestor_id), flag, true)
        {
            return Some(kind);
        }
    }
    direct.map(|_| ParentFlagKind::NotDeclared)
}

/// The names and types of the holes, flags and sources of one declaration (an `extern` body or a
/// `type`'s sequence), with the inline sequences of its holes and any spliced `...type` spreads,
/// but not the `type`s its holes reference by value.
#[derive(Default)]
struct Declaration<'e> {
    holes: Vec<&'e Hole>,
    flags: Vec<&'e FlagSpec>,
    sources: Vec<(&'e TableSource, Span)>,
    /// Bare `@name` sources: providers without a column.
    providers: Vec<(DeclId, Span)>,
    /// The `type`s the declaration's holes name.
    aliases: Vec<TypeAliasId>,
    remotes: Vec<&'e Spanned<String>>,
    /// The elements of each sequence, and whether it lists parameters rather than one word's parts.
    sequences: Vec<(&'e [Element], bool)>,
    expanded_spreads: HashSet<TypeAliasId>,
}

impl<'e> Declaration<'e> {
    fn of(working_set: &'e StateWorkingSet, elements: &'e [Element]) -> Self {
        let mut declaration = Self::default();
        declaration.add_elements(working_set, elements, true);
        declaration
    }

    fn add_hole(&mut self, working_set: &'e StateWorkingSet, hole: &'e Hole) {
        self.holes.push(hole);
        self.add_shape(working_set, &hole.shape);
    }

    fn add_elements(
        &mut self,
        working_set: &'e StateWorkingSet,
        elements: &'e [Element],
        words: bool,
    ) {
        self.sequences.push((elements, words));
        for element in elements {
            match &element.kind {
                ElementKind::Hole(hole) => self.add_hole(working_set, hole),
                ElementKind::Flag(flag) => {
                    self.flags.push(flag);
                    flag.holes().for_each(|h| self.add_hole(working_set, h));
                    if let Some(s) = flag.direct_shape() {
                        self.add_shape(working_set, s);
                    }
                }
                ElementKind::Group(group) => self.add_sequence(working_set, &group.body),
                ElementKind::Spread(spread) if self.expanded_spreads.insert(spread.item) => {
                    if let Some(seq) = sequence_of_type_alias(working_set, spread.item) {
                        self.add_sequence(working_set, seq);
                    }
                }
                ElementKind::Spread(_) | ElementKind::Literal(_) | ElementKind::Terminator => {}
            }
        }
    }

    fn add_sequence(&mut self, working_set: &'e StateWorkingSet, sequence: &'e Sequence) {
        for branch in &sequence.branches {
            self.add_elements(working_set, &branch.elements, sequence.words);
        }
    }

    fn add_shape(&mut self, working_set: &'e StateWorkingSet, shape: &'e SyntaxShape) {
        match shape {
            SyntaxShape::WithCompletion(inner, completion) => {
                match &completion.item {
                    Completion::Table(source) => self.sources.push((source, completion.span)),
                    Completion::Delegation(Delegation::Remote {
                        destination: Some(destination),
                    }) => self.remotes.push(destination),
                    Completion::Command(decl_id) => {
                        self.providers.push((*decl_id, completion.span))
                    }
                    _ => {}
                }
                self.add_shape(working_set, inner);
            }
            SyntaxShape::TypeRef(id) => self.aliases.push(*id),
            SyntaxShape::Sequence(sequence) => self.add_sequence(working_set, sequence),
            other => other.visit_children(|child| self.add_shape(working_set, child)),
        }
    }

    fn hole(&self, key: &str) -> Option<&'e Hole> {
        self.holes
            .iter()
            .copied()
            .find(|hole| hole.join_key() == Some(key))
    }

    fn harvest_bindings(&self, bound: &mut Vec<String>, providers: &mut Vec<(DeclId, Span, bool)>) {
        bound.extend(self.flags.iter().flat_map(|flag| spec_names(flag)));
        bound.extend(
            self.holes
                .iter()
                .filter_map(|hole| hole.join_key())
                .map(str::to_string),
        );
        providers.extend(
            self.sources
                .iter()
                .filter_map(|(source, span)| match source.table {
                    TableRef::Provider(decl_id) => Some((decl_id, *span, false)),
                    _ => None,
                }),
        );
        providers.extend(self.providers.iter().map(|&(id, span)| (id, span, true)));
    }
}

/// The type a hole's value has, for comparing it with a column it joins: the element type of a
/// `list<T>`, the shape of an ordinary type, `string` for text.
fn hole_type(working_set: &StateWorkingSet, shape: &SyntaxShape) -> Type {
    match shape.strip_completion() {
        SyntaxShape::List(inner) => hole_type(working_set, inner),
        other => word_shape(working_set, other).to_type(),
    }
}

/// The names an `extern`'s ancestors and siblings give a provider's parameters: the flags and
/// holes of the parent commands of `route`.
fn ancestor_names(working_set: &StateWorkingSet, route: &[RoutePart]) -> Vec<String> {
    let words: Vec<&str> = route
        .iter()
        .filter_map(|part| match part {
            RoutePart::Word(word) => Some(word.item.as_str()),
            _ => None,
        })
        .collect();
    let mut names = vec![];
    let mut ignored = vec![];
    for len in 1..=words.len() {
        let name = words[..len].join(" ");
        let Some(decl_id) = working_set.find_decl(name.as_bytes()) else {
            continue;
        };
        let decl = working_set.get_decl(decl_id);
        if let Some(ext) = decl.as_extern() {
            for reading in &ext.readings {
                Declaration::of(working_set, &reading.elements)
                    .harvest_bindings(&mut names, &mut ignored);
            }
        } else {
            names.extend(decl.signature().named.iter().flat_map(flag_names));
        }
    }
    names
}

fn flag_name(flag: &Flag) -> String {
    match flag.short {
        Some(short) if flag.long.is_empty() => short.to_string(),
        _ => flag.long.clone(),
    }
}

fn flag_names(flag: &Flag) -> impl Iterator<Item = String> {
    (!flag.long.is_empty())
        .then(|| flag.long.clone())
        .into_iter()
        .chain(flag.short.map(String::from))
}

fn spec_names(flag: &FlagSpec) -> impl Iterator<Item = String> {
    std::iter::once(flag.name()).chain(flag.short.as_ref().map(|s| s.item.to_string()))
}

const ENGINE_PARAMETERS: &[&str] = &["token", "place", "buffer"];

fn same_name(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(a, b)| a == b || (matches!(a, b'-' | b'_') && matches!(b, b'-' | b'_')))
}

/// The shape a hole of `shape` reads and the source that offers its values, through `type`s.
/// A `type` still to be declared reads as `any`.
fn resolved<'s>(
    working_set: &'s StateWorkingSet,
    mut shape: &'s SyntaxShape,
) -> (&'s SyntaxShape, Option<&'s Completion>) {
    let mut completion = None;
    let mut seen = HashSet::new();
    loop {
        match shape {
            SyntaxShape::WithCompletion(inner, attached) => {
                completion = completion.or(Some(&attached.item));
                shape = inner;
            }
            SyntaxShape::TypeRef(id) if seen.insert(*id) && !is_unread(working_set, *id) => {
                shape = &working_set.get_type_alias(*id).shape;
            }
            SyntaxShape::TypeRef(_) => return (&SyntaxShape::Any, completion),
            _ => return (shape, completion),
        }
    }
}

/// Where nothing marks the boundary of a part of a word.
#[derive(Clone, Copy, Default)]
struct OpenEnds {
    /// Nothing marks where it begins.
    start: bool,
    /// Nothing marks where it ends.
    end: bool,
    /// A word may leave it out, so that the parts around it meet.
    absent: bool,
}

impl OpenEnds {
    /// The ends of one of a hole's values. Nothing marks those of `text`, or of a `string` a
    /// command offers. A number, a list of values, a constant and a sequence each read up to
    /// where they stop.
    fn of_hole(working_set: &StateWorkingSet, hole: &Hole) -> Self {
        let open = match resolved(working_set, &hole.shape) {
            (_, Some(Completion::List(_))) => false,
            (_, Some(Completion::Table(source))) if matches!(source.table, TableRef::Const(_)) => {
                false
            }
            (SyntaxShape::Text, _) => true,
            (shape, _) => !matches!(
                shape,
                SyntaxShape::Int
                    | SyntaxShape::Boolean
                    | SyntaxShape::Sequence(_)
                    | SyntaxShape::OneOf(_)
                    | SyntaxShape::List(_)
            ),
        };
        Self {
            start: open,
            end: open,
            absent: false,
        }
    }

    /// The ends of `element`, of which a group and a `type` spread here have those of any of
    /// their alternatives. `spread` has the ends of the `type`s seen, each looked into once.
    fn of(
        working_set: &StateWorkingSet,
        element: &Element,
        spread: &mut HashMap<TypeAliasId, Self>,
    ) -> Self {
        match &element.kind {
            ElementKind::Hole(hole) => Self::of_hole(working_set, hole),
            ElementKind::Group(group) => {
                let mut ends = Self::of_any(working_set, &group.body, spread);
                ends.absent |= group.repeat.is_optional();
                ends
            }
            ElementKind::Spread(Spanned { item: id, .. }) => {
                if let Some(ends) = spread.get(id) {
                    return *ends;
                }
                // What a `type` that spreads itself finds.
                spread.insert(*id, Self::default());
                let ends = sequence_of_type_alias(working_set, *id)
                    .map(|sequence| Self::of_any(working_set, sequence, spread))
                    .unwrap_or_default();
                spread.insert(*id, ends);
                ends
            }
            _ => Self::default(),
        }
    }

    fn of_any(
        working_set: &StateWorkingSet,
        sequence: &Sequence,
        spread: &mut HashMap<TypeAliasId, Self>,
    ) -> Self {
        (sequence.branches.iter())
            .map(|branch| Self::of_all(working_set, &branch.elements, spread, |_| ()))
            .fold(Self::default(), |a, b| Self {
                start: a.start || b.start,
                end: a.end || b.end,
                absent: a.absent || b.absent,
            })
    }

    /// The ends of `elements` one after the other. `meet` gets each whose boundary with what
    /// comes before it nothing marks.
    fn of_all(
        working_set: &StateWorkingSet,
        elements: &[Element],
        spread: &mut HashMap<TypeAliasId, Self>,
        mut meet: impl FnMut(&Element),
    ) -> Self {
        let nothing = Self {
            absent: true,
            ..Self::default()
        };
        elements.iter().fold(nothing, |before, element| {
            let next = Self::of(working_set, element, spread);
            if before.end && next.start {
                meet(element);
            }
            Self {
                start: before.start || before.absent && next.start,
                end: next.end || next.absent && before.end,
                absent: before.absent && next.absent,
            }
        })
    }
}

/// The errors of one declaration as a whole: `(remote NAME)` names a hole, no two `text` holes
/// follow each other, and a source's columns that join a hole agree with its type. Of an
/// `extern`'s reading, given its elements and route, also: its positionals are in order, and every
/// parameter of a provider is bound by a hole or flag of the declaration or of its parent commands.
fn declaration_errors<'e>(
    ws: &'e StateWorkingSet,
    declaration: &Declaration<'e>,
    reading: Option<(&[Element], &[RoutePart])>,
) -> Vec<ParseError> {
    let mut errors = Vec::new();
    if let Some((elements, _)) = reading {
        errors.extend(check_extern_positionals(ws, elements));
    }
    for name in &declaration.remotes {
        let has_hole = declaration
            .holes
            .iter()
            .any(|h| h.name.as_ref().is_some_and(|n| n.item == name.item));
        if !has_hole {
            errors.push(ParseError::InvalidSequence(
                format!("No hole named `{}`", name.item),
                name.span,
                "names no hole of this declaration".into(),
                Some("name a hole: `name: TYPE`".into()),
            ));
        }
    }
    let mut spread = HashMap::new();
    for (elements, words) in &declaration.sequences {
        if !words {
            OpenEnds::of_all(ws, elements, &mut spread, |element| {
                errors.push(ParseError::AdjacentParts(element.span))
            });
        }
    }
    for (source, span) in &declaration.sources {
        let Some(columns) = table_columns(ws, &source.table) else {
            continue;
        };
        // What a source offers joins nothing, and neither does what describes it: the `value`
        // a source without a column offers, a constant record's among them, and `description`.
        let offered = source.column.as_ref().map_or("value", |c| c.item.as_str());
        for (column, column_type) in &columns {
            if column == offered || column == "description" {
                continue;
            }
            let Some(hole) = declaration.hole(column) else {
                continue;
            };
            let hole_ty = hole_type(ws, &hole.shape);
            let agree = matches!(column_type, Type::Any)
                || matches!(hole_ty, Type::Any)
                || column_type.is_assignable_to(&hole_ty)
                || hole_ty.is_assignable_to(column_type);
            if !agree {
                errors.push(ParseError::JoinTypeMismatch {
                    source_name: source_name(ws, source),
                    column: column.clone(),
                    column_type: column_type.to_string(),
                    hole_type: hole_ty.to_string(),
                    span: *span,
                    hole: hole.name.as_ref().map_or(hole.shape_span, |n| n.span),
                });
            }
        }
    }
    let Some((_, route)) = reading else {
        return errors;
    };
    let mut bound = ancestor_names(ws, route);
    let mut providers = Vec::new();
    declaration.harvest_bindings(&mut bound, &mut providers);
    let mut reached = declaration.aliases.clone();
    let mut seen = HashSet::new();
    while let Some(id) = reached.pop() {
        if !seen.insert(id) {
            continue;
        }
        let mut inner = Declaration::default();
        inner.expanded_spreads.insert(id);
        inner.add_shape(ws, &ws.get_type_alias(id).shape);
        inner.harvest_bindings(&mut bound, &mut providers);
        reached.extend(inner.aliases);
    }
    for (decl_id, span, is_bare) in providers {
        let decl = ws.get_decl(decl_id);
        let signature = decl.signature();
        if is_bare && is_legacy_completer_signature(&signature) {
            continue;
        }
        let parameters = signature
            .required_positional
            .iter()
            .map(|p| (p.name.clone(), vec![p.name.clone()]))
            .chain(
                signature
                    .named
                    .iter()
                    .filter(|f| f.required)
                    .map(|f| (flag_name(f), flag_names(f).collect())),
            );
        for (param, names) in parameters {
            if !ENGINE_PARAMETERS.contains(&param.as_str())
                && !bound
                    .iter()
                    .any(|b| names.iter().any(|name| same_name(b, name)))
            {
                errors.push(ParseError::UnboundProviderParameter {
                    provider: decl.name().to_string(),
                    param,
                    span,
                });
            }
        }
    }
    errors
}

/// Check what the current block declared and called, now that it is parsed: the `type`s each
/// `type` and `extern` names, each declaration as a whole, the spreads by which a `type` would
/// spread itself, and the calls of strict externs. An extern projected before the `type`s it
/// names were complete is projected again. What waits for a declaration that a block around this
/// one has still to parse is left for that block.
pub(crate) fn finish_block(working_set: &mut StateWorkingSet) {
    let (mut types, mut externs, mut calls) = (Vec::new(), Vec::new(), Vec::new());
    for pending in working_set.take_pending() {
        let waits_for = match &pending {
            Pending::Type(id) => {
                types_wait_for(working_set, &working_set.get_type_alias(*id).types)
            }
            Pending::Extern(_, decl) => extern_waits_for(working_set, decl),
            // What a call reaches is found by checking it.
            Pending::Call(_) => None,
        };
        match (waits_for, pending) {
            (Some(frame), pending) => working_set.defer(Some(frame), pending),
            (None, Pending::Type(id)) => types.push(id),
            (None, Pending::Extern(id, decl)) => externs.push((id, decl)),
            (None, Pending::Call(call)) => calls.push(call),
        }
    }
    let ws: &StateWorkingSet = working_set;
    let named = |types: &[TypeReference]| {
        let errors = types
            .iter()
            .filter_map(|reference| reference_error(ws, reference));
        errors.collect::<Vec<_>>()
    };
    let mut errors = spread_cycles(ws, &types);
    for &id in &types {
        let alias = ws.get_type_alias(id);
        errors.extend(named(&alias.types));
        if resolves_to_sequence(ws, &alias.shape) {
            let mut declaration = Declaration::default();
            declaration.add_shape(ws, &alias.shape);
            errors.extend(declaration_errors(ws, &declaration, None));
        }
    }
    for (_, decl) in &externs {
        for reading in &decl.readings {
            errors.extend(named(&reading.types));
            let declaration = Declaration::of(ws, &reading.elements);
            let reading = Some((reading.elements.as_slice(), decl.route.as_slice()));
            errors.extend(declaration_errors(ws, &declaration, reading));
        }
    }
    let mut waiting = Vec::new();
    for mut pending in calls {
        let names = std::mem::take(&mut pending.names);
        let command = pending.command.iter().map(Spanned::as_str);
        let words = call_words(ws, command, &pending.call, 0);
        match strict_call_errors(ws, &words, names) {
            Ok(found) => errors.extend(found),
            Err((frame, names)) => {
                pending.names = names;
                waiting.push((frame, pending));
            }
        }
    }
    working_set.parse_errors.extend(errors);
    for (frame, pending) in waiting {
        working_set.defer(Some(frame), Pending::Call(pending));
    }

    let mut projected = HashSet::new();
    for (id, _) in externs {
        if projected.insert(id)
            && let Some(mut known) = KnownExternal::find(working_set, id).cloned()
        {
            known.project(working_set);
            *working_set.get_decl_mut(id) = Box::new(known);
        }
    }
}

/// The frame of a block that has still to parse one of the `types`, or a `type` that one of them
/// names in turn: a spread stands for what the `type`s it spreads list.
fn types_wait_for(working_set: &StateWorkingSet, types: &[TypeReference]) -> Option<usize> {
    let parsed = working_set.permanent_state.num_type_aliases();
    let mut seen = HashSet::new();
    let mut ahead: Vec<_> = types.iter().map(|named| named.id).collect();
    while let Some(id) = ahead.pop() {
        if id.get() < parsed || !seen.insert(id) {
            continue;
        }
        if let Some(frame) = working_set.frame_expecting(Declared::Type(id)) {
            return Some(frame);
        }
        ahead.extend(
            working_set
                .get_type_alias(id)
                .types
                .iter()
                .map(|named| named.id),
        );
    }
    None
}

fn extern_waits_for(working_set: &StateWorkingSet, decl: &ExternDecl) -> Option<usize> {
    (decl.readings.iter()).find_map(|reading| types_wait_for(working_set, &reading.types))
}

/// Check `call`, a call of an extern, as `extern --strict` asks, or leave it for the block that
/// has still to parse some of what it reaches.
pub(crate) fn check_extern_call(working_set: &mut StateWorkingSet, call: &Call) {
    let command = command_words(working_set, call);
    let words = call_words(working_set, command.iter().copied(), call, 0);
    match strict_call_errors(working_set, &words, NamesInSight::default()) {
        Ok(errors) => working_set.parse_errors.extend(errors),
        Err((frame, names)) => {
            let pending = PendingCall {
                call: call.clone(),
                command: command.iter().map(Spanned::to_owned).collect(),
                names,
            };
            working_set.defer(Some(frame), Pending::Call(Box::new(pending)));
        }
    }
}

/// The errors of the call of `words` where the command it reaches is declared `extern --strict`,
/// or the frame of a block that has still to parse some of what it reaches, with what the names
/// it may reach mean here. Those in `names` mean what they are said to there.
fn strict_call_errors(
    working_set: &StateWorkingSet,
    words: &[Atom],
    names: NamesInSight,
) -> Result<Vec<ParseError>, (usize, NamesInSight)> {
    let sight = Sight {
        scope: WorkingSetCatalog(working_set),
        names: RefCell::new(names),
    };
    let errors = nu_completion::check(&sight, words);
    let Some(frame) = sight.waits_for() else {
        return Ok(errors);
    };
    // Which command its words are handed on to is known once what hands them on is declared: one
    // of the words, or one that the declaration names, which the blocks left by then may declare.
    let named = (working_set.names_declared_within(frame))
        .filter_map(|name| std::str::from_utf8(name).ok()?.split(' ').next());
    // Several subcommands can share a head. Keep its family once, including empty
    // families that must not pick up a declaration in an outer scope later.
    let mut names = sight.names.into_inner();
    for head in words
        .iter()
        .filter_map(|word| word.text)
        .chain(named)
        .map(bare_head)
    {
        if !names.externs.contains_key(head) {
            names
                .externs
                .insert(head.to_owned(), sight.scope.externs(head));
        }
    }
    let unseen = names.externs.iter().filter_map(|(head, family)| {
        (!family.is_empty() && !names.aliases.contains_key(head)).then_some(head.as_str())
    });
    let aliases = sight.scope.aliases_of(unseen);
    names.aliases.extend(aliases);
    Err((frame, names))
}

/// The declarations a call sees where it is written: each name it looks up means what it did
/// when it was first looked up.
struct Sight<'a> {
    scope: WorkingSetCatalog<'a>,
    names: RefCell<NamesInSight>,
}

impl Sight<'_> {
    fn externs(&self, head: &str) -> Vec<DeclId> {
        let head = bare_head(head);
        let externs = &mut self.names.borrow_mut().externs;
        (externs.entry(head.to_owned()))
            .or_insert_with(|| self.scope.externs(head))
            .clone()
    }

    /// The innermost frame whose block has still to parse an extern that was looked up, another
    /// reading of it, or a `type` it names.
    fn waits_for(&self) -> Option<usize> {
        let working_set = self.scope.0;
        if (working_set.delta.scope.iter()).all(|frame| frame.unread.is_empty()) {
            return None;
        }
        let names = self.names.borrow();
        let externs = names.externs.values().flatten();
        externs
            .filter_map(|&id| {
                let unread = working_set.frame_expecting(Declared::Extern(id));
                unread.or_else(|| {
                    extern_waits_for(working_set, working_set.get_decl(id).as_extern()?)
                })
            })
            .max()
    }
}

impl Declarations for Sight<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.scope.declared(self.externs(head))
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<nu_completion::TypeDef<'_>> {
        self.scope.resolve_type(id)
    }

    fn aliases(&self, head: &str) -> Vec<RouteAlias> {
        let head = bare_head(head);
        let aliases = &mut self.names.borrow_mut().aliases;
        (aliases.entry(head.to_owned()))
            .or_insert_with(|| self.scope.aliases(head))
            .clone()
    }
}

/// What is wrong with naming the `type` of `reference` as it is named, once the `type`s it can
/// stand for are complete.
fn reference_error(working_set: &StateWorkingSet, reference: &TypeReference) -> Option<ParseError> {
    let TypeReference { id, span, used_as } = *reference;
    let alias = working_set.get_type_alias(id);
    let name = &alias.name;
    match used_as {
        TypeUse::Spread { words } => match sequence_of_type_alias(working_set, id) {
            None => Some(non_sequence_spread_error(name, span)),
            Some(sequence) if sequence.words != words => Some(spread_kind_error(name, span, words)),
            Some(_) => None,
        },
        TypeUse::Parameter => type_spread_only(working_set, id).then(|| {
            ParseError::InvalidSequence(
                "A list of parameters as a type".into(),
                span,
                "its `name?:`, `...name:` or `--` go at the top of an extern".into(),
                Some(
                    "spread it there, `extern x [...name]`, rather than typing a word with it"
                        .into(),
                ),
            )
        }),
        TypeUse::Part => lists_parameters(working_set, &SyntaxShape::TypeRef(id))
            .then(|| parameters_in_word(span)),
        TypeUse::Ahead if alias.span.contains_span(span) => {
            let sequence = matches!(alias.shape.strip_completion(), SyntaxShape::Sequence(_));
            (!sequence).then(|| ParseError::TypeAliasSelfReference(name.clone(), span))
        }
        TypeUse::Ahead => (!resolves_to_sequence(working_set, &SyntaxShape::TypeRef(id)))
            .then(|| ParseError::TypeAliasUsedBeforeDefinition(name.clone(), span, alias.span)),
        TypeUse::Shape => None,
    }
}

/// The spreads by which the sequence `type`s of `types` would spread themselves, through the
/// `type`s they spread: one error for the spread that closes each cycle. Each `type` is walked
/// once, with no stack of its own for how deep the spreads go.
fn spread_cycles(working_set: &StateWorkingSet, types: &[TypeAliasId]) -> Vec<ParseError> {
    // The sequence a spread of `id` splices in, when it is this parse's to check.
    let parsed = working_set.permanent_state.num_type_aliases();
    let spliced =
        |id| sequence_alias(working_set, id).filter(|id: &TypeAliasId| id.get() >= parsed);
    // Whether each `type` walked is done, rather than still being walked.
    let mut done: HashMap<TypeAliasId, bool> = HashMap::new();
    let mut errors = Vec::new();
    for root in types.iter().filter_map(|&id| spliced(id)) {
        if done.contains_key(&root) {
            continue;
        }
        done.insert(root, false);
        // Each `type` being walked, and how many of the `type`s it names are walked.
        let mut walk = vec![(root, 0)];
        while let Some(&(id, at)) = walk.last() {
            let Some(reference) = working_set.get_type_alias(id).types.get(at) else {
                done.insert(id, true);
                walk.pop();
                continue;
            };
            if let Some(top) = walk.last_mut() {
                top.1 += 1;
            }
            let TypeUse::Spread { .. } = reference.used_as else {
                continue;
            };
            let Some(next) = spliced(reference.id) else {
                continue;
            };
            match done.get(&next) {
                Some(false) => {
                    let name = &working_set.get_type_alias(reference.id).name;
                    errors.push(ParseError::InvalidSequence(
                        "Cyclic sequence spread".into(),
                        reference.span,
                        format!("`...{name}` spreads itself recursively"),
                        Some("sequence spreads splice in place and cannot form a cycle".into()),
                    ));
                }
                Some(true) => {}
                None => {
                    done.insert(next, false);
                    walk.push((next, 0));
                }
            }
        }
    }
    errors
}

/// Check that each flag of a section's route is declared on its parent: the `extern` named by
/// the route's words, or the section the flags before it open (`extern "pacman -Q -o"`, where
/// `"pacman -Q"` has `-o`).
pub(crate) fn check_route_flags(working_set: &mut StateWorkingSet, route: &[RoutePart]) {
    let mut parent_words = vec![];
    let mut errors = vec![];
    // The route so far, as a section's name spells it.
    let mut opened: Vec<&str> = vec![];
    for part in route {
        match part {
            RoutePart::Word(word) => {
                parent_words.push(word.item.as_str());
                opened.push(word.item.as_str());
            }
            RoutePart::Flag { flag, value } => {
                let in_section = (opened.len() > parent_words.len())
                    .then(|| working_set.find_decl(opened.join(" ").as_bytes()))
                    .flatten()
                    .and_then(|id| {
                        classify_decl_flag(working_set, working_set.get_decl(id), &flag.item, false)
                    })
                    .filter(|kind| *kind != ParentFlagKind::NotDeclared);
                opened.push(flag.item.as_str());
                opened.extend(value.as_ref().map(|v| v.item.as_str()));
                let classified = in_section
                    .or_else(|| classify_parent_route_flag(working_set, &parent_words, &flag.item));
                match classified {
                    Some(ParentFlagKind::Switch | ParentFlagKind::TakesValue) => {}
                    Some(ParentFlagKind::NotDeclared) => {
                        errors.push(ParseError::RouteFlagNotDeclared {
                            parent: parent_words.join(" "),
                            flag: flag.item.clone(),
                            span: flag.span,
                        });
                    }
                    None => {
                        let parent = parent_words.join(" ");
                        errors.push(ParseError::InvalidSequence(
                            format!("No extern `{parent}` declares this section's flag"),
                            flag.span,
                            format!("`{parent}` is not declared"),
                            Some(format!(
                                "declare `extern {parent} [ … ]` with the flag first"
                            )),
                        ));
                    }
                }
            }
        }
    }
    for error in errors {
        working_set.error(error);
    }
}

/// True when `sig` is a legacy custom completer (`[context: string, position?: int]`) rather
/// than a completion-language provider whose parameters bind to the extern's own slots.
fn is_legacy_completer_signature(sig: &nu_protocol::Signature) -> bool {
    if sig.named.iter().any(|f| f.long != "help") {
        return false;
    }
    let Some(first) = sig.required_positional.first() else {
        return false;
    };
    matches!(first.shape, SyntaxShape::String | SyntaxShape::Any)
        && sig.required_positional.len() <= 2
        && matches!(first.name.as_str(), "context" | "spans" | "line")
}

/// The command word `head` without the `^` that has it name a program.
fn bare_head(head: &str) -> &str {
    head.trim_start_matches('^')
}

/// Normalize a command head (stripping `^`, directory prefix, and `.exe` extension) so specs like
/// `/usr/bin/sudo`, `sudo.exe`, or `^find` resolve to their declared family.
pub fn head_stem(head: &str) -> &str {
    let bare = bare_head(head);
    std::path::Path::new(bare)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(bare)
}

/// Syntax-only [`Declarations`] over a [`StateWorkingSet`], shared by strict extern
/// call validation, syntax highlighting, status-line help, and `nu-cli` (never runs providers).
pub struct WorkingSetCatalog<'a>(pub &'a StateWorkingSet<'a>);

impl<'a> WorkingSetCatalog<'a> {
    /// The `type` behind `id`, lent from the working set rather than from this catalog.
    pub fn type_def(&self, id: TypeAliasId) -> nu_completion::TypeDef<'a> {
        let alias = self.0.get_type_alias(id);
        // An alias of a sequence `type` stands for that sequence.
        let shape = match alias.shape.strip_completion() {
            SyntaxShape::TypeRef(_) => sequence_alias(self.0, id).map_or(&alias.shape, |id| {
                self.0.get_type_alias(id).shape.strip_completion()
            }),
            _ => &alias.shape,
        };
        nu_completion::TypeDef {
            name: &alias.name,
            description: &alias.description,
            shape,
        }
    }

    /// The externs of the command `head`, or where it has none, of its stem.
    fn externs(&self, head: &str) -> Vec<DeclId> {
        let bare = bare_head(head);
        let mut family = self.0.extern_family(bare.as_bytes());
        if family.is_empty() {
            family = self.0.extern_family(head_stem(bare).as_bytes());
        }
        family.into_iter().map(|(_, id)| id).collect()
    }

    /// The aliases that name subcommands of each of `heads`, which are bare, in one pass over the
    /// commands in scope.
    fn aliases_of<'h>(
        &self,
        heads: impl IntoIterator<Item = &'h str>,
    ) -> HashMap<String, Vec<RouteAlias>> {
        let words = |name: &str| name.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let mut aliases: HashMap<_, _> = (heads.into_iter())
            .map(|head| (head.to_owned(), Vec::new()))
            .collect();
        if aliases.is_empty() {
            return aliases;
        }
        let mut seen = HashSet::new();
        self.0.traverse_commands(|name, id| {
            let name = String::from_utf8_lossy(name);
            let mut heads = name.match_indices(' ').map(|(end, _)| &name[..end]);
            let Some(head) = heads.find(|head| aliases.contains_key(*head)) else {
                return;
            };
            if !seen.insert(name.to_string()) {
                return;
            }
            // Only an alias that names a command and gives it nothing is another name of it.
            let Some(alias) = self.0.get_decl(id).as_alias() else {
                return;
            };
            let nu_protocol::ast::Expr::Call(call) = &alias.wrapped_call.expr else {
                return;
            };
            if call.arguments.is_empty()
                && let Some(of_head) = aliases.get_mut(head)
            {
                of_head.push(RouteAlias {
                    name: words(&name),
                    target: words(self.0.get_decl(call.decl_id).name()),
                });
            }
        });
        aliases
    }

    /// What those of `externs` that are parsed declare.
    fn declared(&self, externs: Vec<DeclId>) -> Vec<Arc<ExternDecl>> {
        (externs.into_iter())
            .filter_map(|id| self.0.get_decl(id).as_extern().cloned())
            .collect()
    }

    /// Whether any extern is declared for the command `head` or its stem.
    pub fn has_family(&self, head: &str) -> bool {
        !self.externs(head).is_empty()
    }
}

impl Declarations for WorkingSetCatalog<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.declared(self.externs(head))
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<nu_completion::TypeDef<'_>> {
        Some(self.type_def(id))
    }

    fn aliases(&self, head: &str) -> Vec<RouteAlias> {
        (self.aliases_of([bare_head(head)]).into_values())
            .next()
            .unwrap_or_default()
    }
}
