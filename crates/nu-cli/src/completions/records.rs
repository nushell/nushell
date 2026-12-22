//! What a record being written can go on with. The keys come from what says what they are: the
//! records beside it in a list, the record its parameter declares, what a value being assigned
//! to already holds, and the rows that flow in. What a key already has beside it says what its
//! value can be.

use super::{
    Context, SemanticSuggestion, Source, ask, evaluate_text,
    quote::{Spelling, quote, unquote},
    sources,
};
use crate::signature_help::find_active_call;
use nu_parser::{TokenContents, ending, lex};
use nu_protocol::{
    Span, SuggestionKind, SyntaxShape, Type, Value,
    ast::{Assignment, Block, Expr, Expression, Operator, Traverse},
};
use std::{borrow::Cow, ops::Range};

/// Where the cursor is in a record.
#[derive(Debug, PartialEq, Eq)]
enum Place<'a> {
    Key {
        typed: Range<usize>,
    },
    Value {
        key: Cow<'a, str>,
        typed: Range<usize>,
    },
}

/// The keys of a record, each as it reads, with the values as they are written.
type Pairs<'a> = Vec<(Cow<'a, str>, Option<&'a str>)>;

/// A record as far as it is written.
#[derive(Debug, PartialEq, Eq)]
struct Written<'a> {
    pairs: Pairs<'a>,
    place: Place<'a>,
}

/// The brackets still open at the end of `text`, each with where it is, as the lexer reads it:
/// not in a string, not in a comment.
fn open_brackets(text: &str) -> Vec<(char, usize)> {
    (ending(text.as_bytes(), 0).groups.into_iter())
        .filter_map(|at| Some((char::from(*text.as_bytes().get(at)?), at)))
        .collect()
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
    let spelt = |r: &Range<usize>| text.get(r.clone());
    let is_colon = |r: &Range<usize>| spelt(r) == Some(":");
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
            return (key.end == text.len()).then(|| Written {
                pairs,
                place: Place::Key { typed: key.clone() },
            });
        };
        if !is_colon(colon) {
            return None;
        }
        let name = unquote(spelt(key)?);
        let Some(value) = items.get(at + 2) else {
            pairs.push((name.clone(), None));
            return Some(Written {
                pairs,
                place: Place::Value {
                    key: name,
                    typed: point,
                },
            });
        };
        if value.end == text.len() && items.len() == at + 3 {
            pairs.push((name.clone(), spelt(value)));
            return Some(Written {
                pairs,
                place: Place::Value {
                    key: name,
                    typed: value.clone(),
                },
            });
        }
        pairs.push((name, spelt(value)));
        at += 3;
    }
}

/// The records finished before the one at `start` in the list that is open at `list`.
fn siblings(text: &str, list: usize, start: usize) -> Vec<Pairs<'_>> {
    let body = &text[list + 1..start];
    let (items, _) = lex(body.as_bytes(), 0, b"\n\r,", b"", true);
    (items.iter())
        .filter_map(|item| body.get(item.span.start..item.span.end))
        .filter_map(|item| item.strip_prefix('{')?.strip_suffix('}'))
        .filter_map(|written| Some(read(written)?.pairs))
        .collect()
}

fn key_suggestion(name: &str, description: Option<String>, ctx: &Context) -> SemanticSuggestion {
    let written = quote(name, Spelling::MEMBER);
    ctx.offer(format!("{written}: "), SuggestionKind::CellPath)
        .described(description)
        .shown_as(written)
        .ends_word(false)
}

fn value_suggestion(text: &str, ctx: &Context) -> SemanticSuggestion {
    ctx.offer(text, SuggestionKind::Value(Type::Any))
        .ends_word(false)
}

fn columns_of(ty: &Type) -> Vec<(String, Type)> {
    match ty {
        Type::Table(columns) | Type::Record(columns) => columns.iter().cloned().collect(),
        Type::List(inner) => columns_of(inner),
        _ => Vec::new(),
    }
}

fn declared(block: &Block, cursor: usize, ctx: &Context) -> Vec<(String, SyntaxShape)> {
    let Some(active) = find_active_call(block, ctx.working_set, cursor.saturating_sub(1), true)
    else {
        return Vec::new();
    };
    let sig = ctx.working_set.get_decl(active.call.decl_id).signature();
    match sig
        .get_positional(active.positionals_before(cursor))
        .map(|arg| &arg.shape)
    {
        Some(SyntaxShape::Record(fields)) => fields.iter().cloned().collect(),
        _ => Vec::new(),
    }
}

fn assigned_to(block: &Block, start: usize, ctx: &Context) -> Option<(String, Value)> {
    let working_set = ctx.working_set;
    let mut found: Vec<&Expression> = Vec::new();
    block.flat_map(
        working_set,
        &|expr| match &expr.expr {
            Expr::BinaryOp(lhs, op, rhs)
                if matches!(
                    op.expr,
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
        &ctx.stack,
        &path.head,
        &path.tail,
        path.head.span,
    )
    .ok()?;
    Some((
        String::from_utf8_lossy(working_set.get_span_contents(lhs.span)).into_owned(),
        value,
    ))
}

fn row_of_closure(before: &str, ctx: &Context) -> Option<Type> {
    let (input, command) = before.rsplit_once('|')?;
    matches!(command.trim(), "each" | "par-each" | "each while")
        .then(|| evaluate_text(ctx.working_set.permanent_state, &ctx.stack, input.trim()))
        .flatten()
        .map(|rows| rows.get_type())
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
    let &('{', start) = open.last()? else {
        return None;
    };
    let written = read(&typed[start + 1..])?;
    let record_start = ctx.offset + start;
    // A record that opens a closure run on each row is most often written from that row.
    let per_row = open.iter().rev().nth(1).and_then(|&(bracket, outer)| {
        let rest = typed[outer + 1..start]
            .trim_start()
            .trim_start_matches(|c: char| {
                matches!(c, '|' | ',' | '_' | ' ') || c.is_alphanumeric()
            });
        (bracket == '{' && rest.is_empty())
            .then(|| row_of_closure(&typed[..outer], ctx))
            .flatten()
    });
    let row_body = per_row.is_some();
    let piped = piped.cloned().or(per_row);
    let beside = match open.iter().rev().nth(1) {
        Some(&('[', list)) => siblings(typed, list, start),
        _ => Vec::new(),
    };

    let (range, offers) = match &written.place {
        Place::Key { typed: range } => {
            let (mut offers, mut offered) = (Vec::new(), Vec::new());
            let mut offer = |name: &str, desc: Option<String>| {
                if !written.pairs.iter().any(|(k, _)| *k == name)
                    && !offered.iter().any(|s| s == name)
                {
                    offered.push(name.to_owned());
                    offers.push(key_suggestion(name, desc, ctx));
                }
            };
            for (name, _) in beside.iter().flatten() {
                offer(name, None);
            }
            for (name, shape) in declared(block, cursor, ctx) {
                offer(&name, Some(shape.to_string()));
            }
            if let Some((path, Value::Record { val, .. })) = assigned_to(block, record_start, ctx) {
                let setting = path.trim_start_matches("$env.");
                for (name, held) in val.iter() {
                    let docs = sources::config_doc(&format!("{setting}.{name}"));
                    offer(
                        name,
                        Some(docs.map_or_else(|| held.get_type().to_string(), |(f, _)| f)),
                    );
                }
            }
            let merging = find_active_call(block, ctx.working_set, cursor.saturating_sub(1), true)
                .is_some_and(|a| ctx.working_set.get_decl(a.call.decl_id).name() == "merge");
            if merging || row_body || !written.pairs.is_empty() {
                for (name, ty) in piped.as_ref().map(columns_of).unwrap_or_default() {
                    offer(&name, Some(ty.to_string()));
                }
            }
            (range.clone(), offers)
        }
        Place::Value { key, typed: range } => {
            let (mut offers, mut offered) = (Vec::new(), Vec::new());
            if let Some((_, ty)) = piped
                .as_ref()
                .map(columns_of)
                .unwrap_or_default()
                .into_iter()
                .find(|(name, _)| name == key)
            {
                offers.push(value_suggestion(&format!("$in.{key}"), ctx).described(ty.to_string()));
            }
            for (_, held) in beside.iter().flatten().filter(|(name, _)| name == key) {
                if let Some(held) = *held
                    && !offered.contains(&held)
                {
                    offered.push(held);
                    offers.push(value_suggestion(held, ctx));
                }
            }
            (range.clone(), offers)
        }
    };
    if offers.is_empty() {
        return None;
    }
    let token = ctx.token(Span::new(
        record_start + 1 + range.start,
        record_start + 1 + range.end,
    ));
    Some(ask([Source::Offered(offers)], &token)).filter(|found| !found.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_read_as_far_as_it_is_written() {
        assert_eq!(read("").expect("record").place, Place::Key { typed: 0..0 });
        let w = read("a: 1, ").expect("record");
        assert_eq!(
            (w.pairs.as_slice(), w.place),
            (&[("a".into(), Some("1"))][..], Place::Key { typed: 6..6 })
        );
        assert_eq!(
            read("a: 1, b").expect("record").place,
            Place::Key { typed: 6..7 }
        );
        let w = read("a: 1, b: ").expect("record");
        assert_eq!(w.pairs, [("a".into(), Some("1")), ("b".into(), None)]);
        assert_eq!(
            w.place,
            Place::Value {
                key: "b".into(),
                typed: 9..9
            }
        );
        assert_eq!(
            read("a: 1 b: fo").expect("record").place, // spellchecker:disable-line
            Place::Value {
                key: "b".into(),
                typed: 8..10
            }
        );
    }

    #[test]
    fn what_is_no_record_is_left_alone() {
        for s in ["|x| $x", "ls | get name", "print a b"] {
            assert_eq!(read(s), None, "{s}");
        }
    }

    #[test]
    fn the_records_beside_one_are_found_and_comments_ignore_brackets() {
        let text = r#"[{a: 1, "b\"{": 2}, {a: 3}, {"#;
        let last = text.len() - 1;
        assert_eq!(open_brackets(text), [('[', 0), ('{', last)]);
        let beside = siblings(text, 0, last);
        assert_eq!(beside.len(), 2);
        assert_eq!(
            beside[0],
            [("a".into(), Some("1")), ("b\"{".into(), Some("2"))]
        );

        assert!(open_brackets("ls # TODO {").is_empty());
        assert!(open_brackets("ls # }").is_empty());
        assert_eq!(open_brackets("{a: 1 # }"), [('{', 0)]);
    }
}
