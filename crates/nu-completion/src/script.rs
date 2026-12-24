//! Static POSIX simple-command splitter, attached-quote slicer, and quote-preserving edit encoder
//! for `script` domains and attached option values (`--opt="val with 🦀"`).

use crate::router::range_within;
use std::{borrow::Cow, ops::Range};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fragment;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    Bare,
    Single,
    Double,
}

/// Who reads a word, and so what has to be escaped in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Nushell,
    Shell,
}

/// A word as it is written, in the line or in the script that a word of the line holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word<'a> {
    pub said: Cow<'a, str>,
    pub written: Range<usize>,
    pub quoting: Quoting,
    /// Inner range (without outer quotes) if uniformly quoted or bare with no escapes.
    pub inner: Option<Range<usize>>,
}

impl Word<'_> {
    /// The edit after which the word says `value` in place of `part`, as `dialect` reads it: in
    /// the quotes it is written in where they hold it, and else with the whole word written anew.
    /// So is a word whose quotes are still open in a script, which nothing after it may close.
    pub(crate) fn edit(
        &self,
        dialect: Dialect,
        part: &Range<usize>,
        value: &str,
    ) -> Option<(Range<usize>, String)> {
        let whole = part.start == 0 && part.end == self.said.len();
        let left_open = |inner: &Range<usize>| {
            dialect == Dialect::Shell
                && self.quoting != Quoting::Bare
                && inner.end == self.written.end
        };
        let as_said = (self.inner.as_ref())
            .filter(|inner| inner.len() == self.said.len() && !left_open(inner));
        match (dialect.encode(value, self.quoting), as_said) {
            (Some(held), Some(inner)) => {
                let part = range_within(&self.said, part);
                Some((inner.start + part.start..inner.start + part.end, held))
            }
            (Some(held), None) if whole && self.quoting == Quoting::Bare => {
                Some((self.written.clone(), held))
            }
            _ => {
                let (before, after) = (self.said.get(..part.start)?, self.said.get(part.end..)?);
                let said = format!("{before}{value}{after}");
                let anew = dialect.quote(&said, self.quoting == Quoting::Double);
                Some((self.written.clone(), anew))
            }
        }
    }
}

/// The words that a word of a script is written in: itself, the word that says its script, and
/// so on out to a word of the line. Nushell reads the outermost and a shell each within, so what
/// is put in the innermost is written for all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InScript {
    /// The innermost first, each written where it is in what the next one says.
    within: Vec<Word<'static>>,
    line: Word<'static>,
}

impl InScript {
    pub(crate) fn new(word: Word<'static>, line: Word<'static>) -> Self {
        Self {
            within: vec![word],
            line,
        }
    }

    /// `word`, of the script that the innermost of these says.
    pub(crate) fn within(&self, word: Word<'static>) -> Self {
        Self {
            within: std::iter::once(word)
                .chain(self.within.iter().cloned())
                .collect(),
            line: self.line.clone(),
        }
    }

    /// The edit of the line after which the innermost word says `value` in place of `part`.
    pub fn edit(&self, part: &Range<usize>, value: &str) -> Option<(Range<usize>, String)> {
        let (part, written) = (self.within.iter())
            .try_fold((part.clone(), value.to_owned()), |(part, value), word| {
                word.edit(Dialect::Shell, &part, &value)
            })?;
        self.line.edit(Dialect::Nushell, &part, &written)
    }
}

#[inline]
fn is_dq_esc(c: char) -> bool {
    matches!(c, '$' | '`' | '"' | '\\')
}

/// Map a byte offset `raw_cursor` inside `text` to the corresponding decoded byte offset inside
/// `word.said` (guaranteed to sit on a UTF-8 char boundary of `word.said`).
pub(crate) fn decoded_offset_in_script_word(
    text: &str,
    word: &Word<'_>,
    raw_cursor: usize,
) -> usize {
    if let Some(inner) = &word.inner {
        let rel = raw_cursor.clamp(inner.start, inner.end) - inner.start;
        return word.said.floor_char_boundary(rel.min(word.said.len()));
    }
    if raw_cursor <= word.written.start {
        return 0;
    }
    if raw_cursor >= word.written.end {
        return word.said.len();
    }
    let Some(slice) = text.get(word.written.clone()) else {
        return 0;
    };
    let (limit, mut chars, mut q, mut len) = (
        raw_cursor - word.written.start,
        slice.char_indices().peekable(),
        Quoting::Bare,
        0usize,
    );
    while let Some((at, c)) = chars.next() {
        if at >= limit {
            break;
        }
        match (q, c) {
            (Quoting::Single, '\'') | (Quoting::Double, '"') => q = Quoting::Bare,
            (Quoting::Bare, '\'') => q = Quoting::Single,
            (Quoting::Bare, '"') => q = Quoting::Double,
            // An escape is one character of what is said, there once its second half is typed.
            (Quoting::Double, '\\') => match chars.peek() {
                Some(&(escaped, esc)) if is_dq_esc(esc) => {
                    chars.next();
                    if escaped < limit {
                        len += esc.len_utf8();
                    }
                }
                _ => len += 1,
            },
            (Quoting::Bare, '\\') => {
                if let Some((_, esc)) = chars.next().filter(|&(escaped, _)| escaped < limit) {
                    len += esc.len_utf8();
                }
            }
            _ => len += c.len_utf8(),
        }
    }
    word.said.floor_char_boundary(len.min(word.said.len()))
}

/// Split a static POSIX simple command into words; rejects expansions, pipes, redirects, and
/// subshells with `Err(Fragment)`.
pub fn split_simple_command(text: &str) -> Result<Vec<Word<'static>>, Fragment> {
    let (mut words, mut chars) = (Vec::new(), text.char_indices().peekable());
    let (mut cur, mut quoting) = (
        None::<(String, usize, usize, Quoting, bool, bool)>,
        Quoting::Bare,
    );
    let flush =
        |words: &mut Vec<Word<'static>>,
         (said, start, end, q, mixed, escaped): (String, usize, usize, Quoting, bool, bool),
         unclosed: bool| {
            let inner = (!mixed && !escaped).then(|| match q {
                Quoting::Bare => start..end,
                Quoting::Single | Quoting::Double if unclosed => (start + 1)..end,
                Quoting::Single | Quoting::Double => (start + 1)..end.saturating_sub(1),
            });
            words.push(Word {
                said: said.into(),
                written: start..end,
                quoting: q,
                inner,
            });
        };

    while let Some((at, c)) = chars.next() {
        let next = at + c.len_utf8();
        if quoting == Quoting::Bare && matches!(c, ' ' | '\t') {
            if let Some(item) = cur.take() {
                flush(&mut words, item, false);
            }
            continue;
        }
        let entry = cur.get_or_insert_with(|| (String::new(), at, next, quoting, false, false));
        entry.2 = next;
        match (quoting, c) {
            (Quoting::Single, '\'') | (Quoting::Double, '"') => quoting = Quoting::Bare,
            (Quoting::Single, _) => entry.0.push(c),
            (Quoting::Double, '$' | '`') => return Err(Fragment),
            (Quoting::Double, '\\') => match chars.peek() {
                Some(&(_, esc)) if is_dq_esc(esc) => {
                    chars.next();
                    entry.0.push(esc);
                    (entry.5, entry.2) = (true, next + esc.len_utf8());
                }
                _ => entry.0.push('\\'),
            },
            (Quoting::Double, _) => entry.0.push(c),
            (Quoting::Bare, '\'' | '"') => {
                let target = if c == '\'' {
                    Quoting::Single
                } else {
                    Quoting::Double
                };
                if entry.0.is_empty() {
                    entry.3 = target
                } else {
                    entry.4 = true
                }
                quoting = target;
            }
            (Quoting::Bare, '\\') => match chars.next() {
                Some((_, esc)) => {
                    entry.0.push(esc);
                    (entry.5, entry.2) = (true, next + esc.len_utf8());
                }
                None => return Err(Fragment),
            },
            (Quoting::Bare, '$' | '`' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '\n') => {
                return Err(Fragment);
            }
            (Quoting::Bare, '#') if entry.0.is_empty() => return Err(Fragment),
            (Quoting::Bare, _) => {
                entry.4 |= entry.3 != Quoting::Bare;
                entry.0.push(c);
            }
        }
    }
    if let Some(item) = cur {
        flush(&mut words, item, quoting != Quoting::Bare);
    }
    Ok(words)
}

impl Dialect {
    /// `value` as it is written in `quoting`, or `None` where that cannot hold it.
    pub fn encode(self, value: &str, quoting: Quoting) -> Option<String> {
        match quoting {
            Quoting::Single => (!value.contains('\'')).then(|| value.to_owned()),
            // Of what a shell escapes, a backtick has no escape in Nushell, and needs none.
            Quoting::Double => Some(escaped(value, |c| {
                is_dq_esc(c) && (c != '`' || self == Self::Shell)
            })),
            // An empty value written bare is no word at all.
            Quoting::Bare if value.is_empty() => None,
            // A line that goes on after a newline is the one thing a backslash does not escape.
            Quoting::Bare if self == Self::Shell => {
                // `~` and `~/…` name the home, and `~ann` that of another user.
                let home = value == "~" || value.starts_with("~/");
                let plain = |c: char| c.is_alphanumeric() || "_./~@%+=:,-".contains(c);
                let held = escaped(value, |c| !plain(c));
                let held = if value.starts_with('~') && !home {
                    format!("\\{held}")
                } else {
                    held
                };
                (!value.contains('\n')).then_some(held)
            }
            // `=` is literal inside a word (`status=none`); only a standalone operator (`==`)
            // quotes.
            Quoting::Bare => {
                let special = |c: char| c.is_whitespace() || "'\"\\$`;|&<>()#*?[]{}~".contains(c);
                let operator = value.contains('=') && value.chars().all(|c| "=!~+*/".contains(c));
                (!operator && !value.chars().any(special)).then(|| value.to_owned())
            }
        }
    }

    /// `word` in quotes of its own: in `"..."` when `prefer_double` or when it has a `'`, and
    /// else in `'...'`.
    fn quote(self, word: &str, prefer_double: bool) -> String {
        let single = (!prefer_double).then(|| self.encode(word, Quoting::Single));
        match single.flatten() {
            Some(held) => format!("'{held}'"),
            None => {
                let held = self.encode(word, Quoting::Double);
                format!("\"{}\"", held.unwrap_or_default())
            }
        }
    }
}

/// `value` with a backslash before each character that is `special`.
fn escaped(value: &str, special: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if special(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Unescape `\$`, `` \` ``, `\"`, and `\\` inside a double-quoted slice.
pub(crate) fn unescape_double_quoted(raw: &str) -> Cow<'_, str> {
    if !raw.contains('\\') {
        return Cow::Borrowed(raw);
    }
    let (mut out, mut chars) = (String::with_capacity(raw.len()), raw.chars().peekable());
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&esc) = chars.peek().filter(|&&e| is_dq_esc(e))
        {
            chars.next();
            out.push(esc);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Inspect an attached option value slice (`--opt="val with 🦀"`), returning its inner unquoted
/// byte range inside `word` and `(Quoting, quote_char, is_closed)` when quoted.
pub(crate) fn unquoted_attached_range(
    word: &str,
    sub: Range<usize>,
) -> (Range<usize>, Option<(Quoting, char, bool)>) {
    let start = word.floor_char_boundary(sub.start.min(word.len()));
    let end = word.floor_char_boundary(sub.end.min(word.len())).max(start);
    let raw = &word[start..end];
    let Some(quote) = raw.chars().next().filter(|c| matches!(c, '\'' | '"' | '`')) else {
        return (start..end, None);
    };
    let (quoting, mut escaped) = (
        if quote == '"' {
            Quoting::Double
        } else {
            Quoting::Single
        },
        false,
    );
    for (rel, ch) in raw[1..].char_indices() {
        if escaped {
            escaped = false;
        } else if quote == '"' && ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return if rel + 1 == raw.len() - 1 {
                ((start + 1)..(end - 1), Some((quoting, quote, true)))
            } else {
                (start..end, None)
            };
        }
    }
    ((start + 1)..end, Some((quoting, quote, false)))
}

#[cfg(test)]
mod tests {
    use super::{
        Dialect::{self, Nushell, Shell},
        InScript, Quoting, Word, decoded_offset_in_script_word, split_simple_command,
    };

    #[test]
    fn a_word_is_written_for_who_reads_it() {
        #[rustfmt::skip]
        let cases = [
            (Nushell, "status=", Some("status="), "'status='", r#""status=""#),
            (Nushell, "a=b", Some("a=b"), "'a=b'", r#""a=b""#),
            (Nushell, "", None, "''", r#""""#),
            (Nushell, "==", None, "'=='", r#""==""#),
            (Nushell, "a b", None, "'a b'", r#""a b""#),
            (Nushell, "it's $x", None, r#""it's \$x""#, r#""it's \$x""#),
            (Nushell, "a`b", None, "'a`b'", r#""a`b""#),
            (Shell, "", None, "''", r#""""#),
            (Shell, "a b", Some(r"a\ b"), "'a b'", r#""a b""#),
            (Shell, "it's `x`", Some(r"it\'s\ \`x\`"), r#""it's \`x\`""#, r#""it's \`x\`""#),
            (Shell, "a\nb", None, "'a\nb'", "\"a\nb\""),
            (Shell, "~/notes", Some("~/notes"), "'~/notes'", r#""~/notes""#),
            (Shell, "~backup", Some(r"\~backup"), "'~backup'", r#""~backup""#),
        ];
        for (dialect, word, bare, quoted, double) in cases {
            let of: Dialect = dialect;
            assert_eq!(of.encode(word, Quoting::Bare).as_deref(), bare, "{word:?}");
            let written = [of.quote(word, false), of.quote(word, true)];
            assert_eq!(written, [quoted, double], "{word:?}");
        }
    }

    /// Whatever quotes a word of a script is in, and those of the word that holds the script,
    /// the shell reads back the value that is put in it.
    #[test]
    fn a_value_put_in_a_script_is_read_back_by_its_shell() {
        let values = ["plain", "my notes", "it's", "a`b`", r#"it's `$x` "\""#, ""];
        for (script, value, quoting) in ["pick x", "pick 'x'", r#"pick "x""#, r"pick \x"]
            .into_iter()
            .flat_map(|script| values.map(|value| (script, value)))
            .flat_map(|(script, value)| {
                [Quoting::Bare, Quoting::Single, Quoting::Double].map(|q| (script, value, q))
            })
        {
            let word = split_simple_command(script)
                .expect("simple command")
                .remove(1);
            // The script as it says itself, in a word whose text is all there is of the line.
            let line = Word {
                said: script.into(),
                written: 0..script.len(),
                quoting,
                inner: None,
            };
            let (_, written) = (InScript::new(word, line).edit(&(0..1), value)).expect("an edit");
            let said = match written.as_bytes()[0] {
                b'\'' => written.trim_matches('\'').to_owned(),
                b'"' => super::unescape_double_quoted(&written[1..written.len() - 1]).into_owned(),
                _ => written.clone(),
            };
            let read = split_simple_command(&said).expect("no expansion in it");
            let read: Vec<&str> = read.iter().map(|word| &*word.said).collect();
            assert_eq!(
                read,
                ["pick", value],
                "{script} with {value:?} as {written}"
            );
        }
    }

    #[test]
    fn an_escaped_word_of_a_script_says_what_it_is_read_as() {
        let cmd = r#"cmd "a\"héllo:80""#;
        let words = split_simple_command(cmd).expect("simple command");
        assert_eq!((&*words[1].said, &words[1].inner), ("a\"héllo:80", &None));
        assert_eq!(
            decoded_offset_in_script_word(cmd, &words[1], cmd.len() - 1),
            words[1].said.len()
        );
        assert_eq!(decoded_offset_in_script_word(cmd, &words[1], 8), 2);
    }

    /// A cursor between the halves of an escape has typed nothing of the character it says.
    #[test]
    fn a_cursor_inside_an_escape_is_before_its_character() {
        for (cmd, cursor, typed) in [
            (r"cmd a\ b", 6, 1),
            (r#"cmd "\$x""#, 6, 0),
            (r"cmd a\ b", 7, 2),
        ] {
            let words = split_simple_command(cmd).expect("simple command");
            assert_eq!(
                decoded_offset_in_script_word(cmd, &words[1], cursor),
                typed,
                "{cmd} at {cursor}"
            );
        }
    }
}
