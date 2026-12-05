//! Spelling a completion as a Nushell token.
//!
//! Every completion that inserts user data (a file name, a command name, a cell-path member, a
//! module item) goes through [`quote`], which returns text that the parser reads back as exactly
//! the input. The rules come from what `nu-parser` does with a word:
//!
//! * The lexer (`lex.rs`) ends a word at ASCII whitespace, `|` and `;`, starts a comment at `#`,
//!   and nests `(`, `[` and `{`. A quote starts a string anywhere in a word. A whole word that is
//!   `=` or one of the other assignment operators, a redirection (`o>`, `e>|`, ...) or `&&`
//!   becomes an operator token.
//! * `parse_value` reads a word that starts with `$`, `(`, `{` or `r#` as an expression, and a
//!   word in an `any` slot as a number, a filesize, a duration, a date, a range, `true`, `false`
//!   or `null` before it falls back to a string. A leading `-` is a flag, `^` an external call,
//!   `%` a builtin, `@` an attribute, and a leading `~` is the home directory in a path slot.
//! * `parse_path_like` (`parse_filepath`, `parse_directory`, `parse_glob_pattern`) treats only
//!   `'...'` and `"..."` as quoted. A backtick word is still expanded: its `~` is the home
//!   directory and its glob characters are patterns.
//! * Only a double-quoted string has escapes. Single quotes and backticks hold their content
//!   verbatim and cannot hold their own delimiter; a raw control character is only reliably
//!   written as an escape.

use nu_path::expand_tilde;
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
}

/// How the token is going to be read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Spelling {
    /// The slot expands globs (a file or glob argument): glob characters must be written in
    /// `'...'` or `"..."`, which the parser keeps literal. Backticks do not.
    pub glob: bool,
    /// The user has opened this quote and is typing inside it: when the text needs quoting, stay in
    /// that quote if it can hold the text. A word that is safe bare is still returned bare.
    pub inside: Option<Quote>,
    /// The text starts with `~/` (or is `~`) and means the home directory, as typed. A bare word or
    /// a backtick word keeps the `~`; a form that cannot expand it gets the home directory spelled
    /// out instead.
    pub home: bool,
    /// The token is a cell-path member: a `.`, `?` or `!` would split it, and a number is an index.
    /// It is bare or in double quotes, the way members are written.
    pub member: bool,
}

/// Spells `text` as a Nushell token that parses back to exactly `text`.
///
/// Chooses the shortest correct form: the bare word when it is safe, else backticks, else single
/// quotes, else double quotes with escapes (see [`Spelling`] for the exceptions). The result is
/// borrowed when the bare word is used.
pub fn quote(text: &str, how: Spelling) -> Cow<'_, str> {
    let home = how.home && is_home_path(text);
    let plain = !text.chars().any(char::is_control);
    // A path slot expands a bare word and a backtick word: a glob pattern matches files, `~` is
    // the home directory and a run of dots is `../..`. Only real quotes keep them literal.
    let expanded_by_slot = (how.glob && nu_glob::is_glob_with_backend(text))
        || (text.starts_with('~') && !home)
        || is_dots(text);

    let single = plain && !text.contains('\'');
    let backtick = plain && !text.is_empty() && !text.contains('`') && !expanded_by_slot;
    let bare = plain && !expanded_by_slot && !would_misread(text, how.member, home);

    let fits = |quote: Quote| match quote {
        Quote::Double => true,
        Quote::Single => single,
        Quote::Backtick => backtick,
    };
    let form = match how.inside {
        _ if bare => return Cow::Borrowed(text),
        Some(quote) if fits(quote) => quote,
        // A cell-path member is written in double quotes, as `$x."a b"` always was.
        _ if backtick && !how.member => Quote::Backtick,
        _ if single && !how.member => Quote::Single,
        _ => Quote::Double,
    };

    // A real quote does not expand `~`: spell the home directory out.
    if home && form != Quote::Backtick {
        let spelled_out = expand_tilde(text).to_string_lossy().into_owned();
        return Cow::Owned(quote(&spelled_out, Spelling { home: false, ..how }).into_owned());
    }
    Cow::Owned(wrap(text, form))
}

/// `text` inside `quote`, escaped when the quote has escapes.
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
                        // Writing to a `String` cannot fail.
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

/// Whether `text` is three or more dots: `...` is the grandparent directory in a path, and every
/// longer run is one more level.
fn is_dots(text: &str) -> bool {
    text.len() >= 3 && text.bytes().all(|b| b == b'.')
}

/// Whether `text` is `~` or starts with `~` and a separator: the home directory.
fn is_home_path(text: &str) -> bool {
    text.strip_prefix('~')
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(is_separator))
}

/// The words that are operators, redirections or keywords as a whole word. `-` (a flag, or the
/// sign of a number) and the operators that start with it are caught by their first character.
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

/// The unit suffixes of filesizes (compared in upper case) and durations (compared as written):
/// `FILESIZE_UNIT_GROUPS` and `DURATION_UNIT_GROUPS` in `nu-parser`.
const FILESIZE_UNITS: &[&str] = &[
    "B", "KB", "MB", "GB", "TB", "PB", "EB", "KIB", "MIB", "GIB", "TIB", "PIB", "EIB",
];
const DURATION_UNITS: &[&str] = &[
    "ns", "us", "\u{b5}s", "\u{3bc}s", "ms", "sec", "min", "hr", "day", "wk",
];

/// Whether a bare word `text` would parse as something other than the string `text`, or as more
/// than one token. This is the one predicate behind "bare when safe": see the module
/// documentation for where each rule comes from.
///
/// `home` allows a leading `~` (the caller means the home directory); `member` is for a cell-path
/// member, which is bare only if it is made of letters, digits, `_` and `-`.
pub fn would_misread(text: &str, member: bool, home: bool) -> bool {
    let Some(first) = text.chars().next() else {
        return true;
    };
    if RESERVED.contains(&text) || text.contains("&&") {
        return true;
    }
    // Separators and openers of the lexer, quotes, and a comment.
    if text.chars().any(|c| {
        c.is_ascii_whitespace()
            || c.is_control()
            || matches!(
                c,
                '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | ';' | '#'
            )
    }) {
        return true;
    }
    // A sigil: a flag or negative number, a variable, an external call, a builtin, an attribute,
    // or (in a path slot) the home directory.
    if matches!(first, '-' | '$' | '^' | '%' | '@') || (first == '~' && !home) {
        return true;
    }
    if is_dots(text) {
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

/// Whether `text` reads as a number, filesize, duration, date or range literal (or `inf`, `nan`)
/// where the slot takes any value. Most words are not: `1.txt` and `2024-report.pdf` are strings.
fn reads_as_literal(text: &str) -> bool {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if matches!(unsigned, "inf" | "nan" | "NaN") {
        return true;
    }
    let digit_after = |s: &str| s.chars().next().is_some_and(|c| c.is_ascii_digit());
    let numeric_start =
        digit_after(unsigned) || unsigned.strip_prefix('.').is_some_and(digit_after);
    // `1..2`, `1..`, `..5`, `inf..` and `1..$x` (a range needs a bound; `../src` is a path).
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
    // `0x1f`, `0b1`, `0o7`, and `0x[...]`, whatever follows: a bad digit is an error, not a string.
    if unsigned.starts_with("0x") || unsigned.starts_with("0b") || unsigned.starts_with("0o") {
        return true;
    }
    // `2024-01-15` and `2024-01-15T10:00:00Z`; anything else after the date is a string.
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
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
    // An integer or float (with `_` separators), and a number with a unit.
    let compact: String = text.chars().filter(|c| *c != '_').collect();
    if compact.parse::<f64>().is_ok() {
        return true;
    }
    let upper = text.to_uppercase();
    FILESIZE_UNITS.iter().any(|unit| upper.ends_with(unit))
        || DURATION_UNITS.iter().any(|unit| text.ends_with(unit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_parser::{TokenContents, lex};
    use rstest::rstest;

    fn spell(text: &str) -> String {
        quote(text, Spelling::default()).into_owned()
    }

    fn glob(text: &str) -> String {
        quote(
            text,
            Spelling {
                glob: true,
                ..Spelling::default()
            },
        )
        .into_owned()
    }

    #[rstest]
    #[case::plain("plain.txt", "plain.txt")]
    #[case::hidden(".hidden", ".hidden")]
    #[case::parent("../src/lib.rs", "../src/lib.rs")]
    #[case::version("a-1.2.3.tar.gz", "a-1.2.3.tar.gz")]
    #[case::digit_name("1.txt", "1.txt")]
    #[case::dated("2024-report.pdf", "2024-report.pdf")]
    #[case::date_log("2024-01-15.log", "2024-01-15.log")]
    #[case::backslash("a\\b", "a\\b")]
    #[case::unicode("ünï😀", "ünï😀")]
    #[case::space("a b", "`a b`")]
    #[case::hash("a#b", "`a#b`")]
    #[case::paren("a(b)", "`a(b)`")]
    #[case::semicolon("a;b", "`a;b`")]
    #[case::pipe("a|b", "`a|b`")]
    #[case::single_quote("it's", "`it's`")]
    #[case::double_quote("a\"b", "`a\"b`")]
    #[case::backtick_and_single("a`b'c", "\"a`b'c\"")]
    #[case::backtick("a`b", "'a`b'")]
    #[case::empty("", "''")]
    #[case::number("123", "`123`")]
    #[case::float("1.5", "`1.5`")]
    #[case::exponent("1e3", "`1e3`")]
    #[case::hex("0x1f", "`0x1f`")]
    #[case::filesize("1kb", "`1kb`")]
    #[case::duration("5sec", "`5sec`")]
    #[case::date("2024-01-15", "`2024-01-15`")]
    #[case::range("1..2", "`1..2`")]
    #[case::infinity("inf", "`inf`")]
    #[case::boolean("true", "`true`")]
    #[case::null("null", "`null`")]
    #[case::equals("=", "`=`")]
    #[case::and_and("&&", "`&&`")]
    #[case::greater(">", "`>`")]
    #[case::flag("-dash", "`-dash`")]
    #[case::dollar("$x", "`$x`")]
    #[case::tilde("~tilde", "'~tilde'")]
    #[case::caret("^ls", "`^ls`")]
    #[case::percent("%x", "`%x`")]
    #[case::at("@x", "`@x`")]
    #[case::dots("...", "'...'")]
    #[case::tab("a\tb", "\"a\\tb\"")]
    #[case::newline("a\nb", "\"a\\nb\"")]
    #[case::carriage_return("a\rb", "\"a\\rb\"")]
    #[case::nul("a\0b", "\"a\\u{0}b\"")]
    #[case::escape_char("a\u{1b}b", "\"a\\u{1b}b\"")]
    #[case::control_with_quote("\"\t\\", "\"\\\"\\t\\\\\"")]
    fn the_shortest_correct_form(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(spell(text), expected);
    }

    #[rstest]
    #[case::glob_star("a*b", "'a*b'")]
    #[case::glob_bracket("[a] b", "'[a] b'")]
    #[case::glob_question("q?", "'q?'")]
    #[case::glob_with_single_quote("it's*", "\"it's*\"")]
    #[case::glob_with_both("it's`*", "\"it's`*\"")]
    #[case::glob_with_tab("*\t", "\"*\\t\"")]
    #[case::no_glob_stays_short("a b", "`a b`")]
    #[case::curly_is_not_a_glob("{a,b}", "`{a,b}`")]
    fn glob_slots_use_real_quotes(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(glob(text), expected);
    }

    #[rstest]
    #[case::bare_text_stays_bare(Quote::Double, "plain", "plain")]
    #[case::spaced_text_stays_in_double(Quote::Double, "a b", "\"a b\"")]
    #[case::double_escapes(Quote::Double, "a\"b", "\"a\\\"b\"")]
    #[case::stay_in_single(Quote::Single, "a b", "'a b'")]
    #[case::single_cannot_hold_single(Quote::Single, "it's", "`it's`")]
    #[case::stay_in_backtick(Quote::Backtick, "a b", "`a b`")]
    #[case::backtick_cannot_hold_backtick(Quote::Backtick, "a`b", "'a`b'")]
    #[case::backtick_cannot_hold_control(Quote::Backtick, "a\tb", "\"a\\tb\"")]
    fn an_open_quote_is_kept_when_it_can_hold_the_text(
        #[case] inside: Quote,
        #[case] text: &str,
        #[case] expected: &str,
    ) {
        let how = Spelling {
            inside: Some(inside),
            ..Spelling::default()
        };
        assert_eq!(quote(text, how), expected);
    }

    #[test]
    fn a_glob_slot_leaves_an_open_backtick() {
        let how = Spelling {
            glob: true,
            inside: Some(Quote::Backtick),
            ..Spelling::default()
        };
        assert_eq!(quote("a*", how), "'a*'");
    }

    #[test]
    fn the_home_directory_keeps_its_tilde_unless_a_real_quote_is_needed() {
        let home = Spelling {
            home: true,
            glob: true,
            ..Spelling::default()
        };
        assert_eq!(quote("~/plain", home), "~/plain");
        assert_eq!(quote("~/with space", home), "`~/with space`");
        let expanded = expand_tilde("~/a*").to_string_lossy().into_owned();
        assert_eq!(quote("~/a*", home), format!("'{expanded}'"));
        // Not meant as the home directory: literal.
        assert_eq!(quote("~x", home), "'~x'");
    }

    #[rstest]
    #[case("name", "name")]
    #[case("my-key_2", "my-key_2")]
    #[case("é", "é")]
    #[case("1", "\"1\"")]
    #[case("a b", "\"a b\"")]
    #[case("a.b", "\"a.b\"")]
    #[case("a?", "\"a?\"")]
    #[case("", "\"\"")]
    fn cell_path_members(#[case] member: &str, #[case] expected: &str) {
        let how = Spelling {
            member: true,
            ..Spelling::default()
        };
        assert_eq!(quote(member, how), expected);
    }

    /// The bare words the predicate lets through are one lexer item, and the words it refuses
    /// include every word the lexer splits or turns into an operator.
    #[test]
    fn bare_words_are_one_lexer_item() {
        let samples = [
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
            "a^b",
            "a~b",
            "../x",
            "..",
            ".",
            "1.txt",
            "a$b",
        ];
        for sample in samples {
            assert!(!would_misread(sample, false, false), "{sample:?} is safe");
            let (tokens, error) = lex(sample.as_bytes(), 0, &[], &[], false);
            assert!(error.is_none(), "{sample:?}: {error:?}");
            assert_eq!(tokens.len(), 1, "{sample:?} lexes as {tokens:?}");
            assert_eq!(tokens[0].contents, TokenContents::Item, "{sample:?}");
        }
        for word in [
            "=", "+=", "&&", "o>", "e>|", "a b", "a|b", "a;b", "a#b", "a(b", "a'b", "-",
        ] {
            assert!(would_misread(word, false, false), "{word:?} is unsafe");
        }
    }

    #[test]
    fn the_open_quote_is_read_from_what_was_typed() {
        assert_eq!(Quote::opened_by("\"ab"), Some(Quote::Double));
        assert_eq!(Quote::opened_by("'ab"), Some(Quote::Single));
        assert_eq!(Quote::opened_by("`ab"), Some(Quote::Backtick));
        assert_eq!(Quote::opened_by("ab"), None);
        assert_eq!(Quote::opened_by(""), None);
    }
}
