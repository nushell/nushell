//! Checking a declaration as a whole.

use super::definition::word_shape;
use crate::parse_shape_specs::{source_name, table_columns};
use nu_protocol::{
    CompareTypes, Completion, DeclId, Delegation, Element, ElementKind, Flag, FlagSpec, FlagValue,
    Hole, ParseError, RoutePart, Sequence, SequenceBuiltin, Span, Spanned, SpellingPart,
    SyntaxShape, TableRef, TableSource, Type, TypeAliasId, engine::StateWorkingSet,
};

/// The names and type of the holes, flags and sources of one declaration (an `extern` body or a
/// `type`'s sequence), with the inline sequences of its holes, but not the `type`s it names.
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
}

impl<'e> Declaration<'e> {
    fn of(elements: &'e [Element]) -> Self {
        let mut declaration = Self::default();
        declaration.add_elements(elements);
        declaration
    }

    fn add_elements(&mut self, elements: &'e [Element]) {
        self.sequences.push(elements);
        for element in elements {
            match &element.kind {
                ElementKind::Hole(hole) => {
                    self.holes.push(hole);
                    self.add_shape(&hole.shape);
                }
                ElementKind::Flag(flag) => {
                    self.flags.push(flag);
                    for part in &flag.spelling {
                        if let SpellingPart::Hole(hole) = part {
                            self.holes.push(hole);
                            self.add_shape(&hole.shape);
                        }
                    }
                    match &flag.value {
                        FlagValue::Switch | FlagValue::Glued { .. } => {}
                        FlagValue::Value(shape) | FlagValue::Variadic(shape) => {
                            self.add_shape(&shape.item)
                        }
                        FlagValue::Words(holes) => {
                            for hole in holes {
                                self.holes.push(hole);
                                self.add_shape(&hole.shape);
                            }
                        }
                    }
                }
                ElementKind::Group(group) => self.add_sequence(&group.body),
                ElementKind::BackRef(name) => self.back_refs.push(name),
                ElementKind::Literal(_) | ElementKind::Terminator => {}
            }
        }
    }

    fn add_sequence(&mut self, sequence: &'e Sequence) {
        for branch in &sequence.branches {
            self.add_elements(&branch.elements);
        }
    }

    fn add_shape(&mut self, shape: &'e SyntaxShape) {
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
                self.add_shape(inner);
            }
            SyntaxShape::TypeRef(id) => self.aliases.push(*id),
            SyntaxShape::List(inner) | SyntaxShape::Keyword(_, inner) => self.add_shape(inner),
            SyntaxShape::Record(fields) | SyntaxShape::Table(fields) => {
                for (_, field_shape) in fields.iter() {
                    self.add_shape(field_shape);
                }
            }
            SyntaxShape::OneOf(shapes) | SyntaxShape::Closure(Some(shapes)) => {
                for inner in shapes {
                    self.add_shape(inner);
                }
            }
            SyntaxShape::Sequence(sequence) => self.add_sequence(sequence),
            _ => {}
        }
    }

    fn hole(&self, key: &str) -> Option<&'e Hole> {
        self.holes
            .iter()
            .copied()
            .find(|hole| hole.join_key() == Some(key))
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
        .map_while(|part| match part {
            RoutePart::Word(word) => Some(word.item.as_str()),
            _ => None,
        })
        .collect();
    let mut names = vec![];
    for len in 1..=words.len() {
        let name = words[..len].join(" ");
        let Some(decl_id) = working_set.find_decl(name.as_bytes()) else {
            continue;
        };
        let decl = working_set.get_decl(decl_id);
        if let Some(ext) = decl.as_extern() {
            for reading in &ext.readings {
                let declaration = Declaration::of(&reading.elements);
                names.extend(declaration.flags.iter().flat_map(|flag| spec_names(flag)));
                names.extend(
                    declaration
                        .holes
                        .iter()
                        .filter_map(|hole| hole.join_key())
                        .map(str::to_string),
                );
            }
        } else {
            let signature = decl.signature();
            names.extend(signature.named.iter().flat_map(flag_names));
        }
    }
    names
}

/// The name a signature flag binds a parameter by: its long name, or its letter.
fn flag_name(flag: &Flag) -> String {
    match flag.short {
        Some(short) if flag.long.is_empty() => short.to_string(),
        _ => flag.long.clone(),
    }
}

/// The names a signature flag is bound by: its long name and its letter.
fn flag_names(flag: &Flag) -> impl Iterator<Item = String> {
    (!flag.long.is_empty())
        .then(|| flag.long.clone())
        .into_iter()
        .chain(flag.short.map(String::from))
}

/// The names a flag of a declaration binds by: its name and its letter.
fn spec_names(flag: &FlagSpec) -> impl Iterator<Item = String> {
    std::iter::once(flag.name().to_string()).chain(flag.short.as_ref().map(|s| s.item.to_string()))
}

/// The parameters completion itself gives every provider: the text at the cursor, where it
/// is, and the whole line.
const ENGINE_PARAMETERS: &[&str] = &["token", "place", "buffer"];

fn same_name(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(a, b)| a == b || (matches!(a, b'-' | b'_') && matches!(b, b'-' | b'_')))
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
    let declaration = Declaration::of(elements);
    let mut errors = vec![];
    for name in declaration.back_refs.iter().chain(&declaration.remotes) {
        let named = |hole: &&Hole| {
            hole.name
                .as_ref()
                .is_some_and(|hole| hole.item == name.item)
        };
        if !declaration.holes.iter().any(named) {
            errors.push(ParseError::InvalidSequence(
                format!("No hole named `{}`", name.item),
                name.span,
                "names no hole of this declaration".into(),
                Some("name a hole: `name: TYPE`".into()),
            ));
        }
    }

    for elements in &declaration.sequences {
        for pair in elements.windows(2) {
            let is_text = |element: &Element| {
                matches!(
                    &element.kind,
                    ElementKind::Hole(Hole { shape, .. })
                        if matches!(
                            shape.strip_completion(),
                            SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
                        )
                )
            };
            if is_text(&pair[0]) && is_text(&pair[1]) {
                errors.push(ParseError::AdjacentText(pair[1].span));
            }
        }
    }

    for (source, span) in &declaration.sources {
        let Some(columns) = table_columns(working_set, &source.table) else {
            continue;
        };
        let offered = source.column.as_ref().map(|column| column.item.as_str());
        for (column, column_type) in &columns {
            if Some(column.as_str()) == offered {
                continue;
            }
            let Some(hole) = declaration.hole(column) else {
                continue;
            };
            let hole_ty = hole_type(working_set, &hole.shape);
            let agree = matches!(column_type, Type::Any)
                || matches!(hole_ty, Type::Any)
                || column_type.is_assignable_to(&hole_ty)
                || hole_ty.is_assignable_to(column_type);
            if !agree {
                errors.push(ParseError::JoinTypeMismatch {
                    source_name: source_name(working_set, source),
                    column: column.clone(),
                    column_type: column_type.to_string(),
                    hole_type: hole_ty.to_string(),
                    span: *span,
                    hole: hole.name.as_ref().map_or(hole.shape_span, |name| name.span),
                });
            }
        }
    }

    if let Some(route) = route {
        let mut bound: Vec<String> = ancestor_names(working_set, route);
        bound.extend(declaration.flags.iter().flat_map(|flag| spec_names(flag)));
        bound.extend(
            declaration
                .holes
                .iter()
                .filter_map(|hole| hole.join_key())
                .map(str::to_string),
        );
        for part in route {
            if let RoutePart::Hole { hole, .. } = part
                && let Some(key) = hole.join_key()
            {
                bound.push(key.to_string());
            }
        }
        // The providers of the declaration, of the types it reaches (whose holes bind them
        // too), and its bare `@name`s (skipping legacy `[context: string, pos?: int]` custom
        // completers which receive the raw line context).
        let mut providers: Vec<(DeclId, Span, bool)> = (declaration.sources.iter())
            .filter_map(|(source, span)| match source.table {
                TableRef::Provider(decl_id) => Some((decl_id, *span, false)),
                _ => None,
            })
            .collect();
        providers.extend(
            declaration
                .providers
                .iter()
                .map(|&(decl_id, span)| (decl_id, span, true)),
        );
        let mut reached: Vec<TypeAliasId> = declaration.aliases.clone();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = reached.pop() {
            if !seen.insert(id) {
                continue;
            }
            let shape = working_set.get_type_alias(id).shape.clone();
            let mut inner = Declaration::default();
            inner.add_shape(&shape);
            bound.extend(inner.flags.iter().flat_map(|flag| spec_names(flag)));
            bound.extend(
                (inner.holes.iter())
                    .filter_map(|hole| hole.join_key())
                    .map(str::to_string),
            );
            providers.extend((inner.sources.iter()).filter_map(
                |(source, span)| match source.table {
                    TableRef::Provider(decl_id) => Some((decl_id, *span, false)),
                    _ => None,
                },
            ));
            providers.extend(
                inner
                    .providers
                    .iter()
                    .map(|(decl_id, span)| (*decl_id, *span, true)),
            );
            reached.extend(inner.aliases.iter().copied());
        }
        for (decl_id, span, is_bare) in providers {
            let decl = working_set.get_decl(decl_id);
            let signature = decl.signature();
            if is_bare && is_legacy_completer_signature(&signature) {
                continue;
            }
            // Each parameter the provider requires, with the names it may be bound by; an
            // optional one (`file?`, a flag, a rest) may stay unbound.
            let parameters = (signature.required_positional.iter())
                .map(|positional| (positional.name.clone(), vec![positional.name.clone()]))
                .chain(
                    (signature.named.iter())
                        .filter(|flag| flag.required)
                        .map(|flag| (flag_name(flag), flag_names(flag).collect())),
                );
            for (param, names) in parameters {
                if !ENGINE_PARAMETERS.contains(&param.as_str())
                    && !(bound.iter()).any(|bound| names.iter().any(|name| same_name(bound, name)))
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

    for error in errors {
        working_set.error(error);
    }
}

/// Check that each flag of a section's route is declared on its parent: the `extern` named by
/// the route's words, or the sequence `type` the route starts with.
pub(crate) fn check_route_flags(working_set: &mut StateWorkingSet, route: &[RoutePart]) {
    let mut parent_words = vec![];
    let mut parent_type = None;
    let mut errors = vec![];
    let mut deferred = vec![];
    for part in route {
        match part {
            RoutePart::Word(word) => parent_words.push(word.item.as_str()),
            RoutePart::Type(id) => parent_type = Some(id.item),
            RoutePart::Flag { flag, .. } => {
                let (parent, declared) = match parent_type {
                    Some(id) if working_set.is_type_predeclared(id) => {
                        deferred.push((id, flag.clone()));
                        continue;
                    }
                    Some(id) => {
                        let alias = working_set.get_type_alias(id);
                        let declared = match &alias.shape {
                            SyntaxShape::Sequence(sequence) => {
                                let mut found = false;
                                sequence.visit(&mut |element| {
                                    if let ElementKind::Flag(spec) = &element.kind {
                                        found |= spec.spellings().contains(&flag.item);
                                    }
                                });
                                found
                            }
                            _ => false,
                        };
                        (alias.name.clone(), Some(declared))
                    }
                    None => {
                        let parent = parent_words.join(" ");
                        let declared = working_set.find_decl(parent.as_bytes()).map(|decl_id| {
                            let decl = working_set.get_decl(decl_id);
                            match decl.as_extern() {
                                Some(ext) => ext.flag(&flag.item).is_some(),
                                None => {
                                    let signature = decl.signature();
                                    signature.named.iter().any(|named| {
                                        flag.item.strip_prefix("--") == Some(named.long.as_str())
                                            || named.short.is_some_and(|short| {
                                                flag.item.strip_prefix('-')
                                                    == Some(short.encode_utf8(&mut [0; 4]))
                                            })
                                    })
                                }
                            }
                        });
                        (parent, declared)
                    }
                };
                match declared {
                    Some(true) => {}
                    Some(false) => errors.push(ParseError::RouteFlagNotDeclared {
                        parent,
                        flag: flag.item.clone(),
                        span: flag.span,
                    }),
                    None => errors.push(ParseError::InvalidSequence(
                        format!("No extern `{parent}` declares this section's flag"),
                        flag.span,
                        format!("`{parent}` is not declared"),
                        Some(format!(
                            "declare `extern {parent} [ … ]` with the flag first"
                        )),
                    )),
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

impl WorkingSetCatalog<'_> {
    /// Whether any visible extern family (or shipped fallback) matches `head` or its stem.
    pub fn has_family(&self, head: &str) -> bool {
        let bare = head.trim_start_matches('^');
        self.0.has_extern_family(bare.as_bytes())
            || self.0.has_extern_family(head_stem(bare).as_bytes())
    }
}

impl nu_completion::Catalog for WorkingSetCatalog<'_> {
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

    fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        let alias = self.0.get_type_alias(id);
        Some((alias.name.clone(), alias.shape.clone()))
    }

    fn type_sections(&self, id: TypeAliasId) -> Vec<std::sync::Arc<nu_protocol::ExternDecl>> {
        self.0
            .type_sections(id)
            .into_iter()
            .filter_map(|decl_id| self.0.get_decl(decl_id).as_extern_arc())
            .collect()
    }
}
