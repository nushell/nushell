//! What taking a suggestion does to the line beyond putting its value in: how much of the word
//! at the cursor it replaces, whether a space follows it, and the closure a command that takes
//! only a closure opens.

use super::{Detail, SemanticSuggestion};
use nu_parser::cursor;
use nu_protocol::{DeclId, SuggestionKind, SyntaxShape, Type, engine::EngineState};
use reedline::Opening;
use std::path::is_separator;

const WORD_ENDS: &[char] = &[
    '|', ';', '(', ')', '{', '}', '[', ']', ',', '\'', '"', '`', '=', ':', '@', '#',
];

/// Whether the cursor that `typed` ends at is in a word: one that has begun before it. A cursor
/// where a word may begin is before the word that follows it, which is then no part of what is
/// completed: what is taken there is a word of its own.
pub(crate) fn in_a_word(typed: &str) -> bool {
    typed
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace() && !matches!(c, '|' | ';' | '(' | '{' | '[' | ','))
}

/// How far the word `item` completes goes on past the cursor, in `after`, the text that follows
/// the cursor on its line, where the word is not quoted: a quoted one is as long as the lexer
/// reads it.
pub(crate) fn rest_of_word(after: &str, item: &SemanticSuggestion) -> usize {
    let path = matches!(
        item.detail.kind,
        Some(SuggestionKind::File | SuggestionKind::Directory)
    );
    let member = matches!(item.detail.kind, Some(SuggestionKind::CellPath));
    let value = &item.suggestion.value;
    for (at, c) in after.char_indices() {
        if c.is_whitespace()
            || WORD_ENDS.contains(&c)
            || (path && is_separator(c))
            || (member && matches!(c, '.' | '?' | '!'))
        {
            let value = value.trim_end_matches(['"', '\'', '`']);
            return if value.ends_with(c) && !c.is_whitespace() {
                at + c.len_utf8()
            } else {
                at
            };
        }
    }
    after.len()
}

/// Take a directory in quotes for its own part of the path alone, where the word goes on past it
/// in `after`, the text after the `cursor`: the quote that closes the word is then the word's.
pub(crate) fn keep_what_follows(after: &str, cursor: usize, item: &mut SemanticSuggestion) {
    let end = cursor + rest_of_word(after, item);
    let more = after.get(end - cursor..).is_some_and(|rest| {
        !rest.is_empty() && !rest.starts_with(['"', '\'', '`']) && !rest.starts_with(is_separator)
    });
    if matches!(item.detail.kind, Some(SuggestionKind::Directory))
        && more
        && end < item.suggestion.span.end
        && item.suggestion.value.ends_with(['"', '\'', '`'])
    {
        item.suggestion.value.pop();
        item.suggestion.span.end = end;
    }
}

/// Whether a value ends an argument, so that a space should follow it once it is taken.
pub(crate) fn ends_an_argument(value: &str, kind: Option<&SuggestionKind>) -> bool {
    !matches!(kind, Some(SuggestionKind::Directory))
        && !value.ends_with(|c: char| {
            is_separator(c)
                || matches!(
                    c,
                    '@' | '#' | '=' | ':' | '.' | ',' | '~' | '(' | '[' | '{' | '$'
                )
        })
}

/// Build a `"<name> <rest>"` suggestion when the user forgot a space after `name` in `typed`.
pub(crate) fn space_between(
    base: &SemanticSuggestion,
    name: &str,
    rest: &str,
    typed: &str,
) -> Option<SemanticSuggestion> {
    if !rest.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '.' | '/' | '~' | '-')) {
        return None;
    }
    let both = format!("{name} {rest}");
    Some(SemanticSuggestion {
        suggestion: reedline::Suggestion {
            value: both.clone(),
            display_override: Some(both),
            description: Some(format!("`{name}`, then `{rest}`: a space between")),
            match_indices: Some(Vec::new()),
            append_whitespace: !rest.ends_with('/'),
            ..base.suggestion.clone()
        },
        detail: Detail {
            fixes: Some(typed.to_owned()),
            ..base.detail.clone()
        },
        score: None,
        ..base.clone()
    })
}

/// Whether a value of type `ty` may go on with a cell path, as a record's or a table's does.
pub(crate) fn has_members(ty: &Type) -> bool {
    match ty {
        Type::List(inner) => has_members(inner),
        ty => matches!(
            ty,
            Type::Record(_) | Type::Table(_) | Type::Any | Type::Custom(_)
        ),
    }
}

/// `text` up to its first `<placeholder>`, which the cursor is left at, if it has one that is not
/// in a string.
pub(super) fn next_placeholder(text: &str) -> Option<Opening> {
    let start = (cursor::placeholders(text).map(|found| found.start))
        .find(|start| cursor::placeholder_at(text, *start).is_some())?;
    Some(Opening {
        text: text[..start].to_owned(),
        cursor: start,
    })
}

/// The closure `item` opens once taken, when it is a command that takes only a closure (`each`)
/// or a flag that takes one. `follows` is the text after what `item` replaces.
pub(crate) fn closure_opening(
    item: &SemanticSuggestion,
    engine_state: &EngineState,
    follows: &str,
) -> Option<Opening> {
    if !follows
        .trim_start()
        .chars()
        .next()
        .is_none_or(|c| matches!(c, '|' | ')' | '}' | ';'))
    {
        return None;
    }
    let known = |decl_id: DeclId| decl_id.get() < engine_state.num_decls();
    let (decl_id, shape) = match &item.detail.kind {
        Some(SuggestionKind::Command(_, Some(decl_id))) if known(*decl_id) => {
            match &*engine_state
                .get_decl(*decl_id)
                .signature()
                .required_positional
            {
                [only] => (*decl_id, only.shape.clone()),
                _ => return None,
            }
        }
        Some(SuggestionKind::Flag) => {
            let decl_id = item.detail.help_at.as_ref()?.command;
            known(decl_id).then_some(())?;
            let sig = engine_state.get_decl(decl_id).signature();
            let name = item.suggestion.value.trim_start_matches('-');
            let flag = sig
                .named
                .iter()
                .find(|f| f.long == name || f.short.is_some_and(|s| name == s.to_string()))?;
            (decl_id, flag.arg.clone()?)
        }
        _ => return None,
    };
    let params = match shape {
        SyntaxShape::Block => 0,
        SyntaxShape::Closure(params) => params.as_ref().map_or(0, Vec::len),
        _ => return None,
    };
    let (text, cursor) = braces_for(params, decl_id, engine_state);
    Some(Opening {
        text: format!(" {text}"),
        cursor: cursor + 1,
    })
}

/// The braces of a closure of `params` parameters that the command `decl_id` takes, and where
/// the cursor goes in them. A closure of several parameters is opened with the names an example
/// of the command gives them.
fn braces_for(params: usize, decl_id: DeclId, engine_state: &EngineState) -> (String, usize) {
    if params < 2 {
        return ("{  }".to_owned(), 2);
    }
    let named = engine_state
        .get_decl(decl_id)
        .examples()
        .iter()
        .find_map(|ex| {
            let (names, _) = ex.example.split_once("{|")?.1.split_once('|')?;
            (!names.trim().is_empty() && names.split(',').count() == params)
                .then(|| names.trim().to_owned())
        });
    match named {
        Some(names) => {
            let open = format!("{{|{names}| ");
            let cursor = open.len();
            (format!("{open} }}"), cursor)
        }
        // Nothing names them: the cursor is between the bars, where their names go.
        None => ("{|| }".to_owned(), 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_of_word_and_argument_ending() {
        let string = SuggestionKind::Value(Type::String);
        for (val, kind, after, expected) in [
            ("size", SuggestionKind::CellPath, "ze > 1k", 2),
            ("size", SuggestionKind::CellPath, "ze.b", 2),
            ("origin/main", string, "in/x | y", 4),
            ("src/main.rs", SuggestionKind::File, "in.rs", 5),
            ("src/main.rs", SuggestionKind::File, "in/lib.rs", 2),
            ("src/main/", SuggestionKind::Directory, "in/lib.rs", 3),
            ("size", SuggestionKind::CellPath, "", 0),
        ] {
            let item = SemanticSuggestion::new(val, kind, reedline::Span::default());
            assert_eq!(rest_of_word(after, &item), expected, "{val} / {after}");
        }

        let str_kind = SuggestionKind::Value(Type::String);
        assert!(ends_an_argument("rethink/hints", Some(&str_kind)));
        assert!(ends_an_argument("Cargo.toml", Some(&SuggestionKind::File)));
        assert!(!ends_an_argument(
            "crates/",
            Some(&SuggestionKind::Directory)
        ));
        assert!(!ends_an_argument("root@", Some(&str_kind)));
        assert!(!ends_an_argument("PATH=", Some(&str_kind)));
    }
}
