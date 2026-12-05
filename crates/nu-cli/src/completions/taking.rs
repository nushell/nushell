//! What taking a suggestion does to the line beyond putting its value in: how much of the word
//! at the cursor it replaces, and whether a space follows it.

use super::SemanticSuggestion;
use nu_protocol::{SuggestionKind, Type};
use std::path::is_separator;

/// Characters that end a word on the line, whatever is being completed.
const WORD_ENDS: &[char] = &[
    '|', ';', '(', ')', '{', '}', '[', ']', ',', '\'', '"', '`', '=', ':', '@',
];

/// How far the word `item` completes goes on past the cursor, in `after`, the text that follows
/// the cursor on its line. `replaced` is the part of the word before the cursor.
///
/// A suggestion replaces the whole word, not only what is before the cursor: taking `size` at
/// `si⌶ze` makes `size`, not `sizeze`. The word is a name, a path up to its next separator, a
/// cell path's member, or a quoted string to its closing quote. A character that ends the word
/// is replaced too when the suggestion ends with it, as `src/` does `/`.
pub(crate) fn rest_of_word(after: &str, replaced: &str, item: &SemanticSuggestion) -> usize {
    if let Some(quote) = replaced
        .chars()
        .next()
        .filter(|c| matches!(c, '\'' | '"' | '`'))
    {
        let open = !replaced[quote.len_utf8()..].contains(quote);
        return match after.find(quote) {
            Some(at) if open && !after[..at].contains('\n') => at + quote.len_utf8(),
            _ => 0,
        };
    }
    let path = matches!(
        item.kind,
        Some(SuggestionKind::File | SuggestionKind::Directory)
    );
    let member = matches!(item.kind, Some(SuggestionKind::CellPath));
    let value = &item.suggestion.value;
    for (at, c) in after.char_indices() {
        let ends = c.is_whitespace()
            || WORD_ENDS.contains(&c)
            || (path && is_separator(c))
            || (member && matches!(c, '.' | '?' | '!'));
        if ends {
            return if value.ends_with(c) && !c.is_whitespace() {
                at + c.len_utf8()
            } else {
                at
            };
        }
    }
    after.len()
}

/// Whether a value ends an argument, so that a space should follow it once it is taken: not when
/// it ends in a character that more is written after, as a directory's `/`, `user@`, `key=` or
/// `$env.` do.
pub(crate) fn ends_an_argument(value: &str, kind: Option<&SuggestionKind>) -> bool {
    if matches!(kind, Some(SuggestionKind::Directory)) {
        return false;
    }
    !value.ends_with(|c: char| {
        is_separator(c) || matches!(c, '@' | '=' | ':' | '.' | ',' | '(' | '[' | '{' | '$')
    })
}

/// Whether a value of type `ty` may go on with a cell path, as a record's or a table's does:
/// then no space follows it, for a `.` to be typed. A list of plain values, such as `PATH`, is
/// piped on more often than indexed.
pub(crate) fn has_members(ty: &Type) -> bool {
    match ty {
        Type::List(inner) => has_members(inner),
        ty => matches!(
            ty,
            Type::Record(_) | Type::Table(_) | Type::Any | Type::Custom(_)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reedline::Suggestion;

    fn item(value: &str, kind: SuggestionKind) -> SemanticSuggestion {
        SemanticSuggestion {
            suggestion: Suggestion {
                value: value.to_owned(),
                ..Suggestion::default()
            },
            kind: Some(kind),
            ..SemanticSuggestion::default()
        }
    }

    #[test]
    fn the_rest_of_the_word_is_replaced_too() {
        let column = item("size", SuggestionKind::CellPath);
        assert_eq!(rest_of_word("ze > 1k", "si", &column), 2);
        assert_eq!(
            rest_of_word("ze.b", "si", &column),
            2,
            "a member ends at `.`"
        );

        let branch = item(
            "origin/main",
            SuggestionKind::Value(nu_protocol::Type::String),
        );
        assert_eq!(rest_of_word("in/x | y", "origin/ma", &branch), 4);

        let file = item("src/main.rs", SuggestionKind::File);
        assert_eq!(rest_of_word("in.rs", "src/ma", &file), 5);
        assert_eq!(rest_of_word("in/lib.rs", "src/ma", &file), 2);
        let dir = item("src/main/", SuggestionKind::Directory);
        assert_eq!(
            rest_of_word("in/lib.rs", "src/ma", &dir),
            3,
            "a directory takes the separator it ends with"
        );

        let quoted = item("'my file.txt'", SuggestionKind::File);
        assert_eq!(rest_of_word("le.txt' x", "'my fi", &quoted), 7);
        assert_eq!(rest_of_word("", "", &column), 0);
    }

    #[test]
    fn a_space_follows_only_a_finished_argument() {
        let string = SuggestionKind::Value(nu_protocol::Type::String);
        assert!(ends_an_argument("rethink/hints", Some(&string)));
        assert!(ends_an_argument("Cargo.toml", Some(&SuggestionKind::File)));
        assert!(!ends_an_argument(
            "crates/",
            Some(&SuggestionKind::Directory)
        ));
        assert!(!ends_an_argument("root@", Some(&string)));
        assert!(!ends_an_argument("PATH=", Some(&string)));
    }
}
