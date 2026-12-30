//! What a POSIX shell reads of a script, the slicer of attached quotes and the encoder of edits
//! that keep the quotes they are in, for `script` domains and attached option values
//! (`--opt="val with 🦀"`).

use crate::router::range_within;
use std::{borrow::Cow, ops::Range};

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
        let part = range_within(&self.said, part);
        let whole = part.start == 0 && part.end == self.said.len();
        let left_open = |inner: &Range<usize>| {
            dialect == Dialect::Shell
                && self.quoting != Quoting::Bare
                && inner.end == self.written.end
        };
        let as_said = (self.inner.as_ref())
            .filter(|inner| inner.len() == self.said.len() && !left_open(inner));
        let (before, after) = (self.said.get(..part.start)?, self.said.get(part.end..)?);
        match (dialect.encode_after(before, value, self.quoting), as_said) {
            (Some(held), Some(inner)) => {
                Some((inner.start + part.start..inner.start + part.end, held))
            }
            (Some(held), None) if whole && self.quoting == Quoting::Bare => {
                Some((self.written.clone(), held))
            }
            _ => {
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
    /// What `word`, one of the line, says.
    pub(crate) fn line(word: Word<'_>) -> Self {
        Self {
            within: Vec::new(),
            line: Word {
                said: word.said.into_owned().into(),
                ..word
            },
        }
    }

    /// Who reads what the innermost word says.
    pub fn reader(&self) -> Dialect {
        match self.within.is_empty() {
            true => Dialect::Nushell,
            false => Dialect::Shell,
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

/// What a shell reads a script as, one after another, each where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Word(Word<'static>),
    /// A word that holds an expansion, so that only the shell knows what it says.
    Expanded(Range<usize>),
    /// What stands between two commands: `|`, `&&`, `;`, a newline, a bracket around some.
    Control(Range<usize>),
    /// What sends a stream to the word after it, or takes one from it: `2>`, `<<<`.
    Redirect(Range<usize>),
}

impl Token {
    pub fn written(&self) -> &Range<usize> {
        match self {
            Self::Word(word) => &word.written,
            Self::Expanded(at) | Self::Control(at) | Self::Redirect(at) => at,
        }
    }
}

/// The tokens of `script`, which may end anywhere: a quote or a substitution that is left open
/// goes on to the end.
pub fn tokens(script: &str) -> Vec<Token> {
    let lexer = Lexer {
        script,
        at: 0,
        depth: 0,
        heredoc: false,
        ends: None,
    };
    lexer.collect()
}

/// How deep substitutions nest before the outer ones are taken for left open.
const NESTED: usize = 16;

/// What stands between two words and is nothing itself. A shell takes any other space, as one that
/// does not break, for a letter.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r')
}

struct Lexer<'s> {
    script: &'s str,
    at: usize,
    depth: usize,
    /// Whether a `<<` was read, so that what follows the line is text.
    heredoc: bool,
    /// Where a substitution was last looked for, and where it ends. What ends a word there and what
    /// begins the next token both ask, and to look reads all that is in it.
    ends: Option<(usize, Option<usize>)>,
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        const CONTROLS: &[&str] = &[
            "||", "|&", "|", "&&", "&", ";;", ";", "\n", "(", ")", "$(", "`",
        ];
        const REDIRECTS: &[&str] = &["<<<", "<<-", "<<", "<&", "<>", "<", ">>", ">&", ">|", ">"];
        let begins = |rest: &str, tokens: &[&'static str]| {
            tokens.iter().copied().find(|token| rest.starts_with(token))
        };
        let from = loop {
            let rest = self.script.get(self.at..)?;
            self.at += match rest.chars().next()? {
                blank if is_blank(blank) => 1,
                '\\' if rest.starts_with("\\\n") => 2,
                '#' => rest.find('\n').unwrap_or(rest.len()),
                _ => break self.at,
            };
        };
        let rest = &self.script[from..];
        // `2>` is of the second stream, and `&>` of both.
        let streams = match rest.strip_prefix('&') {
            Some(after) if after.starts_with('>') => 1,
            _ => rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len(),
        };
        if let Some(sent) = begins(&rest[streams..], REDIRECTS) {
            self.heredoc |= matches!(sent, "<<" | "<<-");
            self.at = from + streams + sent.len();
            return Some(Token::Redirect(from..self.at));
        }
        if self.substitution_end(from).is_none()
            && let Some(control) = begins(rest, CONTROLS)
        {
            self.at = from + control.len();
            let ends = self.heredoc && control == "\n";
            let token = Token::Control(from..self.at);
            self.at = if ends { self.script.len() } else { self.at };
            return Some(token);
        }
        Some(self.word())
    }
}

impl Lexer<'_> {
    /// Where the `$(…)` or `` `…` `` that begins at `from` ends, if one does and is closed.
    fn substitution_end(&mut self, from: usize) -> Option<usize> {
        match self.ends {
            Some((at, end)) if at == from => end,
            _ => self.ends.insert((from, self.find_substitution_end(from))).1,
        }
    }

    fn find_substitution_end(&self, from: usize) -> Option<usize> {
        let rest = &self.script[from..];
        if let Some(inner) = rest.strip_prefix('`') {
            return inner.find('`').map(|end| from + 1 + end + 1);
        }
        let inner = from + rest.strip_prefix("$(").map(|_| "$(".len())?;
        if self.depth == NESTED {
            return None;
        }
        let mut open = 0usize;
        let within = Lexer {
            at: inner,
            depth: self.depth + 1,
            heredoc: false,
            ends: None,
            ..*self
        };
        for token in within {
            let Token::Control(at) = token else { continue };
            match &self.script[at.clone()] {
                "(" => open += 1,
                ")" if open == 0 => return Some(at.end),
                ")" => open -= 1,
                // One within that is left open leaves this open too.
                "$(" | "`" => return None,
                _ => {}
            }
        }
        None
    }

    /// The word that begins here, up to what ends it.
    fn word(&mut self) -> Token {
        let from = self.at;
        let (mut said, mut quoting, mut open) = (String::new(), Quoting::Bare, Quoting::Bare);
        // Whether it is written otherwise than in one pair of quotes, or bare, as it says itself.
        let (mut mixed, mut expanded) = (false, false);
        while let Some(c) = self.script[self.at..].chars().next() {
            let next = self.at + c.len_utf8();
            let after = self.script[next..].chars().next();
            match (open, c) {
                (Quoting::Single, '\'') | (Quoting::Double, '"') => open = Quoting::Bare,
                (Quoting::Single, _) => said.push(c),
                (_, '$' | '`') if let Some(end) = self.substitution_end(self.at) => {
                    expanded = true;
                    self.at = end;
                    continue;
                }
                // The commands of a substitution left open are read as those of the script.
                (_, '`') => break,
                (_, '$') if after == Some('(') => break,
                (_, '$') => {
                    let names = |c: char| c.is_alphanumeric() || "_{?$!#@*-".contains(c);
                    expanded |= after.is_some_and(names);
                    said.push(c);
                }
                (Quoting::Double, '\\') if after.is_none_or(|esc| !is_dq_esc(esc)) => said.push(c),
                (_, '\\') => {
                    mixed = true;
                    said.extend(after);
                    self.at = next + after.map_or(0, char::len_utf8);
                    continue;
                }
                (Quoting::Double, _) => said.push(c),
                (Quoting::Bare, '\'' | '"') => {
                    open = match c {
                        '"' => Quoting::Double,
                        _ => Quoting::Single,
                    };
                    match self.at == from {
                        true => quoting = open,
                        false => mixed = true,
                    }
                }
                (Quoting::Bare, _) if is_blank(c) || "\n|&;<>()".contains(c) => break,
                (Quoting::Bare, _) => {
                    mixed |= quoting != Quoting::Bare;
                    said.push(c);
                }
            }
            self.at = next;
        }
        let written = from..self.at;
        if expanded {
            return Token::Expanded(written);
        }
        let quote = usize::from(quoting != Quoting::Bare);
        let closed = if open == Quoting::Bare { quote } else { 0 };
        Token::Word(Word {
            said: said.into(),
            inner: (!mixed).then(|| from + quote..(self.at - closed).max(from + quote)),
            written,
            quoting,
        })
    }
}

/// A command of a script, by the places of its tokens among those of the script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Simple {
    /// The program and the words that it is given.
    pub argv: Vec<usize>,
    /// The words of the shell's own around it: `if`, `do`.
    pub keywords: Vec<usize>,
    /// The words that name what its streams are sent to.
    pub files: Vec<usize>,
}

/// The commands of `script`, which reads as `tokens`.
pub fn commands(script: &str, tokens: &[Token]) -> Vec<Simple> {
    /// Words that a command goes on after.
    const LEADING: &[&str] = &[
        "!", "do", "elif", "else", "if", "then", "time", "until", "while", "{",
    ];
    /// Words that begin or end what is no command.
    const ALONE: &[&str] = &[
        "case", "done", "esac", "fi", "for", "function", "select", "}",
    ];
    let assigns = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
    };
    let (mut read, mut simple) = (Vec::new(), Simple::default());
    // The command that each open bracket is in, where it is one that `<(` gives a file.
    let mut brackets: Vec<Option<Simple>> = Vec::new();
    // Whether the words to come are of no program, as those after `for` are.
    let mut alone = false;
    let mut numbered = tokens.iter().enumerate().peekable();
    while let Some((at, token)) = numbered.next() {
        let word = &script[token.written().clone()];
        match token {
            Token::Control(_) if word == "(" => {
                let given = match at.checked_sub(1).map(|before| &tokens[before]) {
                    Some(Token::Redirect(_)) => {
                        simple.argv.push(at);
                        Some(std::mem::take(&mut simple))
                    }
                    _ => {
                        // `name (` defines a function.
                        simple.argv.clear();
                        read.push(std::mem::take(&mut simple));
                        None
                    }
                };
                brackets.push(given);
                alone = false;
            }
            Token::Control(_) => {
                let goes_on = match word {
                    ")" => brackets.pop().flatten(),
                    _ => None,
                };
                read.push(std::mem::replace(&mut simple, goes_on.unwrap_or_default()));
                // What ends a case is followed by the pattern of the next.
                alone = word == ";;";
            }
            Token::Redirect(_) => simple.files.extend(
                numbered
                    .next_if(|(_, next)| matches!(next, Token::Word(_) | Token::Expanded(_)))
                    .map(|(file, _)| file),
            ),
            _ if alone && word != "esac" => {}
            _ if !simple.argv.is_empty() => simple.argv.push(at),
            _ if ALONE.contains(&word) => {
                simple.keywords.push(at);
                alone = true;
            }
            _ if LEADING.contains(&word) => simple.keywords.push(at),
            _ if assigns(word) => {}
            _ => simple.argv.push(at),
        }
    }
    read.push(simple);
    read.extend(brackets.into_iter().flatten());
    read
}

/// Whether a shell runs `name` itself, wherever it is.
pub fn is_shell_builtin(name: &str) -> bool {
    const BUILTINS: &[&str] = &[
        ".", ":", "[", "[[", "alias", "bg", "break", "builtin", "cd", "command", "continue",
        "declare", "echo", "eval", "exec", "exit", "export", "false", "fg", "getopts", "hash",
        "help", "history", "jobs", "kill", "let", "local", "popd", "printf", "pushd", "pwd",
        "read", "readonly", "return", "set", "shift", "shopt", "source", "test", "times", "trap",
        "true", "type", "typeset", "ulimit", "umask", "unalias", "unset", "wait",
    ];
    BUILTINS.binary_search(&name).is_ok()
}

impl Dialect {
    /// `value` as it is written in `quoting`, or `None` where that cannot hold it.
    pub fn encode(self, value: &str, quoting: Quoting) -> Option<String> {
        self.encode_after("", value, quoting)
    }

    /// [`encode`](Self::encode), for a `value` that goes on a word that says `before`. A `#` begins
    /// a comment and a `~` names the home only where they begin a word: `nixpkgs#hello` and
    /// `main~2` are words as they are.
    fn encode_after(self, before: &str, value: &str, quoting: Quoting) -> Option<String> {
        let begins = before.is_empty();
        match quoting {
            Quoting::Single => (!value.contains('\'')).then(|| value.to_owned()),
            // Of what a shell escapes, a backtick has no escape in Nushell, and needs none.
            Quoting::Double => Some(escaped(value, |c| {
                is_dq_esc(c) && (c != '`' || self == Self::Shell)
            })),
            // An empty value written bare is no word at all.
            Quoting::Bare if begins && value.is_empty() => None,
            // A line that goes on after a newline is the one thing a backslash does not escape.
            Quoting::Bare if self == Self::Shell => {
                // `~` and `~/…` name the home, and `~ann` that of another user.
                let home = value == "~" || value.starts_with("~/");
                let plain = |c: char| c.is_alphanumeric() || "_./~@%+=:,-#".contains(c);
                let held = escaped(value, |c| !plain(c));
                let held = if begins && value.starts_with(['#', '~']) && !home {
                    format!("\\{held}")
                } else {
                    held
                };
                (!value.contains('\n')).then_some(held)
            }
            // `=` is literal inside a word (`status=none`); only a standalone operator (`==`)
            // quotes.
            Quoting::Bare => {
                let special = |c: char| c.is_whitespace() || "'\"\\$`;|&<>()*?[]{}".contains(c);
                let first = value.starts_with(['#', '~']);
                let operator = value.contains('=') && value.chars().all(|c| "=!~+*/".contains(c));
                // `r#` opens a raw string wherever it is.
                let raw = value.contains("r#") || before.ends_with('r') && value.starts_with('#');
                let misread = raw || begins && (operator || first);
                (!misread && !value.chars().any(special)).then(|| value.to_owned())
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
        InScript, Quoting, Token, Word, commands, decoded_offset_in_script_word, is_shell_builtin,
        tokens,
    };

    /// The words of `script`, which has nothing else in it.
    fn words(script: &str) -> Vec<Word<'static>> {
        (tokens(script).into_iter())
            .map(|token| match token {
                Token::Word(word) => word,
                other => panic!("`{script}` has {other:?}"),
            })
            .collect()
    }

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
            (Nushell, "nixpkgs#", Some("nixpkgs#"), "'nixpkgs#'", r#""nixpkgs#""#),
            (Nushell, "main~", Some("main~"), "'main~'", r#""main~""#),
            (Nushell, "~a", None, "'~a'", r#""~a""#),
            (Nushell, "#a", None, "'#a'", r##""#a""##),
            (Nushell, "for#a", None, "'for#a'", r##""for#a""##),
            (Shell, "", None, "''", r#""""#),
            (Shell, "a b", Some(r"a\ b"), "'a b'", r#""a b""#),
            (Shell, "it's `x`", Some(r"it\'s\ \`x\`"), r#""it's \`x\`""#, r#""it's \`x\`""#),
            (Shell, "a\nb", None, "'a\nb'", "\"a\nb\""),
            (Shell, "~/notes", Some("~/notes"), "'~/notes'", r#""~/notes""#),
            (Shell, "nixpkgs#", Some("nixpkgs#"), "'nixpkgs#'", r#""nixpkgs#""#),
            (Shell, "#a", Some(r"\#a"), "'#a'", r##""#a""##),
            (Shell, "~backup", Some(r"\~backup"), "'~backup'", r#""~backup""#),
        ];
        for (dialect, word, bare, quoted, double) in cases {
            let of: Dialect = dialect;
            assert_eq!(of.encode(word, Quoting::Bare).as_deref(), bare, "{word:?}");
            let written = [of.quote(word, false), of.quote(word, true)];
            assert_eq!(written, [quoted, double], "{word:?}");
        }
    }

    #[test]
    fn what_goes_on_a_word_does_not_begin_one() {
        #[rustfmt::skip]
        let cases = [
            ("pick nixpkgs", "#", "#"), ("pick main", "~2", "~2"), ("pick a", "==", "=="),
            ("pick for", "#", "'for#'"), ("pick a", " b", "'a b'"),
        ];
        for (line, value, written) in cases {
            let word = words(line).remove(1);
            let end = word.said.len();
            let edit = word.edit(Nushell, &(end..end), value);
            assert_eq!(
                edit.map(|(_, held)| held).as_deref(),
                Some(written),
                "{line}"
            );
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
            let word = words(script).remove(1);
            // The script as it says itself, in a word whose text is all there is of the line.
            let line = Word {
                said: script.into(),
                written: 0..script.len(),
                quoting,
                inner: None,
            };
            let (_, written) =
                (InScript::line(line).within(word).edit(&(0..1), value)).expect("an edit");
            let said = match written.as_bytes()[0] {
                b'\'' => written.trim_matches('\'').to_owned(),
                b'"' => super::unescape_double_quoted(&written[1..written.len() - 1]).into_owned(),
                _ => written.clone(),
            };
            let read = words(&said);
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
        let words = words(cmd);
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
            let words = words(cmd);
            assert_eq!(
                decoded_offset_in_script_word(cmd, &words[1], cursor),
                typed,
                "{cmd} at {cursor}"
            );
        }
    }

    /// What a shell runs of a script, the commands between `/` with their words between spaces,
    /// `?` for one that an expansion is in.
    #[test]
    fn a_script_is_read_down_to_the_commands_in_it() {
        #[rustfmt::skip]
        let cases = [
            ("git status -s | wc -l", "git status -s/wc -l"),
            ("a && b || c; d & e\nf", "a/b/c/d/e/f"),
            ("a 'x | y' \"p; q\" z\\ w", "a x | y p; q z w"),
            ("make 2>err >>log <in all", "make all"),
            ("a &>both b >&2", "a b"),
            ("cat <<EOF\nnot a command\nEOF", "cat"),
            ("FOO=1 BAR=$x env -i", "env -i"),
            ("if test -f a; then b; else c; fi", "test -f a/b/c"),
            ("for x in 1 2; do echo $x; done", "echo ?"),
            ("cd \"$HOME\" # and | more\nls", "cd ?/ls"),
            ("a $(b | c) d", "a ? d"),
            ("a $(b | c", "a/b/c"),
            ("a \"in $(b `c", "a in /b/c"),
            ("(cd x; ls) 2>log", "cd x/ls"),
            ("diff <(sort a) b", "sort a/diff ? b"),
            ("case $x in a) b;; c) d;; esac; e", "b/d/e"),
            ("greet() { echo hi; }; greet you", "echo hi/greet you"),
            ("a 'left open", "a left open"),
            ("cost 5$ a#b", "cost 5$ a#b"),
            ("ls\u{a0}a \u{3000}b\u{c}", "ls\u{a0}a \u{3000}b\u{c}"),
        ];
        for (script, expected) in cases {
            let tokens = tokens(script);
            let said = |at: &usize| match &tokens[*at] {
                Token::Word(word) => word.said.to_string(),
                _ => "?".to_owned(),
            };
            let read: Vec<String> = (commands(script, &tokens).iter())
                .filter(|command| !command.argv.is_empty())
                .map(|command| {
                    (command.argv.iter().map(said))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            assert_eq!(read.join("/"), expected, "{script}");
        }
    }

    /// However a script ends, its tokens are in order and cover all but space and comments.
    #[test]
    fn a_script_may_end_anywhere() {
        let script = "A=\"$(b 'c' `d`)\" e\\ f 2>&1 <<<\"é$g\" | h; ${i} $((1 + 2)) &";
        for end in (0..=script.len()).filter(|&end| script.is_char_boundary(end)) {
            let mut from = 0;
            for token in tokens(&script[..end]) {
                let at = token.written();
                assert!(from <= at.start && at.start < at.end, "{token:?} at {end}");
                assert!(script[from..at.start].trim().is_empty(), "before {token:?}");
                from = at.end;
            }
        }
        for (level, read) in [("$(", 1), ("a$(", 2), ("\"$(", 2)] {
            assert_eq!(tokens(&level.repeat(5_000)).len(), read * 5_000, "{level}");
        }
    }

    #[test]
    fn a_shell_knows_its_builtins() {
        assert!([".", "[[", "echo", "cd", "wait"].map(is_shell_builtin) == [true; 5]);
        assert!(!is_shell_builtin("git"));
    }
}
