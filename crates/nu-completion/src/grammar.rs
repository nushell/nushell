//! Bounded regular grammars with named captures (`export syntax NAME over chars|argv { ... }`).
//!
//! Compiles to an NFA of at most [`MAX_STATES`] (256) states represented with a stack-allocated
//! `[u64; 4]` bitset so epsilon-closure and stepping require zero heap allocation.

use crate::spec::{Code, Diagnostic, unescape_string};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    ops::Range,
};

pub const MAX_STATES: usize = 256;
pub const MAX_INPUT: usize = 4096;
pub const MAX_WITNESS_STEPS: usize = 8192;
pub const MAX_SOURCE: usize = 8192;
const MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alphabet {
    Chars,
    Argv,
}

impl fmt::Display for Alphabet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Chars => "chars",
            Self::Argv => "argv",
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    Chars(&'a str),
    Words(&'a [Option<&'a str>]),
}

impl<'a> From<&'a str> for Input<'a> {
    fn from(s: &'a str) -> Self {
        Self::Chars(s)
    }
}

impl<'a> From<&'a [Option<&'a str>]> for Input<'a> {
    fn from(w: &'a [Option<&'a str>]) -> Self {
        Self::Words(w)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sym<'a> {
    Char(char),
    Word(&'a str),
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CharClass {
    IdentStart,
    IdentRest,
    Digit,
    Word,
    AnyChar,
}

impl CharClass {
    fn matches(self, c: char) -> bool {
        match self {
            Self::IdentStart => c.is_ascii_alphabetic() || c == '_',
            Self::IdentRest => c.is_ascii_alphanumeric() || c == '_',
            Self::Digit => c.is_ascii_digit(),
            Self::Word => c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'),
            Self::AnyChar => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum On {
    Skip,
    Open(u16),
    Close(u16),
    Char(char),
    Class(CharClass),
    Except(Box<str>),
    Word(Box<str>),
    AnyWord,
}

impl On {
    fn takes(&self, sym: Sym<'_>) -> bool {
        match (self, sym) {
            (Self::Char(e), Sym::Char(c)) => *e == c,
            (Self::Class(cl), Sym::Char(c)) => cl.matches(c),
            (Self::Except(delims), Sym::Char(c)) => c != '\\' && !delims.contains(c),
            (Self::Word(e), Sym::Word(w)) => e.as_ref() == w,
            (Self::AnyWord, Sym::Word(_)) | (Self::Word(_) | Self::AnyWord, Sym::Any) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    on: On,
    to: u16,
}

/// Compact 256-state bitset on the stack.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct StateSet([u64; MAX_STATES / 64]);

impl StateSet {
    const EMPTY: Self = Self([0; MAX_STATES / 64]);

    fn of(s: u16) -> Self {
        let mut set = Self::EMPTY;
        set.insert(s);
        set
    }

    fn insert(&mut self, s: u16) -> bool {
        let (w, bit) = (usize::from(s) >> 6, 1u64 << (s & 63));
        let fresh = self.0[w] & bit == 0;
        self.0[w] |= bit;
        fresh
    }

    fn contains(&self, s: u16) -> bool {
        self.0[usize::from(s) >> 6] & (1u64 << (s & 63)) != 0
    }

    fn is_empty(&self) -> bool {
        self.0 == [0; MAX_STATES / 64]
    }

    fn intersects(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).any(|(a, b)| a & b != 0)
    }

    fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.iter().enumerate().flat_map(|(i, &word)| {
            let mut rem = word;
            std::iter::from_fn(move || {
                (rem != 0).then(|| {
                    let b = rem.trailing_zeros() as u16;
                    rem &= rem - 1;
                    ((i as u16) << 6) | b
                })
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chain {
    start: u16,
    end: u16,
    lexeme: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grammar {
    name: String,
    alphabet: Alphabet,
    states: Vec<Vec<Edge>>,
    entry: u16,
    accept: u16,
    lexemes: Vec<String>,
    chains: Vec<Chain>,
    literal_starts: StateSet,
    openers: StateSet,
    captures: Vec<String>,
    separators: String,
}

impl fmt::Debug for StateSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured<'g> {
    pub name: &'g str,
    pub span: Range<usize>,
}

#[derive(Debug, Clone, Copy)]
pub struct Pool<'a> {
    pub role: &'a str,
    pub values: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion<'g> {
    pub range: Range<usize>,
    pub role: Option<&'g str>,
    pub proved: Vec<(String, Range<usize>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordCompletion<'g> {
    pub role: Option<&'g str>,
    pub proved: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    Whole,
    Prefix,
}

type Closed = (u16, usize, usize);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
struct Marks {
    open: Vec<(u16, usize)>,
    closed: Vec<Closed>,
}

impl Grammar {
    /// Parse `syntax NAME over chars|argv { root = ... }` (with optional leading `export`).
    pub fn parse(source: &str) -> Result<Self, Diagnostic> {
        let trimmed = source.trim();
        let body_src = trimmed
            .strip_prefix("export")
            .filter(|r| r.starts_with(char::is_whitespace))
            .map_or(trimmed, str::trim_start);
        let shift = source.len() - body_src.len();
        if body_src.len() > MAX_SOURCE {
            return Err(Diagnostic::new(
                Code::Grammar,
                0..0,
                format!("grammar exceeds {MAX_SOURCE} bytes"),
            ));
        }
        let err = |at: usize, msg: &str| Diagnostic::new(Code::Grammar, at..at, msg);
        let rest = body_src
            .strip_prefix("syntax")
            .filter(|r| r.starts_with(char::is_whitespace))
            .ok_or_else(|| err(shift, "expected `syntax NAME over chars|argv { ... }`"))?
            .trim_start();
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '{')
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return Err(err(shift, "expected a valid grammar name"));
        }
        let rest = rest[name_end..].trim_start();
        let rest = rest
            .strip_prefix("over")
            .filter(|r| r.starts_with(char::is_whitespace))
            .ok_or_else(|| err(shift, "expected `over chars` or `over argv`"))?
            .trim_start();
        let alpha_end = rest
            .find(|c: char| c.is_whitespace() || c == '{')
            .unwrap_or(rest.len());
        let alphabet = match &rest[..alpha_end] {
            "chars" => Alphabet::Chars,
            "argv" => Alphabet::Argv,
            _ => return Err(err(shift, "alphabet must be `chars` or `argv`")),
        };
        let rest = rest[alpha_end..].trim_start();
        let inner = rest
            .strip_prefix('{')
            .and_then(|r| r.trim_end().strip_suffix('}'))
            .ok_or_else(|| err(shift, "expected `{ rules }` body"))?;
        let base = source.len() - rest.len() + 1;
        Self::compile(name, alphabet, inner, base)
    }

    fn compile(
        name: &str,
        alphabet: Alphabet,
        body: &str,
        base: usize,
    ) -> Result<Self, Diagnostic> {
        let toks = lex_grammar(body, base)?;
        let is_head = |i: usize| {
            matches!(
                (&toks[i].kind, toks.get(i + 1).map(|t| &t.kind)),
                (GTok::Name(_), Some(GTok::Punct('=')))
            )
        };
        let heads: Vec<usize> = (0..toks.len()).filter(|&i| is_head(i)).collect();
        if heads.first() != Some(&0) {
            return Err(Diagnostic::new(
                Code::Grammar,
                base..base,
                "expected `root = ...` rule",
            ));
        }
        let mut rules: HashMap<&str, &[GToken]> = HashMap::new();
        for (idx, &h) in heads.iter().enumerate() {
            let GTok::Name(rname) = &toks[h].kind else {
                continue;
            };
            let end = heads.get(idx + 1).copied().unwrap_or(toks.len());
            if rname.contains('.') {
                return Err(Diagnostic::new(
                    Code::Grammar,
                    toks[h].range(),
                    format!("rule name `{rname}` cannot contain `.`"),
                ));
            }
            if rules.insert(rname.as_str(), &toks[h + 2..end]).is_some() {
                return Err(Diagnostic::new(
                    Code::Grammar,
                    toks[h].range(),
                    format!("duplicate rule `{rname}`"),
                ));
            }
        }
        let mut b = Builder {
            rules: &rules,
            alphabet,
            states: Vec::new(),
            chains: Vec::new(),
            captures: Vec::new(),
            separators: BTreeSet::new(),
            active: Vec::new(),
            capturing: 0,
            end: base + body.len(),
        };
        let (entry, accept) = b.rule("root", 0, base..base)?;
        let lexemes: Vec<String> = b
            .chains
            .iter()
            .map(|(_, _, t)| t.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let chains: Vec<Chain> = b
            .chains
            .into_iter()
            .filter_map(|(start, end, text)| {
                let lexeme = lexemes.binary_search(&text).ok()? as u16;
                Some(Chain { start, end, lexeme })
            })
            .collect();
        let mut literal_starts = StateSet::EMPTY;
        for ch in &chains {
            literal_starts.insert(ch.start);
        }
        let mut openers = StateSet::EMPTY;
        for (s, edges) in b.states.iter().enumerate() {
            if edges.iter().any(|e| matches!(e.on, On::Open(_))) {
                openers.insert(s as u16);
            }
        }
        Ok(Self {
            name: name.to_owned(),
            alphabet,
            states: b.states,
            entry,
            accept,
            lexemes,
            chains,
            literal_starts,
            openers,
            captures: b.captures,
            separators: b.separators.into_iter().collect(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn alphabet(&self) -> Alphabet {
        self.alphabet
    }

    pub fn lexemes(&self) -> &[String] {
        &self.lexemes
    }

    pub fn capture_names(&self) -> &[String] {
        &self.captures
    }

    fn symbols<'a>(&self, input: Input<'a>) -> Option<Vec<Sym<'a>>> {
        match (self.alphabet, input) {
            (Alphabet::Chars, Input::Chars(s)) => Some(s.chars().map(Sym::Char).collect()),
            (Alphabet::Argv, Input::Words(ws)) => {
                Some(ws.iter().map(|w| w.map_or(Sym::Any, Sym::Word)).collect())
            }
            _ => None,
        }
    }

    fn closure(&self, mut set: StateSet) -> StateSet {
        let mut stack: Vec<u16> = set.iter().collect();
        while let Some(s) = stack.pop() {
            for e in &self.states[usize::from(s)] {
                if matches!(e.on, On::Skip | On::Open(_) | On::Close(_)) && set.insert(e.to) {
                    stack.push(e.to);
                }
            }
        }
        set
    }

    fn advance<'a>(&self, mut set: StateSet, syms: impl IntoIterator<Item = Sym<'a>>) -> StateSet {
        for sym in syms {
            if set.is_empty() {
                break;
            }
            let mut next = StateSet::EMPTY;
            for s in set.iter() {
                for e in &self.states[usize::from(s)] {
                    if e.on.takes(sym) {
                        next.insert(e.to);
                    }
                }
            }
            set = self.closure(next);
        }
        set
    }

    fn start(&self) -> StateSet {
        self.closure(StateSet::of(self.entry))
    }

    pub fn accepts<'a>(&self, text: impl Into<Input<'a>>) -> bool {
        let Some(syms) = self.symbols(text.into()) else {
            return false;
        };
        syms.len() <= MAX_INPUT && self.advance(self.start(), syms).contains(self.accept)
    }

    pub fn can_start(&self, word: &str) -> bool {
        self.alphabet == Alphabet::Argv && !self.advance(self.start(), [Sym::Word(word)]).is_empty()
    }

    /// Unambiguous captures of a whole text; `None` if rejected or ambiguously captured.
    pub fn captures<'a>(&self, text: impl Into<Input<'a>>) -> Option<Vec<Captured<'_>>> {
        let input = text.into();
        let syms = self.symbols(input)?;
        let mut found = self.readings(&syms, Extent::Whole)?.into_iter();
        let only = match (found.next(), found.next()) {
            (Some(w), None) => w,
            _ => return None,
        };
        let pos = |idx: usize| match input {
            Input::Chars(s) => s.char_indices().nth(idx).map_or(s.len(), |(p, _)| p),
            Input::Words(_) => idx,
        };
        Some(
            only.into_iter()
                .map(|(cap, s, e)| Captured {
                    name: &self.captures[usize::from(cap)],
                    span: pos(s)..pos(e),
                })
                .collect(),
        )
    }

    fn readings(&self, syms: &[Sym<'_>], extent: Extent) -> Option<HashSet<Vec<Closed>>> {
        if syms.len() > MAX_INPUT {
            return None;
        }
        let mut steps = 0usize;
        let mut live: Vec<(u16, Marks)> = vec![(self.entry, Marks::default())];
        for at in 0..=syms.len() {
            let mut seen: HashSet<(u16, Marks)> = live.iter().cloned().collect();
            let mut settled = Vec::with_capacity(live.len());
            while let Some((state, marks)) = live.pop() {
                steps += 1;
                if steps > MAX_WITNESS_STEPS {
                    return None;
                }
                for edge in &self.states[usize::from(state)] {
                    let next = match edge.on {
                        On::Skip => marks.clone(),
                        On::Open(cap) => {
                            let mut n = marks.clone();
                            n.open.push((cap, at));
                            n
                        }
                        On::Close(cap) => match marks.open.last() {
                            Some(&(open, start)) if open == cap => {
                                let mut n = marks.clone();
                                n.open.pop();
                                n.closed.push((cap, start, at));
                                n
                            }
                            _ => continue,
                        },
                        _ => continue,
                    };
                    if seen.insert((edge.to, next.clone())) {
                        live.push((edge.to, next));
                    }
                }
                settled.push((state, marks));
            }
            let Some(&sym) = syms.get(at) else {
                let mut found = HashSet::new();
                for (state, marks) in settled {
                    match extent {
                        Extent::Whole if state == self.accept && marks.open.is_empty() => {
                            found.insert(marks.closed);
                        }
                        Extent::Whole => {}
                        Extent::Prefix => {
                            let open = marks.open.iter().rev().map(|&(c, s)| (c, s, at));
                            found.insert(
                                marks
                                    .closed
                                    .into_iter()
                                    .chain(open)
                                    .filter(|&(_, s, _)| s < at)
                                    .collect(),
                            );
                        }
                    }
                }
                return Some(found);
            };
            let mut next_live = HashSet::new();
            for (state, marks) in settled {
                for edge in &self.states[usize::from(state)] {
                    if edge.on.takes(sym) {
                        next_live.insert((edge.to, marks.clone()));
                    }
                }
            }
            if next_live.is_empty() {
                return Some(HashSet::new());
            }
            live = next_live.into_iter().collect();
        }
        Some(HashSet::new())
    }

    /// Captures active (open, closing, or opening) at byte `cursor` of a `chars` text.
    pub fn roles(&self, text: &str, cursor: usize) -> Vec<&str> {
        let (Alphabet::Chars, Some(typed)) = (self.alphabet, text.get(..cursor)) else {
            return Vec::new();
        };
        let syms: Vec<Sym<'_>> = typed.chars().map(Sym::Char).collect();
        let at = syms.len();
        let mut out = Vec::new();
        if let Some(readings) = self.readings(&syms, Extent::Prefix) {
            for r in readings {
                for (cap, _, end) in r {
                    if end == at {
                        out.push(self.captures[usize::from(cap)].as_str());
                    }
                }
            }
        }
        let set = self.advance(self.start(), syms);
        for s in set.iter() {
            for e in &self.states[usize::from(s)] {
                if let On::Open(cap) = e.on {
                    out.push(&self.captures[usize::from(cap)]);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn in_word(&self, c: char) -> bool {
        c.is_alphanumeric() || (matches!(c, '_' | '.' | '-') && !self.separators.contains(c))
    }

    fn role_at(&self, set: &StateSet) -> Option<&str> {
        let mut caps = set.iter().flat_map(|s| {
            self.states[usize::from(s)]
                .iter()
                .filter_map(|e| match e.on {
                    On::Open(c) => Some(c),
                    _ => None,
                })
        });
        let first = caps.next()?;
        caps.all(|c| c == first)
            .then(|| self.captures[usize::from(first)].as_str())
    }

    fn opens(&self, set: &StateSet, role: &str) -> bool {
        set.iter().any(|s| {
            self.states[usize::from(s)].iter().any(|e| match e.on {
                On::Open(c) => self.captures[usize::from(c)] == role,
                _ => false,
            })
        })
    }

    fn after_literal(&self, set: &StateSet, lexeme: usize) -> StateSet {
        let mut out = StateSet::EMPTY;
        for ch in &self.chains {
            if usize::from(ch.lexeme) == lexeme && set.contains(ch.start) {
                out.insert(ch.end);
            }
        }
        out
    }

    /// Complete at byte `cursor` of a `chars` word, keeping everything after the current token.
    pub fn complete<'g>(
        &'g self,
        text: &str,
        cursor: usize,
        pool: Option<Pool<'g>>,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Option<Completion<'g>> {
        let (Alphabet::Chars, Some(typed), Some(following)) =
            (self.alphabet, text.get(..cursor), text.get(cursor..))
        else {
            return None;
        };
        if text.chars().count() > MAX_INPUT {
            return None;
        }
        let mut set = self.start();
        let mut openings: Vec<(usize, StateSet)> = Vec::new();
        for (at, next) in typed
            .char_indices()
            .map(|(i, c)| (i, Some(c)))
            .chain([(cursor, None)])
        {
            if set.intersects(&self.openers) || set.intersects(&self.literal_starts) {
                openings.push((at, set));
            }
            let Some(c) = next else { break };
            set = self.advance(set, [Sym::Char(c)]);
            if set.is_empty() {
                break;
            }
        }
        if openings.is_empty() {
            return None;
        }
        let rest_len = following
            .char_indices()
            .find(|(_, c)| !self.in_word(*c))
            .map_or(following.len(), |(i, _)| i);
        let word_end = cursor + rest_len;
        let ends: Vec<usize> = if word_end > cursor {
            vec![cursor, word_end]
        } else {
            vec![cursor]
        };

        let mut proved: BTreeSet<(String, usize, usize)> = BTreeSet::new();
        let mut chosen_role = None;
        let mut fallback_start = cursor;

        // 1. Try grammar literals at the last matching opening.
        for (lex_id, lexeme) in self.lexemes.iter().enumerate() {
            let found = openings.iter().rev().find(|&&(start, ref states)| {
                fits(&typed[start..], lexeme) && !self.after_literal(states, lex_id).is_empty()
            });
            let Some(&(start, ref states)) = found else {
                continue;
            };
            let after_lit = self.closure(self.after_literal(states, lex_id));
            for &end in &ends {
                let tail = text[end..].chars().map(Sym::Char);
                if !self.advance(after_lit, tail).is_empty() {
                    proved.insert((lexeme.clone(), start, end));
                    break;
                }
            }
        }

        // 2. Try pool values where their capture opens.
        if let Some(pool) = pool {
            let cap_open = openings
                .iter()
                .rev()
                .find(|(_, states)| self.opens(states, pool.role));
            if let Some(&(start, _)) = cap_open {
                chosen_role = Some(pool.role);
                fallback_start = start;
                let prefix = &typed[start..];
                for cand in pool.values {
                    if !fits(prefix, cand) {
                        continue;
                    }
                    for &end in &ends {
                        let edited = format!("{}{cand}{}", &text[..start], &text[end..]);
                        let syms: Vec<Sym<'_>> = edited.chars().map(Sym::Char).collect();
                        let Ok(valid) = self.readings(&syms, Extent::Prefix).ok_or(()).map(|rs| {
                            let want_start = text[..start].chars().count();
                            let want_end = want_start + cand.chars().count();
                            rs.iter().any(|r| {
                                r.iter().any(|&(c, s, e)| {
                                    self.captures[usize::from(c)] == pool.role
                                        && s == want_start
                                        && e == want_end
                                })
                            })
                        }) else {
                            continue;
                        };
                        if valid {
                            proved.insert((cand.clone(), start, end));
                            break;
                        }
                    }
                }
            }
        } else if let Some(&(start, ref states)) = openings.last() {
            chosen_role = self.role_at(states);
            fallback_start = start;
        }

        let proved: Vec<(String, Range<usize>)> =
            proved.into_iter().map(|(v, s, e)| (v, s..e)).collect();
        let range = proved
            .first()
            .map_or(fallback_start..word_end, |(_, r)| r.clone());
        Some(Completion {
            range,
            role: chosen_role,
            proved,
        })
    }

    /// Complete word `hole` of an `argv` grammar.
    pub fn complete_word<'g>(
        &'g self,
        words: &[Option<&str>],
        hole: usize,
        typed: &str,
        pool: Option<Pool<'g>>,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Option<WordCompletion<'g>> {
        if self.alphabet != Alphabet::Argv || hole >= words.len() {
            return None;
        }
        let before = words[..hole].iter().map(|w| w.map_or(Sym::Any, Sym::Word));
        let set = self.advance(self.start(), before);
        if set.is_empty() {
            return None;
        }
        let after: Vec<Sym<'_>> = words[hole + 1..]
            .iter()
            .map(|w| w.map_or(Sym::Any, Sym::Word))
            .collect();
        let mut proved = BTreeSet::new();
        for (lex_id, lexeme) in self.lexemes.iter().enumerate() {
            if !fits(typed, lexeme) {
                continue;
            }
            let next = self.closure(self.after_literal(&set, lex_id));
            if !next.is_empty() && !self.advance(next, after.iter().copied()).is_empty() {
                proved.insert(lexeme.clone());
            }
        }
        let role = if let Some(pool) = pool.filter(|p| self.opens(&set, p.role)) {
            for cand in pool.values {
                if !fits(typed, cand) {
                    continue;
                }
                let next = self.advance(set, [Sym::Word(cand)]);
                if !next.is_empty() && !self.advance(next, after.iter().copied()).is_empty() {
                    proved.insert(cand.clone());
                }
            }
            Some(pool.role)
        } else {
            self.role_at(&set)
        };
        Some(WordCompletion {
            role,
            proved: proved.into_iter().collect(),
        })
    }
}

// --- Grammar lexer & compiler ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum GTok {
    Name(String),
    Str(String),
    Punct(char),
}

#[derive(Debug, Clone)]
struct GToken {
    kind: GTok,
    at: usize,
    len: usize,
}

impl GToken {
    fn range(&self) -> Range<usize> {
        self.at..self.at + self.len
    }
}

fn lex_grammar(body: &str, base: usize) -> Result<Vec<GToken>, Diagnostic> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        let c = rest.chars().next().unwrap_or(' ');
        if c.is_whitespace() {
            i += c.len_utf8();
        } else if c == '#' {
            i += rest.find('\n').unwrap_or(rest.len());
        } else if "=()|?*+:[]".contains(c) {
            out.push(GToken {
                kind: GTok::Punct(c),
                at: base + i,
                len: 1,
            });
            i += 1;
        } else if matches!(c, '"' | '\'') {
            let (s, len) = unescape_string(rest).ok_or_else(|| {
                Diagnostic::new(Code::Grammar, base + i..base + i + 1, "unterminated string")
            })?;
            out.push(GToken {
                kind: GTok::Str(s),
                at: base + i,
                len,
            });
            i += len;
        } else {
            let len = rest
                .find(|ch: char| ch.is_whitespace() || "=()|?*+:[]\"'#".contains(ch))
                .unwrap_or(rest.len());
            out.push(GToken {
                kind: GTok::Name(rest[..len].to_owned()),
                at: base + i,
                len,
            });
            i += len;
        }
    }
    Ok(out)
}

struct Builder<'a> {
    rules: &'a HashMap<&'a str, &'a [GToken]>,
    alphabet: Alphabet,
    states: Vec<Vec<Edge>>,
    chains: Vec<(u16, u16, String)>,
    captures: Vec<String>,
    separators: BTreeSet<char>,
    active: Vec<String>,
    capturing: usize,
    end: usize,
}

impl<'a> Builder<'a> {
    fn state(&mut self, at: Range<usize>) -> Result<u16, Diagnostic> {
        if self.states.len() >= MAX_STATES {
            return Err(Diagnostic::new(
                Code::Grammar,
                at,
                format!("grammar exceeds {MAX_STATES} states"),
            ));
        }
        let id = self.states.len() as u16;
        self.states.push(Vec::new());
        Ok(id)
    }

    fn edge(&mut self, from: u16, on: On, to: u16) {
        self.states[usize::from(from)].push(Edge { on, to });
    }

    fn rule(
        &mut self,
        name: &str,
        depth: usize,
        at: Range<usize>,
    ) -> Result<(u16, u16), Diagnostic> {
        if depth > MAX_DEPTH {
            return Err(Diagnostic::new(
                Code::Grammar,
                at,
                "grammar nesting too deep",
            ));
        }
        if self.active.iter().any(|r| r == name) {
            return Err(Diagnostic::new(
                Code::Grammar,
                at,
                format!("recursive grammar rule `{name}` is not allowed"),
            ));
        }
        let Some(&toks) = self.rules.get(name) else {
            return Err(Diagnostic::new(
                Code::Grammar,
                at,
                format!("unknown grammar rule `{name}`"),
            ));
        };
        self.active.push(name.to_owned());
        let mut idx = 0;
        let pair = self.parse_choice(toks, &mut idx, depth + 1)?;
        if let Some(tok) = toks.get(idx) {
            return Err(Diagnostic::new(
                Code::Grammar,
                tok.range(),
                "unexpected token in grammar rule",
            ));
        }
        self.active.pop();
        Ok(pair)
    }

    fn parse_choice(
        &mut self,
        toks: &[GToken],
        idx: &mut usize,
        depth: usize,
    ) -> Result<(u16, u16), Diagnostic> {
        let mut alts = vec![self.parse_seq(toks, idx, depth)?];
        while matches!(toks.get(*idx).map(|t| &t.kind), Some(GTok::Punct('|'))) {
            *idx += 1;
            alts.push(self.parse_seq(toks, idx, depth)?);
        }
        if alts.len() == 1 {
            return Ok(alts[0]);
        }
        let at = toks.get(*idx).map_or(self.end..self.end, GToken::range);
        let (s, e) = (self.state(at.clone())?, self.state(at)?);
        for (a, b) in alts {
            self.edge(s, On::Skip, a);
            self.edge(b, On::Skip, e);
        }
        Ok((s, e))
    }

    fn parse_seq(
        &mut self,
        toks: &[GToken],
        idx: &mut usize,
        depth: usize,
    ) -> Result<(u16, u16), Diagnostic> {
        let mut items = Vec::new();
        while let Some(tok) = toks.get(*idx) {
            if matches!(tok.kind, GTok::Punct(')' | '|')) {
                break;
            }
            items.push(self.parse_postfix(toks, idx, depth)?);
        }
        let Some(first) = items.first().copied() else {
            let at = toks.get(*idx).map_or(self.end..self.end, GToken::range);
            return Err(Diagnostic::new(Code::Grammar, at, "expected grammar atom"));
        };
        let mut cur = first;
        for (a, b) in items.into_iter().skip(1) {
            self.edge(cur.1, On::Skip, a);
            cur.1 = b;
        }
        Ok(cur)
    }

    fn parse_postfix(
        &mut self,
        toks: &[GToken],
        idx: &mut usize,
        depth: usize,
    ) -> Result<(u16, u16), Diagnostic> {
        let (a, b) = self.parse_atom(toks, idx, depth)?;
        let Some(tok) = toks.get(*idx) else {
            return Ok((a, b));
        };
        let quant = match tok.kind {
            GTok::Punct(q @ ('?' | '*' | '+')) => q,
            _ => return Ok((a, b)),
        };
        let at = tok.range();
        *idx += 1;
        let (s, e) = (self.state(at.clone())?, self.state(at)?);
        self.edge(s, On::Skip, a);
        self.edge(b, On::Skip, e);
        if matches!(quant, '?' | '*') {
            self.edge(s, On::Skip, e);
        }
        if matches!(quant, '*' | '+') {
            self.edge(b, On::Skip, a);
        }
        Ok((s, e))
    }

    fn parse_atom(
        &mut self,
        toks: &[GToken],
        idx: &mut usize,
        depth: usize,
    ) -> Result<(u16, u16), Diagnostic> {
        let tok = toks.get(*idx).ok_or_else(|| {
            Diagnostic::new(Code::Grammar, self.end..self.end, "unexpected end of rule")
        })?;
        // Capture: `name: atom`
        if let GTok::Name(cap) = &tok.kind
            && matches!(toks.get(*idx + 1).map(|t| &t.kind), Some(GTok::Punct(':')))
        {
            let at = tok.range();
            let rule = self.active.last().map_or("root", String::as_str);
            let full = format!("{rule}.{cap}");
            let cap_id = self
                .captures
                .iter()
                .position(|c| c == &full)
                .unwrap_or_else(|| {
                    self.captures.push(full);
                    self.captures.len() - 1
                }) as u16;
            *idx += 2;
            self.capturing += 1;
            let (a, b) = self.parse_atom(toks, idx, depth + 1)?;
            self.capturing -= 1;
            let (s, e) = (self.state(at.clone())?, self.state(at)?);
            self.edge(s, On::Open(cap_id), a);
            self.edge(b, On::Close(cap_id), e);
            return Ok((s, e));
        }
        let at = tok.range();
        match &tok.kind {
            GTok::Punct('(') => {
                *idx += 1;
                let pair = self.parse_choice(toks, idx, depth + 1)?;
                match toks.get(*idx).map(|t| &t.kind) {
                    Some(GTok::Punct(')')) => {
                        *idx += 1;
                        Ok(pair)
                    }
                    _ => Err(Diagnostic::new(Code::Grammar, at, "unclosed `(`")),
                }
            }
            GTok::Str(lit) => {
                *idx += 1;
                self.literal(lit, at)
            }
            GTok::Name(word) => {
                *idx += 1;
                match word.as_str() {
                    "words" => self.parse_words(toks, idx, at),
                    "until" => {
                        let Some(GToken {
                            kind: GTok::Str(delims),
                            ..
                        }) = toks.get(*idx)
                        else {
                            return Err(Diagnostic::new(
                                Code::Grammar,
                                at,
                                "`until` expects a delimiter string",
                            ));
                        };
                        *idx += 1;
                        self.repeat_one(On::Except(delims.clone().into_boxed_str()), at)
                    }
                    "ident" | "ascii-identifier" => self.ident(at),
                    "digit" => self.single(On::Class(CharClass::Digit), at),
                    "word" => match self.alphabet {
                        Alphabet::Chars => self.repeat_one(On::Class(CharClass::Word), at),
                        Alphabet::Argv => self.single(On::AnyWord, at),
                    },
                    "any" => match self.alphabet {
                        Alphabet::Chars => self.single(On::Class(CharClass::AnyChar), at),
                        Alphabet::Argv => self.single(On::AnyWord, at),
                    },
                    other => self.rule(other, depth, at),
                }
            }
            _ => Err(Diagnostic::new(Code::Grammar, at, "expected grammar atom")),
        }
    }

    fn parse_words(
        &mut self,
        toks: &[GToken],
        idx: &mut usize,
        at: Range<usize>,
    ) -> Result<(u16, u16), Diagnostic> {
        if !matches!(toks.get(*idx).map(|t| &t.kind), Some(GTok::Punct('['))) {
            return Err(Diagnostic::new(
                Code::Grammar,
                at,
                "expected `[` after `words`",
            ));
        }
        *idx += 1;
        let (s, e) = (self.state(at.clone())?, self.state(at.clone())?);
        let mut count = 0;
        while let Some(tok) = toks.get(*idx) {
            if tok.kind == GTok::Punct(']') {
                *idx += 1;
                return if count > 0 {
                    Ok((s, e))
                } else {
                    Err(Diagnostic::new(
                        Code::Grammar,
                        at,
                        "`words [...]` cannot be empty",
                    ))
                };
            }
            let text = match &tok.kind {
                GTok::Name(w) | GTok::Str(w) => w.clone(),
                _ => return Err(Diagnostic::new(Code::Grammar, tok.range(), "expected word")),
            };
            *idx += 1;
            let (a, b) = self.literal(&text, tok.range())?;
            self.edge(s, On::Skip, a);
            self.edge(b, On::Skip, e);
            count += 1;
        }
        Err(Diagnostic::new(Code::Grammar, at, "unclosed `words [`"))
    }

    fn single(&mut self, on: On, at: Range<usize>) -> Result<(u16, u16), Diagnostic> {
        let (s, e) = (self.state(at.clone())?, self.state(at)?);
        self.edge(s, on, e);
        Ok((s, e))
    }

    fn repeat_one(&mut self, on: On, at: Range<usize>) -> Result<(u16, u16), Diagnostic> {
        let (s, e) = self.single(on.clone(), at)?;
        self.edge(e, on, e);
        Ok((s, e))
    }

    fn ident(&mut self, at: Range<usize>) -> Result<(u16, u16), Diagnostic> {
        let (s, m) = self.single(On::Class(CharClass::IdentStart), at.clone())?;
        let e = self.state(at)?;
        self.edge(m, On::Class(CharClass::IdentRest), m);
        self.edge(m, On::Skip, e);
        Ok((s, e))
    }

    fn literal(&mut self, text: &str, at: Range<usize>) -> Result<(u16, u16), Diagnostic> {
        if self.alphabet == Alphabet::Argv {
            let (s, e) = self.single(On::Word(text.into()), at)?;
            self.chains.push((s, e, text.to_owned()));
            return Ok((s, e));
        }
        if self.capturing == 0 {
            for c in text.chars().filter(|c| matches!(c, '.' | '_' | '-')) {
                self.separators.insert(c);
            }
        }
        let s = self.state(at.clone())?;
        let mut cur = s;
        for c in text.chars() {
            let next = self.state(at.clone())?;
            self.edge(cur, On::Char(c), next);
            cur = next;
        }
        self.chains.push((s, cur, text.to_owned()));
        Ok((s, cur))
    }
}
