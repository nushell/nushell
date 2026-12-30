//! A script that words of the line say (`bash -c 'git add . && git commit'`), read down to its
//! commands, each a call whose words are found again where the line has them.

use super::Atom;
use crate::script::{
    InScript, Quoting, Simple, Token, Word, commands, decoded_offset_in_script_word, tokens,
};
use std::ops::Range;

pub(crate) struct Script<'s, 'a> {
    atoms: &'s [Atom<'a>],
    said: String,
    /// Where in `said` each atom says its part.
    parts: Vec<Range<usize>>,
    tokens: Vec<Token>,
}

/// The word of a script that the cursor is in.
pub(crate) struct Under {
    /// Its place among the tokens.
    pub(crate) token: usize,
    /// How much of what it says is before the cursor.
    pub(crate) typed: usize,
}

/// What a word of a script is there for.
pub(crate) enum Use {
    /// It is the word at `at` of the command of the tokens at `argv`.
    Of { argv: Vec<usize>, at: usize },
    /// It names a file that a stream is sent to.
    File,
}

impl<'s, 'a> Script<'s, 'a> {
    /// The script that `atoms` say with a space between each, as `ssh` sends them on.
    pub(crate) fn of(atoms: &'s [Atom<'a>]) -> Self {
        let (mut said, mut parts) = (String::new(), Vec::with_capacity(atoms.len()));
        for atom in atoms {
            if !parts.is_empty() {
                said.push(' ');
            }
            let from = said.len();
            // What only a run of the line can tell is an expansion to the shell as well.
            said.push_str(atom.text.unwrap_or("$?"));
            parts.push(from..said.len());
        }
        let tokens = tokens(&said);
        Self {
            atoms,
            said,
            parts,
            tokens,
        }
    }

    pub(crate) fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    pub(crate) fn commands(&self) -> Vec<Simple> {
        commands(&self.said, &self.tokens)
    }

    /// The word that the cursor is in, `typed` bytes into what the atom at `hole` says. An empty
    /// one is put in where the cursor is in none, and none is found where a word is no part of a
    /// command: in a comment, in the text of a `<<`, in an expansion.
    pub(crate) fn under(&mut self, hole: usize, typed: usize) -> Option<Under> {
        let part = self.parts.get(hole)?.clone();
        let within = &self.said[part.clone()];
        let cursor = part.start + within.floor_char_boundary(typed.min(within.len()));
        let from = (self.tokens).partition_point(|token| token.written().end < cursor);
        let touched = (self.tokens.iter().enumerate().skip(from))
            .take_while(|(_, token)| token.written().start <= cursor)
            .find(|(_, token)| matches!(token, Token::Word(_) | Token::Expanded(_)));
        match touched {
            Some((token, Token::Word(word))) => Some(Under {
                token,
                typed: decoded_offset_in_script_word(&self.said, word, cursor),
            }),
            Some(_) => None,
            None => {
                let token = (self.tokens).partition_point(|token| token.written().end <= cursor);
                let before = (token.checked_sub(1)).map_or(0, |at| self.tokens[at].written().end);
                let blank = |c: char| c.is_whitespace() || c == '\\';
                self.said[before..cursor].chars().all(blank).then(|| {
                    let empty = Word {
                        said: "".into(),
                        written: cursor..cursor,
                        quoting: Quoting::Bare,
                        inner: Some(cursor..cursor),
                    };
                    self.tokens.insert(token, Token::Word(empty));
                    Under { token, typed: 0 }
                })
            }
        }
    }

    /// What the word at `token` is there for, if a shell gives it to a command or a stream.
    pub(crate) fn used(&self, token: usize) -> Option<Use> {
        self.commands().into_iter().find_map(|simple| {
            if simple.files.contains(&token) {
                return Some(Use::File);
            }
            // A word that is one of the shell's own so far may go on as the name of a program.
            let argv = match simple.keywords.contains(&token) {
                true => vec![token],
                false => simple.argv,
            };
            let at = argv.iter().position(|&word| word == token)?;
            Some(Use::Of { argv, at })
        })
    }

    /// The words at `argv` as those of a call. One that the line doesn't write as the script
    /// says it, as with an escape before it, is nowhere in the line.
    pub(crate) fn call(&self, argv: &[usize]) -> Vec<Atom<'_>> {
        let atom = |&token: &usize| {
            let token = &self.tokens[token];
            let word = match token {
                Token::Word(word) => Some(word),
                _ => None,
            };
            Atom {
                text: word.map(|word| &*word.said),
                spread: false,
                span: self.lift(token.written()).unwrap_or_default(),
                inner: word.and_then(|word| self.lift(word.inner.as_ref()?)),
                quoting: word.map_or(Quoting::Bare, |word| word.quoting),
                script: None,
            }
        };
        argv.iter().map(atom).collect()
    }

    /// Where the line writes what the script says at `at`.
    pub(crate) fn lift(&self, at: &Range<usize>) -> Option<Range<usize>> {
        let (atom, within) = self.holding(at)?;
        atom.lift(within)
    }

    /// The atom that says the word at `token`, and the words that one is written in.
    pub(crate) fn written(&self, token: usize) -> Option<(&'s Atom<'a>, InScript)> {
        let Token::Word(word) = &self.tokens[token] else {
            return None;
        };
        let (atom, written) = self.holding(&word.written)?;
        let inner = word.inner.as_ref().and_then(|at| Some(self.holding(at)?.1));
        let word = Word {
            written,
            inner,
            ..word.clone()
        };
        Some((atom, atom.in_script(word)?))
    }

    /// The atom that says all of `at`, and where in what it says.
    fn holding(&self, at: &Range<usize>) -> Option<(&'s Atom<'a>, Range<usize>)> {
        let of = self.parts.partition_point(|part| part.end < at.end);
        let part = self.parts.get(of)?;
        let from = at.start.checked_sub(part.start)?;
        Some((&self.atoms[of], from..at.end - part.start))
    }
}
