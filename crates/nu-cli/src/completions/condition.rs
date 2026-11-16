//! A row condition read word by word as it is written: what it can go on with at the cursor, and
//! which of its words say in another language what nushell says one way, as `=` for `==` and
//! `&&` for `and`.
//!
//! The text is read rather than its parse, because a condition being written is mostly what the
//! parser gives up on, and more so as it is chained: `a == 1 && b` has no shape the parser can
//! tell, but its words do.

use nu_parser::{TokenContents, lex};
use std::ops::Range;

/// What makes a comparison of what is on either side of it.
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

/// What computes with what is on either side of it.
const ARITHMETIC: &[&str] = &[
    "+", "-", "*", "/", "//", "**", "++", "mod", "bit-and", "bit-or", "bit-xor", "bit-shl",
    "bit-shr",
];

/// What joins comparisons.
const CONNECTORS: &[&str] = &["and", "or", "xor"];

/// The units a number is written with, as the parser knows them, in lower case.
const UNITS: &[&str] = &[
    "b", "kb", "mb", "gb", "tb", "pb", "eb", "kib", "mib", "gib", "tib", "pib", "eib", "ns", "us",
    "ms", "sec", "min", "hr", "day", "wk",
];

/// What a condition can go on with at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Next {
    /// A column, at its start or after a connector.
    Column,
    /// An operator after a column.
    Operator,
    /// A value after the operator `operator`, which the column `column` is compared with or
    /// computed from. `left` is what the operator works on when that is not the column, as the
    /// `(date now)` of `(date now) - ⌶`.
    Value {
        column: String,
        operator: String,
        left: Option<String>,
    },
    /// A connector, the comparison before it being complete.
    Connector,
}

/// Words that say what nushell says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Slip {
    /// Where the words are in the text read.
    pub span: Range<usize>,
    /// What is written.
    pub written: String,
    /// What nushell says instead.
    pub meant: String,
}

/// What [`read`] makes of a condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading {
    /// What can come at the cursor.
    pub next: Next,
    /// The word at the cursor, empty where it is after a space.
    pub typed: Range<usize>,
    /// The words that say what nushell says otherwise, before the one at the cursor.
    pub slips: Vec<Slip>,
}

/// The operator `word` was most likely written for, when it is none.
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

/// The connector `word` was most likely written for, when it is none.
fn connector_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "&&" | "&" | "AND" | "And" => "and",
        "||" | "OR" | "Or" => "or",
        "^" | "XOR" | "Xor" => "xor",
        _ => return None,
    })
}

/// The literal `word` was most likely written for, when it is none.
fn literal_meant(word: &str) -> Option<&'static str> {
    Some(match word {
        "True" | "TRUE" => "true",
        "False" | "FALSE" => "false",
        "None" | "NULL" | "Null" | "nil" => "null",
        _ => return None,
    })
}

/// Whether `word` is a plain number.
fn is_number(word: &str) -> bool {
    !word.is_empty()
        && word.chars().all(|c| c.is_ascii_digit() || c == '.')
        && word.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether `word` is a unit a number is written with.
fn is_unit(word: &str) -> bool {
    UNITS.contains(&word.to_ascii_lowercase().as_str())
}

/// Reads `text`, a condition from its start to the cursor. `None` when the cursor is past the
/// end of it, behind a `|` or `;`, or when its words cannot be told apart, which leaves the
/// condition to what its parse says.
pub(crate) fn read(text: &[u8]) -> Option<Reading> {
    let (tokens, _) = lex(text, 0, &[], &[], false);
    let mut words = Vec::with_capacity(tokens.len());
    for token in tokens {
        let range = token.span.start..token.span.end;
        match token.contents {
            TokenContents::Item | TokenContents::PipePipe | TokenContents::AssignmentOperator => {
                words.push(range)
            }
            // The lexer takes `&&` for the pipe it would be if it were one.
            TokenContents::Pipe if text.get(range.clone()) == Some(b"&&") => words.push(range),
            _ => return None,
        }
    }
    let spelt = |range: &Range<usize>| std::str::from_utf8(text.get(range.clone())?).ok();
    // The word the cursor is at the end of is not written yet.
    let typed = match words.last() {
        Some(last) if last.end == text.len() => words.pop()?,
        _ => text.len()..text.len(),
    };

    let mut next = Next::Column;
    let mut column = "";
    let mut left: Option<Range<usize>> = None;
    let mut slips = Vec::new();
    for range in &words {
        let word = spelt(range)?;
        let mut slip = |range: Range<usize>, written: &str, meant: &str| {
            slips.push(Slip {
                span: range,
                written: written.to_owned(),
                meant: meant.to_owned(),
            })
        };
        let value = |operator: &str, left: Option<String>| Next::Value {
            column: column.to_owned(),
            operator: operator.to_owned(),
            left,
        };
        next = match &next {
            Next::Column => match word {
                "not" | "!" => Next::Column,
                _ => {
                    column = word;
                    Next::Operator
                }
            },
            Next::Operator if CONNECTORS.contains(&word) => Next::Column,
            Next::Operator if COMPARISONS.contains(&word) || ARITHMETIC.contains(&word) => {
                value(word, None)
            }
            Next::Operator => {
                if let Some(meant) = operator_meant(word) {
                    slip(range.clone(), word, meant);
                    value(meant, None)
                } else {
                    slip(range.clone(), word, connector_meant(word)?);
                    Next::Column
                }
            }
            Next::Value { .. } => {
                if let Some(meant) = literal_meant(word) {
                    slip(range.clone(), word, meant);
                }
                left = Some(range.clone());
                Next::Connector
            }
            Next::Connector if CONNECTORS.contains(&word) => Next::Column,
            Next::Connector if ARITHMETIC.contains(&word) || COMPARISONS.contains(&word) => {
                let on = left.as_ref().and_then(spelt).map(str::to_owned);
                value(word, on)
            }
            Next::Connector => {
                let number = left
                    .as_ref()
                    .filter(|left| spelt(left).is_some_and(is_number))
                    .filter(|_| is_unit(word));
                if let Some(number) = number {
                    let number_text = spelt(number)?;
                    let whole = number.start..range.end;
                    let written = spelt(&whole)?.to_owned();
                    slip(whole, &written, &format!("{number_text}{word}"));
                    Next::Connector
                } else if let Some(meant) = connector_meant(word) {
                    slip(range.clone(), word, meant);
                    Next::Column
                } else {
                    let meant = operator_meant(word)?;
                    slip(range.clone(), word, meant);
                    let on = left.as_ref().and_then(spelt).map(str::to_owned);
                    value(meant, on)
                }
            }
        };
    }
    Some(Reading { next, typed, slips })
}

/// How much of `text`, which starts at a condition, is that condition: up to the first pipe,
/// `;`, or bracket that closes something opened before it.
pub(crate) fn extent(text: &[u8]) -> usize {
    let (tokens, _) = lex(text, 0, &[], &[], false);
    for token in &tokens {
        let word = text
            .get(token.span.start..token.span.end)
            .unwrap_or_default();
        let ends = match token.contents {
            TokenContents::Pipe => word != b"&&",
            TokenContents::Semicolon | TokenContents::Eol => true,
            _ => matches!(word.first(), Some(b')' | b']' | b'}')),
        };
        if ends {
            return token.span.start;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(text: &str) -> Next {
        read(text.as_bytes()).expect("a reading").next
    }

    fn value(column: &str, operator: &str) -> Next {
        Next::Value {
            column: column.into(),
            operator: operator.into(),
            left: None,
        }
    }

    /// The first slip of `text`, as written and as meant.
    fn slip(text: &str) -> (String, String) {
        let reading = read(text.as_bytes()).expect("a reading");
        let slip = reading.slips.first().expect("a slip").clone();
        assert_eq!(&text[slip.span.clone()], slip.written);
        (slip.written, slip.meant)
    }

    #[test]
    fn a_condition_goes_on_as_far_as_it_is_chained() {
        assert_eq!(next(""), Next::Column);
        assert_eq!(next("siz"), Next::Column);
        assert_eq!(next("size "), Next::Operator);
        assert_eq!(next("size >"), Next::Operator);
        assert_eq!(next("size > "), value("size", ">"));
        assert_eq!(next("size > 1k"), value("size", ">"));
        assert_eq!(next("size > 1kb "), Next::Connector);
        assert_eq!(next("size > 1kb a"), Next::Connector);
        assert_eq!(next("size > 1kb and "), Next::Column);
        assert_eq!(next("size > 1kb and name "), Next::Operator);
        assert_eq!(next("size > 1kb and name == "), value("name", "=="));
        assert_eq!(next("not "), Next::Column);
        assert_eq!(next("a == 1 or not b == 2 "), Next::Connector);
    }

    #[test]
    fn what_a_value_is_worked_out_from_is_kept() {
        assert_eq!(
            next("modified > (date now) - "),
            Next::Value {
                column: "modified".into(),
                operator: "-".into(),
                left: Some("(date now)".into()),
            }
        );
        assert_eq!(next("modified > (date now) - 1day "), Next::Connector);
    }

    #[test]
    fn a_word_from_another_language_is_read_as_what_it_means() {
        assert_eq!(slip("name = "), ("=".into(), "==".into()));
        assert_eq!(slip("name === foo"), ("===".into(), "==".into()));
        assert_eq!(slip("size => 1kb "), ("=>".into(), ">=".into()));
        assert_eq!(slip("name <> foo"), ("<>".into(), "!=".into()));
        assert_eq!(slip("a == 1 && "), ("&&".into(), "and".into()));
        assert_eq!(slip("a == 1 || b"), ("||".into(), "or".into()));
        assert_eq!(slip("a == 1 AND b"), ("AND".into(), "and".into()));
        assert_eq!(slip("a == True "), ("True".into(), "true".into()));
    }

    #[test]
    fn a_number_and_its_unit_written_apart_are_put_together() {
        let reading = read(b"size > 1 kb ").expect("a reading");
        let slip = reading.slips.first().expect("a slip");
        assert_eq!(slip.written, "1 kb");
        assert_eq!(slip.meant, "1kb");
        assert_eq!(reading.next, Next::Connector);
    }

    #[test]
    fn what_is_still_being_typed_is_no_slip() {
        assert!(read(b"name =").expect("a reading").slips.is_empty());
        assert!(read(b"a == 1 &").expect("a reading").slips.is_empty());
        assert!(read(b"a == 1 AN").expect("a reading").slips.is_empty());
    }

    #[test]
    fn a_condition_goes_as_far_as_what_ends_it() {
        assert_eq!(extent(b"a = 1 and b"), 11);
        assert_eq!(extent(b"a == 1 | get b"), 7);
        assert_eq!(extent(b"a == 1 && b | c"), 12);
        assert_eq!(extent(b"a == 1; b"), 6);
    }

    #[test]
    fn a_pipe_ends_the_condition() {
        assert_eq!(read(b"a == 1 | get b"), None);
        assert_eq!(read(b"a == 1; b"), None);
    }
}
