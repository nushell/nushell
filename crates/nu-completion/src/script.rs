//! Static POSIX simple-command splitter, attached-quote slicer, and quote-preserving edit encoder
//! for `script` domains and attached option values (`--opt="val with 🦀"`).

use std::{borrow::Cow, ops::Range};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fragment;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    Bare,
    Single,
    Double,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptWord {
    pub said: String,
    pub written: Range<usize>,
    pub quoting: Quoting,
    /// Inner range (without outer quotes) if uniformly quoted or bare with no escapes.
    pub inner: Option<Range<usize>>,
}

#[inline]
fn is_dq_esc(c: char) -> bool {
    matches!(c, '$' | '`' | '"' | '\\')
}

/// Map a byte offset `raw_cursor` inside `text` to the corresponding decoded byte offset inside
/// `word.said` (guaranteed to sit on a UTF-8 char boundary of `word.said`).
pub(crate) fn decoded_offset_in_script_word(
    text: &str,
    word: &ScriptWord,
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
pub fn split_simple_command(text: &str) -> Result<Vec<ScriptWord>, Fragment> {
    let (mut words, mut chars) = (Vec::new(), text.char_indices().peekable());
    let (mut cur, mut quoting) = (
        None::<(String, usize, usize, Quoting, bool, bool)>,
        Quoting::Bare,
    );
    let flush =
        |words: &mut Vec<ScriptWord>,
         (said, start, end, q, mixed, escaped): (String, usize, usize, Quoting, bool, bool),
         unclosed: bool| {
            let inner = (!mixed && !escaped).then(|| match q {
                Quoting::Bare => start..end,
                Quoting::Single | Quoting::Double if unclosed => (start + 1)..end,
                Quoting::Single | Quoting::Double => (start + 1)..end.saturating_sub(1),
            });
            words.push(ScriptWord {
                said,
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

fn escape_double_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        // Of what a shell escapes, a backtick has no escape in Nushell.
        if c != '`' && is_dq_esc(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Encode `value` to sit inside `quoting`; returns `None` if unrepresentable without requoting.
pub fn encode_for_quoting(value: &str, quoting: Quoting) -> Option<String> {
    match quoting {
        Quoting::Single => (!value.contains('\'')).then(|| value.to_owned()),
        // Where the word is a shell's, a backtick that nothing escapes begins a command.
        Quoting::Double => (!value.contains('`')).then(|| escape_double_quoted(value)),
        // `=` is literal inside a word (`status=none`); only a standalone operator (`==`) quotes.
        // An empty value written bare is no word at all.
        Quoting::Bare => {
            let special = |c: char| c.is_whitespace() || "'\"\\$`;|&<>()#*?[]{}~".contains(c);
            let operator = value.contains('=') && value.chars().all(|c| "=!~+*/".contains(c));
            let bare = !value.is_empty() && !operator && !value.chars().any(special);
            bare.then(|| value.to_owned())
        }
    }
}

/// Wrap `word` in outer quotes: in `"..."` when `prefer_double` and it can hold the word, or when
/// the word contains `'`, and else in `'...'`.
pub(crate) fn quote_word(word: &str, prefer_double: bool) -> String {
    if (prefer_double && !word.contains('`')) || word.contains('\'') {
        format!("\"{}\"", escape_double_quoted(word))
    } else {
        format!("'{word}'")
    }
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
        Quoting, decoded_offset_in_script_word, encode_for_quoting, quote_word,
        split_simple_command,
    };

    #[test]
    fn a_word_is_written_so_that_it_is_read_back() {
        for (word, bare, quoted, double) in [
            ("status=", true, "'status='", r#""status=""#),
            ("a=b", true, "'a=b'", r#""a=b""#),
            ("", false, "''", "\"\""),
            ("==", false, "'=='", r#""==""#),
            ("a b", false, "'a b'", r#""a b""#),
            ("it's $x", false, r#""it's \$x""#, r#""it's \$x""#),
            ("a`b", false, "'a`b'", "'a`b'"),
        ] {
            assert_eq!(
                encode_for_quoting(word, Quoting::Bare).is_some(),
                bare,
                "{word}"
            );
            let written = [quote_word(word, false), quote_word(word, true)];
            assert_eq!(written, [quoted, double], "{word}");
        }
    }

    #[test]
    fn an_escaped_word_of_a_script_says_what_it_is_read_as() {
        let cmd = r#"cmd "a\"héllo:80""#;
        let words = split_simple_command(cmd).expect("simple command");
        assert_eq!(
            (words[1].said.as_str(), &words[1].inner),
            ("a\"héllo:80", &None)
        );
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
