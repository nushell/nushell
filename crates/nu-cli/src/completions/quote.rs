//! Spelling a completion as a Nushell token.
//!
//! Every completion that inserts user data (a file name, a command name, a cell-path member, a
//! module item) goes through [`quote`], which returns text that the parser reads back as exactly
//! the input. The rules come from what `nu-parser` does with a word:
//!
//! * The lexer (`lex.rs`) ends a word at ASCII whitespace, `|` and `;`, starts a comment at a `#`
//!   that begins a word and a raw string at `r#` anywhere in one, and nests `(`, `[` and `{`. A
//!   quote starts a string anywhere in a word. A whole word that is `=` or one of the other
//!   assignment operators, a redirection (`o>`, `e>|`, ...) or `&&` becomes an operator token.
//! * `parse_value` reads a word that starts with `$`, `(`, `{` or `r#` as an expression, and a
//!   word in an `any` slot as a number, a filesize, a duration, a date, a range, `true`, `false`
//!   or `null` before it falls back to a string. A leading `-` is a flag, `^` an external call,
//!   `%` a builtin, `@` an attribute, and a leading `~` is the home directory in a path slot.
//! * `parse_path_like` treats only `'...'` and `"..."` as quoted. A backtick word is still
//!   expanded: its `~` is the home directory and its glob characters are patterns.
//! * Only a double-quoted string has escapes. Single quotes and backticks hold their content
//!   verbatim and cannot hold their own delimiter; a raw control character is only reliably
//!   written as an escape.

use nu_parser::unescape_unquote_string;
use nu_path::expand_tilde;
use nu_protocol::Span;
use std::{borrow::Cow, fmt::Write as _, path::is_separator};

/// The three quote characters Nushell strings use.
pub const QUOTES: [char; 3] = ['"', '\'', '`'];

/// A kind of quote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quote {
    /// `"..."`: the only kind with escapes, so the only one that can hold anything.
    Double,
    /// `'...'`: verbatim, and the delimiter of a literal that a glob slot does not expand.
    Single,
    /// `` `...` ``: a bare word that may hold spaces, verbatim, but still expanded by path slots.
    Backtick,
}

impl Quote {
    /// The quote that opens `typed`, if it opens one: the user is inside it while typing.
    pub fn opened_by(typed: &str) -> Option<Self> {
        match typed.chars().next()? {
            '"' => Some(Self::Double),
            '\'' => Some(Self::Single),
            '`' => Some(Self::Backtick),
            _ => None,
        }
    }

    /// The quote that `typed` opens and doesn't close.
    pub fn left_open_by(typed: &str) -> Option<Self> {
        let quote = Self::opened_by(typed)?;
        let mut said = typed[1..].chars();
        while let Some(c) = said.next() {
            match c {
                '\\' if quote == Self::Double => _ = said.next(),
                c if quote.delimiter().starts_with(c) => return None,
                _ => {}
            }
        }
        Some(quote)
    }

    pub(crate) fn delimiter(self) -> &'static str {
        match self {
            Self::Double => "\"",
            Self::Single => "'",
            Self::Backtick => "`",
        }
    }
}

/// How the token is going to be read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Spelling {
    pub glob: bool,
    pub inside: Option<Quote>,
    pub home: bool,
    pub member: bool,
}

impl Spelling {
    /// The name of a column, in a cell path or as the key of a record.
    pub(crate) const MEMBER: Self = Self {
        glob: false,
        inside: None,
        home: false,
        member: true,
    };

    /// A value that replaces `typed`: in the quote that opens it, if one does.
    pub(crate) fn of_typed(typed: &str) -> Self {
        Self {
            inside: Quote::opened_by(typed),
            ..Self::default()
        }
    }
}

/// What `word` says, as the parser reads a string: without its quotes and escapes.
pub fn unquote(word: &str) -> Cow<'_, str> {
    if Quote::opened_by(word).is_none() {
        return word.into();
    }
    let (text, _) = unescape_unquote_string(word.as_bytes(), Span::unknown());
    text.into()
}

/// Spells `text` as a Nushell token that parses back to exactly `text`.
pub fn quote(text: &str, how: Spelling) -> Cow<'_, str> {
    let home = how.home && is_home_path(text);
    let plain = !text.chars().any(char::is_control);
    let expanded_by_slot = (how.glob && nu_glob::is_glob_with_backend(text))
        || (text.starts_with('~') && !home)
        || is_dots(text);

    let single = plain && !text.contains('\'');
    let backtick = plain && !text.is_empty() && !text.contains('`') && !expanded_by_slot;
    let bare = plain && !expanded_by_slot && !would_misread(text, how.member, home);

    let fits = |q: Quote| match q {
        Quote::Double => true,
        Quote::Single => single,
        Quote::Backtick => backtick,
    };
    let form = match how.inside {
        _ if bare => return Cow::Borrowed(text),
        Some(q) if fits(q) => q,
        _ if backtick && !how.member => Quote::Backtick,
        _ if single && !how.member => Quote::Single,
        _ => Quote::Double,
    };

    if home && form != Quote::Backtick {
        let spelled_out = expand_tilde(text).to_string_lossy().into_owned();
        return Cow::Owned(quote(&spelled_out, Spelling { home: false, ..how }).into_owned());
    }
    Cow::Owned(wrap(text, form))
}

fn wrap(text: &str, quote: Quote) -> String {
    match quote {
        Quote::Single => format!("'{text}'"),
        Quote::Backtick => format!("`{text}`"),
        Quote::Double => {
            let mut out = String::with_capacity(text.len() + 2);
            out.push('"');
            for c in text.chars() {
                match c {
                    '"' | '\\' => {
                        out.push('\\');
                        out.push(c);
                    }
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c.is_control() => {
                        let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
    }
}

fn is_dots(text: &str) -> bool {
    text.len() >= 3 && text.bytes().all(|b| b == b'.')
}

fn is_home_path(text: &str) -> bool {
    text.strip_prefix('~')
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(is_separator))
}

const RESERVED: &[&str] = &[
    "true",
    "false",
    "null",
    "=",
    "+=",
    "++=",
    "*=",
    "/=",
    "&&",
    "||",
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "=~",
    "!~",
    "out>",
    "o>",
    "out>>",
    "o>>",
    "out>|",
    "o>|",
    "err>",
    "e>",
    "err>>",
    "e>>",
    "err>|",
    "e>|",
    "out+err>",
    "err+out>",
    "o+e>",
    "e+o>",
    "out+err>>",
    "err+out>>",
    "o+e>>",
    "e+o>>",
    "out+err>|",
    "err+out>|",
    "o+e>|",
    "e+o>|",
    "2>",
    "2>&1",
];

const FILESIZE_UNITS: &[&str] = &[
    "B", "KB", "MB", "GB", "TB", "PB", "EB", "KIB", "MIB", "GIB", "TIB", "PIB", "EIB",
];
const DURATION_UNITS: &[&str] = &[
    "ns", "us", "\u{b5}s", "\u{3bc}s", "ms", "sec", "min", "hr", "day", "wk",
];

/// Whether a bare word `text` would parse as something other than the string `text`, or as more
/// than one token.
pub fn would_misread(text: &str, member: bool, home: bool) -> bool {
    let Some(first) = text.chars().next() else {
        return true;
    };
    if RESERVED.contains(&text)
        || text.contains("&&")
        || text.contains("r#")
        || matches!(first, '-' | '$' | '^' | '%' | '@' | '#')
        || (first == '~' && !home)
        || is_dots(text)
    {
        return true;
    }
    if text.chars().any(|c| {
        c.is_ascii_whitespace()
            || c.is_control()
            || matches!(
                c,
                '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | ';'
            )
    }) {
        return true;
    }
    if member
        && !text
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return true;
    }
    reads_as_literal(text)
}

fn reads_as_literal(text: &str) -> bool {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if matches!(unsigned, "inf" | "nan" | "NaN") {
        return true;
    }
    let digit_after = |s: &str| s.chars().next().is_some_and(|c| c.is_ascii_digit());
    let numeric_start =
        digit_after(unsigned) || unsigned.strip_prefix('.').is_some_and(digit_after);
    let range_bound_start =
        numeric_start || ["inf", "nan", "NaN"].iter().any(|n| text.starts_with(n));
    if text.contains("..")
        && (range_bound_start
            || text.contains('$')
            || text.strip_prefix("..").is_some_and(|rest| {
                digit_after(rest)
                    || rest.starts_with(['<', '='])
                    || matches!(rest, "inf" | "nan" | "NaN")
            }))
    {
        return true;
    }
    if !numeric_start {
        return false;
    }
    if unsigned.starts_with("0x") || unsigned.starts_with("0b") || unsigned.starts_with("0o") {
        return true;
    }
    let bytes = text.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        bytes
            .get(r)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    if digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10)
        && matches!(bytes.get(10), None | Some(b'T' | b't'))
    {
        return true;
    }
    if text
        .chars()
        .filter(|c| *c != '_')
        .collect::<String>()
        .parse::<f64>()
        .is_ok()
    {
        return true;
    }
    let upper = text.to_uppercase();
    FILESIZE_UNITS.iter().any(|u| upper.ends_with(u))
        || DURATION_UNITS.iter().any(|u| text.ends_with(u))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_parser::{TokenContents, lex};

    #[test]
    fn shortest_forms_globs_open_quotes_tilde_members_and_bare_words() {
        #[rustfmt::skip]
        let default_cases = [
            ("plain.txt", "plain.txt"), (".hidden", ".hidden"), ("../src/lib.rs", "../src/lib.rs"),
            ("a-1.2.3.tar.gz", "a-1.2.3.tar.gz"), ("1.txt", "1.txt"),
            ("2024-report.pdf", "2024-report.pdf"), ("2024-01-15.log", "2024-01-15.log"),
            ("a\\b", "a\\b"), ("ünï😀", "ünï😀"), ("a b", "`a b`"), ("a#b", "a#b"),
            ("#a", "`#a`"), ("r#a", "`r#a`"), ("for#a", "`for#a`"),
            ("a(b)", "`a(b)`"), ("a;b", "`a;b`"), ("a|b", "`a|b`"), ("it's", "`it's`"),
            ("a\"b", "`a\"b`"), ("a`b'c", "\"a`b'c\""), ("a`b", "'a`b'"), ("", "''"),
            ("123", "`123`"), ("1.5", "`1.5`"), ("1e3", "`1e3`"), ("0x1f", "`0x1f`"),
            ("1kb", "`1kb`"), ("5sec", "`5sec`"), ("2024-01-15", "`2024-01-15`"),
            ("1..2", "`1..2`"), ("inf", "`inf`"), ("true", "`true`"), ("null", "`null`"),
            ("=", "`=`"), ("&&", "`&&`"), (">", "`>`"), ("-dash", "`-dash`"), ("$x", "`$x`"),
            ("~tilde", "'~tilde'"), ("^ls", "`^ls`"), ("%x", "`%x`"), ("@x", "`@x`"),
            ("...", "'...'"), ("a\tb", "\"a\\tb\""), ("a\nb", "\"a\\nb\""),
            ("a\rb", "\"a\\rb\""), ("a\0b", "\"a\\u{0}b\""), ("a\u{1b}b", "\"a\\u{1b}b\""),
            ("\"\t\\", "\"\\\"\\t\\\\\""),
        ];
        for (text, expected) in default_cases {
            assert_eq!(quote(text, Spelling::default()), expected, "{text:?}");
        }

        let glob_how = Spelling {
            glob: true,
            ..Spelling::default()
        };
        for (text, expected) in [
            ("a*b", "'a*b'"),
            ("[a] b", "'[a] b'"),
            ("q?", "'q?'"),
            ("it's*", "\"it's*\""),
            ("it's`*", "\"it's`*\""),
            ("*\t", "\"*\\t\""),
            ("a b", "`a b`"),
            ("{a,b}", "`{a,b}`"),
        ] {
            assert_eq!(quote(text, glob_how), expected, "{text:?}");
        }

        #[rustfmt::skip]
        let inside_cases = [
            (Quote::Double, "plain", "plain"), (Quote::Double, "a b", "\"a b\""),
            (Quote::Double, "a\"b", "\"a\\\"b\""), (Quote::Single, "a b", "'a b'"),
            (Quote::Single, "it's", "`it's`"), (Quote::Backtick, "a b", "`a b`"),
            (Quote::Backtick, "a`b", "'a`b'"), (Quote::Backtick, "a\tb", "\"a\\tb\""),
        ];
        for (inside, text, expected) in inside_cases {
            assert_eq!(
                quote(
                    text,
                    Spelling {
                        inside: Some(inside),
                        ..Spelling::default()
                    }
                ),
                expected
            );
        }
        assert_eq!(
            quote(
                "a*",
                Spelling {
                    glob: true,
                    inside: Some(Quote::Backtick),
                    ..Spelling::default()
                }
            ),
            "'a*'"
        );

        let home = Spelling {
            home: true,
            glob: true,
            ..Spelling::default()
        };
        let expanded = expand_tilde("~/a*").to_string_lossy().into_owned();
        for (text, expected) in [
            ("~/plain", "~/plain".into()),
            ("~/with space", "`~/with space`".into()),
            ("~/a*", format!("'{expanded}'")),
            ("~x", "'~x'".into()),
        ] {
            assert_eq!(quote(text, home), expected);
        }

        for (m, expected) in [
            ("name", "name"),
            ("my-key_2", "my-key_2"),
            ("é", "é"),
            ("1", "\"1\""),
            ("a b", "\"a b\""),
            ("a.b", "\"a.b\""),
            ("a?", "\"a?\""),
            ("", "\"\""),
        ] {
            assert_eq!(quote(m, Spelling::MEMBER), expected);
        }

        for sample in [
            "plain.txt",
            ".hidden",
            "a=b",
            "a<b",
            "a>b",
            "a,b",
            "a:b",
            "a&b",
            "a*b",
            "a?b",
            "100%",
            "a\\b",
            "e\u{301}",
            "ünï",
            "a!",
            "a@b",
            "a#b",
            "a^b",
            "a~b",
            "../x",
            "..",
            ".",
            "1.txt",
            "a$b",
        ] {
            assert!(!would_misread(sample, false, false), "{sample:?}");
            let (tokens, error) = lex(sample.as_bytes(), 0, &[], &[], false);
            assert!(
                error.is_none() && tokens.len() == 1 && tokens[0].contents == TokenContents::Item
            );
        }
        for word in [
            "=", "+=", "&&", "o>", "e>|", "a b", "a|b", "a;b", "#a", "r#a", "a(b", "a'b", "-",
        ] {
            assert!(would_misread(word, false, false), "{word:?}");
        }
        for (input, want) in [
            ("\"ab", Some(Quote::Double)),
            ("'ab", Some(Quote::Single)),
            ("`ab", Some(Quote::Backtick)),
            ("ab", None),
            ("", None),
        ] {
            assert_eq!(Quote::opened_by(input), want);
        }
    }
}
