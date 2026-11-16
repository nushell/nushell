//! Placeholders: the words of an example that the user is to replace, written `<name>` as navi
//! writes them (`git checkout -b <branch>`). The name is letters, digits, `_` and `-`, and
//! nothing else makes one, so a type such as `list<int>` or a redirection is never mistaken
//! for a placeholder.
//!
//! The pages of tldr write them `{{name}}`; [`from_tldr`] turns those into the same thing.

use std::ops::Range;

/// Whether `c` may be in the name of a placeholder.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

/// The byte ranges of the placeholders in `text`, in order, each from its `<` to its `>`.
pub(crate) fn find(text: &str) -> Vec<Range<usize>> {
    text.match_indices('<')
        .filter_map(|(start, _)| {
            let name = &text[start + 1..];
            let len = name.find('>').filter(|&len| len > 0)?;
            let wholly_a_name = name[..len].chars().all(is_name_char);
            // `list<int>` is a type: a placeholder starts a word.
            let starts_a_word = text[..start]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_alphanumeric() && before != '_');
            (wholly_a_name && starts_a_word).then_some(start..start + 1 + len + 1)
        })
        .collect()
}

/// The placeholder the cursor is in or at the end of, when the line is not inside a quote at
/// its start: `echo "a <b> c"` holds text, not a placeholder.
pub(crate) fn at(line: &str, cursor: usize) -> Option<Range<usize>> {
    let found = find(line)
        .into_iter()
        .find(|found| (found.start..=found.end).contains(&cursor))?;
    let unquoted = |quote| line[..found.start].matches(quote).count().is_multiple_of(2);
    ['"', '\'', '`'].into_iter().all(unquoted).then_some(found)
}

/// `code` with the `{{placeholders}}` of a tldr page written the way placeholders are here.
///
/// A name that is a path or has spaces (`{{path/to/file}}`) becomes the words of it joined
/// with `_`. tldr's choice between the short and the long form of an option
/// (`{{[-f|--force]}}`) is not a word to replace: the first form is written in its place.
pub(crate) fn from_tldr(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open + 2..].find("}}") else {
            break;
        };
        out.push_str(&rest[..open]);
        let inner = rest[open + 2..open + 2 + close].trim();
        match inner.strip_prefix('[').and_then(|o| o.strip_suffix(']')) {
            Some(options) => out.push_str(options.split('|').next().unwrap_or(options).trim()),
            None => {
                let words: Vec<&str> = inner
                    .split(|c: char| !is_name_char(c))
                    .filter(|word| !word.is_empty())
                    .collect();
                out.push('<');
                out.push_str(&if words.is_empty() {
                    "value".to_owned()
                } else {
                    words.join("_")
                });
                out.push('>');
            }
        }
        rest = &rest[open + 2 + close + 2..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placeholder_is_a_word_in_angle_brackets_and_nothing_else() {
        let found = |text: &str| -> Vec<String> {
            find(text)
                .iter()
                .map(|r| text[r.clone()].to_owned())
                .collect()
        };
        assert_eq!(
            found("git checkout -b <branch> <from-ref>"),
            ["<branch>", "<from-ref>"]
        );
        assert_eq!(found("--name=<value>"), ["<value>"]);
        assert!(found("def f [x: list<int>] {}").is_empty());
        assert!(found("a <b c> <> < d>").is_empty());
    }

    #[test]
    fn the_cursor_in_or_at_the_end_of_one_is_at_it() {
        let line = "git checkout -b <branch> now";
        let found = |cursor| at(line, cursor).map(|r| line[r].to_owned());
        assert_eq!(found(16).as_deref(), Some("<branch>"));
        assert_eq!(found(20).as_deref(), Some("<branch>"));
        assert_eq!(found(24).as_deref(), Some("<branch>"));
        assert_eq!(found(15), None);
        assert_eq!(found(25), None);
        // In a string it is text.
        assert_eq!(at("echo \"a <b> c\"", 9), None);
    }

    #[test]
    fn tldr_placeholders_are_written_the_same_way() {
        assert_eq!(
            from_tldr("git checkout -b {{branch_name}}"),
            "git checkout -b <branch_name>"
        );
        assert_eq!(
            from_tldr("cp {{path/to/source file}} {{path/to/target}}"),
            "cp <path_to_source_file> <path_to_target>"
        );
        assert_eq!(
            from_tldr("tar {{[-x|--extract]}} {{[-f|--file]}} <a>"),
            "tar -x -f <a>"
        );
        assert_eq!(from_tldr("echo {{open"), "echo {{open");
        assert_eq!(from_tldr("echo {{...}}"), "echo <value>");
    }
}
