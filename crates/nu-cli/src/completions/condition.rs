//! A row condition read word by word as it is written: what it can go on with at the cursor, and
//! which of its words say in another language what Nushell says one way (`=` for `==`, `&&` for
//! `and`).
//!
//! The text is read rather than its parse, because a condition being written is mostly what the
//! parser gives up on, and more so as it is chained: `a == 1 && b` has no shape the parser can
//! tell, but its words do.

use super::{Context, Detail, SemanticSuggestion, Source, ask, to_reedline_span};
use nu_parser::{TokenContents, lex};
use nu_protocol::{
    Span, SuggestionKind,
    ast::{Block, Expr, Expression, Traverse},
    engine::StateWorkingSet,
};
use reedline::Suggestion;
use std::{borrow::Cow, ops::Range};

const COMPARISONS: &[&str] = &[
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "=~",
    "!~",
    "like",
    "not-like",
    "in",
    "not-in",
    "has",
    "not-has",
    "starts-with",
    "not-starts-with",
    "ends-with",
    "not-ends-with",
    "older-than",
    "newer-than",
];
const ARITHMETIC: &[&str] = &[
    "+", "-", "*", "/", "//", "**", "++", "mod", "bit-and", "bit-or", "bit-xor", "bit-shl",
    "bit-shr",
];
const CONNECTORS: &[&str] = &["and", "or", "xor"];
const UNITS: &[&str] = &[
    "b", "kb", "mb", "gb", "tb", "pb", "eb", "kib", "mib", "gib", "tib", "pib", "eib", "ns", "us",
    "ms", "sec", "min", "hr", "day", "wk",
];

/// What a condition can go on with at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Next {
    Column,
    Operator,
    /// A value after `operator` comparing `column` (or `left` when computed, as `(date now) - ⌶`).
    Value {
        column: String,
        operator: String,
        left: Option<String>,
    },
    Connector,
}

/// Words that say what Nushell says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Slip {
    pub span: Range<usize>,
    pub written: String,
    pub meant: String,
}

/// What [`read`] makes of a condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading {
    pub next: Next,
    pub typed: Range<usize>,
    pub slips: Vec<Slip>,
}

fn operator_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "=" | "===" | "is" | "eq" | "equals" => "==",
        "!==" | "<>" | "=!" | "ne" | "isnt" | "is-not" => "!=",
        "=>" | "ge" | "gte" => ">=",
        "=<" | "le" | "lte" => "<=",
        "gt" => ">",
        "lt" => "<",
        "~=" | "~" | "matches" | "match" | "contains" => "=~",
        "!=~" | "~!" => "!~",
        "notin" | "not_in" | "!in" => "not-in",
        "startswith" | "starts_with" | "start-with" | "begins-with" => "starts-with",
        "endswith" | "ends_with" | "end-with" => "ends-with",
        "IN" => "in",
        _ => return None,
    })
}

fn connector_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "&&" | "&" | "AND" | "And" => "and",
        "||" | "OR" | "Or" => "or",
        "^" | "XOR" | "Xor" => "xor",
        _ => return None,
    })
}

fn literal_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "True" | "TRUE" => "true",
        "False" | "FALSE" => "false",
        "None" | "NULL" | "Null" | "nil" => "null",
        _ => return None,
    })
}

/// Reads `text`, a condition from its start to the cursor. `None` when the cursor is past a `|`
/// or `;`, or when its words cannot be told apart.
pub(crate) fn read(text: &[u8]) -> Option<Reading> {
    let (tokens, _) = lex(text, 0, &[], &[], false);
    let mut words = Vec::with_capacity(tokens.len());
    for token in tokens {
        let range = token.span.start..token.span.end;
        match token.contents {
            TokenContents::Item | TokenContents::PipePipe | TokenContents::AssignmentOperator => {
                words.push(range);
            }
            TokenContents::Pipe if text.get(range.clone()) == Some(b"&&") => words.push(range),
            _ => return None,
        }
    }
    let spelt = |r: &Range<usize>| std::str::from_utf8(text.get(r.clone())?).ok();
    let is_op = |w: &str| COMPARISONS.contains(&w) || ARITHMETIC.contains(&w);
    let is_num = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_digit())
            && w.chars().all(|c| c.is_ascii_digit() || c == '.')
    };
    let typed = match words.last() {
        Some(last) if last.end == text.len() => words.pop()?,
        _ => text.len()..text.len(),
    };

    let (mut next, mut column, mut left, mut slips) = (Next::Column, "", None, Vec::new());
    for range in &words {
        let word = spelt(range)?;
        let mut slip = |span: Range<usize>, written: &str, meant: &str| {
            slips.push(Slip {
                span,
                written: written.to_owned(),
                meant: meant.to_owned(),
            });
        };
        let value = |op: &str, on: Option<String>| Next::Value {
            column: column.to_owned(),
            operator: op.to_owned(),
            left: on,
        };
        next = match &next {
            Next::Column if matches!(word, "not" | "!") => Next::Column,
            Next::Column => {
                column = word;
                Next::Operator
            }
            Next::Operator if CONNECTORS.contains(&word) => Next::Column,
            Next::Operator if is_op(word) => value(word, None),
            Next::Operator => match operator_meant(word) {
                Some(meant) => {
                    slip(range.clone(), word, meant);
                    value(meant, None)
                }
                None => {
                    slip(range.clone(), word, connector_meant(word)?);
                    Next::Column
                }
            },
            Next::Value { .. } => {
                if let Some(meant) = literal_meant(word) {
                    slip(range.clone(), word, meant);
                }
                left = Some(range.clone());
                Next::Connector
            }
            Next::Connector if CONNECTORS.contains(&word) => Next::Column,
            Next::Connector if is_op(word) => {
                value(word, left.as_ref().and_then(spelt).map(str::to_owned))
            }
            Next::Connector => {
                if let Some(num) = left
                    .as_ref()
                    .filter(|l| spelt(l).is_some_and(is_num))
                    .filter(|_| UNITS.contains(&word.to_ascii_lowercase().as_str()))
                {
                    let whole = num.start..range.end;
                    slip(
                        whole.clone(),
                        spelt(&whole)?,
                        &format!("{}{word}", spelt(num)?),
                    );
                    Next::Connector
                } else if let Some(meant) = connector_meant(word) {
                    slip(range.clone(), word, meant);
                    Next::Column
                } else {
                    let meant = operator_meant(word)?;
                    slip(range.clone(), word, meant);
                    value(meant, left.as_ref().and_then(spelt).map(str::to_owned))
                }
            }
        };
    }
    Some(Reading { next, typed, slips })
}

/// Start offset of the innermost row condition containing or immediately preceding `cursor`.
fn start_at(block: &Block, working_set: &StateWorkingSet, cursor: usize) -> Option<usize> {
    let mut spans = Vec::new();
    block.flat_map(
        working_set,
        &|e: &Expression| match e.expr {
            Expr::RowCondition(_) => vec![e.span],
            _ => vec![],
        },
        &mut spans,
    );
    spans
        .into_iter()
        .filter(|s| {
            s.start <= cursor
                && (cursor <= s.end
                    || !working_set
                        .get_span_contents(Span::new(s.end, cursor))
                        .iter()
                        .any(|c| matches!(c, b')' | b']' | b'}' | b';')))
        })
        .map(|s| s.start)
        .max()
}

/// Complete operator slips, logical connectors, or `(date now) - ⌶` durations inside an open row
/// condition when the parser cannot classify the site on its own.
pub(crate) fn help(block: &Block, cursor: usize, ctx: &Context) -> Option<Vec<SemanticSuggestion>> {
    let start = start_at(block, ctx.working_set, cursor)?;
    let reading = read(ctx.working_set.get_span_contents(Span::new(start, cursor)))?;
    let within = |r: &Range<usize>| Span::new(start + r.start, start + r.end);
    if let Some(slip) = reading.slips.first() {
        return Some(vec![SemanticSuggestion {
            suggestion: Suggestion {
                value: slip.meant.clone(),
                span: to_reedline_span(within(&slip.span), ctx.offset),
                ..Suggestion::default()
            },
            detail: Detail {
                kind: Some(SuggestionKind::Operator),
                source: Some(Cow::Borrowed("what is meant")),
                fixes: Some(slip.written.clone()),
                ..Detail::default()
            },
            ..SemanticSuggestion::default()
        }]);
    }
    let token = ctx.token(within(&reading.typed));
    match reading.next {
        Next::Connector => Some(ask([Source::Connectors], &token)),
        Next::Value {
            operator,
            left: Some(left),
            ..
        } if matches!(operator.as_str(), "+" | "-") && left.starts_with("(date") => {
            Some(ask([Source::Durations], &token))
        }
        _ => None,
    }
}

/// How much of `text` (starting at a condition) belongs to that condition: up to the first pipe,
/// `;`, EOL, or closing bracket.
pub(crate) fn extent(text: &[u8]) -> usize {
    let (tokens, _) = lex(text, 0, &[], &[], false);
    tokens
        .iter()
        .find(|token| {
            let word = text
                .get(token.span.start..token.span.end)
                .unwrap_or_default();
            match token.contents {
                TokenContents::Pipe => word != b"&&",
                TokenContents::Semicolon | TokenContents::Eol => true,
                _ => matches!(word.first(), Some(b')' | b']' | b'}')),
            }
        })
        .map_or(text.len(), |token| token.span.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condition_chaining_slips_units_and_extents() {
        let val = |col: &str, op: &str, left: Option<&str>| Next::Value {
            column: col.into(),
            operator: op.into(),
            left: left.map(Into::into),
        };
        for (src, expected) in [
            ("", Next::Column),
            ("siz", Next::Column), // spellchecker:disable-line
            ("size ", Next::Operator),
            ("size >", Next::Operator),
            ("size > ", val("size", ">", None)),
            ("size > 1k", val("size", ">", None)),
            ("size > 1kb ", Next::Connector),
            ("size > 1kb a", Next::Connector),
            ("size > 1kb and ", Next::Column),
            ("size > 1kb and name ", Next::Operator),
            ("size > 1kb and name == ", val("name", "==", None)),
            ("not ", Next::Column),
            ("a == 1 or not b == 2 ", Next::Connector),
            (
                "modified > (date now) - ",
                val("modified", "-", Some("(date now)")),
            ),
            ("modified > (date now) - 1day ", Next::Connector),
        ] {
            assert_eq!(read(src.as_bytes()).expect(src).next, expected, "{src:?}");
        }

        for (src, written, meant) in [
            ("name = ", "=", "=="),
            ("name === foo", "===", "=="),
            ("size => 1kb ", "=>", ">="),
            ("name <> foo", "<>", "!="),
            ("a == 1 && ", "&&", "and"),
            ("a == 1 || b", "||", "or"),
            ("a == 1 AND b", "AND", "and"),
            ("a == True ", "True", "true"),
            ("size > 1 kb ", "1 kb", "1kb"),
        ] {
            let s = &read(src.as_bytes()).expect(src).slips[0];
            assert_eq!(
                (&src[s.span.clone()], s.written.as_str(), s.meant.as_str()),
                (written, written, meant)
            );
        }

        for partial in ["name =", "a == 1 &", "a == 1 AN"] {
            assert!(read(partial.as_bytes()).unwrap().slips.is_empty());
        }
        for (src, len) in [
            ("a = 1 and b", 11),
            ("a == 1 | get b", 7),
            ("a == 1 && b | c", 12),
            ("a == 1; b", 6),
        ] {
            assert_eq!(extent(src.as_bytes()), len);
        }
        assert_eq!((read(b"a == 1 | get b"), read(b"a == 1; b")), (None, None));
    }
}
