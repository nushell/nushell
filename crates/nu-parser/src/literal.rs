//! The strings, short flags and brackets of text that is read byte by byte: types, `@source`s,
//! word lists, `extern` bodies and names.
//!
//! Every reader of such text goes through here, so that a string or a bracket ends at the same
//! place whichever of them reads it.

use crate::{parse_literals::unescape_string, parse_sequence::is_name_byte};
use nu_protocol::{ParseError, Span};
use std::{borrow::Cow, ops::Range};

/// A string as written: `"…"`, `'…'`, `` `…` ``, or raw, `r#'…'#`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Quoted<'t> {
    /// The byte the string is quoted with.
    pub quote: u8,
    /// The `#`s of a raw string.
    hashes: usize,
    /// What is between the quotes, escapes and all.
    pub body: &'t [u8],
    /// Whether the string ends, rather than the text.
    pub closed: bool,
}

impl<'t> Quoted<'t> {
    /// The string that `text` begins with, up to the first quote that closes it.
    pub fn read(text: &'t [u8]) -> Option<Self> {
        let mut quoted = Self::open(text)?;
        let mut at = 0;
        while at < quoted.body.len() {
            if quoted.quote == b'"' && quoted.body[at] == b'\\' {
                at += 2;
            } else if quoted.closes(&quoted.body[at..]) {
                quoted.body = &quoted.body[..at];
                quoted.closed = true;
                break;
            } else {
                at += 1;
            }
        }
        Some(quoted)
    }

    /// The string that all of `word` is. As the value parser reads it, it runs to the last quote
    /// of the word: `'a''b'` is one string.
    pub fn whole(word: &'t [u8]) -> Option<Self> {
        let mut quoted = Self::open(word)?;
        if let Some(end) = quoted.body.len().checked_sub(1 + quoted.hashes)
            && quoted.closes(&quoted.body[end..])
        {
            let body = &quoted.body[..end];
            let escapes = body.iter().rev().take_while(|b| **b == b'\\').count();
            if quoted.quote != b'"' || escapes.is_multiple_of(2) {
                (quoted.body, quoted.closed) = (body, true);
            }
        }
        Some(quoted)
    }

    fn open(text: &'t [u8]) -> Option<Self> {
        let (quote, hashes, body) = match text {
            [quote @ (b'"' | b'\'' | b'`'), body @ ..] => (*quote, 0, body),
            [b'r', b'#', ..] => {
                let hashes = text[1..].iter().take_while(|b| **b == b'#').count();
                (b'\'', hashes, text[1 + hashes..].strip_prefix(b"'")?)
            }
            _ => return None,
        };
        Some(Self {
            quote,
            hashes,
            body,
            closed: false,
        })
    }

    fn closes(&self, text: &[u8]) -> bool {
        text.first() == Some(&self.quote)
            && (text.get(1..=self.hashes)).is_some_and(|after| after.iter().all(|b| *b == b'#'))
    }

    /// Where the body is in the text the string was read from.
    pub fn body_range(&self) -> Range<usize> {
        let open = match self.hashes {
            0 => 1,
            hashes => hashes + 2,
        };
        open..open + self.body.len()
    }

    /// The length of the string as written, quotes included.
    pub fn len(&self) -> usize {
        let close = if self.closed { 1 + self.hashes } else { 0 };
        self.body_range().end + close
    }

    /// What closes the string.
    pub fn closer(&self) -> String {
        format!("{}{}", char::from(self.quote), "#".repeat(self.hashes))
    }

    /// What the string says, read as a value's is. `span` is where the body is.
    pub fn text(&self, span: Span) -> (Cow<'t, str>, Option<ParseError>) {
        if self.quote != b'"' || !self.body.contains(&b'\\') {
            return (String::from_utf8_lossy(self.body), None);
        }
        let (text, error) = unescape_string(self.body, span);
        (String::from_utf8_lossy(&text).into_owned().into(), error)
    }
}

/// The bytes of `text` outside its strings and comments, each with its index.
pub(crate) fn code(text: &[u8]) -> impl Iterator<Item = (usize, u8)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let byte = *text.get(at)?;
            // A comment starts where a word would, and an `r` in a word is part of it.
            let before = at.checked_sub(1).map(|before| text[before]);
            let starts_word = before.is_none_or(|before| {
                before.is_ascii_whitespace()
                    || matches!(before, b',' | b'|' | b'(' | b'[' | b'{' | b'<')
            });
            if byte == b'#' && starts_word {
                at += text[at..].iter().take_while(|b| **b != b'\n').count();
            } else if (byte != b'r' || !before.is_some_and(is_name_byte))
                && let Some(quoted) = Quoted::read(&text[at..])
            {
                at += quoted.len();
            } else {
                at += 1;
                return Some((at - 1, byte));
            }
        }
    })
}

/// The index just past the bracket that closes the one `text` begins with.
pub(crate) fn bracket_end(text: &[u8]) -> Option<usize> {
    let open = *text.first()?;
    let close = closer(open)?;
    let mut depth = 0usize;
    code(text).find_map(|(at, byte)| {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
        }
        (depth == 0).then_some(at + 1)
    })
}

/// The bracket that closes `open`.
pub(crate) fn closer(open: u8) -> Option<u8> {
    Some(match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        _ => return None,
    })
}

/// The letter of a short flag, `-s` or `-é`.
pub(crate) fn short_flag(word: &[u8]) -> Option<char> {
    let mut chars = std::str::from_utf8(word).ok()?.strip_prefix('-')?.chars();
    let letter = chars.next()?;
    (chars.next().is_none() && !letter.is_whitespace() && !letter.is_control()).then_some(letter)
}
