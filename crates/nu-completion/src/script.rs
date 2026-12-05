//! Static POSIX simple-command splitter & quote-preserving edit lifter for `script` domains
//! (e.g. `ssh render 'ffmpeg -i in.mov -filter_complex "[0:v]forma"'`).

use std::ops::Range;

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

/// Split a static POSIX simple command into words; rejects expansions, pipes, redirects, and
/// subshells with `Err(Fragment)`.
pub fn split_simple_command(text: &str) -> Result<Vec<ScriptWord>, Fragment> {
    let mut words = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut cur: Option<(String, usize, usize, Quoting, bool, bool)> = None;
    let mut quoting = Quoting::Bare;

    while let Some((at, c)) = chars.next() {
        let next = at + c.len_utf8();
        if quoting == Quoting::Bare && matches!(c, ' ' | '\t') {
            if let Some((said, start, end, q, mixed, escaped)) = cur.take() {
                let inner = (!mixed && !escaped).then(|| match q {
                    Quoting::Bare => start..end,
                    Quoting::Single | Quoting::Double => (start + 1)..end.saturating_sub(1),
                });
                words.push(ScriptWord {
                    said,
                    written: start..end,
                    quoting: q,
                    inner,
                });
            }
            continue;
        }
        let entry = cur.get_or_insert_with(|| (String::new(), at, next, quoting, false, false));
        match (quoting, c) {
            (Quoting::Single, '\'') | (Quoting::Double, '"') => {
                quoting = Quoting::Bare;
                entry.2 = next;
            }
            (Quoting::Single, _) => {
                entry.0.push(c);
                entry.2 = next;
            }
            (Quoting::Double, '$' | '`') => return Err(Fragment),
            (Quoting::Double, '\\') => match chars.peek() {
                Some(&(_, esc @ ('$' | '`' | '"' | '\\'))) => {
                    chars.next();
                    entry.0.push(esc);
                    entry.5 = true;
                    entry.2 = next + esc.len_utf8();
                }
                _ => {
                    entry.0.push('\\');
                    entry.2 = next;
                }
            },
            (Quoting::Double, _) => {
                entry.0.push(c);
                entry.2 = next;
            }
            (Quoting::Bare, '\'') => {
                if !entry.0.is_empty() {
                    entry.4 = true;
                } else {
                    entry.3 = Quoting::Single;
                }
                quoting = Quoting::Single;
                entry.2 = next;
            }
            (Quoting::Bare, '"') => {
                if !entry.0.is_empty() {
                    entry.4 = true;
                } else {
                    entry.3 = Quoting::Double;
                }
                quoting = Quoting::Double;
                entry.2 = next;
            }
            (Quoting::Bare, '\\') => match chars.next() {
                Some((_, esc)) => {
                    entry.0.push(esc);
                    entry.5 = true;
                    entry.2 = next + esc.len_utf8();
                }
                None => return Err(Fragment),
            },
            (Quoting::Bare, '$' | '`' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '\n') => {
                return Err(Fragment);
            }
            (Quoting::Bare, '#') if entry.0.is_empty() => return Err(Fragment),
            (Quoting::Bare, _) => {
                if entry.3 != Quoting::Bare {
                    entry.4 = true;
                }
                entry.0.push(c);
                entry.2 = next;
            }
        }
    }
    let unclosed = quoting != Quoting::Bare;
    if let Some((said, start, end, q, mixed, escaped)) = cur {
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
    }
    Ok(words)
}

/// Encode `value` to sit inside `quoting`; returns `None` if unrepresentable without requoting.
pub fn encode_for_quoting(value: &str, quoting: Quoting) -> Option<String> {
    match quoting {
        Quoting::Single => (!value.contains('\'')).then(|| value.to_owned()),
        Quoting::Double => {
            let mut out = String::with_capacity(value.len());
            for c in value.chars() {
                if matches!(c, '$' | '`' | '"' | '\\') {
                    out.push('\\');
                }
                out.push(c);
            }
            Some(out)
        }
        // `=` is literal inside a word (`status=none`, `ControlMaster=`); only a word that is an
        // operator as a whole (`=`, `==`, `!=`, `+=`) needs quotes.
        Quoting::Bare => {
            let special = |c: char| c.is_whitespace() || "'\"\\$`;|&<>()#*?[]{}~".contains(c);
            let operator = value.contains('=') && value.chars().all(|c| "=!~+*/".contains(c));
            (!operator && !value.chars().any(special)).then(|| value.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Quoting, encode_for_quoting};

    #[test]
    fn an_equals_sign_inside_a_bare_word_is_literal() {
        assert_eq!(
            encode_for_quoting("status=", Quoting::Bare).as_deref(),
            Some("status=")
        );
        assert_eq!(
            encode_for_quoting("a=b", Quoting::Bare).as_deref(),
            Some("a=b")
        );
        for operator in ["=", "==", "!=", "+=", "=~"] {
            assert_eq!(
                encode_for_quoting(operator, Quoting::Bare),
                None,
                "{operator}"
            );
        }
        assert_eq!(encode_for_quoting("a b", Quoting::Bare), None);
    }
}
