//! What a record being written can go on with. The keys come from what says what they are: the
//! records beside it in a list, the record its parameter declares, what a value being assigned
//! to already holds, and the rows that flow in. What a key already has beside it says what its
//! value can be.

use super::{Context, SemanticSuggestion, Source, ask, config_docs, evaluate_text};
use crate::signature_help::find_active_call;
use nu_parser::{TokenContents, lex};
use nu_protocol::{
    Span, SuggestionKind, SyntaxShape, Type, Value,
    ast::{Assignment, Block, Expr, Expression, Operator, Traverse},
};
use reedline::Suggestion;
use std::ops::Range;

/// Where the cursor is in a record.
#[derive(Debug, PartialEq, Eq)]
enum Place<'a> {
    /// At a key, `typed` being what is written of it.
    Key { typed: Range<usize> },
    /// At the value of `key`.
    Value { key: &'a str, typed: Range<usize> },
}

/// A record as far as it is written.
#[derive(Debug, PartialEq, Eq)]
struct Written<'a> {
    /// The keys it has, each with what is written after it, if anything.
    pairs: Vec<(&'a str, Option<&'a str>)>,
    place: Place<'a>,
}

/// The brackets still open at the end of `text`, each with where it is.
fn open_brackets(text: &str) -> Vec<(char, usize)> {
    let mut open = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    let mut at_word_start = true;
    for (at, c) in text.char_indices() {
        if comment {
            if c == '\n' {
                comment = false;
                at_word_start = true;
            }
            continue;
        }
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if c == '#' && at_word_start {
                    comment = true;
                    continue;
                }
                match c {
                    '\'' | '"' | '`' => quote = Some(c),
                    '(' | '[' | '{' => open.push((c, at)),
                    ')' | ']' | '}' => {
                        open.pop();
                    }
                    _ => {}
                }
                at_word_start = c.is_whitespace() || matches!(c, '|' | ';' | ',');
            }
        }
    }
    open
}

/// Reads `text`, what is written in a record's braces, with the cursor at its end. `None` for
/// what cannot be a record: a closure's parameters, or anything but `key: value` pairs.
fn read(text: &str) -> Option<Written<'_>> {
    if text.trim_start().starts_with('|') {
        return None;
    }
    let (tokens, _) = lex(text.as_bytes(), 0, b"\n\r,", b":", false);
    let mut items = Vec::with_capacity(tokens.len());
    for token in tokens {
        match token.contents {
            TokenContents::Item => items.push(token.span.start..token.span.end),
            TokenContents::Comment | TokenContents::Eol => {}
            _ => return None,
        }
    }
    let spelt = |range: &Range<usize>| text.get(range.clone());
    let is_colon = |range: &Range<usize>| spelt(range) == Some(":");
    let at_end = |range: &Range<usize>| range.end == text.len();
    let point = text.len()..text.len();

    let mut pairs = Vec::new();
    let mut at = 0;
    loop {
        let Some(key) = items.get(at) else {
            return Some(Written {
                pairs,
                place: Place::Key { typed: point },
            });
        };
        if is_colon(key) {
            return None;
        }
        let Some(colon) = items.get(at + 1) else {
            return at_end(key).then(|| Written {
                pairs,
                place: Place::Key { typed: key.clone() },
            });
        };
        if !is_colon(colon) {
            return None;
        }
        let name = spelt(key)?.trim_matches(['\'', '"', '`']);
        let Some(value) = items.get(at + 2) else {
            pairs.push((name, None));
            return Some(Written {
                pairs,
                place: Place::Value {
                    key: name,
                    typed: point,
                },
            });
        };
        pairs.push((name, spelt(value)));
        if at_end(value) && items.len() == at + 3 {
            return Some(Written {
                pairs,
                place: Place::Value {
                    key: name,
                    typed: value.clone(),
                },
            });
        }
        at += 3;
    }
}

/// The records finished before the one at `start` in the list that is open at `list`.
fn siblings(text: &str, list: usize, start: usize) -> Vec<Vec<(&str, Option<&str>)>> {
    let mut found = Vec::new();
    let body = &text[list + 1..start];
    let mut open = None;
    let mut quote = None;
    let mut depth = 0usize;
    for (at, c) in body.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '{' | '[' | '(' => {
                if depth == 0 && c == '{' {
                    open = Some(at);
                }
                depth += 1;
            }
            '}' | ']' | ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && c == '}'
                    && let Some(from) = open.take()
                    && let Some(written) = read(&body[from + 1..at])
                {
                    found.push(written.pairs);
                }
            }
            _ => {}
        }
    }
    found
}

/// A key offered for a record, `name: `, with what it holds.
fn key(name: &str, description: Option<String>) -> SemanticSuggestion {
    let needs_quotes = name
        .chars()
        .any(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-')));
    let written = if needs_quotes {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    };
    SemanticSuggestion {
        suggestion: Suggestion {
            value: format!("{written}: "),
            display_override: Some(written),
            description,
            ..Suggestion::default()
        },
        kind: Some(SuggestionKind::CellPath),
        ..SemanticSuggestion::default()
    }
}

/// A value offered for a key.
fn value(text: &str, description: Option<String>) -> SemanticSuggestion {
    SemanticSuggestion {
        suggestion: Suggestion {
            value: text.to_owned(),
            description,
            ..Suggestion::default()
        },
        kind: Some(SuggestionKind::Value(Type::Any)),
        ..SemanticSuggestion::default()
    }
}

/// The columns of `ty`, with the type of each.
fn columns_of(ty: &Type) -> Vec<(String, Type)> {
    match ty {
        Type::Table(columns) | Type::Record(columns) => columns.iter().cloned().collect(),
        Type::List(inner) => columns_of(inner),
        _ => Vec::new(),
    }
}

/// The record the parameter of the call around `cursor` declares, as its fields.
fn declared(block: &Block, cursor: usize, ctx: &Context) -> Vec<(String, SyntaxShape)> {
    let working_set = ctx.working_set;
    let Some(active) = find_active_call(block, working_set, cursor.saturating_sub(1), true) else {
        return Vec::new();
    };
    let signature = working_set.get_decl(active.call.decl_id).signature();
    let index = active.positionals_before(cursor);
    match signature.get_positional(index).map(|arg| arg.shape.clone()) {
        Some(SyntaxShape::Record(fields)) => fields.into_iter().collect(),
        _ => Vec::new(),
    }
}

/// What the variable or cell path being assigned the record that starts at `start` holds now.
fn assigned_to(block: &Block, start: usize, ctx: &Context) -> Option<(String, Value)> {
    let working_set = ctx.working_set;
    let mut found: Vec<&Expression> = Vec::new();
    block.flat_map(
        working_set,
        &|expr| match &expr.expr {
            Expr::BinaryOp(lhs, operator, rhs)
                if matches!(
                    operator.expr,
                    Expr::Operator(Operator::Assignment(Assignment::Assign))
                ) && rhs.span.start == start =>
            {
                vec![lhs.as_ref()]
            }
            _ => vec![],
        },
        &mut found,
    );
    let lhs = found.first()?;
    let Expr::FullCellPath(path) = &lhs.expr else {
        return None;
    };
    let value = super::cell_path_completions::eval_cell_path(
        working_set,
        ctx.stack,
        &path.head,
        &path.tail,
        path.head.span,
    )
    .ok()?;
    let written = String::from_utf8_lossy(working_set.get_span_contents(lhs.span)).into_owned();
    Some((written, value))
}

/// What each row is for the closure that `before`, the line up to its `{`, hands rows to: `ls |
/// each `.
fn row_of_closure(before: &str, ctx: &Context) -> Option<Type> {
    let (input, command) = before.rsplit_once('|')?;
    if !matches!(command.trim(), "each" | "par-each" | "each while") {
        return None;
    }
    let rows = evaluate_text(ctx.working_set.permanent_state, ctx.stack, input.trim())?;
    Some(rows.get_type())
}

/// What the record the cursor is in can go on with, when something says. `None` leaves it to the
/// sites of the parse.
pub(crate) fn help(
    block: &Block,
    cursor: usize,
    typed: &str,
    piped: Option<&Type>,
    ctx: &Context,
) -> Option<Vec<SemanticSuggestion>> {
    let open = open_brackets(typed);
    let &(bracket, start) = open.last()?;
    if bracket != '{' {
        return None;
    }
    let written = read(&typed[start + 1..])?;
    let record_start = ctx.offset + start;
    // A record that opens a closure run on each row is most often written from that row.
    let per_row = open.iter().rev().nth(1).and_then(|&(bracket, outer)| {
        let body_starts_here =
            typed[outer + 1..start]
                .trim_start()
                .trim_start_matches(|c: char| {
                    c == '|' || c == ',' || c.is_alphanumeric() || c == '_' || c == ' '
                });
        (bracket == '{' && body_starts_here.is_empty())
            .then(|| row_of_closure(&typed[..outer], ctx))
            .flatten()
    });
    let row_body = per_row.is_some();
    let piped = piped.cloned().or(per_row);
    let piped = piped.as_ref();
    let beside = match open.iter().rev().nth(1) {
        Some(&('[', list)) => siblings(typed, list, start),
        _ => Vec::new(),
    };
    let token_span = |range: &Range<usize>| {
        Span::new(record_start + 1 + range.start, record_start + 1 + range.end)
    };
    let has = |name: &str| written.pairs.iter().any(|(key, _)| *key == name);

    let (range, offers) = match &written.place {
        Place::Key { typed: range } => {
            let mut offers: Vec<SemanticSuggestion> = Vec::new();
            let mut offered: Vec<String> = Vec::new();
            let mut offer = |name: &str, description: Option<String>| {
                if !has(name) && !offered.iter().any(|seen| seen == name) {
                    offered.push(name.to_owned());
                    offers.push(key(name, description));
                }
            };
            for (name, _) in beside.iter().flatten() {
                offer(name, None);
            }
            for (name, shape) in declared(block, cursor, ctx) {
                offer(&name, Some(shape.to_string()));
            }
            if let Some((path, Value::Record { val, .. })) = assigned_to(block, record_start, ctx) {
                for (name, held) in val.iter() {
                    let setting = path.trim_start_matches("$env.");
                    let docs = config_docs::doc(&format!("{setting}.{name}"));
                    offer(
                        name,
                        Some(docs.map_or_else(|| held.get_type().to_string(), |(first, _)| first)),
                    );
                }
            }
            // The rows flowing in have the columns a record written from them often does, but a
            // `{` alone may as well be a closure: it takes a key to tell.
            let merging = find_active_call(block, ctx.working_set, cursor.saturating_sub(1), true)
                .is_some_and(|active| {
                    ctx.working_set.get_decl(active.call.decl_id).name() == "merge"
                });
            if merging || row_body || !written.pairs.is_empty() {
                for (name, ty) in piped.map(columns_of).unwrap_or_default() {
                    offer(&name, Some(ty.to_string()));
                }
            }
            (range.clone(), offers)
        }
        Place::Value { key, typed: range } => {
            let mut offers: Vec<SemanticSuggestion> = Vec::new();
            let mut offered: Vec<&str> = Vec::new();
            // A key named after a column of the rows flowing in is most often filled from it.
            if let Some((_, ty)) = (piped.map(columns_of).unwrap_or_default().into_iter())
                .find(|(name, _)| name == key)
            {
                offers.push(value(&format!("$in.{key}"), Some(ty.to_string())));
            }
            for held in beside.iter().flatten().filter(|(name, _)| name == key) {
                if let Some(held) = held.1
                    && !offered.contains(&held)
                {
                    offered.push(held);
                    offers.push(value(held, None));
                }
            }
            (range.clone(), offers)
        }
    };
    if offers.is_empty() {
        return None;
    }
    let token = ctx.token(token_span(&range));
    Some(ask([Source::Offered(offers)], &token)).filter(|found| !found.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_read_as_far_as_it_is_written() {
        let written = read("").expect("a record");
        assert_eq!(written.place, Place::Key { typed: 0..0 });

        let written = read("a: 1, ").expect("a record");
        assert_eq!(written.pairs, [("a", Some("1"))]);
        assert_eq!(written.place, Place::Key { typed: 6..6 });

        let written = read("a: 1, b").expect("a record");
        assert_eq!(written.place, Place::Key { typed: 6..7 });

        let written = read("a: 1, b: ").expect("a record");
        assert_eq!(written.pairs, [("a", Some("1")), ("b", None)]);
        assert_eq!(
            written.place,
            Place::Value {
                key: "b",
                typed: 9..9
            }
        );

        let written = read("a: 1 b: fo").expect("a record");
        assert_eq!(
            written.place,
            Place::Value {
                key: "b",
                typed: 8..10
            }
        );
    }

    #[test]
    fn what_is_no_record_is_left_alone() {
        assert_eq!(read("|x| $x"), None);
        assert_eq!(read("ls | get name"), None);
        assert_eq!(read("print a b"), None);
    }

    #[test]
    fn the_records_beside_one_are_found() {
        let text = "[{a: 1, b: 2}, {a: 3}, {";
        let open = open_brackets(text);
        assert_eq!(open, [('[', 0), ('{', 23)]);
        let beside = siblings(text, 0, 23);
        assert_eq!(beside.len(), 2);
        assert_eq!(beside[0], [("a", Some("1")), ("b", Some("2"))]);
    }

    #[test]
    fn brackets_in_a_comment_are_not_brackets() {
        assert!(open_brackets("ls # TODO {").is_empty());
        assert!(open_brackets("ls # }").is_empty());
        // A closing brace written in a comment does not close the record.
        assert_eq!(open_brackets("{a: 1 # }"), [('{', 0)]);
    }
}
