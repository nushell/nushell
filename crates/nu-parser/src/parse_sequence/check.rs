//! Checking a declaration as a whole.

use super::{check_extern_positionals, word_shape};
use crate::parse_shape_specs::{source_name, table_columns};
use nu_protocol::{
    CompareTypes, Completion, DeclId, Delegation, Element, ElementKind, Flag, FlagSpec, FlagValue,
    Hole, ParseError, RoutePart, Sequence, SequenceBuiltin, Span, Spanned, Spreads, SyntaxShape,
    TableRef, TableSource, Type, TypeAliasId,
    engine::{Command, StateWorkingSet},
};
use std::collections::HashSet;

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
    match sequence_shape_of_type_alias(working_set, id)? {
        SyntaxShape::Sequence(seq) => Some(seq),
        _ => None,
    }
}

/// The [`SyntaxShape::Sequence`] `id` stands for, as [`sequence_of_type_alias`] finds it.
fn sequence_shape_of_type_alias<'a>(
    working_set: &'a StateWorkingSet,
    mut id: TypeAliasId,
) -> Option<&'a SyntaxShape> {
    let mut seen = Vec::new();
    while !seen.contains(&id) {
        seen.push(id);
        match working_set.get_type_alias(id).shape.strip_completion() {
            shape @ SyntaxShape::Sequence(_) => return Some(shape),
            SyntaxShape::TypeRef(next) => id = *next,
            _ => return None,
        }
    }
    None
}

/// True when `id` itself or a `TypeRef` target along its alias chain is still predeclared in the
/// current block (awaiting its `type <name> = ...` RHS).
pub(crate) fn type_alias_reaches_predeclared(
    working_set: &StateWorkingSet,
    mut id: TypeAliasId,
) -> bool {
    let mut seen = Vec::new();
    loop {
        if working_set.is_type_predeclared(id) {
            return true;
        }
        if seen.contains(&id) {
            return false;
        }
        seen.push(id);
        match working_set.get_type_alias(id).shape.strip_completion() {
            SyntaxShape::TypeRef(next) => id = *next,
            _ => return false,
        }
    }
}

/// Build the standard parse error when `...name` targets a non-sequence `type`.
pub(crate) fn non_sequence_spread_error(name: &str, span: Span) -> ParseError {
    ParseError::InvalidSequence(
        format!("Cannot spread non-sequence type `{name}`"),
        span,
        "not a sequence `type`".into(),
        Some("only a sequence `type name = [ … ]` can be spread with `...name`".into()),
    )
}

/// Whether the sequence `type` `id` (or any `...type` spread inside it) declares `flag`.
pub(crate) fn sequence_declares_flag(
    working_set: &StateWorkingSet,
    id: TypeAliasId,
    flag: &str,
) -> bool {
    matches!(
        classify_type_flag(working_set, id, flag),
        Some(ParentFlagKind::Switch | ParentFlagKind::TakesValue)
    )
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
            let is_negated = spec.negatable.is_some()
                && flag.starts_with("--no-")
                && spec.leading_text() != flag;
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

fn classify_type_flag(
    working_set: &StateWorkingSet,
    id: TypeAliasId,
    flag: &str,
) -> Option<ParentFlagKind> {
    if working_set.is_type_predeclared(id) {
        return None;
    }
    let Some(sequence) = sequence_of_type_alias(working_set, id) else {
        return Some(ParentFlagKind::NotDeclared);
    };
    let resolve = |spread_id| sequence_of_type_alias(working_set, spread_id);
    let mut specs = Vec::new();
    sequence.visit_with(&mut Spreads::new(&resolve).inside(id), &mut |element| {
        if let ElementKind::Flag(spec) = &element.kind {
            specs.push(spec.as_ref());
        }
    });
    Some(classify_flag_specs(specs, flag).unwrap_or(ParentFlagKind::NotDeclared))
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

/// Classify `flag` on the parent named by `parent_type` or `parent_words` (including `@global`
/// flags inherited from ancestor commands). Returns `None` when the parent itself is undeclared or
/// still predeclared.
pub(super) fn classify_parent_route_flag(
    working_set: &StateWorkingSet,
    parent_type: Option<TypeAliasId>,
    parent_words: &[&str],
    flag: &str,
) -> Option<ParentFlagKind> {
    if let Some(id) = parent_type {
        return classify_type_flag(working_set, id, flag);
    }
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

/// Push each error in `errors` onto `working_set` if not already reported at the same span.
pub(crate) fn report_unique_errors(working_set: &mut StateWorkingSet, errors: Vec<ParseError>) {
    for error in errors {
        let repr = format!("{error:?}");
        let duplicate = working_set
            .parse_errors
            .iter()
            .any(|existing| existing.span() == error.span() && format!("{existing:?}") == repr);
        if !duplicate {
            working_set.error(error);
        }
    }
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
    back_refs: Vec<&'e Spanned<String>>,
    remotes: Vec<&'e Spanned<String>>,
    sequences: Vec<&'e [Element]>,
    expanded_spreads: HashSet<TypeAliasId>,
    errors: Vec<ParseError>,
}

impl<'e> Declaration<'e> {
    fn of(working_set: &'e StateWorkingSet, elements: &'e [Element]) -> Self {
        let mut declaration = Self::default();
        declaration.add_elements(working_set, elements);
        declaration
    }

    fn add_hole(&mut self, working_set: &'e StateWorkingSet, hole: &'e Hole) {
        self.holes.push(hole);
        self.add_shape(working_set, &hole.shape);
    }

    fn add_elements(&mut self, working_set: &'e StateWorkingSet, elements: &'e [Element]) {
        self.sequences.push(elements);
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
                    } else if !type_alias_reaches_predeclared(working_set, spread.item) {
                        let name = &working_set.get_type_alias(spread.item).name;
                        self.errors
                            .push(non_sequence_spread_error(name, spread.span));
                    }
                }
                ElementKind::BackRef(name) => self.back_refs.push(name),
                ElementKind::Spread(_) | ElementKind::Literal(_) | ElementKind::Terminator => {}
            }
        }
    }

    fn add_sequence(&mut self, working_set: &'e StateWorkingSet, sequence: &'e Sequence) {
        for branch in &sequence.branches {
            self.add_elements(working_set, &branch.elements);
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

/// Detect direct (`type a = [...a]`) and transitive (`type a = [...b]; type b = [...a]`) cyclic
/// `...type` spreads starting from `root_id`, emitting `ParseError::InvalidSequence` while
/// permitting valid DAG / diamond spreads (`base` -> `left` & `right` -> `cmd`).
pub(crate) fn check_type_alias_spreads(working_set: &mut StateWorkingSet, root_id: TypeAliasId) {
    let mut memo_ok = HashSet::new();
    let errors = collect_type_alias_spread_errors(working_set, root_id, &mut memo_ok);
    for error in errors {
        working_set.error(error);
    }
}

/// Collect cyclic and non-sequence `...type` spread errors starting from `root_id`, using DFS
/// `visiting` + `memo_ok` so diamond spreads succeed in $O(V + E)$ time without duplicate errors.
pub(crate) fn collect_type_alias_spread_errors(
    working_set: &StateWorkingSet,
    root_id: TypeAliasId,
    memo_ok: &mut HashSet<TypeAliasId>,
) -> Vec<ParseError> {
    if memo_ok.contains(&root_id) || working_set.is_type_predeclared(root_id) {
        return Vec::new();
    }
    let mut errors = Vec::new();
    let mut visiting = vec![root_id];
    let clean = collect_shape_spread_errors(
        working_set,
        &working_set.get_type_alias(root_id).shape,
        &mut visiting,
        memo_ok,
        &mut errors,
    );
    if clean && errors.is_empty() {
        memo_ok.insert(root_id);
    }
    errors
}

fn collect_sequence_spread_errors(
    working_set: &StateWorkingSet,
    sequence: &Sequence,
    visiting: &mut Vec<TypeAliasId>,
    memo_ok: &mut HashSet<TypeAliasId>,
    errors: &mut Vec<ParseError>,
) -> bool {
    let mut clean = true;
    for branch in &sequence.branches {
        for element in &branch.elements {
            match &element.kind {
                ElementKind::Group(group) => {
                    clean &= collect_sequence_spread_errors(
                        working_set,
                        &group.body,
                        visiting,
                        memo_ok,
                        errors,
                    );
                }
                ElementKind::Spread(spread) => {
                    clean &= check_spread_target(
                        working_set,
                        spread.item,
                        spread.span,
                        visiting,
                        memo_ok,
                        errors,
                    );
                }
                ElementKind::Hole(hole) => {
                    clean &= collect_shape_spread_errors(
                        working_set,
                        &hole.shape,
                        visiting,
                        memo_ok,
                        errors,
                    );
                }
                ElementKind::Flag(flag) => {
                    for s in flag.holes().map(|h| &h.shape).chain(flag.direct_shape()) {
                        clean &=
                            collect_shape_spread_errors(working_set, s, visiting, memo_ok, errors);
                    }
                }
                ElementKind::Literal(_) | ElementKind::BackRef(_) | ElementKind::Terminator => {}
            }
        }
    }
    clean
}

fn check_spread_target(
    working_set: &StateWorkingSet,
    target_id: TypeAliasId,
    spread_span: Span,
    visiting: &mut Vec<TypeAliasId>,
    memo_ok: &mut HashSet<TypeAliasId>,
    errors: &mut Vec<ParseError>,
) -> bool {
    let mut cur = target_id;
    let mut chain = Vec::new();
    loop {
        if visiting.contains(&cur) || chain.contains(&cur) {
            let name = &working_set.get_type_alias(target_id).name;
            errors.push(ParseError::InvalidSequence(
                "Cyclic sequence spread".into(),
                spread_span,
                format!("`...{name}` spreads itself recursively"),
                Some("sequence spreads splice in place and cannot form a cycle".into()),
            ));
            return false;
        }
        if memo_ok.contains(&cur) {
            memo_ok.extend(chain);
            return true;
        }
        if working_set.is_type_predeclared(cur) {
            return false;
        }
        chain.push(cur);
        match working_set.get_type_alias(cur).shape.strip_completion() {
            SyntaxShape::TypeRef(next) => cur = *next,
            SyntaxShape::Sequence(inner) => {
                let prev_len = visiting.len();
                visiting.extend_from_slice(&chain);
                let errs_before = errors.len();
                let sub_clean =
                    collect_sequence_spread_errors(working_set, inner, visiting, memo_ok, errors);
                visiting.truncate(prev_len);
                if sub_clean && errors.len() == errs_before {
                    memo_ok.extend(chain);
                    return true;
                }
                return false;
            }
            _ => {
                let name = &working_set.get_type_alias(target_id).name;
                errors.push(non_sequence_spread_error(name, spread_span));
                return false;
            }
        }
    }
}

fn collect_shape_spread_errors(
    working_set: &StateWorkingSet,
    shape: &SyntaxShape,
    visiting: &mut Vec<TypeAliasId>,
    memo_ok: &mut HashSet<TypeAliasId>,
    errors: &mut Vec<ParseError>,
) -> bool {
    if let SyntaxShape::Sequence(seq) = shape {
        return collect_sequence_spread_errors(working_set, seq, visiting, memo_ok, errors);
    }
    let mut clean = true;
    shape.visit_children(|child| {
        clean &= collect_shape_spread_errors(working_set, child, visiting, memo_ok, errors);
    });
    clean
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

fn is_text_hole(element: &Element) -> bool {
    matches!(
        &element.kind,
        ElementKind::Hole(Hole { shape, .. })
            if matches!(
                shape.strip_completion(),
                SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
            )
    )
}

/// Check one declaration as a whole: back-references and `(remote NAME)` name a hole, no two
/// `text` holes follow each other, a source's columns that join a hole agree with its type, and
/// (for an `extern`, given its `route`) every parameter of a provider is bound by a hole or flag
/// of the declaration or of its parent commands.
pub(crate) fn check_declaration(
    working_set: &mut StateWorkingSet,
    elements: &[Element],
    route: Option<&[RoutePart]>,
) {
    let errors = {
        let ws: &StateWorkingSet = working_set;
        let mut declaration = Declaration::of(ws, elements);
        let mut errors = std::mem::take(&mut declaration.errors);
        if route.is_some() {
            errors.extend(check_extern_positionals(ws, elements, false));
        }
        for name in declaration.back_refs.iter().chain(&declaration.remotes) {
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
        for seq in &declaration.sequences {
            for pair in seq.windows(2) {
                if is_text_hole(&pair[0]) && is_text_hole(&pair[1]) {
                    errors.push(ParseError::AdjacentText(pair[1].span));
                }
            }
        }
        for (source, span) in &declaration.sources {
            let Some(columns) = table_columns(ws, &source.table) else {
                continue;
            };
            let offered = source.column.as_ref().map(|c| c.item.as_str());
            for (column, column_type) in &columns {
                if Some(column.as_str()) == offered {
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
        if let Some(route) = route {
            let mut bound = ancestor_names(ws, route);
            let mut providers = Vec::new();
            declaration.harvest_bindings(&mut bound, &mut providers);
            for part in route {
                if let RoutePart::Hole { hole, .. } = part
                    && let Some(key) = hole.join_key()
                {
                    bound.push(key.to_string());
                }
            }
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
        }
        errors
    };

    report_unique_errors(working_set, errors);
}

/// Check that each flag of a section's route is declared on its parent: the `extern` named by
/// the route's words, the sequence `type` the route starts with (including `...type` spreads), or
/// the section the flags before it open (`extern "pacman -Q -o"`, where `"pacman -Q"` has `-o`).
pub(crate) fn check_route_flags(working_set: &mut StateWorkingSet, route: &[RoutePart]) {
    let mut parent_words = vec![];
    let mut parent_type = None;
    let mut errors = vec![];
    let mut deferred = vec![];
    // The route so far, as a section's name spells it.
    let mut opened: Vec<&str> = vec![];
    for part in route {
        match part {
            RoutePart::Word(word) => {
                parent_words.push(word.item.as_str());
                opened.push(word.item.as_str());
            }
            RoutePart::Type(id) => parent_type = Some(id.item),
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
                let classified = in_section.or_else(|| {
                    classify_parent_route_flag(working_set, parent_type, &parent_words, &flag.item)
                });
                match (parent_type, classified) {
                    (_, Some(ParentFlagKind::Switch | ParentFlagKind::TakesValue)) => {}
                    (Some(id), None) => deferred.push((id, flag.clone())),
                    (Some(id), Some(ParentFlagKind::NotDeclared)) => {
                        errors.push(ParseError::RouteFlagNotDeclared {
                            parent: working_set.get_type_alias(id).name.clone(),
                            flag: flag.item.clone(),
                            span: flag.span,
                        });
                    }
                    (None, Some(ParentFlagKind::NotDeclared)) => {
                        errors.push(ParseError::RouteFlagNotDeclared {
                            parent: parent_words.join(" "),
                            flag: flag.item.clone(),
                            span: flag.span,
                        });
                    }
                    (None, None) => {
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
            RoutePart::Hole { .. } | RoutePart::Terminator(_) => {}
        }
    }
    for (id, flag) in deferred {
        working_set.record_deferred_type_route(id, flag);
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

/// Normalize a command head (stripping `^`, directory prefix, and `.exe` extension) so specs like
/// `/usr/bin/sudo`, `sudo.exe`, or `^find` resolve to their declared family.
pub fn head_stem(head: &str) -> &str {
    let bare = head.trim_start_matches('^');
    std::path::Path::new(bare)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(bare)
}

/// Syntax-only [`nu_completion::Catalog`] over a [`StateWorkingSet`], shared by strict extern
/// call validation, syntax highlighting, status-line help, and `nu-cli` (never runs providers).
pub struct WorkingSetCatalog<'a>(pub &'a StateWorkingSet<'a>);

impl<'a> WorkingSetCatalog<'a> {
    /// The `type` behind `id`, lent from the working set rather than from this catalog.
    pub fn type_def(&self, id: TypeAliasId) -> nu_completion::TypeDef<'a> {
        let alias = self.0.get_type_alias(id);
        // An alias of a sequence `type` stands for that sequence.
        let shape = match alias.shape.strip_completion() {
            SyntaxShape::TypeRef(_) => {
                sequence_shape_of_type_alias(self.0, id).unwrap_or(&alias.shape)
            }
            _ => &alias.shape,
        };
        nu_completion::TypeDef {
            name: &alias.name,
            description: &alias.description,
            shape,
        }
    }

    /// Whether any visible extern family (or shipped fallback) matches `head` or its stem.
    pub fn has_family(&self, head: &str) -> bool {
        let bare = head.trim_start_matches('^');
        self.0.has_extern_family(bare.as_bytes())
            || self.0.has_extern_family(head_stem(bare).as_bytes())
    }
}

impl nu_completion::Declarations for WorkingSetCatalog<'_> {
    fn family(&self, head: &str) -> Vec<std::sync::Arc<nu_protocol::ExternDecl>> {
        let lookup = |name: &str| -> Vec<std::sync::Arc<nu_protocol::ExternDecl>> {
            self.0
                .extern_family(name.as_bytes())
                .into_iter()
                .filter_map(|(_, id)| self.0.get_decl(id).as_extern_arc())
                .collect()
        };
        let bare = head.trim_start_matches('^');
        let exact = lookup(bare);
        if !exact.is_empty() {
            return exact;
        }
        let stem = head_stem(bare);
        if stem != bare {
            lookup(stem)
        } else {
            Vec::new()
        }
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<nu_completion::TypeDef<'_>> {
        Some(self.type_def(id))
    }

    fn type_sections(&self, id: TypeAliasId) -> Vec<std::sync::Arc<nu_protocol::ExternDecl>> {
        self.0
            .type_sections(id)
            .into_iter()
            .filter_map(|decl_id| self.0.get_decl(decl_id).as_extern_arc())
            .collect()
    }

    fn aliases(&self, head: &str) -> Vec<(Vec<String>, Vec<String>)> {
        let prefix = format!("{} ", head.trim_start_matches('^'));
        let words = |name: &str| name.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let (mut seen, mut out) = (HashSet::new(), Vec::new());
        self.0.traverse_commands(|name, id| {
            if !name.starts_with(prefix.as_bytes()) || !seen.insert(name.to_vec()) {
                return;
            }
            // Only an alias that names a command and gives it nothing is another name of it.
            let Some(alias) = self.0.get_decl(id).as_alias() else {
                return;
            };
            let nu_protocol::ast::Expr::Call(call) = &alias.wrapped_call.expr else {
                return;
            };
            if call.arguments.is_empty() {
                let target = self.0.get_decl(call.decl_id).name();
                out.push((words(&String::from_utf8_lossy(name)), words(target)));
            }
        });
        out
    }
}
