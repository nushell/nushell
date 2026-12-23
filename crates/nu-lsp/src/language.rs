//! The completion language in the language server: what an `extern` or a `type` written in it
//! holds at a position, what hovering it says, and where its definition is.

use nu_parser::table_columns;
use nu_protocol::{
    Completion, DeclId, Element, ElementKind, ExternDecl, FlagSpec, FlagValue, Hole, OptionalValue,
    Repeat, RoutePart, Sequence, Span, SpellingPart, SyntaxShape, TableRef, TableSource, TypeAlias,
    TypeAliasId, TypeReference,
    ast::{Block, Call, Expr, path_at},
    engine::StateWorkingSet,
};
use std::fmt::Write;

/// Classified completion-language declaration call (`extern` or `type`).
pub(crate) enum LanguageCall<'a> {
    Extern {
        decl: &'a ExternDecl,
        body: Option<Span>,
    },
    Type {
        name_span: Span,
        id: TypeAliasId,
    },
}

/// Inspect `call` to see whether it is an `extern` or completion-syntax `type` declaration.
pub(crate) fn classify_call<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
) -> Option<LanguageCall<'a>> {
    let name = working_set.get_decl(call.decl_id).name();
    match name.strip_prefix("export ").unwrap_or(name) {
        "extern" => {
            let decl = call.positional_iter().find_map(|e| match &e.expr {
                Expr::ExternSignature(decl) => Some(decl.as_ref()),
                _ => None,
            })?;
            let body = call
                .positional_iter()
                .find(|e| matches!(e.expr, Expr::Block(_) | Expr::Closure(_)))
                .map(|e| e.span);
            Some(LanguageCall::Extern { decl, body })
        }
        "type" => {
            let name_span = call.positional_iter().next()?.span;
            let id = call.positional_iter().find_map(|e| match &e.expr {
                Expr::Keyword(kw) if kw.keyword.as_ref() == b"=" => match kw.expr.expr {
                    Expr::TypeAlias(id) => Some(id),
                    _ => None,
                },
                _ => None,
            })?;
            Some(LanguageCall::Type { name_span, id })
        }
        _ => None,
    }
}

/// Returns `Some(optional_body_span)` if `call` is a completion-language `extern` or `type`.
pub(crate) fn language_call(working_set: &StateWorkingSet, call: &Call) -> Option<Option<Span>> {
    match classify_call(working_set, call)? {
        LanguageCall::Extern { body, .. } => Some(body),
        LanguageCall::Type { id, .. } => working_set
            .get_type_alias(id)
            .shape
            .has_completion_syntax()
            .then_some(None),
    }
}

/// What the cursor rests on inside a completion-language `extern` or `type` declaration.
pub(crate) enum Part<'a> {
    Type(TypeAliasId),
    Source {
        source: Box<TableSource>,
        keys: Vec<String>,
        own: Option<String>,
    },
    RouteFlag {
        parent: DeclId,
        spelling: &'a str,
    },
    Route {
        decl: &'a ExternDecl,
        name: &'a str,
    },
    Flag {
        flag: &'a FlagSpec,
        description: &'a str,
    },
}

/// Resolve the completion-language [`Part`] at byte `at` in `block`, along with its span.
pub(crate) fn part_at<'a>(
    working_set: &'a StateWorkingSet,
    block: &'a Block,
    at: usize,
) -> Option<(Part<'a>, Span)> {
    let path = path_at(block, working_set, at);
    let call = path.iter().rev().find_map(|(_, e)| match &e.expr {
        Expr::Call(call) => Some(call.as_ref()),
        _ => None,
    })?;
    match classify_call(working_set, call)? {
        LanguageCall::Extern { decl, .. } => {
            let leaf = path.last()?.1;
            match &leaf.expr {
                Expr::ExternSignature(_) => decl.readings.iter().find_map(|reading| {
                    let mut keys = Vec::new();
                    collect_keys(working_set, &reading.elements, &mut keys, &mut Vec::new());
                    type_named_at(&reading.types, at).or_else(|| {
                        (reading.elements.iter()).find_map(|e| element_at(e, at, &keys))
                    })
                }),
                Expr::String(name) => route_at(working_set, decl, name, leaf.span, at),
                _ => None,
            }
        }
        LanguageCall::Type { name_span, id } => {
            if name_span.contains(at) {
                return Some((Part::Type(id), name_span));
            }
            let alias = working_set.get_type_alias(id);
            let mut keys = Vec::new();
            shape_keys(working_set, &alias.shape, &mut keys, &mut vec![id]);
            type_named_at(&alias.types, at).or_else(|| shape_at(&alias.shape, at, &keys, None))
        }
    }
}

/// The `type` named at `at`, where one of `types`, those a declaration names, is named there.
fn type_named_at<'a>(types: &[TypeReference], at: usize) -> Option<(Part<'a>, Span)> {
    (types.iter().find(|reference| reference.span.contains(at)))
        .map(|reference| (Part::Type(reference.id), reference.span))
}

fn collect_keys(
    ws: &StateWorkingSet,
    elements: &[Element],
    out: &mut Vec<String>,
    visited: &mut Vec<TypeAliasId>,
) {
    for element in elements {
        element.visit(&mut |el| match &el.kind {
            ElementKind::Hole(hole) => out.extend(hole.join_key().map(str::to_owned)),
            ElementKind::Flag(flag) => out.push(flag.name()),
            ElementKind::Spread(s) if !visited.contains(&s.item) => {
                visited.push(s.item);
                shape_keys(ws, &ws.get_type_alias(s.item).shape, out, visited);
            }
            _ => {}
        });
    }
}

fn shape_keys(
    ws: &StateWorkingSet,
    shape: &SyntaxShape,
    out: &mut Vec<String>,
    visited: &mut Vec<TypeAliasId>,
) {
    match shape {
        SyntaxShape::Sequence(seq) => {
            seq.branches
                .iter()
                .for_each(|b| collect_keys(ws, &b.elements, out, visited));
        }
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => {
            shape_keys(ws, inner, out, visited);
        }
        SyntaxShape::Record(fields) => fields.iter().for_each(|(k, fs)| {
            out.push(k.clone());
            shape_keys(ws, fs, out, visited);
        }),
        _ => {}
    }
}

fn sequence_at<'a>(seq: &'a Sequence, at: usize, keys: &[String]) -> Option<(Part<'a>, Span)> {
    seq.branches
        .iter()
        .flat_map(|b| &b.elements)
        .find_map(|el| element_at(el, at, keys))
}

fn hole_at<'a>(hole: &'a Hole, at: usize, keys: &[String]) -> Option<(Part<'a>, Span)> {
    shape_at(&hole.shape, at, keys, hole.join_key())
}

fn element_at<'a>(element: &'a Element, at: usize, keys: &[String]) -> Option<(Part<'a>, Span)> {
    if !element.span.contains(at) {
        return None;
    }
    match &element.kind {
        ElementKind::Hole(hole) => hole_at(hole, at, keys),
        ElementKind::Group(group) => sequence_at(&group.body, at, keys),
        ElementKind::Flag(flag) => {
            let in_spelling = flag.spelling.iter().find_map(|part| match part {
                SpellingPart::Hole(h) => hole_at(h, at, keys),
                SpellingPart::Text(_) => None,
            });
            let in_val = match &flag.value {
                FlagValue::Value(ty) | FlagValue::Variadic(ty) => {
                    shape_at(&ty.item, at, keys, Some(&flag.name()))
                }
                FlagValue::Words(holes) => holes.iter().find_map(|h| hole_at(h, at, keys)),
                FlagValue::Switch | FlagValue::Glued { .. } => None,
            };
            in_spelling.or(in_val).or_else(|| {
                flag.span.contains(at).then_some((
                    Part::Flag {
                        flag,
                        description: &element.description,
                    },
                    flag.span,
                ))
            })
        }
        ElementKind::Spread(_) | ElementKind::Literal(_) | ElementKind::Terminator => None,
    }
}

/// What `shape` holds at `at`: a source it names. The `type`s it names are found by where they
/// are named (see [`type_named_at`]).
fn shape_at<'a>(
    shape: &'a SyntaxShape,
    at: usize,
    keys: &[String],
    own: Option<&str>,
) -> Option<(Part<'a>, Span)> {
    match shape {
        SyntaxShape::WithCompletion(inner, comp) => {
            if !comp.span.contains(at) {
                return shape_at(inner, at, keys, own);
            }
            let source = match &comp.item {
                Completion::Table(src) => src.clone(),
                Completion::Command(decl_id) => Box::new(TableSource {
                    table: TableRef::Provider(*decl_id),
                    table_span: Span::new(comp.span.start + 1, comp.span.end),
                    var_id: None,
                    column: None,
                    fixed: Vec::new(),
                }),
                _ => return None,
            };
            let table_span = source.table_span;
            Some((
                Part::Source {
                    source,
                    keys: keys.to_vec(),
                    own: own.map(str::to_owned),
                },
                table_span,
            ))
        }
        SyntaxShape::List(inner) => shape_at(inner, at, keys, own),
        SyntaxShape::Record(fields) => fields
            .iter()
            .find_map(|(k, fs)| shape_at(fs, at, keys, Some(k))),
        SyntaxShape::Sequence(seq) => sequence_at(seq, at, keys),
        _ => None,
    }
}

fn route_words(route: &[RoutePart]) -> Vec<&str> {
    route
        .iter()
        .filter_map(|p| match p {
            RoutePart::Word(w) => Some(w.item.as_str()),
            _ => None,
        })
        .collect()
}

fn route_at<'a>(
    working_set: &StateWorkingSet,
    decl: &'a ExternDecl,
    name: &'a str,
    span: Span,
    at: usize,
) -> Option<(Part<'a>, Span)> {
    for part in &decl.route {
        if let RoutePart::Flag { flag, .. } = part
            && flag.span.contains(at)
        {
            let parent = working_set.find_decl(route_words(&decl.route).join(" ").as_bytes())?;
            return Some((
                Part::RouteFlag {
                    parent,
                    spelling: &flag.item,
                },
                flag.span,
            ));
        }
    }
    Some((Part::Route { decl, name }, span))
}

/// Format hover Markdown for `part`.
pub(crate) fn hover(working_set: &StateWorkingSet, part: &Part<'_>) -> String {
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
                .map_or_else(|| (*spelling).to_owned(), |f| f.text());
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
    if let SyntaxShape::Sequence(seq) = &alias.shape {
        return String::from_utf8_lossy(working_set.get_span_contents(seq.span)).into_owned();
    }
    String::from_utf8_lossy(working_set.get_span_contents(alias.span))
        .split_once('=')
        .map_or_else(|| alias.shape.to_string(), |(_, rhs)| rhs.trim().to_owned())
}

fn hover_type(working_set: &StateWorkingSet, id: TypeAliasId) -> String {
    let alias = working_set.get_type_alias(id);
    let mut out = format!(
        "```nu\ntype {} = {}\n```\n",
        alias.name,
        alias_rhs_text(working_set, alias)
    );
    if !alias.description.is_empty() {
        let _ = writeln!(out, "{}\n", alias.description);
    }
    let SyntaxShape::Sequence(seq) = &alias.shape else {
        return out;
    };
    let (mut named, mut is_mixin) = (Vec::new(), false);
    seq.visit(&mut |el| match &el.kind {
        ElementKind::Hole(h) => aliases_in(&h.shape, &mut named),
        ElementKind::Spread(s) => {
            is_mixin = true;
            named.push(s.item);
        }
        ElementKind::Flag(_) => is_mixin = true,
        _ => {}
    });
    named.retain(|other| *other != id);
    named.dedup();
    for other in named.into_iter().map(|oid| working_set.get_type_alias(oid)) {
        let _ = writeln!(
            out,
            "where `{}` = `{}`\n",
            other.name,
            alias_rhs_text(working_set, other)
        );
    }
    if is_mixin {
        let _ = write!(
            out,
            "---\nSpliced in place with `...{}` to share its flags and parameters across `extern` and `type` declarations.",
            alias.name
        );
    } else {
        let unordered = matches!(seq.branches.as_slice(), [b] if matches!(
            b.elements.as_slice(),
            [Element { kind: ElementKind::Group(g), .. }]
                if matches!(g.repeat, Repeat::ZeroOrMore | Repeat::OneOrMore) && g.body.branches.len() > 1
        ));
        let order = if unordered {
            "any order: a repeated group of alternatives"
        } else {
            "in the order written"
        };
        let _ = write!(
            out,
            "---\nReads the characters of one word where a word is taken (a flag's value, a positional, a hole), and whole words as a rest (`...name: {}`). Its parts come {order}.",
            alias.name
        );
    }
    out
}

fn aliases_in(shape: &SyntaxShape, out: &mut Vec<TypeAliasId>) {
    match shape {
        SyntaxShape::TypeRef(id) => out.push(*id),
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => aliases_in(inner, out),
        SyntaxShape::Record(fields) => fields.iter().for_each(|(_, s)| aliases_in(s, out)),
        SyntaxShape::Sequence(seq) => seq.visit(&mut |el| match &el.kind {
            ElementKind::Hole(h) => aliases_in(&h.shape, out),
            ElementKind::Spread(s) => out.push(s.item),
            _ => {}
        }),
        _ => {}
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
        let schema: Vec<String> = columns.iter().map(|(c, ty)| format!("{c}: {ty}")).collect();
        let _ = write!(out, "\n\n```nu\ntable<{}>\n```", schema.join(", "));
    }
    match &source.column {
        Some(col) => {
            let _ = write!(out, "\n\nOffers `{}`", col.item);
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
    let offered = source.column.as_ref().map(|c| c.item.as_str()).or(own);
    let joins: Vec<String> = columns
        .iter()
        .map(|(c, _)| c.as_str())
        .filter(|&col| {
            Some(col) != offered
                && !source.fixed.iter().any(|f| f.column.item == col)
                && keys.iter().any(|k| k == col)
        })
        .map(|j| format!("`{j}`"))
        .collect();
    if !joins.is_empty() {
        let _ = write!(
            out,
            "\n\nRows narrow to the values the line gives {}.",
            joins.join(", ")
        );
    }
    out
}

fn hover_route(working_set: &StateWorkingSet, decl: &ExternDecl, name: &str) -> String {
    let words = route_words(&decl.route);
    let mut out = format!("```nu\nextern \"{name}\"\n```\n---\n");
    let flags: Vec<String> = decl
        .route
        .iter()
        .filter_map(|p| match p {
            RoutePart::Flag {
                flag,
                value: Some(v),
            } => Some(format!("`{} {}`", flag.item, v.item)),
            RoutePart::Flag { flag, value: None } => Some(format!("`{}`", flag.item)),
            _ => None,
        })
        .collect();
    let (reading, readings) = working_set
        .find_decl(name.as_bytes())
        .and_then(|id| working_set.get_decl(id).as_extern())
        .filter(|m| !m.readings.is_empty())
        .map_or((1, 1), |m| {
            let idx = decl
                .readings
                .first()
                .and_then(|r| m.readings.iter().position(|mr| mr.span == r.span))
                .unwrap_or(m.readings.len() - 1);
            (idx + 1, m.readings.len())
        });
    if !flags.is_empty() {
        let _ = write!(
            out,
            "Section of `{}`, opened by {}: its flags join the parent's once the line gives it.",
            words.join(" "),
            flags.join(" and ")
        );
    } else if let [parents @ .., sub] = words.as_slice()
        && !parents.is_empty()
    {
        let _ = write!(out, "Subcommand `{sub}` of `{}`.", parents.join(" "));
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
    let notes: Vec<&str> = [
        (
            flag.negation.is_some(),
            "negatable: the last of the pair wins",
        ),
        (
            flag.optional
                .is_some_and(|o| o.item == OptionalValue::Attached),
            "its value is optional and only `=`-attached",
        ),
        (
            flag.optional.is_some_and(|o| o.item == OptionalValue::Next),
            "its value is optional: attached, or the next word unless that is a flag",
        ),
        (flag.repeatable.is_some(), "may be given more than once"),
        (flag.is_glued(), "its value is glued to its spelling"),
        (
            matches!(flag.value, FlagValue::Variadic(_)),
            "takes words up to the next flag",
        ),
    ]
    .into_iter()
    .filter_map(|(cond, msg)| cond.then_some(msg))
    .collect();
    if !notes.is_empty() {
        let _ = write!(out, "---\n{}.", notes.join("; "));
    }
    out
}

/// Definition [`Span`] for go-to-definition on `part`.
pub(crate) fn definition(working_set: &StateWorkingSet, part: &Part<'_>) -> Option<Span> {
    match part {
        Part::Type(id) => Some(working_set.get_type_alias(*id).span),
        Part::Source { source, .. } => match &source.table {
            TableRef::Provider(id) => {
                working_set
                    .get_block(working_set.get_decl(*id).block_id()?)
                    .span
            }
            TableRef::Const(_) => {
                let id =
                    working_set.find_variable(working_set.get_span_contents(source.table_span))?;
                Some(working_set.get_variable(id).declaration_span)
            }
            TableRef::Builtin(_) => None,
        },
        Part::RouteFlag { parent, spelling } => working_set
            .get_decl(*parent)
            .as_extern()?
            .flag(spelling)
            .map(|f| f.span),
        Part::Route { .. } | Part::Flag { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A type is found where it is named, in a record's field or a list, and nothing is found
    /// between the names.
    #[test]
    fn nested_record_type_references_resolve_at_their_own_spans() {
        let src = "type Left = [\"a\"]\ntype Right = [\"b\"]\nextern p [x: record<é: Left, b: list<Right>>]";
        let engine_state = nu_cmd_lang::create_default_context();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let base = working_set.next_span_start();
        let block = nu_parser::parse(&mut working_set, None, src.as_bytes(), false);
        let named = |text: &str| {
            let at = base + src.rfind(text).expect("in the source");
            match part_at(&working_set, &block, at) {
                Some((Part::Type(id), _)) => Some(working_set.get_type_alias(id).name.clone()),
                _ => None,
            }
        };
        for (text, expected) in [
            ("Left", Some("Left")),
            ("Right", Some("Right")),
            ("é", None),
            (", b", None),
        ] {
            assert_eq!(named(text).as_deref(), expected, "{text}");
        }
    }
}
