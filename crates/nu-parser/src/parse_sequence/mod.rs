//! The completion language: `extern` bodies, sequences, signature projection, and route names.
//!
//! An `extern` body and bracketed `[ … ]` sequences are read here into the [`Sequence`] AST of
//! `nu_protocol`, keeping the span of every part. Type annotations and `@source`s are parsed by
//! [`crate::parse_shape_specs`].

mod check;
mod reader;

use check::{ParentFlagKind, classify_parent_route_flag};
pub use check::{WorkingSetCatalog, head_stem};
pub(crate) use check::{
    check_declaration, check_route_flags, check_type_alias_spreads,
    collect_type_alias_spread_errors, lists_parameters, non_sequence_spread_error,
    parameters_in_word, report_unique_errors, sequence_of_type_alias, spread_kind_error,
    type_alias_reaches_predeclared,
};

use crate::{
    known_external::push_unique_projected_flag,
    parse_shape_specs::{Reader, resolve_for_signature, shape_completion, unescape_double_quoted},
};
use nu_protocol::{
    Element, ElementKind, ExternDecl, Flag, FlagSpec, FlagValue, ParseError, PositionalArg, Repeat,
    RoutePart, Sequence, Signature, Span, Spanned, Spreads, SyntaxShape, TypeAliasId,
    engine::StateWorkingSet,
};
use std::sync::Arc;

/// What an element is part of, which decides what a bare word means: the words of a call, or
/// one word.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    /// Among parameters: an extern's body, a `type` written `( … )`, a flag's words, and the
    /// groups in them. A bare word is an untyped positional, as in a signature; a quoted word
    /// that begins with dashes and a name is a flag; `name?:`, `...name:` and `--` are allowed.
    Params,
    /// Inside one word: a `[ … ]` and the groups in it. A bare word is a type, so `TYPE` alone is
    /// an anonymous hole, and quoted text is the text.
    Word,
}

pub(crate) fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') || !byte.is_ascii()
}

pub(crate) fn is_separator(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == b','
}

/// Whether a word ends an element: a separator, or a closer of the enclosing group.
pub(crate) fn ends_word(byte: Option<u8>) -> bool {
    byte.is_none_or(|byte| is_separator(byte) || matches!(byte, b')' | b']' | b'|'))
}

/// A comment-only line that starts like a flag or rest parameter is a commented-out parameter,
/// so it describes nothing (as in a `def` signature).
pub(super) fn is_commented_out_parameter(comment: &str) -> bool {
    ["--", "-", "..."].iter().any(|prefix| {
        comment
            .strip_prefix(prefix)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| c.is_alphabetic() || c == '$' || c == '_')
    })
}

/// The shape Nushell gives an extern's word of this type: an ordinary type's, and `string` for
/// everything the completion language reads inside a word (sequences, `list<T>`, `record<…>`).
pub(crate) fn word_shape(working_set: &StateWorkingSet, shape: &SyntaxShape) -> SyntaxShape {
    match resolve_for_signature(working_set, shape) {
        SyntaxShape::List(_) | SyntaxShape::Record(_) | SyntaxShape::Table(_) => {
            SyntaxShape::String
        }
        shape => shape,
    }
}

/// Parse an `extern` body, the text between its brackets, directly into an [`ExternDecl`].
///
/// The whole body, with every spelling and group, is kept on the declaration's single reading; it
/// is checked as a whole by [`check_declaration`] once the extern's route is known.
pub(crate) fn parse_extern_signature(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Arc<ExternDecl> {
    let mut reader = Reader::new(working_set, span);
    let sequence = reader.parse_sequence(None, Level::Params);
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

    let errors = check_extern_positionals(working_set, &body, true);
    report_unique_errors(working_set, errors);

    Arc::new(ExternDecl::new(String::new(), vec![], body))
}

/// Validate top-level positional ordering (`RequiredAfterOptional` and named extern holes),
/// splicing `...type` sequence spreads without conflating disjoint alternation branches.
pub(super) fn check_extern_positionals(
    working_set: &StateWorkingSet,
    elements: &[Element],
    check_unnamed: bool,
) -> Vec<ParseError> {
    let resolve = |id| sequence_of_type_alias(working_set, id);
    let mut check = PositionalCheck {
        spreads: Spreads::new(&resolve),
        errors: Vec::new(),
    };
    if check_unnamed {
        let unnamed = elements
            .iter()
            .filter(|e| matches!(&e.kind, ElementKind::Hole(hole) if hole.name.is_none()));
        check.errors.extend(unnamed.map(|element| {
            ParseError::InvalidSequence(
                "A positional of an extern needs a name".into(),
                element.span,
                "no name".into(),
                Some("write `name: TYPE`".into()),
            )
        }));
    }
    check.elements(elements, &mut Order::default(), None);
    let first_spread = elements
        .iter()
        .find(|e| matches!(e.kind, ElementKind::Spread(_)));
    if check.spreads.cut()
        && let Some(spread) = first_spread
    {
        check.errors.push(ParseError::InvalidSequence(
            "Spreads that expand too far".into(),
            spread.span,
            format!("more than {} `...type` spreads in all", Spreads::BUDGET),
            Some("spread each type once, or group the spreads a type repeats".into()),
        ));
    }
    check.errors
}

/// Where the positionals read so far leave the next one: after `--` every positional is
/// optional, and a required positional after an optional one is an error.
#[derive(Clone, Copy, Default)]
struct Order {
    after_terminator: bool,
    saw_optional: bool,
}

/// The check of an extern's positional order, across its groups and spreads.
struct PositionalCheck<'r, 's> {
    spreads: Spreads<'r, 's>,
    errors: Vec<ParseError>,
}

impl PositionalCheck<'_, '_> {
    /// Check `elements` from `order`. Inside a spread, an error is reported at the spread
    /// (`at`), since the element itself is written in the type.
    fn elements(&mut self, elements: &[Element], order: &mut Order, at: Option<Span>) {
        for element in elements {
            match &element.kind {
                ElementKind::Hole(hole) => {
                    let Some(name) = hole.name.as_ref().filter(|_| !hole.rest) else {
                        continue;
                    };
                    if hole.optional || order.after_terminator {
                        order.saw_optional = true;
                    } else if order.saw_optional {
                        self.errors.push(ParseError::RequiredAfterOptional(
                            name.item.clone(),
                            at.unwrap_or(element.span),
                        ));
                    }
                }
                ElementKind::Group(group) if !order.after_terminator => match group.repeat {
                    Repeat::Once => self.sequence(&group.body, order, at),
                    Repeat::Optional => {
                        let mut inner = Order {
                            saw_optional: false,
                            ..*order
                        };
                        self.sequence(&group.body, &mut inner, at);
                    }
                    Repeat::ZeroOrMore | Repeat::OneOrMore => {}
                },
                ElementKind::Spread(spread) => {
                    if let Some(seq) = self.spreads.enter(spread.item) {
                        self.sequence(seq, order, at.or(Some(spread.span)));
                        self.spreads.leave();
                    }
                }
                ElementKind::Terminator => order.after_terminator = true,
                _ => {}
            }
        }
    }

    /// Check a sequence: one branch goes on from `order`; of several, each starts from it, the
    /// first error of any is kept, and what all (or any) of them leave carries on.
    fn sequence(&mut self, seq: &Sequence, order: &mut Order, at: Option<Span>) {
        if let [branch] = seq.branches.as_slice() {
            return self.elements(&branch.elements, order, at);
        }
        let (entry, first_error) = (*order, self.errors.len());
        let mut all_terminated = !seq.branches.is_empty();
        for branch in &seq.branches {
            let mut branch_order = entry;
            self.elements(&branch.elements, &mut branch_order, at);
            self.errors.truncate(first_error + 1);
            all_terminated &= branch_order.after_terminator;
            order.saw_optional |= !entry.saw_optional && branch_order.saw_optional;
        }
        order.after_terminator |= all_terminated;
    }
}

#[derive(Default)]
struct ProjectedPos {
    slots: Vec<(PositionalArg, bool)>,
    rest: Option<PositionalArg>,
}

/// Project an `extern` reading's elements onto `signature` with a [`StateWorkingSet`],
/// recursively splicing any `...type-name` sequence spreads and deduplicating projected flags.
pub(crate) fn project_elements_with_working_set(
    working_set: &StateWorkingSet,
    elements: &[Element],
    signature: &mut Signature,
) {
    let resolve = |id| sequence_of_type_alias(working_set, id);
    let mut projection = Projection {
        working_set,
        spreads: Spreads::new(&resolve),
        signature,
    };
    let mut pos = ProjectedPos::default();
    projection.elements(elements, &mut false, &mut pos);
    let signature = projection.signature;
    if pos.rest.is_some() && signature.rest_positional.is_none() {
        signature.rest_positional = pos.rest;
    }
    let mut seen_optional = !signature.optional_positional.is_empty();
    for (arg, is_required) in pos.slots {
        if is_required && !seen_optional {
            signature.required_positional.push(arg);
        } else {
            seen_optional = true;
            signature.optional_positional.push(arg);
        }
    }
}

/// The projection of an extern's elements onto a signature, across its groups and spreads.
struct Projection<'p, 'r, 's> {
    working_set: &'s StateWorkingSet<'s>,
    spreads: Spreads<'r, 's>,
    signature: &'p mut Signature,
}

impl Projection<'_, '_, '_> {
    fn elements(
        &mut self,
        elements: &[Element],
        after_terminator: &mut bool,
        pos: &mut ProjectedPos,
    ) {
        for element in elements {
            match &element.kind {
                ElementKind::Hole(hole) => {
                    let Some(name) = &hole.name else {
                        continue;
                    };
                    let positional = PositionalArg {
                        name: name.item.clone(),
                        desc: element.description.clone(),
                        shape: word_shape(self.working_set, &hole.shape),
                        completion: shape_completion(self.working_set, &hole.shape),
                        var_id: None,
                        default_value: None,
                    };
                    if hole.rest {
                        // Keep the first rest positional; subsequent rest runs ride along with it.
                        if pos.rest.is_none() && self.signature.rest_positional.is_none() {
                            pos.rest = Some(positional);
                        }
                    } else {
                        pos.slots
                            .push((positional, !hole.optional && !*after_terminator));
                    }
                }
                ElementKind::Flag(flag) => {
                    project_flag(self.working_set, flag, &element.description, self.signature);
                }
                ElementKind::Group(group) => match group.repeat {
                    Repeat::Once | Repeat::Optional => {
                        self.sequence(&group.body, group.repeat, after_terminator, pos)
                    }
                    Repeat::ZeroOrMore | Repeat::OneOrMore => {
                        let (working_set, signature) = (self.working_set, &mut *self.signature);
                        element.visit_with(&mut self.spreads, &mut |el| {
                            if let ElementKind::Flag(flag) = &el.kind {
                                project_flag(working_set, flag, &el.description, signature);
                            }
                        });
                    }
                },
                ElementKind::Spread(spread) => {
                    if let Some(seq) = self.spreads.enter(spread.item) {
                        self.sequence(seq, Repeat::Once, after_terminator, pos);
                        self.spreads.leave();
                    }
                }
                ElementKind::Terminator => *after_terminator = true,
                ElementKind::Literal(_) => {}
            }
        }
    }

    /// Project a sequence. The branches of an alternation (or an optional group) are merged
    /// slot by slot, a slot required as far as every branch requires it.
    fn sequence(
        &mut self,
        seq: &Sequence,
        repeat: Repeat,
        after_terminator: &mut bool,
        pos: &mut ProjectedPos,
    ) {
        let optional = repeat == Repeat::Optional;
        if let ([branch], false) = (seq.branches.as_slice(), optional) {
            return self.elements(&branch.elements, after_terminator, pos);
        }
        let branch_results: Vec<(ProjectedPos, bool)> = seq
            .branches
            .iter()
            .map(|branch| {
                let (mut term, mut branch_pos) = (*after_terminator, ProjectedPos::default());
                self.elements(&branch.elements, &mut term, &mut branch_pos);
                (branch_pos, term)
            })
            .collect();

        if !optional && !branch_results.is_empty() && branch_results.iter().all(|(_, t)| *t) {
            *after_terminator = true;
        }
        if pos.rest.is_none() && self.signature.rest_positional.is_none() {
            pos.rest = branch_results.iter().find_map(|(bp, _)| bp.rest.clone());
        }

        let min_req = if optional {
            0
        } else {
            branch_results
                .iter()
                .map(|(bp, _)| bp.slots.iter().take_while(|(_, req)| *req).count())
                .min()
                .unwrap_or(0)
        };
        let max_slots = branch_results
            .iter()
            .map(|(bp, _)| bp.slots.len())
            .max()
            .unwrap_or(0);

        for slot_idx in 0..max_slots {
            let candidates: Vec<&PositionalArg> = branch_results
                .iter()
                .filter_map(|(bp, _)| bp.slots.get(slot_idx).map(|(arg, _)| arg))
                .collect();
            if let Some(merged) = merge_projected_positionals(&candidates) {
                pos.slots.push((merged, slot_idx < min_req));
            }
        }
    }
}

fn merge_projected_positionals(candidates: &[&PositionalArg]) -> Option<PositionalArg> {
    let first = *candidates.first()?;
    if candidates.len() == 1 {
        return Some(first.clone());
    }
    let mut names: Vec<&str> = Vec::new();
    let mut descs: Vec<&str> = Vec::new();
    let mut shapes: Vec<SyntaxShape> = Vec::new();
    let mut any_shape = false;
    for cand in candidates {
        if !names.contains(&cand.name.as_str()) {
            names.push(&cand.name);
        }
        if !cand.desc.is_empty() && !descs.contains(&cand.desc.as_str()) {
            descs.push(&cand.desc);
        }
        if cand.shape == SyntaxShape::Any {
            any_shape = true;
        } else if !shapes.contains(&cand.shape) {
            shapes.push(cand.shape.clone());
        }
    }
    let shape = if any_shape || shapes.is_empty() {
        SyntaxShape::Any
    } else if shapes.len() == 1 {
        shapes.remove(0)
    } else {
        SyntaxShape::OneOf(shapes)
    };
    let completion = first
        .completion
        .as_ref()
        .filter(|c| {
            candidates
                .iter()
                .all(|cand| cand.completion.as_ref() == Some(*c))
        })
        .cloned();
    Some(PositionalArg {
        name: names.join("|"),
        desc: descs.join(" / "),
        shape,
        completion,
        var_id: None,
        default_value: None,
    })
}

fn project_flag(
    working_set: &StateWorkingSet,
    flag: &FlagSpec,
    description: &str,
    signature: &mut Signature,
) {
    // A value that may be left out (`--color[=]: T`, `--bin?: T`) is shown as the flag's value:
    // a known external's calls are read as written, so the signature only says what it takes. So
    // is one glued to a long name, `--language=<lang>: T`; other glued spellings are no flag of
    // nushell's to show.
    let text = flag.leading_text();
    let value = match &flag.value {
        FlagValue::Switch if !flag.is_glued() => None,
        FlagValue::Value(shape) if !flag.is_glued() => Some(&shape.item),
        FlagValue::Glued { .. } if text.starts_with("--") && text.ends_with(['=', ':']) => {
            flag.value_hole().map(|hole| &hole.shape)
        }
        _ => return,
    };
    let text = text.trim_end_matches(['=', ':']);
    let arg = value.map(|shape| word_shape(working_set, shape));
    let completion = value.and_then(|shape| shape_completion(working_set, shape));
    let mut named = Flag::new(String::new());
    named.desc = description.to_string();
    named.arg = arg;
    named.completion = completion;
    if let Some(long) = text.strip_prefix("--") {
        named.long = long.to_string();
        named.short = flag.short.as_ref().map(|short| short.item);
        push_unique_projected_flag(signature, named);
        if let Some(negated) = flag.negated() {
            push_unique_projected_flag(
                signature,
                Flag::new(negated.trim_start_matches('-')).desc(description),
            );
        }
    } else if let Some(short) = text.strip_prefix('-') {
        let mut chars = short.chars();
        if let (Some(letter), None) = (chars.next(), chars.next()) {
            named.short = Some(letter);
            push_unique_projected_flag(signature, named);
        }
    }
}

/// Strip outer quotes (`"..."`, `'...'`, `` `...` ``, or raw strings `r#*'...'#*`) from `span`,
/// returning `(inner_span, outer_quote)`.
fn strip_route_delimiters(bytes: &[u8], span: Span) -> (Span, Option<u8>) {
    match bytes.first().copied() {
        Some(quote @ (b'"' | b'\'' | b'`')) => {
            let backslashes = if quote == b'"' && bytes.len() >= 2 {
                bytes[1..bytes.len() - 1]
                    .iter()
                    .rev()
                    .take_while(|&&b| b == b'\\')
                    .count()
            } else {
                0
            };
            let closed =
                bytes.len() >= 2 && bytes.last() == Some(&quote) && backslashes.is_multiple_of(2);
            (
                Span::new(span.start + 1, if closed { span.end - 1 } else { span.end }),
                Some(quote),
            )
        }
        Some(b'r') if bytes.get(1) == Some(&b'#') => {
            let hashes = bytes[1..].iter().take_while(|&&b| b == b'#').count();
            if bytes.get(1 + hashes) == Some(&b'\'') {
                let (prefix_len, suffix_len) = (hashes + 2, hashes + 1);
                let closed = bytes.len() >= prefix_len + suffix_len
                    && bytes[bytes.len() - suffix_len] == b'\''
                    && bytes[bytes.len() - hashes..].iter().all(|&b| b == b'#');
                (
                    Span::new(
                        span.start + prefix_len,
                        if closed {
                            span.end - suffix_len
                        } else {
                            span.end
                        },
                    ),
                    None,
                )
            } else {
                (span, None)
            }
        }
        _ => (span, None),
    }
}

/// Read an inner `\"...\"` segment written inside an outer double-quoted route string
/// (`extern "cmd --label \"foo bar\" sub"`), returning the decoded text and inner span.
fn read_outer_escaped_quote(reader: &Reader<'_, '_>, open: usize) -> (Spanned<String>, usize) {
    let src = reader.src();
    let content_start = (open + 2).min(src.len());
    let mut out = String::new();
    let mut at = content_start;
    while at < src.len() {
        if src[at..].starts_with(b"\\\\\\\"") {
            out.push('"');
            at += 4;
        } else if src[at..].starts_with(b"\\\"") {
            let span = reader.span(content_start, at);
            return (Spanned { item: out, span }, at + 2);
        } else if src[at..].starts_with(b"\\\\") {
            out.push('\\');
            at += 2;
        } else {
            let (ch, step) = std::str::from_utf8(&src[at..])
                .ok()
                .and_then(|s| s.chars().next())
                .map_or((char::REPLACEMENT_CHARACTER, 1), |c| (c, c.len_utf8()));
            out.push(ch);
            at += step;
        }
    }
    let span = reader.span(content_start, src.len());
    (Spanned { item: out, span }, src.len())
}

/// Decode a route value slice `start..end`, unquoting if wrapped in `"..."`, `'...'`, `` `...` ``,
/// or outer-escaped `\"...\"`.
fn decode_route_value(
    reader: &Reader<'_, '_>,
    start: usize,
    end: usize,
    outer_quote: Option<u8>,
) -> Spanned<String> {
    let src = reader.src();
    if start < end && matches!(src[start], b'"' | b'\'' | b'`') {
        let quote = src[start];
        let (inner_end, closed) = match reader.quote_end(start) {
            Some(q_end) if q_end == end => (end - 1, true),
            None => (end, true),
            _ => (end, false),
        };
        if closed {
            let inner_start = (start + 1).min(inner_end);
            let item = if quote == b'"' {
                unescape_double_quoted(&src[inner_start..inner_end])
            } else {
                reader.text(inner_start, inner_end)
            };
            return Spanned {
                item,
                span: reader.span(inner_start, inner_end),
            };
        }
    } else if outer_quote == Some(b'"') && src[start..end].starts_with(b"\\\"") {
        let (spanned, next) = read_outer_escaped_quote(reader, start);
        if next == end {
            return spanned;
        }
    }
    reader.spanned(start, end)
}

fn is_known_subcommand(
    working_set: &StateWorkingSet,
    parent_words: &[&str],
    next_word: &str,
) -> bool {
    if parent_words.is_empty() || next_word.is_empty() {
        return false;
    }
    let candidate = format!("{} {next_word}", parent_words.join(" "));
    let target = candidate.as_bytes();
    if working_set.find_decl(target).is_some() || working_set.find_predecl(target).is_some() {
        return true;
    }
    let matches_prefix = |name: &[u8]| {
        name == target
            || name
                .strip_prefix(target)
                .is_some_and(|rest| rest.starts_with(b" "))
    };
    working_set
        .extern_family(parent_words[0].as_bytes())
        .iter()
        .any(|(name, _)| matches_prefix(name))
        || working_set.delta.scope.iter().any(|frame| {
            frame.predecls.keys().any(|k| matches_prefix(k))
                || frame
                    .overlays
                    .iter()
                    .any(|(_, ov)| ov.predecls.keys().any(|k| matches_prefix(k)))
        })
}

fn route_flag_consumes_word(
    working_set: &StateWorkingSet,
    route: &[RoutePart],
    flag: &str,
    next_word: &str,
    was_quoted: bool,
) -> bool {
    let parent_words: Vec<&str> = route
        .iter()
        .filter_map(|p| match p {
            RoutePart::Word(w) => Some(w.item.as_str()),
            _ => None,
        })
        .collect();
    match classify_parent_route_flag(working_set, &parent_words, flag) {
        Some(ParentFlagKind::Switch) => false,
        Some(ParentFlagKind::TakesValue) => true,
        Some(ParentFlagKind::NotDeclared) | None => {
            was_quoted || !is_known_subcommand(working_set, &parent_words, next_word)
        }
    }
}

/// Parse an `extern`'s name as a route: command and subcommand words, then flags of the parent
/// with an optional literal value, `<name: TYPE>` holes, and `--`.
///
/// `span` is the span of the name as written, quotes included.
pub(crate) fn parse_route(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> (Vec<RoutePart>, Vec<Spanned<String>>) {
    let bytes = working_set.get_span_contents(span);
    let (span, outer_quote) = strip_route_delimiters(bytes, span);
    let mut reader = Reader::new(working_set, span);
    let mut route = vec![];
    // The other names of the subcommand, in parentheses after its word: `"git checkout(co)"`.
    let mut others: Vec<Spanned<String>> = vec![];
    let mut named_at = None;
    loop {
        reader.skip_whitespace();
        let Some(byte) = reader.peek() else {
            break;
        };
        let start = reader.pos;
        // A word in a place is a positional, and `--` is where the body's positionals say.
        if byte == b'<' {
            let (_, end) = reader.bracket_bounds(start);
            let span = reader.span(start, end);
            reader.working_set.error(ParseError::InvalidSequence(
                "A positional in an extern's name".into(),
                span,
                "a name holds command words and flags".into(),
                Some(
                    "declare the positional in the body: `extern \"cmd sub\" [name: T, …]`".into(),
                ),
            ));
            reader.pos = end;
            continue;
        }

        let (word, was_quoted) = if matches!(byte, b'"' | b'\'' | b'`') {
            let end = reader
                .quote_end(start)
                .unwrap_or_else(|| reader.src().len());
            let decoded = decode_route_value(&reader, start, end, outer_quote);
            reader.pos = end;
            (decoded, true)
        } else if outer_quote == Some(b'"') && reader.rest().starts_with(b"\\\"") {
            let (decoded, end) = read_outer_escaped_quote(&reader, start);
            reader.pos = end;
            (decoded, true)
        } else {
            while let Some(b) = reader.peek() {
                if b.is_ascii_whitespace() {
                    break;
                }
                if matches!(b, b'"' | b'\'' | b'`') {
                    reader.pos = reader
                        .quote_end(reader.pos)
                        .unwrap_or_else(|| reader.src().len());
                } else if b == b'(' {
                    reader.pos = reader
                        .closing(reader.pos)
                        .unwrap_or_else(|| reader.src().len());
                } else if outer_quote == Some(b'"') && reader.rest().starts_with(b"\\\"") {
                    let (_, next) = read_outer_escaped_quote(&reader, reader.pos);
                    reader.pos = next;
                } else {
                    reader.pos += 1;
                }
            }
            let end = reader.pos;
            let raw = &reader.src()[start..end];
            if !route.is_empty() && raw != b"--" && matches!(raw.first(), Some(b'-' | b'+' | b'/'))
            {
                let eq_rel = raw
                    .iter()
                    .take_while(|&&b| !matches!(b, b'"' | b'\'' | b'`' | b'\\'))
                    .position(|&b| b == b'=');
                if let Some(eq_rel) = eq_rel.filter(|&i| i > 0) {
                    let eq_pos = start + eq_rel;
                    let flag = reader.spanned(start, eq_pos);
                    let value = decode_route_value(&reader, eq_pos + 1, end, outer_quote);
                    route.push(RoutePart::Flag {
                        flag,
                        value: Some(value),
                    });
                } else {
                    route.push(RoutePart::Flag {
                        flag: reader.spanned(start, end),
                        value: None,
                    });
                }
                continue;
            }
            // `checkout(co sw)`: a subcommand's word and its other names.
            let open = raw.iter().position(|&b| b == b'(').filter(|&at| at > 0);
            match open {
                Some(at) if raw.ends_with(b")") => {
                    let inner = (start + at + 1, end - 1);
                    let mut word_start = inner.0;
                    for at in inner.0..=inner.1 {
                        let ends = at == inner.1
                            || reader.src()[at].is_ascii_whitespace()
                            || reader.src()[at] == b',';
                        if ends {
                            if word_start < at {
                                others.push(reader.spanned(word_start, at));
                            }
                            word_start = at + 1;
                        }
                    }
                    named_at = Some((route.len(), reader.span(start, end)));
                    (reader.spanned(start, start + at), false)
                }
                _ => (reader.spanned(start, end), false),
            }
        };

        if !was_quoted && word.item == "--" {
            reader.working_set.error(ParseError::InvalidSequence(
                "`--` in an extern's name".into(),
                word.span,
                "a name holds command words and flags".into(),
                Some("write `--` in the body, before the positionals after it".into()),
            ));
        } else if let Some(RoutePart::Flag { flag, value: None }) = route.last()
            && route_flag_consumes_word(
                reader.working_set,
                &route,
                &flag.item,
                &word.item,
                was_quoted,
            )
        {
            if let Some(RoutePart::Flag { value, .. }) = route.last_mut() {
                *value = Some(word);
            }
        } else {
            route.push(RoutePart::Word(word));
        }
    }
    // Other names belong to a subcommand, the last word: a command's are nushell aliases.
    match named_at {
        Some((0, span)) => reader.working_set.error(ParseError::InvalidSequence(
            "Other names of a command in its extern's name".into(),
            span,
            "a command's other names are aliases".into(),
            Some("give the command another name with an alias: `export alias other = name`".into()),
        )),
        Some((at, span)) if at + 1 != route.len() => {
            reader.working_set.error(ParseError::InvalidSequence(
                "Other names of a word before the last".into(),
                span,
                "these name a command other than this extern's".into(),
                Some("write them in the name of that command's own extern".into()),
            ))
        }
        _ => {}
    }
    (route, others)
}

/// The name an extern is bound under: its name without the other names a subcommand gives in
/// parentheses, `git checkout` of `"git checkout(co sw)"`.
pub(crate) fn extern_bound_name(name: &str) -> String {
    let (mut out, mut depth, mut word) = (String::with_capacity(name.len()), 0usize, "");
    for (at, ch) in name.char_indices() {
        if depth > 0 {
            depth = match ch {
                '(' => depth + 1,
                ')' => depth - 1,
                _ => depth,
            };
            continue;
        }
        // Other names follow a command word, not a flag's: `-m(state)` is no such thing.
        if ch == '(' && !word.is_empty() && !word.starts_with(['-', '+', '/']) {
            depth = 1;
            continue;
        }
        word = if ch == ' ' {
            ""
        } else {
            &name[at - word.len()..at + ch.len_utf8()]
        };
        out.push(ch);
    }
    out
}

/// Whether the `type` `id` lists parameters that only the top of an extern takes (`name?:`,
/// `...name:`, `--`), so that it is spread there and is no hole's type.
pub(crate) fn type_spread_only(working_set: &StateWorkingSet, id: TypeAliasId) -> bool {
    sequence_of_type_alias(working_set, id).is_some_and(Sequence::spread_only)
}

/// If `name`, spread as `...name`, names a sequence `type` (or a predeclared `type` in the same
/// block when no command of that name exists), return its [`TypeAliasId`].
pub(super) fn find_spread_type(working_set: &StateWorkingSet, name: &[u8]) -> Option<TypeAliasId> {
    if let Some(id) = working_set.find_type_alias(name)
        && (sequence_of_type_alias(working_set, id).is_some()
            || type_alias_reaches_predeclared(working_set, id))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::tests::test_engine;
    use nu_protocol::engine::EngineState;

    fn parse_decls(src: &str) -> (EngineState, Vec<ParseError>) {
        let mut engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        let _ = crate::parse(&mut ws, None, src.as_bytes(), false);
        let errors = ws.parse_errors.clone();
        engine.merge_delta(ws.render()).expect("merge delta");
        (engine, errors)
    }

    fn route_of(es: &EngineState, name: &str) -> Vec<RoutePart> {
        let id = es.find_decl(name.as_bytes(), &[]).expect(name);
        es.get_decl(id).as_extern().expect("extern").route.clone()
    }

    #[test]
    fn route_parsing_raw_strings_attached_equals_quotes_and_switch_subcommands() {
        let src = r###"
            extern r#'git commit'# [--amend]
            extern r##'tool sub'## [--ok]
            extern cmd [--mode: string, -f: string, --label: string]
            extern "cmd --mode=fast sub" [--extra]
            extern 'cmd -f="a b" sub2' [--more]
            extern 'cmd --label "foo \"bar\"" sub3' [--quoted]
            extern "cmd --label \"outer esc\" sub4" [--outer]
            extern git [--bare]
            extern "git init" [--quiet]
            extern "git --bare init" [--shared]
            extern docker [--tls]
            extern "docker --tls container ls" [--all]
        "###;
        let (es, errors) = parse_decls(src);
        assert!(errors.is_empty(), "unexpected parse errors: {errors:#?}");

        let r_git = route_of(&es, "git commit");
        assert!(matches!(
            r_git.as_slice(),
            [RoutePart::Word(a), RoutePart::Word(b)] if a.item == "git" && b.item == "commit"
        ));
        if let [RoutePart::Word(a), RoutePart::Word(b)] = r_git.as_slice() {
            let git_off = src.find("git commit").unwrap();
            assert_eq!(&src.as_bytes()[git_off..git_off + 3], b"git");
            assert_eq!(a.span.end - a.span.start, 3);
            assert_eq!(b.span.end - b.span.start, 6);
        }

        let r_tool = route_of(&es, "tool sub");
        assert!(matches!(
            r_tool.as_slice(),
            [RoutePart::Word(a), RoutePart::Word(b)] if a.item == "tool" && b.item == "sub"
        ));

        let r_eq = route_of(&es, "cmd --mode=fast sub");
        assert!(matches!(
            r_eq.as_slice(),
            [
                RoutePart::Word(c),
                RoutePart::Flag { flag, value: Some(val) },
                RoutePart::Word(sub),
            ] if c.item == "cmd"
                && flag.item == "--mode"
                && flag.span.len() == 6
                && val.item == "fast"
                && val.span.len() == 4
                && sub.item == "sub"
        ));

        let r_qeq = route_of(&es, r#"cmd -f="a b" sub2"#);
        assert!(matches!(
            r_qeq.as_slice(),
            [
                RoutePart::Word(c),
                RoutePart::Flag { flag, value: Some(val) },
                RoutePart::Word(sub),
            ] if c.item == "cmd" && flag.item == "-f" && val.item == "a b" && sub.item == "sub2"
        ));

        let r_qlbl = route_of(&es, r#"cmd --label "foo \"bar\"" sub3"#);
        assert!(matches!(
            r_qlbl.as_slice(),
            [
                RoutePart::Word(c),
                RoutePart::Flag { flag, value: Some(val) },
                RoutePart::Word(sub),
            ] if c.item == "cmd"
                && flag.item == "--label"
                && val.item == "foo \"bar\""
                && sub.item == "sub3"
        ));

        let r_outer = route_of(&es, r#"cmd --label "outer esc" sub4"#);
        assert!(matches!(
            r_outer.as_slice(),
            [
                RoutePart::Word(c),
                RoutePart::Flag { flag, value: Some(val) },
                RoutePart::Word(sub),
            ] if c.item == "cmd"
                && flag.item == "--label"
                && val.item == "outer esc"
                && sub.item == "sub4"
        ));

        let r_bare = route_of(&es, "git --bare init");
        assert!(matches!(
            r_bare.as_slice(),
            [
                RoutePart::Word(g),
                RoutePart::Flag { flag, value: None },
                RoutePart::Word(init),
            ] if g.item == "git" && flag.item == "--bare" && init.item == "init"
        ));

        let r_docker = route_of(&es, "docker --tls container ls");
        assert!(matches!(
            r_docker.as_slice(),
            [
                RoutePart::Word(d),
                RoutePart::Flag { flag, value: None },
                RoutePart::Word(cont),
                RoutePart::Word(ls),
            ] if d.item == "docker"
                && flag.item == "--tls"
                && cont.item == "container"
                && ls.item == "ls"
        ));
    }

    #[test]
    fn multi_branch_spread_signature_projection_and_required_after_optional() {
        let src = "
            type mode = (a: string | b: int)
            type mixed = (--from-file(-f): path | filter: string)
            extern choose [...mode, out?: path]
            extern query [...mixed, extra?: path]
        ";
        let (es, errors) = parse_decls(src);
        assert!(errors.is_empty(), "unexpected parse errors: {errors:#?}");

        let choose_sig = es
            .get_decl(es.find_decl(b"choose", &[]).unwrap())
            .signature();
        assert_eq!(choose_sig.required_positional.len(), 1);
        assert_eq!(choose_sig.required_positional[0].name, "a|b");
        assert_eq!(
            choose_sig.required_positional[0].shape,
            SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::Int])
        );
        assert_eq!(choose_sig.optional_positional.len(), 1);
        assert_eq!(choose_sig.optional_positional[0].name, "out");

        let query_sig = es
            .get_decl(es.find_decl(b"query", &[]).unwrap())
            .signature();
        assert!(
            query_sig
                .named
                .iter()
                .any(|f| f.long == "from-file" && f.short == Some('f'))
        );
        assert_eq!(query_sig.required_positional.len(), 0);
        assert_eq!(query_sig.optional_positional.len(), 2);
        assert_eq!(query_sig.optional_positional[0].name, "filter");
        assert_eq!(query_sig.optional_positional[1].name, "extra");

        let (_, ok_errs) =
            parse_decls(r#"extern "git annotate" [-b, (revision: string)?, file: path]"#);
        assert!(
            ok_errs.is_empty(),
            "optional prefix group must be valid: {ok_errs:#?}"
        );

        for bad in [
            "type req = (b: string); extern bad1 [a?: string, ...req]",
            "extern bad2 [(a?: string, b: string)?]",
            "type mode = (a: string | b: int); extern bad3 [x?: string, ...mode]",
            "extern bad4 [a?: string, ...fwd_req]; type fwd_req = (b: string)",
        ] {
            let (_, errs) = parse_decls(bad);
            assert!(
                errs.iter()
                    .any(|e| matches!(e, ParseError::RequiredAfterOptional(..))),
                "expected RequiredAfterOptional for `{bad}`, got: {errs:#?}"
            );
        }
    }

    /// Types that spread one another twice over double at every level: thirty levels would be a
    /// billion spreads. The walk stops at the budget and says so, and what it reached is kept.
    #[test]
    fn an_extern_is_bound_without_its_subcommand_s_other_names() {
        for (name, bound) in [
            ("git checkout(co)", "git checkout"),
            ("tmux attach-session(attach a)", "tmux attach-session"),
            ("iptables -m(x) state", "iptables -m(x) state"),
            ("ls", "ls"),
        ] {
            assert_eq!(super::extern_bound_name(name), bound);
        }
    }

    #[test]
    fn spreads_that_double_at_every_level_are_cut_short() {
        let doubling: String = (1..=30)
            .map(|level| format!("type t{level} = [...t{0} ...t{0}]\n", level - 1))
            .collect();
        let src = format!("type t0 = (--a)\n{doubling}extern cmd [...t30]\n");
        let (es, errors) = parse_decls(&src);
        assert!(
            errors
                .iter()
                .any(|e| e.to_string() == "Spreads that expand too far"),
            "{errors:#?}"
        );
        let cmd = es.get_decl(es.find_decl(b"cmd", &[]).expect("cmd"));
        assert!(cmd.signature().named.iter().any(|flag| flag.long == "a"));
    }
}
