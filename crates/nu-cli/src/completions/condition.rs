//! A row condition read word by word as it is written: what it can go on with at the cursor, and
//! which of its words say in another language what Nushell says one way (`=` for `==`, `&&` for
//! `and`).
//!
//! The text is read rather than its parse, because a condition being written is mostly what the
//! parser gives up on, and more so as it is chained: `a == 1 && b` has no shape the parser can
//! tell, but its words do.

use super::{Context, SemanticSuggestion, Source, ask};
use nu_parser::{TokenContents, lex, operator_from_bytes};
use nu_protocol::{
    SUPPORTED_FILESIZE_UNITS, Span, SuggestionKind,
    ast::{Block, Expr, Expression, Operator, SUPPORTED_DURATION_UNITS, Traverse},
    engine::StateWorkingSet,
};
use std::{borrow::Cow, ops::Range};

/// What a condition can go on with at the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next<'t> {
    Column,
    Operator,
    /// A value after `operator`, which `left` is before where the value before it is computed
    /// further, as in `(date now) - ⌶`.
    Value {
        operator: &'t str,
        left: Option<&'t str>,
    },
    Connector,
}

/// Words that say what Nushell says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Slip<'t> {
    pub(crate) span: Range<usize>,
    pub(crate) written: &'t str,
    pub(crate) meant: Cow<'t, str>,
}

/// What [`read`] makes of a condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading<'t> {
    next: Next<'t>,
    typed: Range<usize>,
    pub(crate) slips: Vec<Slip<'t>>,
}

/// Whether `word` joins two conditions (`and`), or else is an operator of one (`==`, `+`).
/// `None` where it is no operator.
fn joins(word: &str) -> Option<bool> {
    operator_from_bytes(word.as_bytes()).map(|read| matches!(read, Operator::Boolean(_)))
}

/// Whether `word` is a unit of a number, in any case.
fn is_unit(word: &str) -> bool {
    SUPPORTED_DURATION_UNITS
        .iter()
        .chain(&SUPPORTED_FILESIZE_UNITS)
        .any(|unit| unit.eq_ignore_ascii_case(word))
}

fn operator_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "=" | "===" | "is" | "eq" | "equals" => "==",
        "!==" | "<>" | "=!" | "ne" | "isnt" | "is-not" => "!=",
        "=>" | "ge" | "gte" => ">=",
        "=<" | "le" | "lte" => "<=",
        "gt" => ">",
        "lt" => "<",
        "~=" | "~" | "matches" | "match" => "=~",
        "contains" => "has",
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
pub(crate) fn read(text: &[u8]) -> Option<Reading<'_>> {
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
    let spelt = |r: Range<usize>| std::str::from_utf8(text.get(r)?).ok();
    let is_num = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_digit())
            && w.chars().all(|c| c.is_ascii_digit() || c == '.')
    };
    let typed = match words.last() {
        Some(last) if last.end == text.len() => words.pop()?,
        _ => text.len()..text.len(),
    };

    // The value before the word read, and where it starts.
    let mut left: Option<(usize, &str)> = None;
    let (mut next, mut slips) = (Next::Column, Vec::new());
    for range in words {
        let word = spelt(range.clone())?;
        let mut slip = |meant: &'static str| {
            slips.push(Slip {
                span: range.clone(),
                written: word,
                meant: meant.into(),
            });
            meant
        };
        next = match next {
            Next::Column if matches!(word, "not" | "!") => Next::Column,
            Next::Column => Next::Operator,
            Next::Value { .. } => {
                if let Some(meant) = literal_meant(word) {
                    slip(meant);
                }
                left = Some((range.start, word));
                Next::Connector
            }
            Next::Operator | Next::Connector => {
                // A value is computed further only where one is before the operator.
                let left = left.filter(|_| next == Next::Connector);
                let value = |operator| Next::Value {
                    operator,
                    left: left.map(|(_, value)| value),
                };
                match (joins(word), left) {
                    (Some(true), _) => Next::Column,
                    (Some(false), _) => value(word),
                    (None, Some((start, number))) if is_num(number) && is_unit(word) => {
                        let span = start..range.end;
                        slips.push(Slip {
                            written: spelt(span.clone())?,
                            meant: format!("{number}{word}").into(),
                            span,
                        });
                        Next::Connector
                    }
                    (None, _) => match connector_meant(word) {
                        Some(meant) => {
                            slip(meant);
                            Next::Column
                        }
                        None => value(slip(operator_meant(word)?)),
                    },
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
        let mut meant = ctx
            .token(within(&slip.span))
            .offer(slip.meant.as_ref(), SuggestionKind::Operator)
            .ends_word(false);
        meant.detail.source = Some(Cow::Borrowed("what is meant"));
        meant.detail.fixes = Some(slip.written.to_owned());
        return Some(vec![meant]);
    }
    let token = ctx.token(within(&reading.typed));
    match reading.next {
        Next::Connector => Some(ask([Source::Connectors], &token)),
        Next::Value {
            operator,
            left: Some(left),
        } if matches!(operator, "+" | "-") && left.starts_with("(date") => {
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
    fn what_may_come_next_is_known() {
        let val = |operator, left| Next::Value { operator, left };
        for (src, expected) in [
            ("", Next::Column),
            ("siz", Next::Column), // spellchecker:disable-line
            ("size ", Next::Operator),
            ("size >", Next::Operator),
            ("size > ", val(">", None)),
            ("size > 1k", val(">", None)),
            ("size > 1kb ", Next::Connector),
            ("size > 1kb a", Next::Connector),
            ("size > 1kb and ", Next::Column),
            ("size > 1kb and name ", Next::Operator),
            ("size > 1kb and name == ", val("==", None)),
            ("not ", Next::Column),
            ("a == 1 or not b == 2 ", Next::Connector),
            ("modified > (date now) - ", val("-", Some("(date now)"))),
            ("modified > (date now) - 1day ", Next::Connector),
        ] {
            assert_eq!(read(src.as_bytes()).expect(src).next, expected, "{src:?}");
        }
    }

    #[test]
    fn an_operator_of_another_language_is_a_slip() {
        for (src, written, meant) in [
            ("name = ", "=", "=="),
            ("name === foo", "===", "=="),
            ("size => 1kb ", "=>", ">="),
            ("size equals 1kb and tags contains a", "equals", "=="),
            ("tags contains a", "contains", "has"),
            ("name <> foo", "<>", "!="),
            ("a == 1 && ", "&&", "and"),
            ("a == 1 || b", "||", "or"),
            ("a == 1 AND b", "AND", "and"),
            ("a == True ", "True", "true"),
            ("size > 1 kb ", "1 kb", "1kb"),
        ] {
            let s = &read(src.as_bytes()).expect(src).slips[0];
            assert_eq!(
                (&src[s.span.clone()], s.written, s.meant.as_ref()),
                (written, written, meant)
            );
        }

        for partial in ["name =", "a == 1 &", "a == 1 AN"] {
            assert!(read(partial.as_bytes()).unwrap().slips.is_empty());
        }
    }

    #[test]
    fn a_condition_ends_at_a_pipe_or_a_semicolon() {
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
