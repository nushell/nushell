//! Earley parsing of declared sequences directly from `nu-protocol` [`SyntaxShape`] / [`Sequence`]
//! / [`FlagSpec`] data — no intermediate lowering grammar.
//!
//! ```text
//! type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
//! type tmux-format = [(text | "#{" tmux-expr "}")*]
//! ```
//!
//! A sequence reads the characters of one word ([`Granularity::Chars`]) or whole words
//! ([`Granularity::Words`]); the same rule may be used either way. Rules may refer to each other
//! and to themselves, and a back-reference (`$delim`) matches the text an earlier hole matched.
//!
//! Parsing keeps every reading at once. The chart answers what can be written at the cursor in
//! each of them, and which values each named hole holds on both sides of the cursor: the token
//! under the cursor is read as a wildcard that the rest of the input must still be able to
//! follow, so a value right of the cursor (an output file name, a data file) still binds.

use crate::{
    call_view::{
        is_sequence_shape, is_union_source_alias, is_word_level_shape, list_words,
        shape_and_completion, shape_join_keys,
    },
    router::Catalog,
    table::Table,
    values::extern_argv_command,
};
use nu_protocol::{
    Completion, Delegation, Element, ElementKind, FlagSpec, FlagValue, Hole as ProtoHole, Repeat,
    RoutePart, Sequence, SequenceBuiltin, SpellingPart, SyntaxShape, TableRef, TypeAliasId,
};
use nu_utils::time::Instant;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    ops::Range,
};

/// The longest input read: bytes of a word, or words of a line.
pub const MAX_INPUT: usize = 4096;
/// The most chart items one parse may hold before it gives up.
pub const MAX_ITEMS: usize = 200_000;
/// The most distinct readings reported for a parse or for one candidate.
pub const MAX_READINGS: usize = 32;

/// What a sequence reads: the characters of one word, or the words of a line (`None` for a
/// word whose text is not known, such as a spread or an expression).
#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    Chars(&'a str),
    Words(&'a [Option<&'a str>]),
}

impl Input<'_> {
    fn len(self) -> usize {
        match self {
            Self::Chars(s) => s.len(),
            Self::Words(w) => w.len(),
        }
    }
}

/// A hole of a [`Compiled`] sequence grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HoleId(u32);

/// A flag written inside a [`Compiled`] sequence (`[-name: glob]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FlagId(u32);

/// A nested character-level sub-grammar inside a word-level [`Compiled`] grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubId(u32);

/// An interned string inside a [`Compiled`] grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct StrId(u32);

macro_rules! index_id {
    ($($id:ident),*) => {$(
        impl $id {
            /// The position of this id in its grammar's table.
            pub fn index(self) -> usize {
                self.0 as usize
            }
        }
    )*};
}
index_id!(HoleId, FlagId, SubId, StrId);

/// What a sequence reads: the characters of one word, or whole words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Granularity {
    /// The characters of one word (a flag value, a positional, a hole inside a word).
    Chars,
    /// Whole words (a rest slot, `...x: T`).
    Words,
}

impl fmt::Display for Granularity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Chars => "characters",
            Self::Words => "words",
        })
    }
}

/// How a hole reads its text. What it offers comes from [`CompiledHole::shape`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lexeme {
    /// One or more characters ending where something that may follow begins; one word when
    /// reading words (`string`, `path`, ...).
    Free,
    /// An optional `-` and digits (`int`).
    Int,
    /// Exactly one of these words (`string@[a u x]` or `string@$const_table`).
    OneOf(Vec<String>),
    /// Reading words, one word whose characters a nested rule reads (`destination: ssh-target`).
    Seq(SubId),
}

/// A hole compiled from `nu-protocol`: its name, lexeme, original shape (with `@source`),
/// enclosing declaration join keys, and scoping flags.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledHole {
    pub name: Option<String>,
    pub lexeme: Lexeme,
    /// Original [`SyntaxShape`] (including any [`SyntaxShape::WithCompletion`]).
    pub shape: SyntaxShape,
    /// Join keys of the enclosing declaration (extern or named `type`).
    pub scope_keys: Vec<String>,
    /// True if this hole belongs to an inline sequence (or pure union-of-sources alias) and
    /// therefore joins with the enclosing `extern` call.
    pub inline: bool,
    /// True if this hole is one item of a list (`a@x,b@y`): holes inside it join within it.
    pub instance: bool,
    /// True if the hole holds a ledger label (`(labels pads)`).
    pub is_ledger: bool,
    /// Resolved column name when the hole offers a table column (used as fallback join key).
    pub table_column: Option<String>,
}

impl CompiledHole {
    /// Whether the chart records what the hole matched.
    pub fn binds(&self) -> bool {
        self.instance || self.key().is_some() || self.is_ledger
    }

    /// The name the hole's value joins and binds by: its own, or for an unnamed hole offering
    /// a table column, that column's (`list<string@procs.user>` holds users).
    pub fn key(&self) -> Option<&str> {
        self.name.as_deref().or(self.table_column.as_deref())
    }
}

/// A flag inside a sequence: its spelling, optional value hole, and description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledFlag {
    pub spelling: String,
    pub value: Option<HoleId>,
    pub description: Option<String>,
}

/// A parse gave up: the input or the chart grew past its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overflow;

impl fmt::Display for Overflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "sequence parse exceeds {MAX_INPUT} input symbols or {MAX_ITEMS} chart items"
        )
    }
}

impl std::error::Error for Overflow {}

/// What reads a [`Piece`] of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// A literal (`"#{"`, `"-o"`).
    Literal,
    /// A flag's spelling.
    Flag(FlagId),
    /// A hole.
    Hole(HoleId),
    /// What a back-referenced hole matched (`$delim`).
    BackRef,
    /// `ws`
    Space,
    /// `text`
    Text,
    /// `quoted`
    Quoted,
}

/// A piece of the input and what reads it: bytes reading characters, words reading words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub range: Range<usize>,
    pub read: Read,
}

/// One derivation of an input: its pieces in order, and the literals among them that open and
/// close a bracket written in the same sequence (`"#{" tmux-expr "}"`, `"(" find-expr ")"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Derivation {
    pub pieces: Vec<Piece>,
    /// Pairs of indices into `pieces`: an opening literal and the one closing it.
    pub brackets: Vec<(usize, usize)>,
    /// Whether the whole input is a sentence; if not, the pieces read a prefix of it.
    pub complete: bool,
}

/// Where in `literal` the bracket it opens is (`{` of `#{`), or `None` if it opens none.
pub fn opening_bracket(literal: &str) -> Option<usize> {
    literal.rfind(['(', '[', '{'])
}

/// Where in `literal` the bracket it closes is, or `None` if it closes none.
pub fn closing_bracket(literal: &str) -> Option<usize> {
    literal.find([')', ']', '}'])
}

fn closer_of(open: u8) -> u8 {
    match open {
        b'(' => b')',
        b'[' => b']',
        _ => b'}',
    }
}

/// Where the cursor is, and how typed text is matched against what may be written there.
#[derive(Clone, Copy)]
pub struct Cursor<'f> {
    /// Reading characters: the byte offset of the cursor. Reading words: the word it is in.
    pub at: usize,
    /// Reading words: the byte offset of the cursor in word `at`. Unused reading characters.
    pub offset: usize,
    /// Whether what is typed may become a candidate (`fits(typed, candidate)`).
    pub fits: &'f dyn Fn(&str, &str) -> bool,
}

impl fmt::Debug for Cursor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (f.debug_struct("Cursor"))
            .field("at", &self.at)
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

/// What a hole that binds (see [`CompiledHole::binds`]) matched in one reading.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    pub hole: HoleId,
    /// The word it is in (always 0 reading characters).
    pub atom: usize,
    /// Where in that word, in bytes.
    pub range: Range<usize>,
}

/// The values one reading binds, in input order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Reading {
    pub bindings: Vec<Binding>,
}

impl Reading {
    /// The bindings of holes keyed `key` (see [`CompiledHole::key`]).
    pub fn keyed<'r>(
        &'r self,
        compiled: &'r Compiled,
        key: &'r str,
    ) -> impl Iterator<Item = &'r Binding> + 'r {
        (self.bindings.iter()).filter(move |b| compiled.hole(b.hole).key() == Some(key))
    }
}

/// What may be written at the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expect {
    /// This text: a literal, or what a back-referenced hole matched.
    Literal(String),
    /// A value of this hole.
    Hole(HoleId),
    /// This flag's spelling.
    Flag(FlagId),
}

/// One thing that may be written at the cursor, in the readings the rest of the input allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub expect: Expect,
    /// The word it is written in (always 0 reading characters).
    pub atom: usize,
    /// What it replaces in that word, in bytes: from where it starts to the end of the token at
    /// the cursor that the rest of the input can follow.
    pub replace: Range<usize>,
    /// The readings it is part of, with the values the rest of the input binds.
    pub readings: Vec<Reading>,
    /// Reading words, a hole whose characters a nested sub-rule reads: that inner parse.
    pub nested: Option<Box<Parse>>,
}

/// The result of parsing a sequence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parse {
    /// Whether the whole input is a sentence of the sequence.
    pub complete: bool,
    /// Whether the input may still become one (it is a prefix of a sentence).
    pub viable: bool,
    /// The bindings of each complete reading.
    pub readings: Vec<Reading>,
    /// What may be written at the cursor.
    pub candidates: Vec<Candidate>,
}

// --- Compilation directly from nu-protocol ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Term {
    Lit(StrId),
    Hole(HoleId),
    Flag(FlagId),
    BackRef(StrId),
    Space,
    Text,
    Quoted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sym {
    Nt(u32),
    T(Term),
}

#[derive(Debug)]
struct Prod {
    lhs: u32,
    rhs: Vec<Sym>,
    /// A binding hole whose characters a rule reads: its binding is recorded on completion.
    capture: Option<HoleId>,
}

/// What may begin a symbol string: where a free text may end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct First {
    lits: BTreeSet<StrId>,
    backrefs: BTreeSet<StrId>,
    digit: bool,
    quote: bool,
    space: bool,
    any: bool,
}

impl First {
    fn absorb(&mut self, other: &Self) -> bool {
        let key = |f: &Self| {
            (
                f.lits.len(),
                f.backrefs.len(),
                f.digit,
                f.quote,
                f.space,
                f.any,
            )
        };
        let before = key(self);
        self.lits.extend(other.lits.iter().copied());
        self.backrefs.extend(other.backrefs.iter().copied());
        self.digit |= other.digit;
        self.quote |= other.quote;
        self.space |= other.space;
        self.any |= other.any;
        key(self) != before
    }
}

/// Production table for one root (either the top-level grammar or a nested `Chars` sub-rule
/// inside a `Words` grammar), sharing the parent [`Compiled`]'s `holes`, `flags`, and `strings`.
struct TableProds {
    mode: Granularity,
    prods: Vec<Prod>,
    by_lhs: Vec<Vec<u32>>,
    type_nts: HashMap<TypeAliasId, u32>,
    start: u32,
    stops: HashMap<(u32, u16), First>,
    /// Leading literal if the root always begins with one (`-c:` of `-c:<stream>`).
    leading_literal: Option<StrId>,
    /// Whether this sub-rule is inline (belongs to the enclosing extern rather than a named `type`).
    inline: bool,
}

impl TableProds {
    fn new(mode: Granularity, inline: bool) -> Self {
        Self {
            mode,
            prods: Vec::new(),
            by_lhs: Vec::new(),
            type_nts: HashMap::new(),
            start: 0,
            stops: HashMap::new(),
            leading_literal: None,
            inline,
        }
    }

    fn nt(&mut self) -> u32 {
        self.by_lhs.push(Vec::new());
        self.by_lhs.len() as u32 - 1
    }

    fn prod(&mut self, lhs: u32, rhs: Vec<Sym>, capture: Option<HoleId>) {
        self.by_lhs[lhs as usize].push(self.prods.len() as u32);
        self.prods.push(Prod { lhs, rhs, capture });
    }

    /// Create a Kleene-star non-terminal `nt -> ε | nt item...`.
    fn make_star(&mut self, item: Vec<Sym>) -> u32 {
        let nt = self.nt();
        self.prod(nt, Vec::new(), None);
        let mut rhs = vec![Sym::Nt(nt)];
        rhs.extend(item);
        self.prod(nt, rhs, None);
        nt
    }
}

/// A compiled Earley grammar built directly from `nu-protocol` types/sequences/flags.
pub struct Compiled {
    holes: Vec<CompiledHole>,
    flags: Vec<CompiledFlag>,
    strings: Vec<String>,
    str_map: HashMap<String, StrId>,
    root: TableProds,
    subs: Vec<TableProds>,
}

impl Compiled {
    /// Compile a [`SyntaxShape`] (inline sequence, `TypeRef`, `List`, `Record`, `OneOf`, or scalar)
    /// at granularity `mode`.
    pub fn for_shape(
        catalog: &dyn Catalog,
        shape: &SyntaxShape,
        name: Option<&str>,
        scope_keys: &[String],
        inline: bool,
        mode: Granularity,
    ) -> Self {
        Self::build(catalog, mode, scope_keys, inline, |l| l.shape(name, shape))
    }

    /// Compile a glued flag spelling (`-I<dir>`, `+<toolchain>`, `"-c:<stream: string@[v a]>"`)
    /// at character granularity.
    pub fn for_glued(
        catalog: &dyn Catalog,
        flag: &FlagSpec,
        scope_keys: &[String],
        inline: bool,
    ) -> Self {
        Self::build(catalog, Granularity::Chars, scope_keys, inline, |l| {
            l.spelling(flag)
        })
    }

    /// Compile a sequence of word-level holes: either `FlagValue::Words` (`--arg: [k: T, v: U]`)
    /// or one or more rest positionals (`find [...start: path, ...expr: find-expr]`).
    pub fn for_words(
        catalog: &dyn Catalog,
        holes: &[ProtoHole],
        scope_keys: &[String],
        inline: bool,
    ) -> Self {
        Self::build(catalog, Granularity::Words, scope_keys, inline, |l| {
            let mut rhs = Vec::new();
            for hole in holes {
                if hole.rest {
                    l.rest_hole(hole, &mut rhs);
                } else {
                    let name = hole.name.as_ref().map(|n| n.item.as_str());
                    l.word_hole(name, &hole.shape, &mut rhs);
                }
            }
            rhs
        })
    }

    fn build(
        catalog: &dyn Catalog,
        mode: Granularity,
        scope: &[String],
        inline: bool,
        lower: impl FnOnce(&mut Lower<'_, '_>) -> Vec<Sym>,
    ) -> Self {
        let mut c = Self {
            holes: Vec::new(),
            flags: Vec::new(),
            strings: Vec::new(),
            str_map: HashMap::new(),
            root: TableProds::new(mode, inline),
            subs: Vec::new(),
        };
        let mut t = TableProds::new(mode, inline);
        t.start = t.nt();
        let rhs = lower(&mut Lower {
            c: &mut c,
            catalog,
            t: &mut t,
            scope,
            inline,
        });
        c.root = c.finish_table(t, rhs);
        c
    }

    pub fn hole(&self, id: HoleId) -> &CompiledHole {
        &self.holes[id.index()]
    }

    pub fn flag(&self, id: FlagId) -> &CompiledFlag {
        &self.flags[id.index()]
    }

    pub fn flag_description(&self, spelling: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|f| f.spelling == spelling)
            .and_then(|f| f.description.as_deref())
    }

    pub fn sub_leading_literal(&self, id: SubId) -> Option<&str> {
        self.subs[id.index()]
            .leading_literal
            .map(|sid| self.str(sid))
    }

    pub fn sub_is_inline(&self, id: SubId) -> bool {
        self.subs[id.index()].inline
    }

    fn str(&self, id: StrId) -> &str {
        &self.strings[id.index()]
    }

    fn intern(&mut self, text: &str) -> StrId {
        if let Some(&id) = self.str_map.get(text) {
            return id;
        }
        let id = StrId(self.strings.len() as u32);
        self.strings.push(text.to_owned());
        self.str_map.insert(text.to_owned(), id);
        id
    }

    fn add_hole(&mut self, hole: CompiledHole) -> HoleId {
        let id = HoleId(self.holes.len() as u32);
        self.holes.push(hole);
        id
    }

    fn add_flag(&mut self, flag: CompiledFlag) -> FlagId {
        let id = FlagId(self.flags.len() as u32);
        self.flags.push(flag);
        id
    }

    /// Parse `input` against the root table, optionally finding cursor completions.
    pub fn parse(&self, input: Input<'_>, cursor: Option<Cursor<'_>>) -> Result<Parse, Overflow> {
        self.parse_table(&self.root, input, cursor)
    }

    /// Derive `input` against the root table for syntax highlighting.
    pub fn derive(
        &self,
        input: Input<'_>,
        deadline: Option<Instant>,
    ) -> Result<Derivation, Overflow> {
        Ok(self
            .run_chart(&self.root, input, None, deadline)?
            .derivation())
    }

    /// Derive a nested character-level sub-rule (`SubId`) for syntax highlighting.
    pub fn derive_sub(
        &self,
        sub: SubId,
        input: Input<'_>,
        deadline: Option<Instant>,
    ) -> Result<Derivation, Overflow> {
        Ok(self
            .run_chart(&self.subs[sub.index()], input, None, deadline)?
            .derivation())
    }

    fn parse_table(
        &self,
        table: &TableProds,
        input: Input<'_>,
        cursor: Option<Cursor<'_>>,
    ) -> Result<Parse, Overflow> {
        self.run_chart(table, input, cursor, None)?.finish()
    }

    fn run_chart<'g, 'i>(
        &'g self,
        table: &'g TableProds,
        input: Input<'i>,
        cursor: Option<Cursor<'i>>,
        deadline: Option<Instant>,
    ) -> Result<Chart<'g, 'i>, Overflow> {
        if input.len() > MAX_INPUT {
            return Err(Overflow);
        }
        let mut chart = Chart::new(self, table, input, cursor, deadline);
        chart.run()?;
        Ok(chart)
    }

    fn finish_table(&mut self, mut t: TableProds, rhs: Vec<Sym>) -> TableProds {
        let start = t.start;
        t.prod(start, rhs, None);
        t.leading_literal = self.compute_leading_literal(&t);
        self.compute_stops(&mut t);
        t
    }

    /// Leading literal if the start production always begins with a single literal.
    fn compute_leading_literal(&self, t: &TableProds) -> Option<StrId> {
        let mut nt = t.start;
        let mut entered = BTreeSet::from([nt]);
        loop {
            let prods = &t.by_lhs[nt as usize];
            if prods.len() != 1 {
                return None;
            }
            match t.prods[prods[0] as usize].rhs.first()? {
                Sym::T(Term::Lit(sid)) => return Some(*sid),
                Sym::Nt(next) if entered.insert(*next) => nt = *next,
                _ => return None,
            }
        }
    }

    fn is_free(&self, mode: Granularity, term: Term) -> bool {
        match (mode, term) {
            (_, Term::Text) => true,
            (Granularity::Chars, Term::Hole(h)) => self.holes[h.index()].lexeme == Lexeme::Free,
            _ => false,
        }
    }

    fn is_free_word(&self, mode: Granularity, term: Term) -> bool {
        mode == Granularity::Words
            && matches!(term, Term::Hole(h) if match &self.holes[h.index()].lexeme {
                Lexeme::Free => true,
                Lexeme::Seq(sub) => self.subs[sub.index()].leading_literal.is_none(),
                _ => false,
            })
    }

    fn first_of_term(&mut self, term: Term) -> First {
        let mut first = First::default();
        match term {
            Term::Lit(sid) => {
                first.lits.insert(sid);
            }
            Term::Flag(flag) => {
                let spelling = self.flags[flag.index()].spelling.clone();
                first.lits.insert(self.intern(&spelling));
            }
            Term::Hole(h) => match self.holes[h.index()].lexeme.clone() {
                Lexeme::Int => first.digit = true,
                Lexeme::OneOf(words) => {
                    for w in words {
                        first.lits.insert(self.intern(&w));
                    }
                }
                Lexeme::Free | Lexeme::Seq(_) => first.any = true,
            },
            Term::Quoted => first.quote = true,
            Term::Space => first.space = true,
            Term::BackRef(sid) => {
                first.backrefs.insert(sid);
            }
            Term::Text => first.any = true,
        }
        first
    }

    fn first_of(&mut self, syms: &[Sym], firsts: &[First], nullable: &[bool]) -> (First, bool) {
        let mut out = First::default();
        for sym in syms {
            match *sym {
                Sym::T(term) => {
                    let tf = self.first_of_term(term);
                    out.absorb(&tf);
                    return (out, false);
                }
                Sym::Nt(nt) => {
                    out.absorb(&firsts[nt as usize]);
                    if !nullable[nt as usize] {
                        return (out, false);
                    }
                }
            }
        }
        (out, true)
    }

    fn after_pos(
        &mut self,
        prod: &Prod,
        pos: usize,
        firsts: &[First],
        nullable: &[bool],
        follows: &[First],
    ) -> First {
        let (mut after, null) = self.first_of(&prod.rhs[pos + 1..], firsts, nullable);
        if null {
            after.absorb(&follows[prod.lhs as usize]);
        }
        after
    }

    fn compute_stops(&mut self, t: &mut TableProds) {
        let count = t.by_lhs.len();
        let (mut firsts, mut nullable) = (vec![First::default(); count], vec![false; count]);
        let mut changed = true;
        while changed {
            changed = false;
            for prod in &t.prods {
                let lhs = prod.lhs as usize;
                let (first, null) = self.first_of(&prod.rhs, &firsts, &nullable);
                changed |= firsts[lhs].absorb(&first);
                if null && !nullable[lhs] {
                    nullable[lhs] = true;
                    changed = true;
                }
            }
        }
        let mut follows = vec![First::default(); count];
        changed = true;
        while changed {
            changed = false;
            for prod in &t.prods {
                for (i, &sym) in prod.rhs.iter().enumerate() {
                    if let Sym::Nt(nt) = sym {
                        let after = self.after_pos(prod, i, &firsts, &nullable, &follows);
                        changed |= follows[nt as usize].absorb(&after);
                    }
                }
            }
        }
        for (p, prod) in t.prods.iter().enumerate() {
            for (i, &sym) in prod.rhs.iter().enumerate() {
                if let Sym::T(term) = sym
                    && self.is_free(t.mode, term)
                {
                    let after = self.after_pos(prod, i, &firsts, &nullable, &follows);
                    t.stops.insert((p as u32, i as u16), after);
                }
            }
        }
    }
}

// --- Lowering nu-protocol AST directly to Earley productions ---

struct Lower<'a, 'c> {
    c: &'a mut Compiled,
    catalog: &'c dyn Catalog,
    t: &'a mut TableProds,
    scope: &'a [String],
    inline: bool,
}

impl<'c> Lower<'_, 'c> {
    fn with_scope<'s>(&'s mut self, scope: &'s [String], inline: bool) -> Lower<'s, 'c> {
        Lower {
            c: self.c,
            catalog: self.catalog,
            t: self.t,
            scope,
            inline,
        }
    }

    fn compile_sub(
        &mut self,
        effective_inline: bool,
        lower: impl FnOnce(&mut Lower<'_, '_>) -> Vec<Sym>,
    ) -> SubId {
        let mut sub = TableProds::new(Granularity::Chars, effective_inline);
        sub.start = sub.nt();
        let rhs = lower(&mut Lower {
            c: self.c,
            catalog: self.catalog,
            t: &mut sub,
            scope: self.scope,
            inline: self.inline,
        });
        let sub = self.c.finish_table(sub, rhs);
        let id = SubId(self.c.subs.len() as u32);
        self.c.subs.push(sub);
        id
    }

    fn spelling(&mut self, flag: &FlagSpec) -> Vec<Sym> {
        let mut out = Vec::new();
        for part in &flag.spelling {
            match part {
                SpellingPart::Text(text) if !text.item.is_empty() => {
                    out.push(Sym::T(Term::Lit(self.c.intern(&text.item))));
                }
                SpellingPart::Hole(hole) => {
                    let name = hole.name.as_ref().map(|n| n.item.as_str());
                    let syms = self.shape(name, &hole.shape);
                    out.extend(syms);
                }
                _ => {}
            }
        }
        out
    }

    fn rest_hole(&mut self, hole: &ProtoHole, out: &mut Vec<Sym>) {
        let name = hole.name.as_ref().map(|n| n.item.as_str());
        let item_syms = match hole.shape.strip_completion() {
            SyntaxShape::TypeRef(id)
                if is_sequence_shape(self.catalog, &hole.shape)
                    && is_word_level_shape(self.catalog, &hole.shape) =>
            {
                vec![Sym::Nt(self.type_alias(*id))]
            }
            SyntaxShape::Sequence(seq) if is_word_level_shape(self.catalog, &hole.shape) => {
                self.sequence(seq)
            }
            _ => {
                let mut syms = Vec::new();
                self.word_hole(name, &hole.shape, &mut syms);
                syms
            }
        };
        let nt = self.t.make_star(item_syms);
        out.push(Sym::Nt(nt));
    }

    fn word_hole(&mut self, name: Option<&str>, shape: &SyntaxShape, out: &mut Vec<Sym>) {
        if !is_sequence_shape(self.catalog, shape) {
            let syms = self.shape(name, shape);
            out.extend(syms);
            return;
        }
        let effective_inline = match shape.strip_completion() {
            SyntaxShape::TypeRef(id) => {
                self.inline
                    && self
                        .catalog
                        .resolve_type(*id)
                        .is_some_and(|(_, s)| is_union_source_alias(&s))
            }
            _ => self.inline,
        };
        let sub = self.compile_sub(effective_inline, |l| l.shape(name, shape));
        let hid = self.push_hole(name, Lexeme::Seq(sub), shape, false);
        out.push(Sym::T(Term::Hole(hid)));
    }

    fn type_alias(&mut self, id: TypeAliasId) -> u32 {
        if let Some(&nt) = self.t.type_nts.get(&id) {
            return nt;
        }
        let nt = self.t.nt();
        self.t.type_nts.insert(id, nt);
        let Some((_, shape)) = self.catalog.resolve_type(id) else {
            return nt;
        };
        let (type_scope, type_inline) = if is_union_source_alias(&shape) {
            (self.scope.to_vec(), self.inline)
        } else {
            (shape_join_keys(&shape), false)
        };
        let sections = self.catalog.type_sections(id);
        let mut sub = self.with_scope(&type_scope, type_inline);
        match &shape {
            SyntaxShape::Sequence(seq) if !sections.is_empty() => {
                sub.sequence_with_sections(nt, seq, &sections);
            }
            SyntaxShape::Sequence(seq) => {
                for branch in &seq.branches {
                    let rhs = sub.elements(&branch.elements);
                    sub.t.prod(nt, rhs, None);
                }
            }
            other => {
                let rhs = sub.shape(None, other);
                sub.t.prod(nt, rhs, None);
            }
        }
        nt
    }

    fn sequence_with_sections(
        &mut self,
        lhs: u32,
        seq: &Sequence,
        sections: &[std::sync::Arc<nu_protocol::ExternDecl>],
    ) {
        for branch in &seq.branches {
            let base_rhs = self.elements(&branch.elements);
            self.t.prod(lhs, base_rhs, None);

            // Find the repeated group of flags in this branch to fold sections into.
            let Some((at, repeated_body)) =
                branch.elements.iter().enumerate().find_map(|(i, el)| {
                    if let ElementKind::Group(g) = &el.kind
                        && matches!(g.repeat, Repeat::ZeroOrMore | Repeat::OneOrMore)
                    {
                        Some((i, &g.body))
                    } else {
                        None
                    }
                })
            else {
                continue;
            };

            let before_rhs = self.elements(&branch.elements[..at]);
            let after_rhs = self.elements(&branch.elements[at + 1..]);
            let base_item = self.sequence(repeated_body);
            let base_star = self.t.make_star(base_item);

            for section in sections {
                let Some((flag, value)) = section.route.iter().find_map(|part| match part {
                    RoutePart::Flag { flag, value } => Some((flag, value)),
                    _ => None,
                }) else {
                    continue;
                };
                let open_flag = self.c.add_flag(CompiledFlag {
                    spelling: flag.item.clone(),
                    value: None,
                    description: None,
                });
                let open_val = match value {
                    Some(val) => Sym::T(Term::Lit(self.c.intern(&val.item))),
                    None => self
                        .with_scope(self.scope, false)
                        .free_hole_sym(None, &SyntaxShape::String),
                };
                for reading in &section.readings {
                    let alt_nt = self.t.nt();
                    for rep_branch in &repeated_body.branches {
                        let rhs = self.elements(&rep_branch.elements);
                        self.t.prod(alt_nt, rhs, None);
                    }
                    let mut sec = self.with_scope(&reading.join_keys, false);
                    for el in &reading.elements {
                        let mut el_rhs = Vec::new();
                        sec.element(el, &mut el_rhs);
                        sec.t.prod(alt_nt, el_rhs, None);
                    }
                    let star_nt = sec.t.make_star(vec![Sym::Nt(alt_nt)]);

                    let mut variant = before_rhs.clone();
                    variant.extend([
                        Sym::Nt(base_star),
                        Sym::T(Term::Flag(open_flag)),
                        open_val,
                        Sym::Nt(star_nt),
                    ]);
                    variant.extend(after_rhs.iter().copied());
                    sec.t.prod(lhs, variant, None);
                }
            }
        }
    }

    fn sequence(&mut self, seq: &Sequence) -> Vec<Sym> {
        if seq.branches.len() == 1 {
            return self.elements(&seq.branches[0].elements);
        }
        let nt = self.t.nt();
        for branch in &seq.branches {
            let rhs = self.elements(&branch.elements);
            self.t.prod(nt, rhs, None);
        }
        vec![Sym::Nt(nt)]
    }

    /// Lower a branch's elements in order, rewriting unnamed `text "."` before a trailing element
    /// as `(text ".")+` so `[text "." ext]` reads multi-dot stems (`my.clip.webm`).
    fn elements(&mut self, elements: &[Element]) -> Vec<Sym> {
        let is_plain_text = |el: &Element| {
            matches!(
                &el.kind,
                ElementKind::Hole(h)
                    if h.name.is_none()
                        && !h.rest
                        && matches!(
                            h.shape.strip_completion(),
                            SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
                        )
            )
        };
        let is_dot = |el: &Element| matches!(&el.kind, ElementKind::Literal(s) if s == ".");

        let mut out = Vec::new();
        let mut i = 0;
        while i < elements.len() {
            if i + 2 < elements.len() && is_plain_text(&elements[i]) && is_dot(&elements[i + 1]) {
                let dot_id = self.c.intern(".");
                let stem_nt = self.t.nt();
                self.t.prod(
                    stem_nt,
                    vec![Sym::T(Term::Text), Sym::T(Term::Lit(dot_id))],
                    None,
                );
                let star_nt = self.t.make_star(vec![Sym::Nt(stem_nt)]);
                out.extend([Sym::Nt(stem_nt), Sym::Nt(star_nt)]);
                i += 2;
                continue;
            }
            self.element(&elements[i], &mut out);
            i += 1;
        }
        out
    }

    fn element(&mut self, el: &Element, out: &mut Vec<Sym>) {
        match &el.kind {
            ElementKind::Literal(text) if !text.is_empty() => {
                out.push(Sym::T(Term::Lit(self.c.intern(text))));
            }
            ElementKind::Literal(_) => {}
            ElementKind::Hole(hole) if hole.rest => self.rest_hole(hole, out),
            ElementKind::Hole(hole) => {
                let name = hole.name.as_ref().map(|n| n.item.as_str());
                if self.t.mode == Granularity::Words
                    && is_sequence_shape(self.catalog, &hole.shape)
                    && !is_word_level_shape(self.catalog, &hole.shape)
                {
                    self.word_hole(name, &hole.shape, out);
                } else {
                    let syms = self.shape(name, &hole.shape);
                    out.extend(syms);
                }
            }
            ElementKind::Flag(flag) => {
                let syms = self.seq_flag(flag, &el.description);
                out.extend(syms);
            }
            ElementKind::Group(group) => {
                let inner = self.sequence(&group.body);
                match group.repeat {
                    Repeat::Once => out.extend(inner),
                    Repeat::Optional => {
                        let nt = self.t.nt();
                        self.t.prod(nt, Vec::new(), None);
                        self.t.prod(nt, inner, None);
                        out.push(Sym::Nt(nt));
                    }
                    Repeat::ZeroOrMore => out.push(Sym::Nt(self.t.make_star(inner))),
                    Repeat::OneOrMore => {
                        out.extend(inner.iter().copied());
                        out.push(Sym::Nt(self.t.make_star(inner)));
                    }
                }
            }
            ElementKind::BackRef(name) => {
                out.push(Sym::T(Term::BackRef(self.c.intern(&name.item))));
            }
            ElementKind::Terminator => out.push(Sym::T(Term::Lit(self.c.intern("--")))),
        }
    }

    fn seq_flag(&mut self, flag: &FlagSpec, description: &str) -> Vec<Sym> {
        let description = (!description.is_empty()).then(|| description.to_owned());
        let key = flag.name();
        let mut after: Vec<Sym> = Vec::new();
        let mut value_hole: Option<HoleId> = None;

        match &flag.value {
            FlagValue::Switch | FlagValue::Glued { .. } => {}
            // `-exec: string@(command --until [";" "+"])`: command words up to terminator.
            FlagValue::Value(ty)
                if let Some(Completion::Delegation(Delegation::Command { until, .. })) =
                    ty.item.completion().map(|c| &c.item)
                    && !until.is_empty() =>
            {
                let hid = self.push_hole(Some(&key), Lexeme::Free, &ty.item, false);
                let more_nt = self.t.make_star(vec![Sym::T(Term::Hole(hid))]);
                let end_nt = self.t.nt();
                for raw in until {
                    let parts: Vec<Sym> = raw
                        .split_whitespace()
                        .map(|w| Sym::T(Term::Lit(self.c.intern(w))))
                        .collect();
                    if !parts.is_empty() {
                        self.t.prod(end_nt, parts, None);
                    }
                }
                after.extend([Sym::T(Term::Hole(hid)), Sym::Nt(more_nt), Sym::Nt(end_nt)]);
            }
            FlagValue::Value(ty) => {
                let mut syms = Vec::new();
                self.word_hole(Some(&key), &ty.item, &mut syms);
                if let [Sym::T(Term::Hole(hid))] = syms.as_slice() {
                    value_hole = Some(*hid);
                } else {
                    after.extend(syms);
                }
            }
            FlagValue::Variadic(ty) => {
                let mut item = Vec::new();
                self.word_hole(Some(&key), &ty.item, &mut item);
                after.push(Sym::Nt(self.t.make_star(item)));
            }
            FlagValue::Words(holes) => {
                for hole in holes {
                    let name = hole.name.as_ref().map(|n| n.item.as_str());
                    self.word_hole(name, &hole.shape, &mut after);
                }
            }
        }

        let mut out = Vec::new();
        if flag.is_glued() {
            if self.t.mode == Granularity::Words {
                let sub = self.compile_sub(self.inline, |l| l.spelling(flag));
                let hid = self.push_hole(None, Lexeme::Seq(sub), &SyntaxShape::String, false);
                out.push(Sym::T(Term::Hole(hid)));
            } else {
                out.extend(self.spelling(flag));
            }
            out.extend(value_hole.map(|vh| Sym::T(Term::Hole(vh))));
        } else {
            let spellings = flag.spellings();
            let mut flag_rhs = |spelling: String, desc: Option<String>| {
                let fid = self.c.add_flag(CompiledFlag {
                    spelling,
                    value: value_hole,
                    description: desc,
                });
                let mut rhs = vec![Sym::T(Term::Flag(fid))];
                rhs.extend(value_hole.map(|vh| Sym::T(Term::Hole(vh))));
                rhs
            };
            if spellings.len() == 1 {
                out.extend(flag_rhs(spellings[0].clone(), description));
            } else {
                let nt = self.t.nt();
                for spelling in spellings {
                    let rhs = flag_rhs(spelling, description.clone());
                    self.t.prod(nt, rhs, None);
                }
                out.push(Sym::Nt(nt));
            }
        }
        out.extend(after);
        out
    }

    fn wrap_capture(
        &mut self,
        name: Option<&str>,
        shape: &SyntaxShape,
        instance: bool,
        inner: Vec<Sym>,
    ) -> Vec<Sym> {
        if name.is_none() && !instance {
            return inner;
        }
        let h = self.make_hole(name, Lexeme::Free, shape, instance);
        if !h.binds() {
            return inner;
        }
        let hid = self.c.add_hole(h);
        let nt = self.t.nt();
        self.t.prod(nt, inner, Some(hid));
        vec![Sym::Nt(nt)]
    }

    fn shape(&mut self, name: Option<&str>, shape: &SyntaxShape) -> Vec<Sym> {
        if extern_argv_command(shape).is_some() {
            return vec![self.free_hole_sym(name, shape)];
        }
        match shape.strip_completion() {
            SyntaxShape::SequenceBuiltin(builtin) => match (name, builtin) {
                (None, SequenceBuiltin::Ws) if self.t.mode == Granularity::Words => Vec::new(),
                (None, SequenceBuiltin::Ws) => {
                    let nt = self.t.nt();
                    self.t.prod(nt, Vec::new(), None);
                    self.t.prod(nt, vec![Sym::T(Term::Space)], None);
                    vec![Sym::Nt(nt)]
                }
                (None, SequenceBuiltin::Text) => vec![Sym::T(Term::Text)],
                (_, SequenceBuiltin::Quoted) => {
                    self.wrap_capture(name, shape, false, vec![Sym::T(Term::Quoted)])
                }
                (Some(_), _) => vec![self.free_hole_sym(name, shape)],
            },
            SyntaxShape::TypeRef(id) if is_sequence_shape(self.catalog, shape) => {
                let target_nt = self.type_alias(*id);
                self.wrap_capture(name, shape, false, vec![Sym::Nt(target_nt)])
            }
            SyntaxShape::Sequence(seq) => {
                let inner = self.sequence(seq);
                self.wrap_capture(name, shape, false, inner)
            }
            // `a,b,c`: each item binds by the list's name, or its source's column; a sequence
            // item is marked `instance = true` so its holes join only within that item.
            SyntaxShape::List(inner) if !matches!(inner.as_ref(), SyntaxShape::Any) => {
                let item_syms = if is_sequence_shape(self.catalog, inner) {
                    let raw = self.shape(None, inner);
                    self.wrap_capture(name, inner, true, raw)
                } else {
                    self.shape(name, inner)
                };
                let comma = self.c.intern(",");
                let mut more = vec![Sym::T(Term::Lit(comma))];
                more.extend(item_syms.iter().copied());
                let star_nt = self.t.make_star(more);
                let mut out = item_syms;
                out.push(Sym::Nt(star_nt));
                out
            }
            // `k=v`: one of the fields, its value binding by its key.
            SyntaxShape::Record(fields) if !fields.is_empty() => {
                let nt = self.t.nt();
                for (key, field_shape) in fields {
                    let eq = self.c.intern(&format!("{key}="));
                    let mut rhs = vec![Sym::T(Term::Lit(eq))];
                    rhs.extend(self.shape(Some(key), field_shape));
                    self.t.prod(nt, rhs, None);
                }
                self.wrap_capture(name, shape, false, vec![Sym::Nt(nt)])
            }
            SyntaxShape::OneOf(variants) if variants.len() > 1 => {
                let nt = self.t.nt();
                for variant in variants {
                    let rhs = self.shape(name, variant);
                    self.t.prod(nt, rhs, None);
                }
                vec![Sym::Nt(nt)]
            }
            _ => {
                let (base_shape, completion) = shape_and_completion(self.catalog, shape);
                let lexeme = match (&completion, &base_shape) {
                    (Some(Completion::List(words)), _) => Lexeme::OneOf(list_words(words)),
                    // `string@$const_table` behaves as a closed set in sequences.
                    (Some(Completion::Table(source)), _)
                        if let TableRef::Const(val) = &source.table =>
                    {
                        const_table_lexeme(
                            val,
                            source.column.as_ref().map(|c| c.item.as_str()),
                            name,
                            &source.fixed,
                        )
                    }
                    (_, SyntaxShape::Int) => Lexeme::Int,
                    (_, SyntaxShape::Boolean) => Lexeme::OneOf(vec!["true".into(), "false".into()]),
                    _ => Lexeme::Free,
                };
                vec![Sym::T(Term::Hole(
                    self.push_hole(name, lexeme, shape, false),
                ))]
            }
        }
    }

    fn free_hole_sym(&mut self, name: Option<&str>, shape: &SyntaxShape) -> Sym {
        Sym::T(Term::Hole(self.push_hole(name, Lexeme::Free, shape, false)))
    }

    fn push_hole(
        &mut self,
        name: Option<&str>,
        lexeme: Lexeme,
        shape: &SyntaxShape,
        instance: bool,
    ) -> HoleId {
        let hole = self.make_hole(name, lexeme, shape, instance);
        self.c.add_hole(hole)
    }

    fn make_hole(
        &self,
        name: Option<&str>,
        lexeme: Lexeme,
        shape: &SyntaxShape,
        instance: bool,
    ) -> CompiledHole {
        let (_, completion) = shape_and_completion(self.catalog, shape);
        let is_ledger = matches!(completion, Some(Completion::Ledger(_)));
        let table_column = match &completion {
            Some(Completion::Table(source)) => source.column.as_ref().map(|c| c.item.clone()),
            _ => None,
        };
        CompiledHole {
            name: name.map(str::to_owned),
            lexeme,
            shape: shape.clone(),
            scope_keys: self.scope.to_vec(),
            inline: self.inline,
            instance,
            is_ledger,
            table_column,
        }
    }
}

/// Extract closed-set words for a `TableRef::Const` hole inside a sequence (Gap 5).
fn const_table_lexeme(
    val: &nu_protocol::Value,
    column: Option<&str>,
    hole_name: Option<&str>,
    fixed: &[nu_protocol::FixedColumn],
) -> Lexeme {
    let Some(table) = Table::from_value(val) else {
        return Lexeme::Free;
    };
    let Some(col) = table.resolve_column(column, hole_name) else {
        return Lexeme::Free;
    };
    let mut values = Vec::new();
    for row in table.rows() {
        let matches_fixed = fixed
            .iter()
            .all(|f| table.cell(row, &f.column.item) == Some(f.value.item.as_str()));
        if matches_fixed
            && let Some(cell) = table.cell(row, col)
            && !cell.is_empty()
            && !values.iter().any(|v| v == cell)
        {
            values.push(cell.to_owned());
        }
    }
    if values.is_empty() {
        Lexeme::Free
    } else {
        Lexeme::OneOf(values)
    }
}

// --- The chart ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Bind {
    hole: HoleId,
    atom: u32,
    start: u32,
    end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Item {
    prod: u32,
    dot: u16,
    origin: u32,
    inherited: u16,
    wild: Option<u32>,
    env: Vec<Bind>,
}

#[derive(Debug, Clone, Copy)]
enum Link {
    Predicted { parent: Option<u32> },
    Scanned { from: u32, prev: u32 },
    Completed { parent: u32, child: u32 },
    Wild { from: u32, prev: u32 },
}

#[derive(Default)]
struct Set {
    items: Vec<Item>,
    links: Vec<Link>,
    seen: HashSet<Item>,
    waiting: HashMap<u32, Vec<usize>>,
    done_here: Vec<usize>,
}

struct Chart<'g, 'i> {
    c: &'g Compiled,
    t: &'g TableProds,
    input: Input<'i>,
    cursor: Option<Cursor<'i>>,
    sets: Vec<Set>,
    items: usize,
    wilds: Vec<(usize, Expect, usize)>,
    wild_ids: HashMap<(usize, Expect, usize), u32>,
    deadline: Option<Instant>,
}

const CLOCK_EVERY: usize = 1024;

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn at_boundaries(s: &str, start: usize, end: usize, lit: &str) -> bool {
    let word_like =
        lit.chars().next().is_some_and(is_ident) && lit.chars().last().is_some_and(is_ident);
    !word_like
        || !(s[end..].chars().next().is_some_and(is_ident)
            || s[..start].chars().next_back().is_some_and(is_ident))
}

fn int_len(s: &str) -> usize {
    let sign = usize::from(s.starts_with('-'));
    let digits = s[sign..].bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 { 0 } else { sign + digits }
}

fn is_int(s: &str) -> bool {
    !s.is_empty() && int_len(s) == s.len()
}

fn rank(readings: &mut [Reading]) {
    readings.sort_by_key(|r| std::cmp::Reverse(r.bindings.len()));
}

/// The text of the quoted string `s` starts with, and how many bytes the quoted string takes.
fn unescape_string(s: &str) -> Option<(String, usize)> {
    let quote = s.chars().next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Some((out, i + c.len_utf8()));
        }
        if quote == '"' && c == '\\' {
            let (_, esc) = chars.next()?;
            out.push(match esc {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '\\' => '\\',
                '"' => '"',
                other => other,
            });
        } else {
            out.push(c);
        }
    }
    None
}

impl<'g, 'i> Chart<'g, 'i> {
    fn new(
        c: &'g Compiled,
        t: &'g TableProds,
        input: Input<'i>,
        cursor: Option<Cursor<'i>>,
        deadline: Option<Instant>,
    ) -> Self {
        let len = input.len();
        let mut sets = Vec::with_capacity(len + 1);
        sets.resize_with(len + 1, Set::default);
        Self {
            c,
            t,
            input,
            cursor,
            sets,
            items: 0,
            wilds: Vec::new(),
            wild_ids: HashMap::new(),
            deadline,
        }
    }

    fn len(&self) -> usize {
        self.sets.len() - 1
    }

    fn add(&mut self, at: usize, item: Item, link: Link) -> Result<(), Overflow> {
        let set = &mut self.sets[at];
        if set.seen.insert(item.clone()) {
            set.items.push(item);
            set.links.push(link);
            self.items += 1;
            if self.items > MAX_ITEMS {
                return Err(Overflow);
            }
            if self.items.is_multiple_of(CLOCK_EVERY)
                && self.deadline.is_some_and(|at| Instant::now() >= at)
            {
                return Err(Overflow);
            }
        }
        Ok(())
    }

    fn run(&mut self) -> Result<(), Overflow> {
        for &p in &self.t.by_lhs[self.t.start as usize] {
            self.add(
                0,
                Item {
                    prod: p,
                    dot: 0,
                    origin: 0,
                    inherited: 0,
                    wild: None,
                    env: Vec::new(),
                },
                Link::Predicted { parent: None },
            )?;
        }
        for i in 0..=self.len() {
            // Process non-free items to quiescence before free text (so structure_at sees all
            // structure starting at `i`), then drain free items and repeat if any zero-width
            // injection at `end == i` added further completions/predictions in set `i` (Gap K).
            let mut k = 0;
            loop {
                let mut free = Vec::new();
                while k < self.sets[i].items.len() {
                    let item = self.sets[i].items[k].clone();
                    let prod = &self.t.prods[item.prod as usize];
                    match prod.rhs.get(item.dot as usize).copied() {
                        None => self.complete(i, k, &item)?,
                        Some(Sym::Nt(nt)) => self.predict(i, k, &item, nt)?,
                        Some(Sym::T(term))
                            if self.c.is_free(self.t.mode, term)
                                || self.c.is_free_word(self.t.mode, term) =>
                        {
                            free.push((k, item.clone(), term));
                        }
                        Some(Sym::T(term)) => {
                            self.scan(i, k, &item, term)?;
                            self.inject(i, k, &item, term)?;
                        }
                    }
                    k += 1;
                }
                if free.is_empty() {
                    break;
                }
                for (fk, item, term) in free {
                    self.scan(i, fk, &item, term)?;
                    self.inject(i, fk, &item, term)?;
                }
            }
        }
        Ok(())
    }

    fn advanced(item: &Item, wild: Option<u32>, env: Vec<Bind>) -> Item {
        Item {
            prod: item.prod,
            dot: item.dot + 1,
            origin: item.origin,
            inherited: item.inherited,
            wild,
            env,
        }
    }

    fn combine(&self, parent: &Item, child: &Item, at: usize) -> Option<Item> {
        let inherited = usize::from(child.inherited);
        if child.env.get(..inherited) != Some(&parent.env[..]) {
            return None;
        }
        let wild = match (parent.wild, child.wild) {
            (Some(a), Some(b)) if a != b => return None,
            (a, b) => a.or(b),
        };
        let mut env = child.env.clone();
        if let Some(hole) = self.t.prods[child.prod as usize].capture
            && child.wild.is_none()
            && (child.origin as usize) < at
        {
            env.push(Bind {
                hole,
                atom: 0,
                start: child.origin,
                end: at as u32,
            });
        }
        Some(Self::advanced(parent, wild, env))
    }

    fn try_complete(
        &mut self,
        at: usize,
        parent_idx: usize,
        parent: &Item,
        child_idx: usize,
        child: &Item,
    ) -> Result<(), Overflow> {
        if let Some(next) = self.combine(parent, child, at) {
            let link = Link::Completed {
                parent: parent_idx as u32,
                child: child_idx as u32,
            };
            self.add(at, next, link)?;
        }
        Ok(())
    }

    fn complete(&mut self, at: usize, k: usize, item: &Item) -> Result<(), Overflow> {
        let lhs = self.t.prods[item.prod as usize].lhs;
        let origin = item.origin as usize;
        if origin == at {
            self.sets[at].done_here.push(k);
        }
        let parents = self.sets[origin]
            .waiting
            .get(&lhs)
            .cloned()
            .unwrap_or_default();
        for p in parents {
            let parent = self.sets[origin].items[p].clone();
            self.try_complete(at, p, &parent, k, item)?;
        }
        Ok(())
    }

    fn predict(&mut self, at: usize, k: usize, item: &Item, nt: u32) -> Result<(), Overflow> {
        self.sets[at].waiting.entry(nt).or_default().push(k);
        for &p in &self.t.by_lhs[nt as usize] {
            self.add(
                at,
                Item {
                    prod: p,
                    dot: 0,
                    origin: at as u32,
                    inherited: item.env.len() as u16,
                    wild: item.wild,
                    env: item.env.clone(),
                },
                Link::Predicted {
                    parent: Some(k as u32),
                },
            )?;
        }
        let done: Vec<usize> = (self.sets[at].done_here.iter().copied())
            .filter(|&d| self.t.prods[self.sets[at].items[d].prod as usize].lhs == nt)
            .collect();
        for d in done {
            let child = self.sets[at].items[d].clone();
            self.try_complete(at, k, item, d, &child)?;
        }
        Ok(())
    }

    fn bound<'e>(&self, env: &'e [Bind], name: &str) -> Option<&'e Bind> {
        (env.iter().rev()).find(|b| self.c.hole(b.hole).name.as_deref() == Some(name))
    }

    fn text_of(&self, bind: &Bind) -> Option<&'i str> {
        let range = bind.start as usize..bind.end as usize;
        match self.input {
            Input::Chars(s) => s.get(range),
            Input::Words(words) => words.get(bind.atom as usize).copied().flatten()?.get(range),
        }
    }

    fn stop_lits<'s>(&'s self, stop: &'s First, env: &[Bind]) -> Option<Vec<&'s str>> {
        let mut lits: Vec<&str> = stop.lits.iter().map(|&sid| self.c.str(sid)).collect();
        for &name_id in &stop.backrefs {
            let name = self.c.str(name_id);
            lits.push(self.bound(env, name).and_then(|b| self.text_of(b))?);
        }
        Some(lits)
    }

    fn may_end(&self, at: usize, stop: &First, env: &[Bind]) -> bool {
        let Some(lits) = self.stop_lits(stop, env) else {
            return true;
        };
        if at == self.len() || stop.any {
            return true;
        }
        match self.input {
            Input::Chars(s) => {
                let rest = &s[at..];
                let typed = (self.cursor)
                    .filter(|c| at <= c.at)
                    .and_then(|c| s.get(at..c.at));
                lits.iter()
                    .any(|lit| rest.starts_with(lit) || typed.is_some_and(|t| lit.starts_with(t)))
                    || (stop.digit && rest.starts_with(|c: char| c.is_ascii_digit() || c == '-'))
                    || (stop.quote && rest.starts_with(['"', '\'']))
                    || (stop.space && rest.starts_with(char::is_whitespace))
            }
            Input::Words(words) => match words[at] {
                None => true,
                Some(word) => lits.contains(&word) || (stop.digit && is_int(word)) || stop.quote,
            },
        }
    }

    fn structure_at(&self, at: usize) -> bool {
        self.structure(at).any(|lit| match self.input {
            Input::Chars(s) => {
                s[at..].starts_with(lit) && at_boundaries(s, at, at + lit.len(), lit)
            }
            Input::Words(words) => words.get(at).copied().flatten() == Some(lit),
        })
    }

    fn toward_structure(&self, at: usize, typed: &str) -> bool {
        let words = matches!(self.input, Input::Words(_));
        let glued = self.sets[at].items.iter().any(|item| {
            match self.t.prods[item.prod as usize].rhs.get(item.dot as usize) {
                Some(Sym::T(Term::Hole(hole))) => match self.c.hole(*hole).lexeme {
                    Lexeme::Seq(sub) => (self.c.sub_leading_literal(sub))
                        .is_some_and(|lit| typed.starts_with(lit) || lit.starts_with(typed)),
                    _ => false,
                },
                _ => false,
            }
        });
        words
            && !typed.is_empty()
            && (glued || self.structure(at).any(|lit| lit.starts_with(typed)))
    }

    fn structure(&self, at: usize) -> impl Iterator<Item = &'g str> + '_ {
        self.sets[at].items.iter().filter_map(move |item| {
            match self.t.prods[item.prod as usize].rhs.get(item.dot as usize) {
                Some(Sym::T(Term::Lit(sid))) => Some(self.c.str(*sid)),
                Some(Sym::T(Term::Flag(flag))) => Some(self.c.flag(*flag).spelling.as_str()),
                _ => None,
            }
        })
    }

    fn matches(&self, at: usize, item: &Item, term: Term) -> Vec<(usize, Vec<Bind>)> {
        let stop = || &self.t.stops[&(item.prod, item.dot)];
        let bind = |hole: HoleId, atom: usize, start: usize, end: usize| -> Vec<Bind> {
            (self.c.hole(hole).binds().then_some(()).iter())
                .map(|_| Bind {
                    hole,
                    atom: atom as u32,
                    start: start as u32,
                    end: end as u32,
                })
                .collect()
        };
        match self.input {
            Input::Chars(s) => {
                let rest = &s[at..];
                let literal = |lit: &str| -> Vec<(usize, Vec<Bind>)> {
                    let end = at + lit.len();
                    (rest.starts_with(lit) && at_boundaries(s, at, end, lit))
                        .then(|| (end, Vec::new()))
                        .into_iter()
                        .collect()
                };
                let free = || -> Vec<usize> {
                    if self.structure_at(at) {
                        return Vec::new();
                    }
                    let lits = self.stop_lits(stop(), &item.env).unwrap_or_default();
                    let mut ends = Vec::new();
                    let boundaries = rest.char_indices().skip(1).map(|(i, _)| at + i);
                    for end in boundaries.chain((!rest.is_empty()).then_some(s.len())) {
                        if self.may_end(end, stop(), &item.env) {
                            ends.push(end);
                        }
                        if lits.iter().any(|lit| s[end..].starts_with(lit)) {
                            break;
                        }
                    }
                    ends
                };
                match term {
                    Term::Lit(sid) => literal(self.c.str(sid)),
                    Term::Flag(flag) => literal(&self.c.flag(flag).spelling),
                    Term::BackRef(sid) => {
                        let name = self.c.str(sid);
                        match self.bound(&item.env, name).and_then(|b| self.text_of(b)) {
                            Some(text) if !text.is_empty() && rest.starts_with(text) => {
                                vec![(at + text.len(), Vec::new())]
                            }
                            _ => Vec::new(),
                        }
                    }
                    Term::Space => {
                        let len = rest.len() - rest.trim_start().len();
                        (len > 0)
                            .then(|| (at + len, Vec::new()))
                            .into_iter()
                            .collect()
                    }
                    Term::Quoted => (unescape_string(rest).into_iter())
                        .map(|(_, len)| (at + len, Vec::new()))
                        .collect(),
                    Term::Text => free().into_iter().map(|end| (end, Vec::new())).collect(),
                    Term::Hole(hole) => match &self.c.hole(hole).lexeme {
                        Lexeme::Free => (free().into_iter())
                            .map(|end| (end, bind(hole, 0, at, end)))
                            .collect(),
                        Lexeme::Int => match int_len(rest) {
                            0 => Vec::new(),
                            len => vec![(at + len, bind(hole, 0, at, at + len))],
                        },
                        Lexeme::OneOf(words) => (words.iter())
                            .filter(|w| !w.is_empty() && rest.starts_with(w.as_str()))
                            .map(|w| (at + w.len(), bind(hole, 0, at, at + w.len())))
                            .collect(),
                        Lexeme::Seq(_) => Vec::new(),
                    },
                }
            }
            Input::Words(words) => {
                let word = words[at];
                let whole = |hole| bind(hole, at, 0, word.map_or(0, str::len));
                let one = |ok: bool| -> Vec<(usize, Vec<Bind>)> {
                    ok.then(|| (at + 1, Vec::new())).into_iter().collect()
                };
                match term {
                    Term::Lit(sid) => one(word.is_some_and(|w| w == self.c.str(sid))),
                    Term::Flag(flag) => one(word.is_some_and(|w| w == self.c.flag(flag).spelling)),
                    Term::BackRef(sid) => {
                        let name = self.c.str(sid);
                        let text = self.bound(&item.env, name).and_then(|b| self.text_of(b));
                        one(text.is_some_and(|t| word.is_some_and(|w| w == t)))
                    }
                    Term::Space => Vec::new(),
                    Term::Quoted => one(true),
                    Term::Text => {
                        if self.structure_at(at) {
                            return Vec::new();
                        }
                        let lits = self.stop_lits(stop(), &item.env).unwrap_or_default();
                        let mut ends = Vec::new();
                        for end in at + 1..=words.len() {
                            if self.may_end(end, stop(), &item.env) {
                                ends.push((end, Vec::new()));
                            }
                            let next = words.get(end).copied().flatten();
                            if next.is_some_and(|w| lits.contains(&w)) {
                                break;
                            }
                        }
                        ends
                    }
                    Term::Hole(hole) => match (&self.c.hole(hole).lexeme, word) {
                        (Lexeme::Free, Some(_)) if self.structure_at(at) => Vec::new(),
                        (Lexeme::Seq(_), Some(_))
                            if self.c.is_free_word(self.t.mode, term) && self.structure_at(at) =>
                        {
                            Vec::new()
                        }
                        (_, None) | (Lexeme::Free, _) => vec![(at + 1, whole(hole))],
                        (Lexeme::Int, Some(w)) if is_int(w) => vec![(at + 1, whole(hole))],
                        (Lexeme::OneOf(ws), Some(w)) if ws.iter().any(|x| x == w) => {
                            vec![(at + 1, whole(hole))]
                        }
                        (Lexeme::Seq(sub), Some(w)) => {
                            let Ok(inner) = self.c.parse_table(
                                &self.c.subs[sub.index()],
                                Input::Chars(w),
                                None,
                            ) else {
                                return Vec::new();
                            };
                            (inner.readings.into_iter())
                                .map(|reading| {
                                    let mut binds: Vec<Bind> = (reading.bindings.into_iter())
                                        .map(|b| Bind {
                                            hole: b.hole,
                                            atom: at as u32,
                                            start: b.range.start as u32,
                                            end: b.range.end as u32,
                                        })
                                        .collect();
                                    binds.extend(whole(hole));
                                    (at + 1, binds)
                                })
                                .collect()
                        }
                        _ => Vec::new(),
                    },
                }
            }
        }
    }

    fn scan(&mut self, at: usize, k: usize, item: &Item, term: Term) -> Result<(), Overflow> {
        if at == self.len() {
            return Ok(());
        }
        for (end, binds) in self.matches(at, item, term) {
            let mut env = item.env.clone();
            env.extend(binds);
            let link = Link::Scanned {
                from: at as u32,
                prev: k as u32,
            };
            self.add(end, Self::advanced(item, item.wild, env), link)?;
        }
        Ok(())
    }

    fn typed(&self, at: usize) -> Option<&'i str> {
        let cursor = self.cursor?;
        match self.input {
            Input::Chars(s) => s.get(at..cursor.at.max(at)).filter(|_| at <= cursor.at),
            Input::Words(words) => (at == cursor.at).then(|| {
                let word = words[at].unwrap_or("");
                &word[..word.floor_char_boundary(cursor.offset.min(word.len()))]
            }),
        }
    }

    fn wild_ends(&self, item: &Item, term: Term) -> Vec<usize> {
        let Some(cursor) = self.cursor else {
            return Vec::new();
        };
        match self.input {
            Input::Chars(s) => {
                let at = s.floor_char_boundary(cursor.at.min(s.len()));
                let after = &s[at..];
                let run = after.find(|c: char| !is_ident(c)).unwrap_or(after.len());
                let mut ends = vec![at, at + run];
                if self.c.is_free(self.t.mode, term)
                    && let Some(lits) =
                        self.stop_lits(&self.t.stops[&(item.prod, item.dot)], &item.env)
                {
                    let next = (after.char_indices().map(|(i, _)| i))
                        .find(|&i| lits.iter().any(|lit| after[i..].starts_with(lit)));
                    ends.push(at + next.unwrap_or(after.len()));
                }
                ends.sort_unstable();
                ends.dedup();
                ends
            }
            Input::Words(_) => vec![cursor.at + 1],
        }
    }

    fn expect(&self, item: &Item, term: Term, typed: &str) -> Option<Expect> {
        let fits = self.cursor?.fits;
        match term {
            Term::Lit(sid) => {
                let lit = self.c.str(sid);
                fits(typed, lit).then(|| Expect::Literal(lit.to_owned()))
            }
            Term::Flag(flag) => {
                fits(typed, &self.c.flag(flag).spelling).then_some(Expect::Flag(flag))
            }
            Term::BackRef(sid) => {
                let name = self.c.str(sid);
                let text = self.text_of(self.bound(&item.env, name)?)?;
                fits(typed, text).then(|| Expect::Literal(text.to_owned()))
            }
            Term::Hole(hole) => {
                let admits = match &self.c.hole(hole).lexeme {
                    Lexeme::Int => typed.is_empty() || typed == "-" || is_int(typed),
                    Lexeme::OneOf(words) => words.iter().any(|w| fits(typed, w)),
                    Lexeme::Free if self.t.mode == Granularity::Chars => {
                        let stop = &self.t.stops[&(item.prod, item.dot)];
                        let lits = self.stop_lits(stop, &item.env).unwrap_or_default();
                        !(typed.char_indices().skip(1))
                            .any(|(i, _)| lits.iter().any(|lit| typed[i..].starts_with(lit)))
                    }
                    Lexeme::Free | Lexeme::Seq(_) => true,
                };
                admits.then_some(Expect::Hole(hole))
            }
            Term::Space | Term::Text | Term::Quoted => None,
        }
    }

    fn inject(&mut self, at: usize, k: usize, item: &Item, term: Term) -> Result<(), Overflow> {
        if item.wild.is_some() {
            return Ok(());
        }
        let Some(typed) = self.typed(at) else {
            return Ok(());
        };
        if self.c.is_free_word(self.t.mode, term) && self.toward_structure(at, typed) {
            return Ok(());
        }
        let Some(expect) = self.expect(item, term, typed) else {
            return Ok(());
        };
        for end in self.wild_ends(item, term) {
            let key = (at, expect.clone(), end);
            let id = *self.wild_ids.entry(key.clone()).or_insert_with(|| {
                let id = self.wilds.len() as u32;
                self.wilds.push(key);
                id
            });
            let link = Link::Wild {
                from: at as u32,
                prev: k as u32,
            };
            self.add(end, Self::advanced(item, Some(id), item.env.clone()), link)?;
        }
        Ok(())
    }

    fn is_whole(&self, item: &Item) -> bool {
        let prod = &self.t.prods[item.prod as usize];
        prod.lhs == self.t.start
            && item.origin == 0
            && item.wild.is_none()
            && usize::from(item.dot) == prod.rhs.len()
    }

    fn reading(&self, env: &[Bind]) -> Reading {
        Reading {
            bindings: (env.iter())
                .map(|b| Binding {
                    hole: b.hole,
                    atom: b.atom as usize,
                    range: b.start as usize..b.end as usize,
                })
                .collect(),
        }
    }

    fn derivation(&self) -> Derivation {
        let len = self.len();
        let whole = (self.sets[len].items.iter().enumerate())
            .filter(|(_, item)| self.is_whole(item))
            .max_by_key(|(k, item)| (item.env.len(), std::cmp::Reverse(*k)));
        let (end, k, complete) = match whole {
            Some((k, _)) => (len, k, true),
            None => {
                let Some((end, k)) = (0..=len).rev().find_map(|at| {
                    let set = &self.sets[at];
                    (set.items.iter().enumerate())
                        .filter(|(_, item)| item.dot > 0 && item.wild.is_none())
                        .max_by_key(|(k, item)| (item.env.len(), std::cmp::Reverse(*k)))
                        .map(|(k, _)| (at, k))
                }) else {
                    return Derivation::default();
                };
                (end, k, false)
            }
        };

        let mut pieces: Vec<(Piece, u32, Option<&'g str>)> = Vec::new();
        let mut chains = vec![(end, k, true)];
        let mut instance = 0u32;
        while let Some((mut set, mut k, spine)) = chains.pop() {
            instance += 1;
            loop {
                let item = &self.sets[set].items[k];
                match self.sets[set].links[k] {
                    Link::Scanned { from, prev } => {
                        let (from, prev) = (from as usize, prev as usize);
                        let rhs = &self.t.prods[item.prod as usize].rhs;
                        if let Some(Sym::T(term)) = rhs.get(usize::from(item.dot) - 1) {
                            let (read, literal) = match *term {
                                Term::Lit(sid) => (Read::Literal, Some(self.c.str(sid))),
                                Term::Flag(flag) => (Read::Flag(flag), None),
                                Term::Hole(hole) => (Read::Hole(hole), None),
                                Term::BackRef(_) => (Read::BackRef, None),
                                Term::Space => (Read::Space, None),
                                Term::Text => (Read::Text, None),
                                Term::Quoted => (Read::Quoted, None),
                            };
                            let piece = Piece {
                                range: from..set,
                                read,
                            };
                            pieces.push((piece, instance, literal));
                        }
                        (set, k) = (from, prev);
                    }
                    Link::Completed { parent, child } => {
                        chains.push((set, child as usize, false));
                        let origin = self.sets[set].items[child as usize].origin as usize;
                        (set, k) = (origin, parent as usize);
                    }
                    Link::Wild { from, prev } => (set, k) = (from as usize, prev as usize),
                    Link::Predicted {
                        parent: Some(parent),
                    } if spine && !complete => {
                        instance += 1;
                        k = parent as usize;
                    }
                    Link::Predicted { .. } => break,
                }
            }
        }
        pieces.sort_by_key(|(piece, _, _)| piece.range.start);

        let mut brackets = Vec::new();
        let mut open: HashMap<u32, Vec<(usize, u8)>> = HashMap::new();
        for (i, (_, instance, literal)) in pieces.iter().enumerate() {
            let Some(literal) = literal else { continue };
            let bytes = literal.as_bytes();
            let stack = open.entry(*instance).or_default();
            if let Some(at) = closing_bracket(literal) {
                if let Some(&(opened, kind)) = stack.last()
                    && closer_of(kind) == bytes[at]
                {
                    stack.pop();
                    brackets.push((opened, i));
                }
            } else if let Some(at) = opening_bracket(literal) {
                stack.push((i, bytes[at]));
            }
        }
        brackets.sort_unstable();
        Derivation {
            pieces: pieces.into_iter().map(|(piece, _, _)| piece).collect(),
            brackets,
            complete,
        }
    }

    fn finish(self) -> Result<Parse, Overflow> {
        let last = &self.sets[self.len()];
        let mut parse = Parse {
            viable: last.items.iter().any(|item| item.wild.is_none()),
            ..Parse::default()
        };
        let mut readings = HashSet::new();
        let mut by_wild: HashMap<u32, Vec<&Item>> = HashMap::new();
        for item in &last.items {
            match item.wild {
                Some(id) => by_wild.entry(id).or_default().push(item),
                None if self.is_whole(item) => {
                    parse.complete = true;
                    if readings.len() < MAX_READINGS && readings.insert(&item.env) {
                        parse.readings.push(self.reading(&item.env));
                    }
                }
                None => {}
            }
        }
        rank(&mut parse.readings);
        let mut found: Vec<(usize, Expect, usize, Vec<Reading>)> = Vec::new();
        let mut ids: Vec<u32> = by_wild.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let (start, expect, end) = &self.wilds[id as usize];
            let mut seen = HashSet::new();
            let mut readings: Vec<Reading> = (by_wild[&id].iter())
                .filter(|item| seen.insert(&item.env))
                .take(MAX_READINGS)
                .map(|item| self.reading(&item.env))
                .collect();
            rank(&mut readings);
            match found
                .iter_mut()
                .find(|(s, e, _, _)| s == start && e == expect)
            {
                Some(entry) if *end < entry.2 => {
                    entry.2 = *end;
                    entry.3 = readings;
                }
                Some(_) => {}
                None => found.push((*start, expect.clone(), *end, readings)),
            }
        }
        for (start, expect, end, readings) in found {
            let (atom, replace) = match (self.input, self.cursor) {
                (Input::Words(words), Some(cursor)) => {
                    (cursor.at, 0..words[cursor.at].map_or(0, str::len))
                }
                _ => (0, start..end),
            };
            let nested = match (&expect, self.input, self.cursor) {
                (Expect::Hole(hole), Input::Words(words), Some(cursor)) => {
                    match self.c.hole(*hole).lexeme {
                        Lexeme::Seq(sub) => {
                            let word = words[cursor.at].unwrap_or("");
                            let inner = Cursor {
                                at: word.floor_char_boundary(cursor.offset.min(word.len())),
                                ..cursor
                            };
                            Some(Box::new(self.c.parse_table(
                                &self.c.subs[sub.index()],
                                Input::Chars(word),
                                Some(inner),
                            )?))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            parse.candidates.push(Candidate {
                expect,
                atom,
                replace,
                readings,
                nested,
            });
        }
        Ok(parse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{Branch, ExternDecl, Group, Span, Spanned};
    use nu_utils::NuCow;
    use std::sync::Arc;

    #[derive(Default)]
    struct TestCatalog {
        types: HashMap<TypeAliasId, (String, SyntaxShape)>,
    }

    impl TestCatalog {
        fn add_type(&mut self, id: usize, name: &str, shape: SyntaxShape) -> TypeAliasId {
            let tid = TypeAliasId::new(id);
            self.types.insert(tid, (name.to_owned(), shape));
            tid
        }
    }

    impl Catalog for TestCatalog {
        fn family(&self, _: &str) -> Vec<Arc<ExternDecl>> {
            Vec::new()
        }
        fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
            self.types.get(&id).cloned()
        }
    }

    fn sp<T>(item: T) -> Spanned<T> {
        Spanned {
            item,
            span: Span::unknown(),
        }
    }

    fn el(kind: ElementKind) -> Element {
        Element {
            kind,
            span: Span::unknown(),
            description: String::new(),
        }
    }

    fn lit(s: &str) -> Element {
        el(ElementKind::Literal(s.to_owned()))
    }

    fn hole(name: Option<&str>, shape: SyntaxShape) -> Element {
        el(ElementKind::Hole(ProtoHole {
            name: name.map(|n| sp(n.to_owned())),
            optional: false,
            rest: false,
            shape,
            shape_span: Span::unknown(),
        }))
    }

    fn seq(elements: Vec<Element>) -> SyntaxShape {
        SyntaxShape::Sequence(Box::new(Sequence {
            branches: vec![Branch {
                elements,
                span: Span::unknown(),
            }],
            pipes: vec![],
            span: Span::unknown(),
        }))
    }

    fn alt(branches: Vec<Vec<Element>>) -> SyntaxShape {
        SyntaxShape::Sequence(Box::new(Sequence {
            branches: branches
                .into_iter()
                .map(|elements| Branch {
                    elements,
                    span: Span::unknown(),
                })
                .collect(),
            pipes: vec![],
            span: Span::unknown(),
        }))
    }

    fn grp(repeat: Repeat, branches: Vec<Vec<Element>>) -> Element {
        el(ElementKind::Group(Box::new(Group {
            body: Sequence {
                branches: branches
                    .into_iter()
                    .map(|elements| Branch {
                        elements,
                        span: Span::unknown(),
                    })
                    .collect(),
                pipes: vec![],
                span: Span::unknown(),
            },
            repeat,
            repeat_span: None,
        })))
    }

    fn words_shape(ws: &[&str]) -> SyntaxShape {
        SyntaxShape::WithCompletion(
            Box::new(SyntaxShape::String),
            Box::new(nu_protocol::AttachedCompletion {
                item: Completion::List(NuCow::Owned(ws.iter().map(|w| (*w).to_owned()).collect())),
                span: Span::unknown(),
                tokens: vec![],
            }),
        )
    }

    fn prefix(typed: &str, candidate: &str) -> bool {
        candidate.starts_with(typed)
    }

    fn parse_chars(c: &Compiled, text: &str) -> Parse {
        match text.split_once('⌶') {
            Some((before, after)) => {
                let line = format!("{before}{after}");
                let cursor = Cursor {
                    at: before.len(),
                    offset: 0,
                    fits: &prefix,
                };
                c.parse(Input::Chars(&line), Some(cursor)).expect("parse")
            }
            None => c.parse(Input::Chars(text), None).expect("parse"),
        }
    }

    fn offered(c: &Compiled, parse: &Parse) -> Vec<String> {
        let mut out: Vec<String> = (parse.candidates.iter())
            .map(|cand| match &cand.expect {
                Expect::Literal(text) => {
                    format!("{text:?}@{}..{}", cand.replace.start, cand.replace.end)
                }
                Expect::Flag(flag) => c.flag(*flag).spelling.clone(),
                Expect::Hole(h) => format!(
                    "{}@{}..{}",
                    c.hole(*h).name.as_deref().unwrap_or("_"),
                    cand.replace.start,
                    cand.replace.end
                ),
            })
            .collect();
        out.sort();
        out
    }

    fn bound(c: &Compiled, reading: &Reading, text: &[&str]) -> Vec<String> {
        (reading.bindings.iter())
            .map(|b| {
                let name = c.hole(b.hole).name.as_deref().unwrap_or("_");
                format!("{name}={}", &text[b.atom][b.range.clone()])
            })
            .collect()
    }

    #[test]
    fn ssh_target_binds_and_offers_by_position() {
        let cat = TestCatalog::default();
        let shape = seq(vec![
            grp(
                Repeat::Optional,
                vec![vec![hole(Some("user"), SyntaxShape::String), lit("@")]],
            ),
            hole(Some("host"), SyntaxShape::String),
            grp(
                Repeat::Optional,
                vec![vec![lit(":"), hole(Some("port"), SyntaxShape::Int)]],
            ),
        ]);
        let c = Compiled::for_shape(&cat, &shape, None, &[], true, Granularity::Chars);
        let whole = parse_chars(&c, "alice@example:22");
        assert!(whole.complete);
        assert_eq!(whole.readings.len(), 2);
        assert_eq!(
            bound(&c, &whole.readings[0], &["alice@example:22"]),
            ["user=alice", "host=example", "port=22"]
        );
        assert_eq!(
            offered(&c, &parse_chars(&c, "alice@ex⌶")),
            ["\":\"@8..8", "host@0..8", "host@6..8"]
        );
        assert_eq!(
            offered(&c, &parse_chars(&c, "al⌶")),
            ["\":\"@2..2", "\"@\"@2..2", "host@0..2", "user@0..2"]
        );
    }

    #[test]
    fn recursive_tmux_formats_parse_and_pair_brackets() {
        let mut cat = TestCatalog::default();
        let format_id = TypeAliasId::new(1);
        let expr_id = TypeAliasId::new(2);
        let format_shape = seq(vec![grp(
            Repeat::ZeroOrMore,
            vec![
                vec![hole(
                    None,
                    SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text),
                )],
                vec![
                    lit("#{"),
                    hole(None, SyntaxShape::TypeRef(expr_id)),
                    lit("}"),
                ],
            ],
        )]);
        let expr_shape = alt(vec![
            vec![hole(Some("variable"), SyntaxShape::String)],
            vec![
                lit("#{"),
                hole(None, SyntaxShape::TypeRef(expr_id)),
                lit("}"),
            ],
            vec![
                lit("?"),
                hole(None, SyntaxShape::TypeRef(expr_id)),
                lit(","),
                hole(None, SyntaxShape::TypeRef(format_id)),
                lit(","),
                hole(None, SyntaxShape::TypeRef(format_id)),
            ],
            vec![
                grp(Repeat::Once, vec![vec![lit("==")], vec![lit("!=")]]),
                lit(":"),
                hole(None, SyntaxShape::TypeRef(expr_id)),
                lit(","),
                hole(None, SyntaxShape::TypeRef(expr_id)),
            ],
        ]);
        cat.add_type(1, "tmux-format", format_shape);
        cat.add_type(2, "tmux-expr", expr_shape);

        let c = Compiled::for_shape(
            &cat,
            &SyntaxShape::TypeRef(format_id),
            None,
            &[],
            false,
            Granularity::Chars,
        );
        let text = "#{?#{==:#{pane_current_command},vim},a,b} x";
        let whole = parse_chars(&c, text);
        assert!(whole.complete);
        assert_eq!(whole.readings.len(), 1);
        assert_eq!(
            bound(&c, &whole.readings[0], &[text]),
            ["variable=pane_current_command", "variable=vim"]
        );
        let at = parse_chars(&c, "#{?#{==:#{pane_cur⌶");
        assert!(offered(&c, &at).contains(&"variable@10..18".to_owned()));
        let deriv = c
            .derive(
                Input::Chars("#{?#{==:#{pane_current_command},vim},a,b}"),
                None,
            )
            .expect("derive");
        assert!(deriv.complete);
        assert_eq!(deriv.brackets.len(), 3);
    }

    #[test]
    fn back_references_repeat_what_a_hole_matched() {
        let cat = TestCatalog::default();
        let shape = seq(vec![
            lit("s"),
            hole(Some("delim"), words_shape(&["/", "|", ":", "#"])),
            hole(None, SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)),
            el(ElementKind::BackRef(sp("delim".into()))),
            grp(
                Repeat::Optional,
                vec![vec![hole(
                    None,
                    SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text),
                )]],
            ),
            el(ElementKind::BackRef(sp("delim".into()))),
            grp(
                Repeat::Optional,
                vec![vec![hole(
                    None,
                    SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text),
                )]],
            ),
        ]);
        let c = Compiled::for_shape(&cat, &shape, None, &[], true, Granularity::Chars);
        assert!(parse_chars(&c, "s|a/b|c|g").complete);
        assert!(!parse_chars(&c, "s|a/b/c").complete);
        assert_eq!(offered(&c, &parse_chars(&c, "s#a#b⌶")), ["\"#\"@5..5"]);
        assert_eq!(offered(&c, &parse_chars(&c, "s:x⌶")), ["\":\"@3..3"]);
    }

    /// Gap 5: a `string@$const_table` hole inside a sequence acts as a closed set.
    #[test]
    fn const_table_hole_in_sequence_is_closed_set() {
        let cat = TestCatalog::default();
        let val = nu_protocol::Value::list(
            vec![
                nu_protocol::Value::record(
                    nu_protocol::record! { "value" => nu_protocol::Value::test_string("http") },
                    Span::unknown(),
                ),
                nu_protocol::Value::record(
                    nu_protocol::record! { "value" => nu_protocol::Value::test_string("sftp") },
                    Span::unknown(),
                ),
            ],
            Span::unknown(),
        );
        let proto = SyntaxShape::WithCompletion(
            Box::new(SyntaxShape::String),
            Box::new(nu_protocol::AttachedCompletion {
                item: Completion::Table(Box::new(nu_protocol::TableSource {
                    table: TableRef::Const(Box::new(val)),
                    table_span: Span::unknown(),
                    var_id: None,
                    column: None,
                    fixed: vec![],
                })),
                span: Span::unknown(),
                tokens: vec![],
            }),
        );
        let shape = seq(vec![
            hole(Some("proto"), proto),
            lit("://"),
            hole(Some("host"), SyntaxShape::String),
        ]);
        let c = Compiled::for_shape(&cat, &shape, None, &[], true, Granularity::Chars);
        assert!(parse_chars(&c, "sftp://box").complete);
        assert!(!parse_chars(&c, "bogus://box").complete);
        assert_eq!(offered(&c, &parse_chars(&c, "sf⌶")), ["proto@0..2"]);
    }
}
