//! The completion language in the language server: what an `extern` or a `type` written in it
//! holds at a position, what hovering it says, and where its definition is.

use nu_parser::table_columns;
use nu_protocol::{
    Completion, DeclId, Element, ElementKind, ExternDecl, FlagSpec, FlagValue, Hole, Repeat,
    RoutePart, Sequence, Span, SpellingPart, SyntaxShape, TableRef, TableSource, TypeAlias,
    TypeAliasId,
    ast::{Block, Expr, Expression, path_at},
    engine::StateWorkingSet,
};
use std::fmt::Write;

/// What the cursor is on in a part of the completion language.
pub(crate) enum Part {
    /// A `type` named where a type is written.
    Type(TypeAliasId),
    /// A source after `@`, in a declaration whose holes and flags are keyed `keys`, completing
    /// the hole or flag keyed `own`.
    Source {
        source: Box<TableSource>,
        keys: Vec<String>,
        own: Option<String>,
    },
    /// A flag of the extern `parent` that a section's name opens it with.
    RouteFlag { parent: DeclId, spelling: String },
    /// The name of an extern: a route, which says what reading or section it is.
    Route { decl: Box<ExternDecl>, name: String },
    /// A flag declared in a body.
    Flag {
        flag: Box<FlagSpec>,
        description: String,
    },
}

/// The part of the completion language at `at` in `block`, with its span.
pub(crate) fn part_at(
    working_set: &StateWorkingSet,
    block: &Block,
    at: usize,
) -> Option<(Part, Span)> {
    let path = path_at(block, working_set, at);
    let (index, call) =
        path.iter()
            .enumerate()
            .rev()
            .find_map(|(index, (_, e))| match &e.expr {
                Expr::Call(call) => Some((index, call)),
                _ => None,
            })?;
    let name = working_set.get_decl(call.decl_id).name();
    match name.strip_prefix("export ").unwrap_or(name) {
        "extern" => {
            let decl = call.positional_iter().find_map(|e| match &e.expr {
                Expr::ExternSignature(decl) => Some(decl.as_ref()),
                _ => None,
            })?;
            let leaf: &Expression = path.last()?.1;
            match &leaf.expr {
                Expr::ExternSignature(_) => {
                    let reading = decl.readings.first()?;
                    let keys = keys(&reading.elements);
                    reading
                        .elements
                        .iter()
                        .find_map(|e| element_at(e, at, &keys))
                }
                Expr::String(name) => route_at(working_set, decl, name, leaf.span, at),
                _ => None,
            }
        }
        "type" => {
            let name = call.positional_iter().next()?;
            if name.span.contains(at) {
                let id = working_set.find_type_alias(working_set.get_span_contents(name.span))?;
                return Some((Part::Type(id), name.span));
            }
            let rhs = path[index + 1..].iter().find_map(|(_, e)| match &e.expr {
                Expr::Keyword(keyword) if keyword.keyword.as_ref() == b"=" => Some(&keyword.expr),
                _ => None,
            })?;
            let Expr::TypeAlias(id) = rhs.expr else {
                return None;
            };
            let alias = working_set.get_type_alias(id);
            let mut ks = Vec::new();
            shape_keys(&alias.shape, &mut ks);
            shape_at(&alias.shape, rhs.span, at, &ks, None)
        }
        _ => None,
    }
}

/// The keys the holes and flags of a declaration bind by: what a source's rows are narrowed
/// by when it has columns of those names.
fn keys(elements: &[Element]) -> Vec<String> {
    let mut keys = Vec::new();
    for element in elements {
        element.visit(&mut |element| match &element.kind {
            ElementKind::Hole(hole) => keys.extend(hole.join_key().map(str::to_owned)),
            ElementKind::Flag(flag) => keys.push(flag.name()),
            _ => {}
        });
    }
    keys
}

fn shape_keys(shape: &SyntaxShape, out: &mut Vec<String>) {
    match shape {
        SyntaxShape::Sequence(sequence) => {
            let elements: Vec<Element> = sequence
                .branches
                .iter()
                .flat_map(|b| b.elements.iter().cloned())
                .collect();
            out.extend(keys(&elements));
        }
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => shape_keys(inner, out),
        SyntaxShape::Record(fields) => {
            for (key, field_shape) in fields {
                out.push(key.clone());
                shape_keys(field_shape, out);
            }
        }
        _ => {}
    }
}

fn sequence_at(sequence: &Sequence, at: usize, keys: &[String]) -> Option<(Part, Span)> {
    (sequence.branches.iter())
        .flat_map(|branch| &branch.elements)
        .find_map(|element| element_at(element, at, keys))
}

fn element_at(element: &Element, at: usize, keys: &[String]) -> Option<(Part, Span)> {
    if !element.span.contains(at) {
        return None;
    }
    match &element.kind {
        ElementKind::Hole(hole) => hole_at(hole, at, keys),
        ElementKind::Group(group) => sequence_at(&group.body, at, keys),
        ElementKind::Flag(flag) => {
            let holes = flag.spelling.iter().filter_map(|part| match part {
                SpellingPart::Hole(hole) => Some(hole),
                SpellingPart::Text(_) => None,
            });
            let value = match &flag.value {
                FlagValue::Value(ty) | FlagValue::Variadic(ty) => {
                    shape_at(&ty.item, ty.span, at, keys, Some(&flag.name()))
                }
                FlagValue::Words(holes) => holes.iter().find_map(|hole| hole_at(hole, at, keys)),
                FlagValue::Switch | FlagValue::Glued { .. } => None,
            };
            holes
                .into_iter()
                .find_map(|hole| hole_at(hole, at, keys))
                .or(value)
                .or_else(|| {
                    flag.span.contains(at).then(|| {
                        let part = Part::Flag {
                            flag: flag.clone(),
                            description: element.description.clone(),
                        };
                        (part, flag.span)
                    })
                })
        }
        ElementKind::Literal(_) | ElementKind::BackRef(_) | ElementKind::Terminator => None,
    }
}

fn hole_at(hole: &Hole, at: usize, keys: &[String]) -> Option<(Part, Span)> {
    shape_at(&hole.shape, hole.shape_span, at, keys, hole.join_key())
}

fn shape_at(
    shape: &SyntaxShape,
    span: Span,
    at: usize,
    keys: &[String],
    own: Option<&str>,
) -> Option<(Part, Span)> {
    match shape {
        SyntaxShape::WithCompletion(inner, completion) => {
            if completion.span.contains(at) {
                let source = match &completion.item {
                    Completion::Table(source) => source.clone(),
                    // A bare `@provider`: its rows, no column named.
                    Completion::Command(decl_id) => Box::new(TableSource {
                        table: TableRef::Provider(*decl_id),
                        table_span: Span::new(completion.span.start + 1, completion.span.end),
                        var_id: None,
                        column: None,
                        fixed: Vec::new(),
                    }),
                    _ => return None,
                };
                let table_span = source.table_span;
                return Some((
                    Part::Source {
                        source,
                        keys: keys.to_vec(),
                        own: own.map(str::to_owned),
                    },
                    table_span,
                ));
            }
            shape_at(inner, span, at, keys, own)
        }
        SyntaxShape::TypeRef(id) if span.contains(at) => Some((Part::Type(*id), span)),
        SyntaxShape::List(inner) => shape_at(inner, span, at, keys, own),
        SyntaxShape::Record(fields) => fields
            .iter()
            .find_map(|(key, field_shape)| shape_at(field_shape, span, at, keys, Some(key))),
        SyntaxShape::Sequence(sequence) => sequence_at(sequence, at, keys),
        _ => None,
    }
}

/// In an extern's name: a flag of the parent, a type named, or the route itself.
fn route_at(
    working_set: &StateWorkingSet,
    decl: &ExternDecl,
    name: &str,
    span: Span,
    at: usize,
) -> Option<(Part, Span)> {
    let words: Vec<&str> = (decl.route.iter())
        .filter_map(|part| match part {
            RoutePart::Word(word) => Some(word.item.as_str()),
            _ => None,
        })
        .collect();
    for part in &decl.route {
        match part {
            RoutePart::Flag { flag, .. } if flag.span.contains(at) => {
                let parent = working_set.find_decl(words.join(" ").as_bytes())?;
                let spelling = flag.item.clone();
                return Some((Part::RouteFlag { parent, spelling }, flag.span));
            }
            RoutePart::Type(id) if id.span.contains(at) => {
                return Some((Part::Type(id.item), id.span));
            }
            RoutePart::Hole { hole, .. } => {
                if let Some(found) = hole_at(hole, at, &[]) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    let route = Part::Route {
        decl: Box::new(decl.clone()),
        name: name.to_owned(),
    };
    Some((route, span))
}

/// What hovering `part` says, as Markdown.
pub(crate) fn hover(working_set: &StateWorkingSet, part: &Part) -> String {
    match part {
        Part::Type(id) => hover_type(working_set, *id),
        Part::Source { source, keys, own } => {
            hover_source(working_set, source, keys, own.as_deref())
        }
        Part::RouteFlag { parent, spelling } => {
            let parent = working_set.get_decl(*parent);
            let flag = parent
                .as_extern()
                .and_then(|ext| ext.flag(spelling))
                .map(|flag| flag.text())
                .unwrap_or_else(|| spelling.clone());
            format!(
                "Section of `{}`, opened by its flag `{flag}`.",
                parent.name()
            )
        }
        Part::Route { decl, name } => hover_route(working_set, decl, name),
        Part::Flag { flag, description } => hover_flag(flag, description),
    }
}

fn alias_rhs_text(working_set: &StateWorkingSet, alias: &TypeAlias) -> String {
    if let SyntaxShape::Sequence(sequence) = &alias.shape {
        return String::from_utf8_lossy(working_set.get_span_contents(sequence.span)).into_owned();
    }
    let stmt = String::from_utf8_lossy(working_set.get_span_contents(alias.span));
    stmt.split_once('=')
        .map(|(_, rhs)| rhs.trim().to_owned())
        .unwrap_or_else(|| alias.shape.to_string())
}

fn hover_type(working_set: &StateWorkingSet, id: TypeAliasId) -> String {
    let alias = working_set.get_type_alias(id);
    let mut out = format!(
        "```nu\ntype {} = {}\n```\n",
        alias.name,
        alias_rhs_text(working_set, alias)
    );
    let SyntaxShape::Sequence(sequence) = &alias.shape else {
        return out;
    };
    // The types it reads, each expanded once.
    let mut named = Vec::new();
    sequence.visit(&mut |element| {
        if let ElementKind::Hole(hole) = &element.kind {
            aliases_in(&hole.shape, &mut named);
        }
    });
    named.retain(|other| *other != id);
    named.dedup();
    for other in named {
        let other = working_set.get_type_alias(other);
        let text = alias_rhs_text(working_set, other);
        let _ = writeln!(out, "where `{}` = `{text}`\n", other.name);
    }
    let order = if unordered(sequence) {
        "any order: a repeated group of alternatives"
    } else {
        "in the order written"
    };
    let _ = write!(
        out,
        "---\nReads the characters of one word where a word is taken (a flag's value, a \
         positional, a hole), and whole words as a rest (`...name: {}`). Its parts come {order}.",
        alias.name
    );
    out
}

/// The aliases a type names, directly.
fn aliases_in(shape: &SyntaxShape, out: &mut Vec<TypeAliasId>) {
    match shape {
        SyntaxShape::TypeRef(id) => out.push(*id),
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => aliases_in(inner, out),
        SyntaxShape::Record(fields) => fields.iter().for_each(|(_, s)| aliases_in(s, out)),
        SyntaxShape::Sequence(sequence) => sequence.visit(&mut |element| {
            if let ElementKind::Hole(hole) = &element.kind {
                aliases_in(&hole.shape, out);
            }
        }),
        _ => {}
    }
}

/// Whether a sequence takes its parts in any order: `( a | b | … )*` alone.
fn unordered(sequence: &Sequence) -> bool {
    match sequence.branches.as_slice() {
        [branch] => match branch.elements.as_slice() {
            [element] => matches!(
                &element.kind,
                ElementKind::Group(group)
                    if matches!(group.repeat, Repeat::ZeroOrMore | Repeat::OneOrMore)
                        && group.body.branches.len() > 1
            ),
            _ => false,
        },
        _ => false,
    }
}

fn hover_source(
    working_set: &StateWorkingSet,
    source: &TableSource,
    keys: &[String],
    own: Option<&str>,
) -> String {
    let name = String::from_utf8_lossy(working_set.get_span_contents(source.table_span));
    let kind = match &source.table {
        TableRef::Provider(_) => "provider",
        TableRef::Const(_) => "const table",
        TableRef::Builtin(_) => "builtin table",
    };
    let mut out = format!("Source `{name}` ({kind})");
    let columns = table_columns(working_set, &source.table).unwrap_or_default();
    if !columns.is_empty() {
        out.push_str("\n\n```nu\n");
        let schema: Vec<String> = (columns.iter())
            .map(|(column, ty)| format!("{column}: {ty}"))
            .collect();
        let _ = writeln!(out, "table<{}>", schema.join(", "));
        out.push_str("```");
    }
    match &source.column {
        Some(column) => {
            let _ = write!(out, "\n\nOffers `{}`", column.item);
        }
        None => out.push_str("\n\nOffers its only column, or the one named like the hole"),
    }
    for fixed in &source.fixed {
        let _ = write!(
            out,
            ", where `{}` = `{}`",
            fixed.column.item, fixed.value.item
        );
    }
    out.push('.');
    // The offered column (the hole's own when none is named) and fixed columns don't join.
    let offered = source.column.as_ref().map(|c| c.item.as_str()).or(own);
    let joins: Vec<&str> = (columns.iter())
        .map(|(column, _)| column.as_str())
        .filter(|column| {
            Some(*column) != offered
                && !source
                    .fixed
                    .iter()
                    .any(|fixed| fixed.column.item == *column)
                && keys.iter().any(|key| key == column)
        })
        .collect();
    if !joins.is_empty() {
        let joins: Vec<String> = joins.iter().map(|join| format!("`{join}`")).collect();
        let _ = write!(
            out,
            "\n\nRows narrow to the values the line gives {}.",
            joins.join(", ")
        );
    }
    out
}

/// Which of the readings declared under `name` the hovered `decl` is, and how many there are.
fn reading_of(working_set: &StateWorkingSet, decl: &ExternDecl, name: &str) -> (usize, usize) {
    let Some(merged) = working_set
        .find_decl(name.as_bytes())
        .and_then(|decl_id| working_set.get_decl(decl_id).as_extern())
    else {
        return (1, 1);
    };
    if merged.readings.is_empty() {
        return (1, 1);
    }
    let target_span = decl.readings.first().map(|r| r.span);
    let index = target_span
        .and_then(|span| merged.readings.iter().position(|r| r.span == span))
        .unwrap_or(merged.readings.len() - 1);
    (index + 1, merged.readings.len())
}

fn hover_route(working_set: &StateWorkingSet, decl: &ExternDecl, name: &str) -> String {
    let words: Vec<&str> = (decl.route.iter())
        .filter_map(|part| match part {
            RoutePart::Word(word) => Some(word.item.as_str()),
            _ => None,
        })
        .collect();
    let mut out = format!("```nu\nextern \"{name}\"\n```\n---\n");
    let flags: Vec<String> = (decl.route.iter())
        .filter_map(|part| match part {
            RoutePart::Flag { flag, value } => Some(match value {
                Some(value) => format!("`{} {}`", flag.item, value.item),
                None => format!("`{}`", flag.item),
            }),
            _ => None,
        })
        .collect();
    let (reading, readings) = reading_of(working_set, decl, name);
    if !flags.is_empty() {
        let _ = write!(
            out,
            "Section of `{}`, opened by {}: its flags join the parent's once the line gives it.",
            words.join(" "),
            flags.join(" and ")
        );
    } else if let Some(RoutePart::Type(_)) = decl.route.first() {
        out.push_str("Section of a type, opened inside each of its instances.");
    } else if words.len() > 1 {
        let _ = write!(
            out,
            "Subcommand `{}` of `{}`.",
            words[words.len() - 1],
            words[..words.len() - 1].join(" ")
        );
    } else {
        let _ = write!(out, "Command `{}`.", words.join(" "));
    }
    if readings > 1 {
        let _ = write!(
            out,
            " Reading {reading} of {readings}: all readings stay live until the line rules one out."
        );
    }
    out.push_str(" Flags come in any order, positionals in sequence.");
    out
}

fn hover_flag(flag: &FlagSpec, description: &str) -> String {
    let mut out = format!("```nu\n{}\n```\n", flag.spellings().join(", "));
    if !description.is_empty() {
        let _ = writeln!(out, "{description}\n");
    }
    let mut notes = Vec::new();
    if flag.negatable.is_some() {
        notes.push("negatable: the last of the pair wins");
    }
    if flag.optional_attached.is_some() {
        notes.push("its value is optional and only `=`-attached");
    }
    if flag.repeatable.is_some() {
        notes.push("may be given more than once");
    }
    if flag.is_glued() {
        notes.push("its value is glued to its spelling");
    }
    if matches!(flag.value, FlagValue::Variadic(_)) {
        notes.push("takes words up to the next flag");
    }
    if !notes.is_empty() {
        let _ = write!(out, "---\n{}.", notes.join("; "));
    }
    out
}

/// Where `part` is defined.
pub(crate) fn definition(working_set: &StateWorkingSet, part: &Part) -> Option<Span> {
    match part {
        Part::Type(id) => Some(working_set.get_type_alias(*id).span),
        Part::Source { source, .. } => match &source.table {
            TableRef::Provider(decl_id) => {
                let block_id = working_set.get_decl(*decl_id).block_id()?;
                working_set.get_block(block_id).span
            }
            TableRef::Const(_) => {
                let name = working_set.get_span_contents(source.table_span);
                let var_id = working_set.find_variable(name)?;
                Some(working_set.get_variable(var_id).declaration_span)
            }
            TableRef::Builtin(_) => None,
        },
        Part::RouteFlag { parent, spelling } => working_set
            .get_decl(*parent)
            .as_extern()?
            .flag(spelling)
            .map(|flag| flag.span),
        Part::Route { .. } | Part::Flag { .. } => None,
    }
}
