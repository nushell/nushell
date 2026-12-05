//! Entry points: extern bodies (parsed directly into [`ExternDecl`]) and route names.

use super::Level;
use crate::parse_shape_specs::{
    Reader, resolve_for_signature, resolves_to_sequence, shape_completion,
};
use nu_protocol::{
    Completion, Element, ElementKind, ExternDecl, Flag, FlagSpec, FlagValue, Hole, ParseError,
    PositionalArg, RoutePart, Signature, Span, Spanned, SyntaxShape, engine::StateWorkingSet,
};

/// The shape Nushell gives an extern's word of this type: an ordinary type's, and `string` for
/// everything the completion language reads inside a word (sequences, `list<T>`, `record<…>`).
pub(crate) fn word_shape(working_set: &StateWorkingSet, shape: &SyntaxShape) -> SyntaxShape {
    match resolve_for_signature(working_set, shape) {
        // In an extern's word, `list<T>` and `record<…>` are `a,b` and `k=v`: one string.
        SyntaxShape::List(_) | SyntaxShape::Record(_) | SyntaxShape::Table(_) => {
            SyntaxShape::String
        }
        shape => shape,
    }
}

/// Parse an `extern` body, the text between its brackets, directly into an [`ExternDecl`].
///
/// The whole body, with every spelling and group, is kept on the declaration's single reading; it
/// is checked as a whole by [`super::check_declaration`] once the extern's route is known.
pub(crate) fn parse_extern_signature(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Box<ExternDecl> {
    let mut reader = Reader::new(working_set, span);
    let sequence = reader.parse_sequence(None, Level::Extern);
    if sequence.branches.len() > 1 {
        working_set.error(ParseError::InvalidSequence(
            "Alternatives at the top of an extern".into(),
            sequence.span,
            "the body is one sequence".into(),
            Some(
                "group them, `( a | b )`, or declare the same name again for another reading"
                    .into(),
            ),
        ));
    }
    let body: Vec<Element> = sequence
        .branches
        .into_iter()
        .flat_map(|branch| branch.elements)
        .collect();

    let mut after_terminator = false;
    let mut saw_optional = false;
    for element in &body {
        match &element.kind {
            ElementKind::Hole(hole) => {
                let Some(name) = &hole.name else {
                    working_set.error(ParseError::InvalidSequence(
                        "A positional of an extern needs a name".into(),
                        element.span,
                        "no name".into(),
                        Some("write `name: TYPE`".into()),
                    ));
                    continue;
                };
                if !hole.rest {
                    if hole.optional || after_terminator {
                        saw_optional = true;
                    } else if saw_optional {
                        working_set.error(ParseError::RequiredAfterOptional(
                            name.item.clone(),
                            element.span,
                        ));
                    }
                }
            }
            ElementKind::Terminator => after_terminator = true,
            _ => {}
        }
    }

    Box::new(ExternDecl::new(String::new(), vec![], body))
}

/// Project an `extern` reading's body elements onto a [`Signature`] using `resolve` for shapes
/// and completions.
pub(crate) fn project_elements(
    elements: &[Element],
    signature: &mut Signature,
    resolve: impl Fn(&SyntaxShape) -> (SyntaxShape, Option<Completion>),
) {
    let mut after_terminator = false;
    for element in elements {
        match &element.kind {
            ElementKind::Hole(hole) => {
                project_positional(element, hole, after_terminator, signature, &resolve);
            }
            ElementKind::Flag(_) | ElementKind::Group(_) => element.visit(&mut |element| {
                if let ElementKind::Flag(flag) = &element.kind {
                    project_flag(flag, &element.description, signature, &resolve);
                }
            }),
            ElementKind::Terminator => after_terminator = true,
            ElementKind::Literal(_) | ElementKind::BackRef(_) => {}
        }
    }
}

/// Project an `extern` reading's elements onto `signature` with a [`StateWorkingSet`] (for an
/// `extern` declared with a custom body block).
pub(crate) fn project_elements_with_working_set(
    working_set: &StateWorkingSet,
    elements: &[Element],
    signature: &mut Signature,
) {
    project_elements(elements, signature, |shape| {
        (
            word_shape(working_set, shape),
            shape_completion(working_set, shape),
        )
    });
}

fn project_positional(
    element: &Element,
    hole: &Hole,
    after_terminator: bool,
    signature: &mut Signature,
    resolve: &impl Fn(&SyntaxShape) -> (SyntaxShape, Option<Completion>),
) {
    let Some(name) = &hole.name else {
        return;
    };
    let (shape, completion) = resolve(&hole.shape);
    let positional = PositionalArg {
        name: name.item.clone(),
        desc: element.description.clone(),
        shape,
        completion,
        var_id: None,
        default_value: None,
    };
    if hole.rest {
        // A program may read several runs of words (`find [...start: path, ...expr: find-expr]`);
        // Nushell's signature has room for the first, and passes the rest along with it.
        if signature.rest_positional.is_none() {
            signature.rest_positional = Some(positional);
        }
    } else if hole.optional || after_terminator {
        // After a literal `--` the program reads positionals of a reading of its own (`git
        // checkout [branch] -- paths`), which Nushell's signature can't tell apart.
        signature.optional_positional.push(positional);
    } else {
        signature.required_positional.push(positional);
    }
}

fn project_flag(
    flag: &FlagSpec,
    description: &str,
    signature: &mut Signature,
    resolve: &impl Fn(&SyntaxShape) -> (SyntaxShape, Option<Completion>),
) {
    if flag.is_glued() || flag.optional_attached.is_some() {
        return;
    }
    let (arg, completion) = match &flag.value {
        FlagValue::Switch => (None, None),
        FlagValue::Value(shape) => {
            let (s, c) = resolve(&shape.item);
            (Some(s), c)
        }
        FlagValue::Glued { .. } | FlagValue::Variadic(_) | FlagValue::Words(_) => return,
    };
    let text = flag.leading_text();
    let mut named = Flag::new(String::new());
    named.desc = description.to_string();
    named.arg = arg;
    named.completion = completion;
    if let Some(long) = text.strip_prefix("--") {
        named.long = long.to_string();
        named.short = flag.short.as_ref().map(|short| short.item);
        signature.named.push(named);
        if flag.negatable.is_some() {
            signature
                .named
                .push(Flag::new(format!("no-{long}")).desc(description));
        }
    } else if let Some(short) = text.strip_prefix('-')
        && let [letter] = short.chars().collect::<Vec<_>>().as_slice()
    {
        named.short = Some(*letter);
        signature.named.push(named);
    }
}

/// Parse an `extern`'s name as a route: command and subcommand words, then flags of the parent
/// with an optional literal value, `<name: TYPE>` holes, and `--`. A first word that names a
/// sequence `type` (or a predeclared `type` not shadowed by a command) scopes the section to that
/// type.
///
/// `span` is the span of the name as written, quotes included.
pub(crate) fn parse_route(working_set: &mut StateWorkingSet, span: Span) -> Vec<RoutePart> {
    let bytes = working_set.get_span_contents(span);
    let span = if matches!(bytes.first(), Some(b'"' | b'\'' | b'`')) && bytes.len() >= 2 {
        Span::new(span.start + 1, span.end - 1)
    } else {
        span
    };
    let mut reader = Reader::new(working_set, span);
    let mut route = vec![];
    loop {
        reader.skip_whitespace();
        let Some(byte) = reader.peek() else {
            break;
        };
        let start = reader.pos;
        if byte == b'<' {
            let (inner_end, end) = reader.bracket_bounds(start, ">");
            let inner_start = start + 1;
            let inner = Span::new(
                reader.base + inner_start,
                reader.base + inner_end.max(inner_start),
            );
            let mut inner_reader = Reader::new(reader.working_set, inner);
            inner_reader.skip_whitespace();
            match inner_reader.parse_element(Level::Nested) {
                Some(Element {
                    kind: ElementKind::Hole(hole),
                    ..
                }) if hole.name.is_some() => route.push(RoutePart::Hole {
                    hole,
                    span: reader.span(start, end),
                }),
                _ => {
                    let span = reader.span(start, end);
                    reader.working_set.error(ParseError::InvalidSequence(
                        "Expected `<name: TYPE>` in a route".into(),
                        span,
                        "not a named hole".into(),
                        None,
                    ));
                }
            }
            reader.pos = end;
            continue;
        }
        while reader
            .peek()
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            reader.pos += 1;
        }
        let word = reader.spanned(start, reader.pos);
        if word.item == "--" {
            route.push(RoutePart::Terminator(word.span));
        } else if !route.is_empty() && word.item.starts_with(['-', '+', '/']) {
            route.push(RoutePart::Flag {
                flag: word,
                value: None,
            });
        } else if let Some(RoutePart::Flag {
            value: value @ None,
            ..
        }) = route.last_mut()
        {
            *value = Some(word);
        } else if route.is_empty()
            && let Some(id) = find_route_type(reader.working_set, word.item.as_bytes())
        {
            route.push(RoutePart::Type(Spanned {
                item: id,
                span: word.span,
            }));
        } else {
            route.push(RoutePart::Word(word));
        }
    }
    route
}

/// If the first word of a route names a sequence `type` (or a predeclared `type` in the same
/// block when no command of that name exists), return its [`TypeAliasId`].
fn find_route_type(working_set: &StateWorkingSet, name: &[u8]) -> Option<nu_protocol::TypeAliasId> {
    if let Some(id) = working_set.find_type_alias(name)
        && resolves_to_sequence(working_set, &working_set.get_type_alias(id).shape)
    {
        return Some(id);
    }
    if working_set.find_decl(name).is_none()
        && let Some((id, _)) = working_set.find_type_predecls(name).next()
    {
        return Some(id);
    }
    None
}
