use fancy_regex::Regex;
use std::fmt::Write as _;
use std::sync::LazyLock;

// This hits, in order:
// • Any character of []:`{}#'";()|$,.!?=
// • Any digit (\d)
// • Any whitespace (\s)
// • A NUL, which must be escaped rather than written raw
// • Any other C0 control character and DEL, which are escaped as well
// • Case-insensitive sign-insensitive float "keywords" inf, infinity and nan.
static NEEDS_QUOTING_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[\[\]:`\{\}#'";\(\)\|\$,\.\d\s\x00-\x1f\x7f!?=]|(?i)^[+\-]?(inf(inity)?|nan)$"#)
        .expect("internal error: NEEDS_QUOTING_REGEX didn't compile")
});

pub fn needs_quoting(string: &str) -> bool {
    if string.is_empty() {
        return true;
    }
    // These are case-sensitive keywords
    match string {
        // `true`/`false`/`null` are active keywords in JSON and NUON
        // `&&` is denied by the nu parser for diagnostics reasons
        // (https://github.com/nushell/nushell/pull/7241)
        "true" | "false" | "null" | "&&" => return true,
        // The lexer reads these as redirections, wherever they stand (the `|` forms are quoted below)
        "o>" | "out>" | "o>>" | "out>>" | "e>" | "err>" | "e>>" | "err>>" | "o+e>" | "e+o>"
        | "out+err>" | "err+out>" | "o+e>>" | "e+o>>" | "out+err>>" | "err+out>>" => return true,
        _ => (),
    };
    // All other cases are handled here
    NEEDS_QUOTING_REGEX.is_match(string).unwrap_or(false)
}

/// A control character the writer escapes: every one except the five whitespace controls,
/// which stay verbatim inside quotes.
///
/// The set is C0 plus DEL rather than every `char::is_control` character: C1 controls
/// (U+0080..=U+009F) are written as they are, matching `to json` and the spec, which scopes
/// the escapes to C0 and DEL.
fn must_escape(c: char) -> bool {
    c.is_ascii_control() && !matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r')
}

pub fn escape_quote_string(string: &str) -> String {
    let mut output = String::with_capacity(string.len() + 2);
    output.push('"');

    for c in string.chars() {
        match c {
            '"' | '\\' => {
                output.push('\\');
                output.push(c);
            }
            // A raw NUL is rejected by the reader, so the writer must escape it rather
            // than emit a byte its own reader refuses.
            '\0' => output.push_str("\\0"),
            // The remaining control characters the reader spells with a one-character
            // escape.
            '\u{07}' => output.push_str("\\a"),
            '\u{08}' => output.push_str("\\b"),
            '\u{1b}' => output.push_str("\\e"),
            // Every other control character that must be escaped, DEL included, has no
            // short form. The whitespace controls fall through to the catch-all arm and
            // stay verbatim inside the quotes: the spec allows it, it keeps multi-line
            // strings readable, and it reads back unchanged.
            c if must_escape(c) => {
                let _ = write!(output, "\\u{{{:x}}}", c as u32);
            }
            _ => output.push(c),
        }
    }

    output.push('"');
    output
}

/// Returns a raw string representation if the string contains quotes or backslashes.
/// Otherwise returns None (caller should use regular quoting or bare string).
///
/// A string holding a control character that must be escaped also returns None, even when it
/// has a quote or a backslash: a raw string reproduces its content byte for byte, so it cannot
/// carry the escape and the byte inside one would be written verbatim.
///
/// Raw strings avoid escaping by using `r#'...'#` syntax with enough `#` characters
/// to ensure the closing delimiter is unambiguous.
///
/// Note: Nushell requires at least one `#` in raw strings (i.e., `r#'...'#` not `r'...'`).
pub fn as_raw_string(s: &str) -> Option<String> {
    // Only use raw strings if they would avoid escaping. The escape check comes first so the
    // scan stays single-pass: a raw string cannot represent `\0` at all, and it cannot carry
    // the `\b` escape either, so a value holding a control character that must be escaped has
    // to fall through to `escape_quote_string`, which writes the escape.
    if s.chars().any(must_escape) || !s.contains(['"', '\\']) {
        return None;
    }

    // Find minimum # count needed for delimiter.
    // Nushell requires at least one #, so start at 1.
    // Need to avoid both:
    // - `'#...#` patterns in content that would close early
    // - leading `###...` content, because the opening quote plus the first
    //   `###` would also be parsed as a closing delimiter
    let mut hash_count = 1;
    loop {
        let hashes = "#".repeat(hash_count);
        let closing = format!("'{}", hashes);

        if !s.starts_with(&hashes) && !s.contains(&closing) {
            return Some(format!("r{hashes}'{s}'{hashes}"));
        }

        hash_count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::{as_raw_string, escape_quote_string, needs_quoting};

    #[test]
    fn escape_quote_string_escapes_nul_as_backslash_zero() {
        // The reader is specified to reject a raw NUL, so the writer must not emit one.
        assert_eq!(escape_quote_string("a\0b"), r#""a\0b""#);
        assert_eq!(escape_quote_string("\0"), r#""\0""#);
        assert!(
            !escape_quote_string("\0").contains('\0'),
            "the escaped form must not contain a raw NUL"
        );
    }

    #[test]
    fn escape_quote_string_still_escapes_quotes_and_backslashes() {
        // The NUL arm must not have displaced the existing escapes.
        assert_eq!(escape_quote_string(r#"a"b"#), r#""a\"b""#);
        assert_eq!(escape_quote_string(r"a\b"), r#""a\\b""#);
        assert_eq!(escape_quote_string("a\0b\"c"), r#""a\0b\"c""#);
    }

    #[test]
    fn needs_quoting_forces_a_nul_to_be_quoted() {
        // Without this, a NUL-bearing string is written as a bare word with a raw NUL
        // inside it, which no conforming reader will accept.
        assert!(needs_quoting("a\0b"));
        assert!(needs_quoting("\0"));
        // ...and nothing else changed: ordinary strings still take the fast path.
        assert!(!needs_quoting("hello"));
        assert!(!needs_quoting("plain_name"));
    }

    #[test]
    fn needs_quoting_forces_redirections_to_be_quoted() {
        for redirection in ["o>", "err>>", "out+err>", "e+o>>"] {
            assert!(needs_quoting(redirection), "{redirection}");
        }
        assert!(!needs_quoting("a>b"));
        assert!(!needs_quoting(">"));
    }

    #[test]
    fn raw_string_uses_single_hash_when_safe() {
        assert_eq!(
            as_raw_string(r#"hello \"world\""#),
            Some(r#"r#'hello \"world\"'#"#.to_string())
        );
    }

    #[test]
    fn raw_string_is_refused_when_the_value_has_a_nul() {
        // A raw string cannot represent the `\0` escape, so one would come back out
        // as a raw NUL. Refusing it hands the value to `escape_quote_string` instead.
        for value in ["a\0\"b", "\0\"", "a\\b\0"] {
            assert_eq!(
                as_raw_string(value),
                None,
                "a NUL-bearing value must not take the raw form: {value:?}"
            );
        }

        // And nothing else changed: a NUL-free value that needs escaping still gets it.
        assert_eq!(
            as_raw_string(r#"hello \"world\""#),
            Some(r#"r#'hello \"world\"'#"#.to_string())
        );
    }

    #[test]
    fn raw_string_uses_more_hashes_for_quote_hash_sequence() {
        assert_eq!(
            as_raw_string(r#"contains '# and "quote""#),
            Some(r##"r##'contains '# and "quote"'##"##.to_string())
        );
    }

    #[test]
    fn raw_string_uses_more_hashes_when_content_starts_with_hash() {
        let input = "# example.toml\nname = \"my-app\"\nversion = \"1.0.0\"\n";

        assert_eq!(
            as_raw_string(input),
            Some(
                r##"r##'# example.toml
name = "my-app"
version = "1.0.0"
'##"##
                    .to_string()
            )
        );
    }

    #[test]
    fn raw_string_scales_hash_count_for_longer_sequences() {
        assert_eq!(
            as_raw_string(r#"contains '## and "quote""#),
            Some(r###"r###'contains '## and "quote"'###"###.to_string())
        );
    }

    #[test]
    fn escape_quote_string_escapes_control_characters() {
        // The reader accepts \a, \b, \e and \u{..} escapes, so the writer must spell
        // control characters that way instead of emitting raw bytes that corrupt the
        // terminal when the document is displayed.
        assert_eq!(escape_quote_string("a\u{7}b"), r#""a\ab""#);
        assert_eq!(escape_quote_string("a\u{8}b"), r#""a\bb""#);
        assert_eq!(escape_quote_string("a\u{1b}b"), r#""a\eb""#);
        assert_eq!(escape_quote_string("a\u{1}b"), r#""a\u{1}b""#);
        // Whitespace stays verbatim inside the quotes: the spec allows it and it reads back.
        assert_eq!(escape_quote_string("a\tb\nc\rd"), "\"a\tb\nc\rd\"");
    }

    #[test]
    fn c1_controls_are_written_verbatim() {
        // The escaper's scope is C0 plus DEL; C1 controls stay verbatim, like `to json`
        // and like the writer on main. U+009B is an 8-bit CSI, so the narrow scope is a
        // deliberate choice that keeps the writer in agreement with the spec.
        assert_eq!(escape_quote_string("a\u{9b}b c"), "\"a\u{9b}b c\"");
        // A C1 does not push a value off the raw form either: it is not escaped, so a raw
        // string can still carry it verbatim.
        assert_eq!(
            as_raw_string("a\u{9b}b\"c"),
            Some("r#'a\u{9b}b\"c'#".to_string())
        );
    }

    #[test]
    fn needs_quoting_forces_control_characters_to_be_quoted() {
        // Without this, a control-character string is written as a bare word with the raw
        // byte inside it, which corrupts the terminal when the document is displayed.
        for value in [
            "a\u{7}b", "a\u{8}b", "a\u{1b}b", "a\u{1}b", "\u{1f}", "a\u{7f}b",
        ] {
            assert!(needs_quoting(value), "{value:?} must be quoted");
        }
        // ...and nothing else changed: ordinary strings still take the fast path.
        assert!(!needs_quoting("hello"));
        assert!(!needs_quoting("plain_name"));
    }

    #[test]
    fn raw_string_is_refused_when_the_value_has_control_characters() {
        // A raw string reproduces its content byte for byte, so it cannot carry the \b
        // escape; refusing it hands the value to escape_quote_string instead.
        for value in ["a\u{8}\"b", "\u{1b}\"", "a\\b\u{7}"] {
            assert_eq!(
                as_raw_string(value),
                None,
                "a control character must not take the raw form: {value:?}"
            );
        }
        // And nothing else changed: a control-free value that needs escaping still gets it.
        assert_eq!(as_raw_string(r#"a\"b"#), Some(r#"r#'a\"b'#"#.to_string()));
    }
}
