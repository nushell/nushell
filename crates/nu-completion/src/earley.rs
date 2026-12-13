//! Earley parsing of declared sequences directly from `nu-protocol` [`SyntaxShape`], [`Sequence`],
//! and [`FlagSpec`] data — no intermediate lowering grammar.
//!
//! Character-level ([`Granularity::Chars`]) and word-level ([`Granularity::Words`]) sequences share
//! one compiler (`tables: Vec<TableProds>`, root at `SubId(0)`) and one Earley predictor, scanner,
//! and completer over [`Input`]. The cursor token is read as a wildcard that the remainder of the
//! input must still follow, so bindings on both sides of the cursor narrow completions.

use crate::{
    call_view::{
        SplicedElement, SplicedKind, SplicedSeq, is_sequence_shape, is_union, is_word_level_shape,
        list_words, shape_and_completion, shape_is_inline, shape_join_keys_with, splice_sequence,
    },
    router::{Declarations, TypeDef, command_delegation},
    table::Table,
};
use nu_protocol::{
    Completion, FlagSpec, FlagValue, Hole as ProtoHole, OptionalValue, Repeat, SequenceBuiltin,
    SpellingPart, SyntaxShape, TableRef, TypeAliasId,
};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    ops::Range,
};

pub const MAX_INPUT: usize = 4096;
pub const MAX_ITEMS: usize = 200_000;
pub const MAX_READINGS: usize = 32;

/// How many chart items the parses that share it may still make: what bounds a reading that
/// is done again as each key is pressed.
///
/// It counts what is done and reads no clock, so the same words are read the same way however
/// busy the machine is, and a reading that gives up is one that can be shown to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Work(usize);

impl Work {
    pub const fn of(items: usize) -> Self {
        Self(items)
    }

    /// Whether nothing more may be done.
    pub fn is_spent(self) -> bool {
        self.0 == 0
    }

    fn spend(&mut self, items: usize) {
        self.0 = self.0.saturating_sub(items);
    }
}

/// What a sequence reads: characters of one word, or words of a line (`None` for an unknown word).
#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    Chars(&'a str),
    Words(&'a [Option<&'a str>]),
}

impl<'a> Input<'a> {
    fn len(self) -> usize {
        match self {
            Self::Chars(s) => s.len(),
            Self::Words(ws) => ws.len(),
        }
    }

    fn typed_at(self, at: usize, cur: Cursor<'_>) -> Option<&'a str> {
        match self {
            Self::Chars(s) => s.get(at..cur.at.max(at)).filter(|_| at <= cur.at),
            Self::Words(ws) => (at == cur.at).then(|| {
                let w = ws[at].unwrap_or("");
                &w[..w.floor_char_boundary(cur.offset.min(w.len()))]
            }),
        }
    }

    /// Where `lit` ends when it is written at `at`, in any case when it `folds`.
    fn match_lit(self, at: usize, lit: &str, boundary: bool, folds: bool) -> Option<usize> {
        match self {
            Self::Chars(s) => (begins(&s[at..], lit, folds)
                && (!boundary || at_boundaries(s, at + lit.len(), lit)))
            .then_some(at + lit.len()),
            Self::Words(ws) => ws
                .get(at)
                .copied()
                .flatten()
                .is_some_and(|w| w.len() == lit.len() && begins(w, lit, folds))
                .then_some(at + 1),
        }
    }
}

/// Whether `text` begins with `word`, in any case when it `folds`.
pub(crate) fn begins(text: &str, word: &str, folds: bool) -> bool {
    text.get(..word.len())
        .is_some_and(|head| head == word || (folds && head.eq_ignore_ascii_case(word)))
}

macro_rules! index_id {
    ($($id:ident),*) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $id(u32);
        impl $id { pub fn index(self) -> usize { self.0 as usize } }
    )*};
}
index_id!(HoleId, FlagId, SubId);

/// What a sequence reads: the characters of one word, or whole words.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Granularity {
    #[default]
    Chars,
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
    Free,
    /// A number as it is typed: digits after an optional `-`, and a `.` and digits when it may
    /// have a `fraction`.
    Number {
        fraction: bool,
    },
    /// One of the words, in any case when it `folds` (a table that answers with
    /// `options: {case_sensitive: false}`).
    OneOf {
        words: Vec<String>,
        folds: bool,
    },
    Seq(SubId),
}

/// A hole compiled from `nu-protocol`: its name, lexeme, original shape, and scoping flags.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledHole {
    pub name: Option<String>,
    pub lexeme: Lexeme,
    pub shape: SyntaxShape,
    pub scope_keys: Vec<String>,
    pub inline: bool,
    pub instance: bool,
    pub table_column: Option<String>,
    /// The part of the form this hole was compiled in (see [`Compiled::part`]).
    pub part: Option<u32>,
    /// The `type`s the hole is written in, outermost first.
    pub within: Vec<TypeAliasId>,
    /// For the capture of where a `type` is written, the type: the values of one of its places
    /// don't narrow those of another (`kv ("&" kv)*`).
    pub of_type: Option<TypeAliasId>,
}

impl CompiledHole {
    pub fn binds(&self) -> bool {
        self.instance || self.of_type.is_some() || self.key().is_some()
    }
    pub fn key(&self) -> Option<&str> {
        self.name.as_deref().or(self.table_column.as_deref())
    }
}

/// A flag inside a sequence: its spelling, optional value hole, description, and spread group title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledFlag {
    pub spelling: String,
    pub value: Option<HoleId>,
    pub description: Option<String>,
    pub group_title: Option<String>,
    /// The part of the form this flag was compiled in (see [`Compiled::part`]).
    pub part: Option<u32>,
}

/// A parse gave up: the input or the chart grew past its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overflow;

impl fmt::Display for Overflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "sequence parse exceeds {MAX_INPUT} symbols or {MAX_ITEMS} chart items"
        )
    }
}
impl std::error::Error for Overflow {}

/// What reads a [`Piece`] of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    Literal,
    Flag(FlagId),
    Hole(HoleId),
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub range: Range<usize>,
    pub read: Read,
}

/// One derivation of an input: ordered pieces and matched bracket pairs (`"#{...}"`, `"( ... )"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Derivation {
    pub pieces: Vec<Piece>,
    pub brackets: Vec<(usize, usize)>,
    pub complete: bool,
}

pub fn opening_bracket(literal: &str) -> Option<usize> {
    literal.rfind(['(', '[', '{'])
}
pub fn closing_bracket(literal: &str) -> Option<usize> {
    literal.find([')', ']', '}'])
}

/// Where the cursor is, and how typed text is matched against candidates (`fits(typed, cand)`).
#[derive(Clone, Copy)]
pub struct Cursor<'f> {
    pub at: usize,
    pub offset: usize,
    pub fits: &'f dyn Fn(&str, &str) -> bool,
}

impl fmt::Debug for Cursor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cursor")
            .field("at", &self.at)
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    pub hole: HoleId,
    pub atom: usize,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Reading {
    pub bindings: Vec<Binding>,
}

impl Reading {
    pub fn keyed<'r>(&'r self, c: &'r Compiled, key: &'r str) -> impl Iterator<Item = &'r Binding> {
        self.bindings
            .iter()
            .filter(move |b| c.hole(b.hole).key() == Some(key))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expect {
    Literal(String),
    Hole(HoleId),
    Flag(FlagId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub expect: Expect,
    pub atom: usize,
    pub replace: Range<usize>,
    pub readings: Vec<Reading>,
    pub nested: Option<Box<Parse>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parse {
    pub complete: bool,
    pub viable: bool,
    pub readings: Vec<Reading>,
    pub candidates: Vec<Candidate>,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `a` and `b` are of one run: both letters, or both digits.
fn one_run(a: char, b: char) -> bool {
    a.is_alphanumeric() && b.is_alphanumeric() && a.is_numeric() == b.is_numeric()
}

/// Whether a literal is a word, one run longer than a character, which is read only as a whole
/// run: `FS` begins `FS0026`, but `host` doesn't begin `hostname`. One that mixes them (`0x` of
/// `0xa0d`) or a single character (`P` of `PT10H`, `_` of `size_`) is a sigil, read wherever it
/// is written.
fn is_word(lit: &str) -> bool {
    let first = lit.chars().next();
    lit.chars().nth(1).is_some()
        && first.is_some_and(|first| lit.chars().all(|c| one_run(first, c)))
}

/// Whether the literal `lit` that ends at `end` of `s` ends a run there, as a word does.
fn at_boundaries(s: &str, end: usize, lit: &str) -> bool {
    !is_word(lit)
        || !(s[end..].chars().next())
            .zip(lit.chars().next_back())
            .is_some_and(|(c, last)| one_run(last, c))
}

/// Whether the word `lit` would begin at `at` of `s` inside a run, which a free hole before it
/// reads on: `[text "as" x: string]` doesn't read `classes` as `cl`. After a literal or a
/// value whose end is known, a word begins where it is written: `["M" a: string@[E S] "as"]`
/// reads `MEas`.
fn inside_run(s: &str, at: usize, lit: &str) -> bool {
    is_word(lit)
        && (s[..at].chars().next_back())
            .zip(lit.chars().next())
            .is_some_and(|(c, first)| one_run(c, first))
}

/// Whether the literal at `start..end` of `s` joins two parts of a word, as the `-` of `sub-main`
/// does: where no name can follow the literal, the hole before it may hold the whole word.
fn joins_word(s: &str, start: usize, end: usize) -> bool {
    s[start..end].chars().all(|c| !is_ident(c))
        && s[..start].chars().next_back().is_some_and(is_ident)
        && s[end..].chars().next().is_some_and(is_ident)
}

/// The length of the number `s` starts with: digits after an optional `-`, and with a
/// `fraction`, a `.` and digits after them or in place of them (`1.5`, `.5`).
fn number_len(s: &str, fraction: bool) -> usize {
    let digits = |from: usize| s[from..].bytes().take_while(u8::is_ascii_digit).count();
    let sign = usize::from(s.starts_with('-'));
    let whole = digits(sign);
    let fraction = if fraction && s[sign + whole..].starts_with('.') {
        digits(sign + whole + 1)
    } else {
        0
    };
    match (whole, fraction) {
        (0, 0) => 0,
        (_, 0) => sign + whole,
        _ => sign + whole + 1 + fraction,
    }
}

/// Whether `shape` is `text`, the part of a word nushell has no type for.
fn is_text(shape: &SyntaxShape) -> bool {
    matches!(
        shape.strip_completion(),
        SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
    )
}

/// Whether `typed` may begin a number: digits after an optional `-`, and one `.` among them when
/// the number may have a `fraction`.
fn begins_number(typed: &str, fraction: bool) -> bool {
    let digits = typed.strip_prefix('-').unwrap_or(typed);
    digits.matches('.').count() <= usize::from(fraction)
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Term {
    Lit(String),
    Hole(HoleId),
    Flag(FlagId),
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Sym {
    Nt(u32),
    T(Term),
}

struct Prod {
    lhs: u32,
    rhs: Vec<Sym>,
    capture: Option<HoleId>,
}

const F_DIGIT: u8 = 1;
const F_ANY: u8 = 8;

/// The literals and character classes a free hole stops before.
#[derive(Clone, Default, PartialEq, Eq)]
struct First {
    toks: BTreeSet<Tok>,
    mask: u8,
}

/// A word that may come next: a literal, or one of the words a hole reads, in any case when it
/// `folds`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Tok {
    text: String,
    folds: bool,
}

impl Tok {
    fn exact(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            folds: false,
        }
    }

    /// Whether `text` begins with the word.
    fn starts(&self, text: &str) -> bool {
        begins(text, &self.text, self.folds)
    }
}

impl First {
    fn absorb(&mut self, other: &Self) -> bool {
        let before = (self.toks.len(), self.mask);
        self.toks.extend(other.toks.iter().cloned());
        self.mask |= other.mask;
        (self.toks.len(), self.mask) != before
    }
}

#[derive(Default)]
struct TableProds {
    mode: Granularity,
    prods: Vec<Prod>,
    by_lhs: Vec<Vec<u32>>,
    /// The rules of each `type`, by the part of the form they were compiled in, so that a `type`
    /// written in two parts (`[git-rev ".." git-rev]`) is two parts to a parse.
    type_nts: HashMap<(Option<u32>, TypeAliasId), u32>,
    start: u32,
    stops: HashMap<(u32, u16), First>,
    /// For free text at a place in a rule, what may come right after each literal that may
    /// follow it there: text reads on past a literal that what follows it doesn't follow (`size
    /// > 1` of `[text (" " k: string@[limit] " " n: int)?]`).
    then: HashMap<((u32, u16), Tok), First>,
    /// The literals after which no name can follow, as jj's postfix `-` in `x-`: where one
    /// joins two parts of a name (`sub-main`), it may be inside the hole before it instead.
    joining: BTreeSet<String>,
    leading_literal: Option<String>,
    attached_prefix: Option<String>,
    inline: bool,
}

impl TableProds {
    fn nt(&mut self) -> u32 {
        self.by_lhs.push(Vec::new());
        self.by_lhs.len() as u32 - 1
    }

    fn prod(&mut self, lhs: u32, rhs: Vec<Sym>, capture: Option<HoleId>) {
        self.by_lhs[lhs as usize].push(self.prods.len() as u32);
        self.prods.push(Prod { lhs, rhs, capture });
    }

    fn alt(&mut self, branches: impl IntoIterator<Item = Vec<Sym>>) -> u32 {
        let nt = self.nt();
        branches
            .into_iter()
            .for_each(|rhs| self.prod(nt, rhs, None));
        nt
    }

    fn one_or_alt(&mut self, branches: impl IntoIterator<Item = Vec<Sym>>) -> Vec<Sym> {
        let mut vec: Vec<Vec<Sym>> = branches.into_iter().collect();
        match vec.len() {
            0 => Vec::new(),
            1 => vec.pop().unwrap_or_default(),
            _ => vec![Sym::Nt(self.alt(vec))],
        }
    }

    fn make_star(&mut self, item: Vec<Sym>) -> u32 {
        let nt = self.nt();
        self.prod(nt, Vec::new(), None);
        self.prod(nt, std::iter::once(Sym::Nt(nt)).chain(item).collect(), None);
        nt
    }

    fn make_opt(&mut self, item: Vec<Sym>) -> u32 {
        self.alt([Vec::new(), item])
    }
}

/// A compiled Earley grammar built directly from `nu-protocol` types/sequences/flags.
/// `tables[0]` is the root grammar; `SubId(i)` indexes `tables[i]` (`i >= 1`).
#[derive(Default)]
pub struct Compiled {
    holes: Vec<CompiledHole>,
    flags: Vec<CompiledFlag>,
    tables: Vec<TableProds>,
    /// The part of the form being compiled: which hole of the outermost sequence, or of a call's
    /// tail, the holes and flags compiled now belong to. Parts are numbered as
    /// [`word_form`](crate::call_view::word_form) numbers the holes of a form.
    part: Option<u32>,
    /// The parts numbered so far.
    parts: u32,
    /// The `type`s being compiled, outermost first.
    within: Vec<TypeAliasId>,
    /// The descriptions written on literals, `"!"  # Not`, each literal's first.
    literals: Vec<(String, String)>,
}

impl Compiled {
    fn build(
        catalog: &dyn Declarations,
        mode: Granularity,
        scope: &[String],
        inline: bool,
        lower: impl FnOnce(&mut Lower<'_, '_>) -> Vec<Sym>,
    ) -> Self {
        let mut c = Self::default();
        c.compile_table(catalog, mode, scope, inline, inline, lower);
        c
    }

    pub fn for_shape(
        catalog: &dyn Declarations,
        shape: &SyntaxShape,
        name: Option<&str>,
        scope_keys: &[String],
        inline: bool,
        mode: Granularity,
    ) -> Self {
        Self::build(catalog, mode, scope_keys, inline, |l| l.shape(name, shape))
    }

    pub(crate) fn chars(
        catalog: &dyn Declarations,
        shape: &SyntaxShape,
        name: Option<&str>,
        scope_keys: &[String],
    ) -> Self {
        Self::for_shape(catalog, shape, name, scope_keys, true, Granularity::Chars)
    }

    pub fn for_glued(
        catalog: &dyn Declarations,
        flag: &FlagSpec,
        scope_keys: &[String],
        inline: bool,
    ) -> Self {
        Self::build(catalog, Granularity::Chars, scope_keys, inline, |l| {
            l.spelling(flag)
        })
    }

    pub fn for_words(
        catalog: &dyn Declarations,
        holes: &[ProtoHole],
        scope_keys: &[String],
        inline: bool,
    ) -> Self {
        Self::build(catalog, Granularity::Words, scope_keys, inline, |l| {
            holes
                .iter()
                .flat_map(|h| {
                    let word = l.part(|l| {
                        if h.rest {
                            l.rest_hole(h)
                        } else {
                            l.word_hole(h.name.as_ref().map(|n| n.item.as_str()), &h.shape)
                        }
                    });
                    // A word that may be left out, as a flag's `(depth: int)?`.
                    match h.optional {
                        true => vec![Sym::Nt(l.t.make_opt(word))],
                        false => word,
                    }
                })
                .collect()
        })
    }

    fn compile_table(
        &mut self,
        catalog: &dyn Declarations,
        mode: Granularity,
        scope: &[String],
        table_inline: bool,
        hole_inline: bool,
        lower: impl FnOnce(&mut Lower<'_, '_>) -> Vec<Sym>,
    ) -> SubId {
        let idx = self.tables.len();
        self.tables.push(TableProds::default());
        let mut t = TableProds {
            mode,
            inline: table_inline,
            ..TableProds::default()
        };
        t.start = t.nt();
        let rhs = lower(&mut Lower {
            c: self,
            catalog,
            t: &mut t,
            scope,
            inline: hole_inline,
        });
        t.prod(t.start, rhs, None);
        t.leading_literal = compute_leading_literal(&t);
        self.compute_stops(&mut t);
        self.tables[idx] = t;
        SubId(idx as u32)
    }

    pub fn hole(&self, id: HoleId) -> &CompiledHole {
        &self.holes[id.index()]
    }
    pub fn flag(&self, id: FlagId) -> &CompiledFlag {
        &self.flags[id.index()]
    }
    /// The flag whose value `hole` is, if it is one's.
    pub fn flag_of_value(&self, hole: HoleId) -> Option<&CompiledFlag> {
        self.flags.iter().find(|f| f.value == Some(hole))
    }
    pub fn sub_leading_literal(&self, id: SubId) -> Option<&str> {
        self.tables[id.index()].leading_literal.as_deref()
    }
    pub fn sub_is_inline(&self, id: SubId) -> bool {
        self.tables[id.index()].inline
    }
    /// The description written on the literal `text`.
    pub fn literal_description(&self, text: &str) -> Option<&str> {
        (self.literals.iter())
            .find(|(literal, _)| literal == text)
            .map(|(_, description)| description.as_str())
    }

    pub fn flag_description(&self, spelling: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|f| f.spelling == spelling)
            .and_then(|f| f.description.as_deref())
    }

    fn add_flag(&mut self, mut flag: CompiledFlag) -> FlagId {
        flag.part = self.part;
        if let Some(i) = self
            .flags
            .iter()
            .position(|f| f.spelling == flag.spelling && f.value == flag.value)
        {
            self.flags[i].description = self.flags[i].description.take().or(flag.description);
            self.flags[i].group_title = self.flags[i].group_title.take().or(flag.group_title);
            return FlagId(i as u32);
        }
        let id = FlagId(self.flags.len() as u32);
        self.flags.push(flag);
        id
    }

    pub fn parse(&self, input: Input<'_>, cursor: Option<Cursor<'_>>) -> Result<Parse, Overflow> {
        self.parse_table(SubId(0), input, cursor)
    }

    fn parse_table(
        &self,
        sub: SubId,
        input: Input<'_>,
        cur: Option<Cursor<'_>>,
    ) -> Result<Parse, Overflow> {
        let table = &self.tables[sub.index()];
        let read = |lenient, claims| {
            self.run_chart(table, input, cur, MAX_ITEMS, lenient, claims)?
                .finish()
        };
        let parse = read(false, true)?;
        // Where a literal claims the start of a word and its alternative doesn't read it
        // (`["//" p: string ":" t: string] | string` of `//x`), it is read again unclaimed.
        if cur.is_none() && !parse.complete {
            let unclaimed = read(false, false)?;
            if unclaimed.complete {
                return Ok(unclaimed);
            }
        }
        // A word that fits nowhere ends the reading, and nothing is offered after it. Where
        // nothing reaches the cursor, the words are read again with each word before it that no
        // value fits taken as its hole's anyway (`f -perm b -` offers the flags after `b`).
        if cur.is_some() && parse.candidates.is_empty() {
            let lenient = read(true, true)?;
            if !lenient.candidates.is_empty() {
                return Ok(lenient);
            }
        }
        Ok(parse)
    }

    /// How `input` is read, which `work` pays for: what is left of it is all the parse may
    /// do, and a parse that would do more is an [`Overflow`] that leaves it spent.
    pub fn derive(&self, input: Input<'_>, work: &mut Work) -> Result<Derivation, Overflow> {
        self.derive_sub(SubId(0), input, work)
    }

    pub fn derive_sub(
        &self,
        sub: SubId,
        input: Input<'_>,
        work: &mut Work,
    ) -> Result<Derivation, Overflow> {
        self.derive_claimed(sub, input, work, true)
    }

    /// How `input`, a whole word or the words of a whole call, is read: as [`Self::derive`]
    /// reads it, or where that isn't complete, with no literal claiming the start of a part. A
    /// word being typed may yet read as the alternative that claims it; a whole one that
    /// doesn't is left to the others (`["//" p: string ":" t: string] | string` of `//x`).
    pub fn derive_whole(&self, input: Input<'_>, work: &mut Work) -> Result<Derivation, Overflow> {
        let derivation = self.derive_claimed(SubId(0), input, work, true)?;
        if derivation.complete {
            return Ok(derivation);
        }
        let unclaimed = self.derive_claimed(SubId(0), input, work, false)?;
        Ok(if unclaimed.complete {
            unclaimed
        } else {
            derivation
        })
    }

    fn derive_claimed(
        &self,
        sub: SubId,
        input: Input<'_>,
        work: &mut Work,
        claims: bool,
    ) -> Result<Derivation, Overflow> {
        let table = &self.tables[sub.index()];
        let mut done = 0;
        let chart = self
            .run_chart(table, input, None, work.0, false, claims)
            .inspect(|chart| done = chart.items);
        // A parse that overflows has done all it was let to, and one more.
        work.spend(if chart.is_ok() { done } else { work.0 });
        Ok(chart?.derivation())
    }

    /// The chart of `input`, of no more items than `room` and [`MAX_ITEMS`].
    fn run_chart<'g, 'i>(
        &'g self,
        table: &'g TableProds,
        input: Input<'i>,
        cursor: Option<Cursor<'i>>,
        room: usize,
        lenient: bool,
        claims: bool,
    ) -> Result<Chart<'g, 'i>, Overflow> {
        if input.len() > MAX_INPUT {
            return Err(Overflow);
        }
        let cursor = match input {
            Input::Chars(s) => cursor.map(|c| Cursor {
                at: s.floor_char_boundary(c.at.min(s.len())),
                ..c
            }),
            Input::Words(ws) => cursor.filter(|c| c.at < ws.len()).map(|c| {
                let w = ws[c.at].unwrap_or("");
                Cursor {
                    offset: w.floor_char_boundary(c.offset.min(w.len())),
                    ..c
                }
            }),
        };
        let mut sets = Vec::with_capacity(input.len() + 1);
        sets.resize_with(input.len() + 1, Set::default);
        let mut chart = Chart {
            c: self,
            t: table,
            input,
            cursor,
            sets,
            envs: Envs::default(),
            items: 0,
            wilds: Vec::new(),
            wild_ids: HashMap::new(),
            room: room.min(MAX_ITEMS),
            lenient,
            claims,
        };
        chart.run()?;
        Ok(chart)
    }

    /// Classify free-text or open-hole terminals that defer behind structural literals in the chart.
    fn free_kind(&self, mode: Granularity, term: &Term) -> Option<Granularity> {
        match (mode, term) {
            (_, Term::Text) => Some(Granularity::Chars),
            (Granularity::Chars, Term::Hole(h)) if self.holes[h.index()].lexeme == Lexeme::Free => {
                Some(Granularity::Chars)
            }
            (Granularity::Words, Term::Hole(h)) => match &self.holes[h.index()].lexeme {
                Lexeme::Free => Some(Granularity::Words),
                Lexeme::Seq(sub) if self.tables[sub.index()].leading_literal.is_none() => {
                    Some(Granularity::Words)
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn first_of(&self, syms: &[Sym], firsts: &[First], nullable: &[bool]) -> (First, bool) {
        let mut out = First::default();
        for sym in syms {
            match sym {
                Sym::T(term) => {
                    match term {
                        Term::Lit(s) => _ = out.toks.insert(Tok::exact(s)),
                        Term::Flag(f) => {
                            _ = out.toks.insert(Tok::exact(&self.flags[f.index()].spelling))
                        }
                        Term::Text => out.mask |= F_ANY,
                        Term::Hole(h) => match &self.holes[h.index()].lexeme {
                            Lexeme::Number { .. } => out.mask |= F_DIGIT,
                            Lexeme::OneOf { words, folds } => {
                                out.toks.extend(words.iter().map(|text| Tok {
                                    text: text.clone(),
                                    folds: *folds,
                                }))
                            }
                            Lexeme::Free | Lexeme::Seq(_) => out.mask |= F_ANY,
                        },
                    }
                    return (out, false);
                }
                Sym::Nt(nt) => {
                    out.absorb(&firsts[*nt as usize]);
                    if !nullable[*nt as usize] {
                        return (out, false);
                    }
                }
            }
        }
        (out, true)
    }

    fn compute_stops(&self, t: &mut TableProds) {
        let n = t.by_lhs.len();
        let (mut firsts, mut nullable, mut follows) = (
            vec![First::default(); n],
            vec![false; n],
            vec![First::default(); n],
        );
        while t.prods.iter().fold(false, |ch, p| {
            let (first, null) = self.first_of(&p.rhs, &firsts, &nullable);
            ch | firsts[p.lhs as usize].absorb(&first)
                | (null && !std::mem::replace(&mut nullable[p.lhs as usize], true))
        }) {}
        let after = |p: &Prod, pos: usize, fol: &[First]| {
            let (mut f, null) = self.first_of(&p.rhs[pos + 1..], &firsts, &nullable);
            if null {
                f.absorb(&fol[p.lhs as usize]);
            }
            f
        };
        // The places of the terminals that may come first in each rule, and right after it.
        let (mut begins, mut next) = (vec![BTreeSet::new(); n], vec![BTreeSet::new(); n]);
        while t.prods.iter().enumerate().fold(false, |ch, (p, prod)| {
            let (places, _) = places_from(p, &prod.rhs, 0, &begins, &nullable);
            let before = begins[prod.lhs as usize].len();
            begins[prod.lhs as usize].extend(places);
            ch | (begins[prod.lhs as usize].len() != before)
        }) {}
        while t.prods.iter().enumerate().fold(false, |mut ch, (p, prod)| {
            for (i, sym) in prod.rhs.iter().enumerate() {
                if let Sym::Nt(nt) = sym {
                    let af = after(prod, i, &follows);
                    ch |= follows[*nt as usize].absorb(&af);
                    let (mut places, null) = places_from(p, &prod.rhs, i + 1, &begins, &nullable);
                    if null {
                        places.extend(next[prod.lhs as usize].iter().copied());
                    }
                    let before = next[*nt as usize].len();
                    next[*nt as usize].extend(places);
                    ch |= next[*nt as usize].len() != before;
                }
            }
            ch
        }) {}
        let (mut literals, mut named) = (BTreeSet::new(), BTreeSet::new());
        for (p, prod) in t.prods.iter().enumerate() {
            for (i, sym) in prod.rhs.iter().enumerate() {
                let free = matches!(sym, Sym::T(term) if self.free_kind(t.mode, term) == Some(Granularity::Chars));
                if free {
                    let at = (p as u32, i as u16);
                    t.stops.insert(at, after(prod, i, &follows));
                    let (mut places, null) = places_from(p, &prod.rhs, i + 1, &begins, &nullable);
                    if null {
                        places.extend(next[prod.lhs as usize].iter().copied());
                    }
                    for (q, k) in places {
                        let (rule, k) = (&t.prods[q as usize], k as usize);
                        let (toks, _) = self.first_of(&rule.rhs[k..=k], &firsts, &nullable);
                        for tok in toks.toks {
                            let then = t.then.entry((at, tok)).or_default();
                            then.absorb(&after(rule, k, &follows));
                        }
                    }
                }
                if let Sym::T(Term::Lit(lit)) = sym {
                    literals.insert(lit);
                    let next = after(prod, i, &follows);
                    if next.mask & (F_ANY | F_DIGIT) != 0
                        || next.toks.iter().any(|tok| tok.text.starts_with(is_ident))
                    {
                        named.insert(lit);
                    }
                }
            }
        }
        t.joining = (literals.into_iter())
            .filter(|lit| !named.contains(lit) && !lit.chars().any(is_ident))
            .cloned()
            .collect();
    }
}

/// The places (rule, position) of the terminals that may come first in `rhs` from `from` on, the
/// first places of each rule `begins` holds, and whether all of it may be empty.
fn places_from(
    p: usize,
    rhs: &[Sym],
    from: usize,
    begins: &[BTreeSet<(u32, u16)>],
    nullable: &[bool],
) -> (BTreeSet<(u32, u16)>, bool) {
    let mut out = BTreeSet::new();
    for (k, sym) in rhs.iter().enumerate().skip(from) {
        match sym {
            Sym::T(_) => {
                out.insert((p as u32, k as u16));
                return (out, false);
            }
            Sym::Nt(nt) => {
                out.extend(begins[*nt as usize].iter().copied());
                if !nullable[*nt as usize] {
                    return (out, false);
                }
            }
        }
    }
    (out, true)
}

fn compute_leading_literal(t: &TableProds) -> Option<String> {
    let (mut nt, mut entered) = (t.start, BTreeSet::from([t.start]));
    loop {
        let &[only] = t.by_lhs[nt as usize].as_slice() else {
            return None;
        };
        match t.prods[only as usize].rhs.first()? {
            Sym::T(Term::Lit(s)) => return Some(s.clone()),
            Sym::Nt(next) if entered.insert(*next) => nt = *next,
            _ => return None,
        }
    }
}

struct Lower<'a, 'c> {
    c: &'a mut Compiled,
    catalog: &'c dyn Declarations,
    t: &'a mut TableProds,
    scope: &'a [String],
    inline: bool,
}

impl<'c> Lower<'_, 'c> {
    /// Lower a part of the form: a hole of the outermost sequence, or of a call's tail. What
    /// is compiled inside it belongs to it, and a part inside a part is not one of its own.
    fn part<T>(&mut self, lower: impl FnOnce(&mut Self) -> T) -> T {
        if self.c.part.is_some() {
            return lower(self);
        }
        self.c.part = Some(self.c.parts);
        self.c.parts += 1;
        let lowered = lower(self);
        self.c.part = None;
        lowered
    }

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
        table_inline: bool,
        lower: impl FnOnce(&mut Lower<'_, '_>) -> Vec<Sym>,
    ) -> SubId {
        self.c.compile_table(
            self.catalog,
            Granularity::Chars,
            self.scope,
            table_inline,
            self.inline,
            lower,
        )
    }

    fn spelling(&mut self, flag: &FlagSpec) -> Vec<Sym> {
        flag.spelling
            .iter()
            .enumerate()
            .flat_map(|(at, part)| match part {
                // A value attached after `=` (or `:`) follows any spelling of the flag:
                // `--on_error=` of `--on-error(--on_error)=: T`.
                SpellingPart::Text(t) if at == 0 && t.item.ends_with(['=', ':']) => {
                    let joiner = &t.item[t.item.trim_end_matches(['=', ':']).len()..];
                    let leads = std::iter::once(t.item.clone())
                        .chain(flag.aliases.iter().map(|a| format!("{}{joiner}", a.item)));
                    let branches: Vec<_> =
                        leads.map(|lead| vec![Sym::T(Term::Lit(lead))]).collect();
                    self.t.one_or_alt(branches)
                }
                SpellingPart::Text(t) if !t.item.is_empty() => {
                    vec![Sym::T(Term::Lit(t.item.clone()))]
                }
                SpellingPart::Hole(h) => {
                    self.shape(h.name.as_ref().map(|n| n.item.as_str()), &h.shape)
                }
                _ => Vec::new(),
            })
            .collect()
    }

    fn rest_hole(&mut self, hole: &ProtoHole) -> Vec<Sym> {
        let (name, is_words) = (
            hole.name.as_ref().map(|n| n.item.as_str()),
            is_word_level_shape(self.catalog, &hole.shape),
        );
        let item = match hole.shape.strip_completion() {
            SyntaxShape::TypeRef(id)
                if is_sequence_shape(self.catalog, &hole.shape) && is_words =>
            {
                vec![Sym::Nt(self.type_alias(*id))]
            }
            SyntaxShape::Sequence(seq) if is_words => {
                self.spliced_seq(&splice_sequence(self.catalog, seq))
            }
            _ => self.word_hole(name, &hole.shape),
        };
        vec![Sym::Nt(self.t.make_star(item))]
    }

    fn word_hole(&mut self, name: Option<&str>, shape: &SyntaxShape) -> Vec<Sym> {
        if !is_sequence_shape(self.catalog, shape) {
            return self.shape(name, shape);
        }
        let sub = self.compile_sub(self.inline && shape_is_inline(self.catalog, shape), |l| {
            l.shape(name, shape)
        });
        vec![Sym::T(Term::Hole(self.hole_id(
            name,
            Lexeme::Seq(sub),
            shape,
            false,
        )))]
    }

    fn type_alias(&mut self, id: TypeAliasId) -> u32 {
        let key = (self.c.part, id);
        if let Some(&nt) = self.t.type_nts.get(&key) {
            return nt;
        }
        let nt = self.t.nt();
        self.t.type_nts.insert(key, nt);
        let Some(TypeDef { shape, .. }) = self.catalog.resolve_type(id) else {
            return nt;
        };
        let (type_scope, type_inline) = if is_union(self.catalog, shape) {
            (self.scope.to_vec(), self.inline)
        } else {
            (shape_join_keys_with(self.catalog, shape), false)
        };
        self.c.within.push(id);
        let mut sub = self.with_scope(&type_scope, type_inline);
        let SyntaxShape::Sequence(seq) = shape.strip_completion() else {
            let rhs = sub.shape(None, shape.strip_completion());
            sub.t.prod(nt, rhs, None);
            sub.c.within.pop();
            return nt;
        };
        for branch in &splice_sequence(sub.catalog, seq).branches {
            let rhs = sub.spliced_elements(branch);
            sub.t.prod(nt, rhs, None);
        }
        sub.c.within.pop();
        nt
    }

    fn spliced_seq(&mut self, seq: &SplicedSeq) -> Vec<Sym> {
        let branches: Vec<_> = seq
            .branches
            .iter()
            .map(|b| self.spliced_elements(b))
            .collect();
        self.t.one_or_alt(branches)
    }

    /// Lower a spliced branch, rewriting unnamed `text "."` before a trailing element as `(text ".")+`.
    fn spliced_elements(&mut self, elements: &[SplicedElement]) -> Vec<Sym> {
        let plain_text = |el: &SplicedElement| {
            matches!(
                &el.kind,
                SplicedKind::Hole(h) if h.name.is_none() && !h.rest
                    && is_text(&h.shape)
            )
        };
        let (mut out, mut i) = (Vec::new(), 0);
        while i < elements.len() {
            if i + 2 < elements.len()
                && plain_text(&elements[i])
                && matches!(&elements[i + 1].kind, SplicedKind::Literal(s) if s == ".")
            {
                // The `text` hole is a part of the form, though nothing is compiled for it.
                self.part(|_| ());
                let stem_nt = self.t.nt();
                self.t.prod(
                    stem_nt,
                    vec![Sym::T(Term::Text), Sym::T(Term::Lit(".".into()))],
                    None,
                );
                let star_nt = self.t.make_star(vec![Sym::Nt(stem_nt)]);
                out.extend([Sym::Nt(stem_nt), Sym::Nt(star_nt)]);
                i += 2;
            } else {
                out.extend(self.spliced_element(&elements[i]));
                i += 1;
            }
        }
        out
    }

    fn spliced_element(&mut self, el: &SplicedElement) -> Vec<Sym> {
        match &el.kind {
            SplicedKind::Literal(t) if t.is_empty() => Vec::new(),
            SplicedKind::Literal(t) => {
                if !el.description.is_empty() && self.c.literal_description(t).is_none() {
                    (self.c.literals).push((t.clone(), el.description.clone()));
                }
                vec![Sym::T(Term::Lit(t.clone()))]
            }
            SplicedKind::Hole(h) if h.rest => self.part(|l| l.rest_hole(h)),
            SplicedKind::Hole(h) => self.part(|l| {
                let name = h.name.as_ref().map(|n| n.item.as_str());
                if l.t.mode == Granularity::Words
                    && is_sequence_shape(l.catalog, &h.shape)
                    && !is_word_level_shape(l.catalog, &h.shape)
                {
                    l.word_hole(name, &h.shape)
                } else {
                    l.shape(name, &h.shape)
                }
            }),
            SplicedKind::Flag(f) => self.seq_flag(f, &el.description, el.group_title.as_deref()),
            SplicedKind::Group { repeat, body } => {
                let inner = self.spliced_seq(body);
                match repeat {
                    Repeat::Once => inner,
                    Repeat::Optional => vec![Sym::Nt(self.t.make_opt(inner))],
                    Repeat::ZeroOrMore => vec![Sym::Nt(self.t.make_star(inner))],
                    Repeat::OneOrMore => {
                        let star = self.t.make_star(inner.clone());
                        inner.into_iter().chain([Sym::Nt(star)]).collect()
                    }
                }
            }
            SplicedKind::Terminator => vec![Sym::T(Term::Lit("--".into()))],
        }
    }

    fn seq_flag(&mut self, flag: &FlagSpec, desc: &str, group_title: Option<&str>) -> Vec<Sym> {
        let description = (!desc.is_empty()).then(|| desc.to_owned());
        let group_title = group_title.map(str::to_owned);
        let key = flag.name();

        if self.t.mode == Granularity::Words
            && !flag.is_glued()
            && let FlagValue::Value(ty) = &flag.value
            && command_delegation(self.catalog, &ty.item)
                .filter(|c| !c.until.is_empty())
                .is_none()
        {
            let mut val_tail = Vec::new();
            let mut value_hole = None;
            if flag.optional.is_none_or(|o| o.item == OptionalValue::Next) {
                match self.word_hole(Some(&key), &ty.item).as_slice() {
                    [Sym::T(Term::Hole(hid))] => {
                        value_hole = Some(*hid);
                        val_tail.push(Sym::T(Term::Hole(*hid)));
                    }
                    syms => val_tail.extend_from_slice(syms),
                }
            }
            let mut branches = Vec::new();
            for spelling in flag.spellings() {
                let fid = self.c.add_flag(CompiledFlag {
                    spelling: spelling.clone(),
                    value: value_hole,
                    description: description.clone(),
                    group_title: group_title.clone(),
                    part: None,
                });
                let mut separate = vec![Sym::T(Term::Flag(fid))];
                // A value the next word may give is also one the flag may go without.
                if flag.optional.is_some() && !val_tail.is_empty() {
                    branches.push(separate.clone());
                }
                separate.extend(val_tail.iter().cloned());
                branches.push(separate);

                let pfx = format!("{spelling}=");
                let sub = self.compile_sub(self.inline, |l| {
                    let val = l.shape(Some(&key), &ty.item);
                    let opt_val = l.t.make_opt(val);
                    vec![
                        Sym::T(Term::Lit(spelling)),
                        Sym::T(Term::Lit("=".into())),
                        Sym::Nt(opt_val),
                    ]
                });
                self.c.tables[sub.index()].attached_prefix = Some(pfx);
                let hid = self.hole_id(None, Lexeme::Seq(sub), &SyntaxShape::String, false);
                branches.push(vec![Sym::T(Term::Hole(hid))]);
            }
            return self.t.one_or_alt(branches);
        }

        let (mut after, mut value_hole) = (Vec::new(), None);
        match &flag.value {
            FlagValue::Switch | FlagValue::Glued { .. } => {}
            FlagValue::Value(ty)
                if let Some(cmd) =
                    command_delegation(self.catalog, &ty.item).filter(|c| !c.until.is_empty()) =>
            {
                let hid = self.hole_id(Some(&key), Lexeme::Free, &ty.item, false);
                let more_nt = self.t.make_star(vec![Sym::T(Term::Hole(hid))]);
                let ends = cmd.until.iter().filter_map(|raw| {
                    let parts: Vec<_> = raw
                        .split_whitespace()
                        .map(|w| Sym::T(Term::Lit(w.into())))
                        .collect();
                    (!parts.is_empty()).then_some(parts)
                });
                let end_nt = self.t.alt(ends);
                after.extend([Sym::T(Term::Hole(hid)), Sym::Nt(more_nt), Sym::Nt(end_nt)]);
            }
            FlagValue::Value(ty) => match self.word_hole(Some(&key), &ty.item).as_slice() {
                [Sym::T(Term::Hole(hid))] => value_hole = Some(*hid),
                syms => after.extend_from_slice(syms),
            },
            FlagValue::Variadic(ty) => {
                let item = self.word_hole(Some(&key), &ty.item);
                after.push(Sym::Nt(self.t.make_star(item)));
            }
            FlagValue::Words(holes) => {
                for h in holes {
                    let h_name = h.name.as_ref().map(|n| n.item.as_str());
                    after.extend(self.word_hole(h_name, &h.shape));
                }
            }
        }
        if flag.is_glued()
            && let Some(value) = value_hole
        {
            // Nothing matches this flag by its spelling, which has a part of its own, but its
            // value is said to be its value.
            self.c.add_flag(CompiledFlag {
                spelling: flag.text(),
                value: Some(value),
                description: description.clone(),
                group_title: group_title.clone(),
                part: None,
            });
        }
        let mut head = if flag.is_glued() && self.t.mode == Granularity::Words {
            let sub = self.compile_sub(self.inline, |l| l.spelling(flag));
            let hid = self.hole_id(None, Lexeme::Seq(sub), &SyntaxShape::String, false);
            vec![Sym::T(Term::Hole(hid))]
        } else if flag.is_glued() {
            self.spelling(flag)
        } else {
            let branches: Vec<_> = flag
                .spellings()
                .into_iter()
                .map(|spelling| {
                    let fid = self.c.add_flag(CompiledFlag {
                        spelling,
                        value: value_hole,
                        description: description.clone(),
                        group_title: group_title.clone(),
                        part: None,
                    });
                    vec![Sym::T(Term::Flag(fid))]
                })
                .collect();
            self.t.one_or_alt(branches)
        };
        head.extend(value_hole.map(|vh| Sym::T(Term::Hole(vh))));
        head.extend(after);
        head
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
        let (hid, nt) = (
            self.hole_id(name, Lexeme::Free, shape, instance),
            self.t.nt(),
        );
        self.t.prod(nt, inner, Some(hid));
        vec![Sym::Nt(nt)]
    }

    fn shape(&mut self, name: Option<&str>, shape: &SyntaxShape) -> Vec<Sym> {
        match shape.strip_completion() {
            SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text) => match name {
                None => vec![Sym::T(Term::Text)],
                Some(_) => vec![Sym::T(Term::Hole(self.hole_id(
                    name,
                    Lexeme::Free,
                    shape,
                    false,
                )))],
            },
            SyntaxShape::TypeRef(id) if is_sequence_shape(self.catalog, shape) => {
                let target_nt = self.type_alias(*id);
                let (hid, nt) = (self.hole_id(name, Lexeme::Free, shape, false), self.t.nt());
                self.c.holes[hid.index()].of_type = Some(*id);
                self.t.prod(nt, vec![Sym::Nt(target_nt)], Some(hid));
                vec![Sym::Nt(nt)]
            }
            SyntaxShape::Sequence(seq) => {
                let inner = self.spliced_seq(&splice_sequence(self.catalog, seq));
                self.wrap_capture(name, shape, false, inner)
            }
            SyntaxShape::List(inner) if !matches!(inner.as_ref(), SyntaxShape::Any) => {
                let mut item = self.list_item(name, inner);
                let more = std::iter::once(Sym::T(Term::Lit(",".into())))
                    .chain(item.iter().cloned())
                    .collect();
                item.push(Sym::Nt(self.t.make_star(more)));
                item
            }
            SyntaxShape::OneOf(variants) if variants.len() > 1 => {
                let branches: Vec<_> = variants.iter().map(|v| self.shape(name, v)).collect();
                self.t.one_or_alt(branches)
            }
            _ => {
                let lexeme = leaf_lexeme(self.catalog, shape, name);
                vec![Sym::T(Term::Hole(self.hole_id(name, lexeme, shape, false)))]
            }
        }
    }

    /// One item of a list. Each is an instance of the list's values, so that what the items
    /// written give is known and isn't offered again; so is each type a `|` joins.
    fn list_item(&mut self, name: Option<&str>, inner: &SyntaxShape) -> Vec<Sym> {
        if let SyntaxShape::OneOf(variants) = inner
            && variants.len() > 1
        {
            let branches: Vec<_> = (variants.iter())
                .map(|variant| self.list_item(name, variant))
                .collect();
            return self.t.one_or_alt(branches);
        }
        if is_sequence_shape(self.catalog, inner) {
            let raw = self.shape(None, inner);
            self.wrap_capture(name, inner, true, raw)
        } else if !matches!(
            inner.strip_completion(),
            SyntaxShape::SequenceBuiltin(_) | SyntaxShape::List(_)
        ) {
            let lexeme = leaf_lexeme(self.catalog, inner, name);
            vec![Sym::T(Term::Hole(self.hole_id(name, lexeme, inner, true)))]
        } else {
            self.shape(name, inner)
        }
    }

    fn hole_id(
        &mut self,
        name: Option<&str>,
        lexeme: Lexeme,
        shape: &SyntaxShape,
        instance: bool,
    ) -> HoleId {
        let (_, completion) = shape_and_completion(self.catalog, shape);
        let table_column = match &completion {
            Some(Completion::Table(src)) => src.column.as_ref().map(|c| c.item.clone()),
            _ => None,
        };
        let id = HoleId(self.c.holes.len() as u32);
        self.c.holes.push(CompiledHole {
            name: name.map(str::to_owned),
            lexeme,
            shape: shape.clone(),
            scope_keys: self.scope.to_vec(),
            inline: self.inline,
            instance,
            table_column,
            part: self.c.part,
            within: self.c.within.clone(),
            of_type: None,
        });
        id
    }
}

/// What a value of `shape`, which is no sequence, reads as: the words it offers when they are
/// all it can be (a list, a constant table, a boolean), a number, or any text. `name` is the
/// hole's, which a table without a column named is read by.
pub(crate) fn leaf_lexeme(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
    name: Option<&str>,
) -> Lexeme {
    match (
        closed_values(catalog, shape, name),
        shape_and_completion(catalog, shape).0,
    ) {
        (Some((words, folds)), _) => Lexeme::OneOf { words, folds },
        (None, SyntaxShape::Int) => Lexeme::Number { fraction: false },
        (None, SyntaxShape::Float | SyntaxShape::Number) => Lexeme::Number { fraction: true },
        (None, SyntaxShape::Boolean) => Lexeme::OneOf {
            words: vec!["true".into(), "false".into()],
            folds: false,
        },
        _ => Lexeme::Free,
    }
}

/// Whether the word `w` is a number, as `--strict` reads one.
fn is_number_word(w: &str, fraction: bool) -> bool {
    if fraction {
        w.parse::<f64>().is_ok()
    } else {
        w.parse::<i64>().is_ok()
    }
}

/// The values that are all a value of `shape` may be, from a list or a constant table, and
/// whether they are matched without regard to case (`options: {case_sensitive: false}`).
fn closed_values(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
    name: Option<&str>,
) -> Option<(Vec<String>, bool)> {
    match shape_and_completion(catalog, shape).1? {
        Completion::List(words) => Some((list_words(words), false)),
        Completion::Table(src) if let TableRef::Const(val) = &src.table => {
            let column = src.column.as_ref().map(|c| c.item.as_str());
            let values = const_table_values(val, column, name, &src.fixed)?;
            Some((values, crate::table::folds_case(val)))
        }
        _ => None,
    }
}

/// Why a value of `shape`, which is no sequence, isn't one it takes.
pub(crate) enum Unfit {
    /// It is none of the words that are all the value can be.
    Value(Vec<String>),
    Int,
    Number,
}

/// Whether `value` is one `shape` takes, as far as what is declared can tell: one of the words of
/// a list or constant table that are all it can be (by case, unless the table answers as a
/// completer that says otherwise), or a number as it's typed. What a union offers is no bound on
/// what its variants take.
pub(crate) fn unfit_leaf(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
    name: Option<&str>,
    value: &str,
) -> Option<Unfit> {
    if matches!(
        shape_and_completion(catalog, shape).0,
        SyntaxShape::OneOf(_)
    ) {
        return None;
    }
    match leaf_lexeme(catalog, shape, name) {
        Lexeme::OneOf { words, folds }
            if !words
                .iter()
                .any(|w| w.len() == value.len() && begins(value, w, folds)) =>
        {
            Some(Unfit::Value(words))
        }
        Lexeme::Number { fraction } if !is_number_word(value, fraction) => {
            Some(if fraction { Unfit::Number } else { Unfit::Int })
        }
        _ => None,
    }
}

/// The values of a constant table's column that a hole reads, those of its rows the fixed
/// columns keep, or `None` where the table gives none.
fn const_table_values(
    val: &nu_protocol::Value,
    column: Option<&str>,
    hole_name: Option<&str>,
    fixed: &[nu_protocol::FixedColumn],
) -> Option<Vec<String>> {
    let rows = const_table_rows(val, column, hole_name, fixed)?;
    Some(rows.into_iter().map(|(value, _)| value).collect())
}

/// [`const_table_values`], each with what its row's `description` says of it.
pub(crate) fn const_table_rows(
    val: &nu_protocol::Value,
    column: Option<&str>,
    hole_name: Option<&str>,
    fixed: &[nu_protocol::FixedColumn],
) -> Option<Vec<(String, Option<String>)>> {
    let table = Table::from_value(val)?;
    let col = table.resolve_column(column, hole_name)?;
    let mut values: Vec<(String, Option<String>)> = Vec::new();
    for row in table.rows() {
        if fixed
            .iter()
            .all(|f| table.cell(row, &f.column.item) == Some(f.value.item.as_str()))
            && let Some(cell) = table.cell(row, col).filter(|c| !c.is_empty())
            && !values.iter().any(|(v, _)| v == cell)
        {
            let description = table.cell(row, "description").filter(|d| !d.is_empty());
            values.push((cell.to_owned(), description.map(str::to_owned)));
        }
    }
    (!values.is_empty()).then_some(values)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Bind {
    hole: HoleId,
    atom: u32,
    start: u32,
    end: u32,
}

impl Bind {
    fn new(hole: HoleId, atom: usize, start: usize, end: usize) -> Self {
        Self {
            hole,
            atom: atom as u32,
            start: start as u32,
            end: end as u32,
        }
    }
}

/// What the words an item has read bind: a list of an [`Envs`], which keeps each list once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct Env(u32);

/// A list of bindings that is not empty: the list `before` its last, and the last.
struct Bound {
    before: Env,
    bind: Bind,
    len: u32,
}

/// The lists of bindings that the items of a chart carry.
///
/// A list is another with one more binding, and each is kept once: two items that bind the
/// same carry the same [`Env`], and to carry one, to compare two and to add to one cost the
/// same however long they are. An item is made for each way a word may be read, so a list that
/// was copied into each made a long call cost its length again for every item.
#[derive(Default)]
struct Envs {
    /// Every list but the empty one, which is the [`Env`] before the first of them.
    bound: Vec<Bound>,
    ids: HashMap<(Env, Bind), Env>,
}

impl Envs {
    /// `env` with `bind` after its last.
    fn with(&mut self, env: Env, bind: Bind) -> Env {
        let len = self.len(env) as u32 + 1;
        *self.ids.entry((env, bind)).or_insert_with(|| {
            self.bound.push(Bound {
                before: env,
                bind,
                len,
            });
            Env(self.bound.len() as u32)
        })
    }

    fn last(&self, env: Env) -> Option<&Bound> {
        self.bound.get((env.0 as usize).checked_sub(1)?)
    }

    fn len(&self, env: Env) -> usize {
        self.last(env).map_or(0, |last| last.len as usize)
    }

    /// The bindings of `env`, the last of them first.
    fn latest_first(&self, env: Env) -> impl Iterator<Item = Bind> + '_ {
        std::iter::successors(self.last(env), |last| self.last(last.before)).map(|last| last.bind)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Item {
    prod: u32,
    dot: u16,
    origin: u32,
    /// What was bound when the item was predicted, which the item that waits for it binds too.
    inherited: Env,
    wild: Option<u32>,
    env: Env,
}

#[derive(Clone, Copy)]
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
    envs: Envs,
    items: usize,
    wilds: Vec<(usize, Expect, usize)>,
    wild_ids: HashMap<(usize, Expect, usize), u32>,
    /// How many items the chart may hold.
    room: usize,
    /// Whether a word before the cursor that no value fits is taken as its hole's anyway.
    lenient: bool,
    /// Whether a literal that matches where a hole would start claims the place, so that the
    /// hole doesn't start there (`text` yields to `#{` in a tmux format).
    claims: bool,
}

impl<'g, 'i> Chart<'g, 'i> {
    fn len(&self) -> usize {
        self.sets.len() - 1
    }
    fn next_sym(&self, item: &Item) -> Option<&'g Sym> {
        self.t.prods[item.prod as usize].rhs.get(item.dot as usize)
    }

    fn add(&mut self, at: usize, item: Item, link: Link) -> Result<(), Overflow> {
        let set = &mut self.sets[at];
        if set.seen.insert(item) {
            set.items.push(item);
            set.links.push(link);
            self.items += 1;
            if self.items > self.room {
                return Err(Overflow);
            }
        }
        Ok(())
    }

    fn run(&mut self) -> Result<(), Overflow> {
        for &p in &self.t.by_lhs[self.t.start as usize] {
            let item = Item {
                prod: p,
                dot: 0,
                origin: 0,
                inherited: Env::default(),
                wild: None,
                env: Env::default(),
            };
            self.add(0, item, Link::Predicted { parent: None })?;
        }
        for i in 0..=self.len() {
            let mut k = 0;
            loop {
                let mut free = Vec::new();
                while k < self.sets[i].items.len() {
                    let item = self.sets[i].items[k];
                    match self.next_sym(&item) {
                        None => self.complete(i, k, &item)?,
                        Some(&Sym::Nt(nt)) => self.predict(i, k, &item, nt)?,
                        Some(Sym::T(term)) if self.c.free_kind(self.t.mode, term).is_some() => {
                            free.push((k, item, term));
                        }
                        Some(Sym::T(term)) => self.step_term(i, k, &item, term)?,
                    }
                    k += 1;
                }
                if free.is_empty() {
                    break;
                }
                for (fk, item, term) in free {
                    self.step_term(i, fk, &item, term)?;
                }
            }
        }
        Ok(())
    }

    fn step_term(
        &mut self,
        at: usize,
        k: usize,
        item: &Item,
        term: &'g Term,
    ) -> Result<(), Overflow> {
        if at < self.len() {
            let link = Link::Scanned {
                from: at as u32,
                prev: k as u32,
            };
            for (end, binds) in self.matches(at, item, term) {
                let env = binds
                    .into_iter()
                    .fold(item.env, |env, bind| self.envs.with(env, bind));
                self.add(
                    end,
                    Item {
                        dot: item.dot + 1,
                        env,
                        ..*item
                    },
                    link,
                )?;
            }
        }
        self.inject(at, k, item, term)
    }

    fn try_complete(
        &mut self,
        at: usize,
        parent_idx: usize,
        parent: &Item,
        child_idx: usize,
        child: &Item,
    ) -> Result<(), Overflow> {
        if child.inherited != parent.env {
            return Ok(());
        }
        let wild = match (parent.wild, child.wild) {
            (Some(a), Some(b)) if a != b => return Ok(()),
            (a, b) => a.or(b),
        };
        let mut env = child.env;
        if let Some(hole) = self.t.prods[child.prod as usize].capture
            && child.wild.is_none()
            && (child.origin as usize) < at
        {
            env = self
                .envs
                .with(env, Bind::new(hole, 0, child.origin as usize, at));
        }
        let link = Link::Completed {
            parent: parent_idx as u32,
            child: child_idx as u32,
        };
        self.add(
            at,
            Item {
                dot: parent.dot + 1,
                wild,
                env,
                ..*parent
            },
            link,
        )
    }

    fn complete(&mut self, at: usize, k: usize, item: &Item) -> Result<(), Overflow> {
        let (lhs, origin) = (self.t.prods[item.prod as usize].lhs, item.origin as usize);
        if origin == at {
            self.sets[at].done_here.push(k);
        }
        for p in self.sets[origin]
            .waiting
            .get(&lhs)
            .cloned()
            .unwrap_or_default()
        {
            let parent = self.sets[origin].items[p];
            self.try_complete(at, p, &parent, k, item)?;
        }
        Ok(())
    }

    fn predict(&mut self, at: usize, k: usize, item: &Item, nt: u32) -> Result<(), Overflow> {
        self.sets[at].waiting.entry(nt).or_default().push(k);
        for &p in &self.t.by_lhs[nt as usize] {
            let next = Item {
                prod: p,
                dot: 0,
                origin: at as u32,
                inherited: item.env,
                wild: item.wild,
                env: item.env,
            };
            self.add(
                at,
                next,
                Link::Predicted {
                    parent: Some(k as u32),
                },
            )?;
        }
        for di in 0..self.sets[at].done_here.len() {
            let d = self.sets[at].done_here[di];
            if self.t.prods[self.sets[at].items[d].prod as usize].lhs == nt {
                let child = self.sets[at].items[d];
                self.try_complete(at, k, item, d, &child)?;
            }
        }
        Ok(())
    }

    fn stops_for(&self, item: &Item) -> &'g First {
        &self.t.stops[&(item.prod, item.dot)]
    }

    fn structure(&self, at: usize) -> impl Iterator<Item = &'g str> + '_ {
        self.sets[at]
            .items
            .iter()
            .filter_map(move |item| match self.next_sym(item) {
                Some(Sym::T(Term::Lit(s))) => Some(s.as_str()),
                Some(Sym::T(Term::Flag(flag))) => Some(self.c.flag(*flag).spelling.as_str()),
                _ => None,
            })
    }

    fn structure_at(&self, at: usize) -> bool {
        self.claims
            && self
                .structure(at)
                .any(|lit| self.input.match_lit(at, lit, true, false).is_some())
    }

    /// Where a free hole starting at `at` may end. Text (`text`, `name: text`) `reads_on` past a
    /// literal that what follows it doesn't follow; any other value ends at the first.
    fn free_ends(&self, at: usize, item: &Item, reads_on: bool) -> Vec<usize> {
        if self.structure_at(at) {
            return Vec::new();
        }
        let stop = self.stops_for(item);
        let steps: Vec<usize> = match self.input {
            Input::Chars(s) if !s[at..].is_empty() => s[at..]
                .char_indices()
                .skip(1)
                .map(|(i, _)| at + i)
                .chain([s.len()])
                .collect(),
            Input::Chars(_) => Vec::new(),
            Input::Words(ws) => (at + 1..=ws.len()).collect(),
        };
        // Where a literal that follows the hole starts, unless it may join a word. Text ends
        // there only where what follows the literal starts too, and reads on past it elsewhere:
        // `[text (" " k: string@[limit] " " n: int)?]` reads `size > 1`, and stops before
        // ` limit` of `size limit x`. A value ends at the first: `[host: string (":" port:
        // int)?]` doesn't read `web:http`.
        let stops_at = |end: usize| {
            end < self.len()
                && stop.toks.iter().any(|tok| {
                    (self.input.match_lit(end, &tok.text, false, tok.folds)).is_some_and(|after| {
                        !(self.t.joining.contains(&tok.text)
                            && matches!(self.input, Input::Chars(s) if joins_word(s, end, after)))
                            && (!reads_on || self.then_starts(item, tok, after))
                    })
                })
        };
        let mut ends = Vec::new();
        for end in steps {
            let may_end = end == self.len()
                || (stop.mask & F_ANY) != 0
                || match self.input {
                    Input::Chars(s) => {
                        let (rest, typed) = (
                            &s[end..],
                            self.cursor.and_then(|c| self.input.typed_at(end, c)),
                        );
                        (stop.toks.iter()).any(|tok| {
                            (tok.starts(rest)
                                || typed.is_some_and(|t| begins(&tok.text, t, tok.folds)))
                                && !inside_run(s, end, &tok.text)
                        }) || ((stop.mask & F_DIGIT) != 0
                            && rest
                                .starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.'))
                    }
                    Input::Words(ws) => ws[end].is_none_or(|w| {
                        (stop.toks.iter()).any(|tok| tok.text.len() == w.len() && tok.starts(w))
                            || ((stop.mask & F_DIGIT) != 0 && is_number_word(w, true))
                    }),
                };
            if may_end {
                ends.push(end);
            }
            if stops_at(end) {
                break;
            }
        }
        ends
    }

    /// Whether what may follow the literal `tok` after the free text of `item` starts at `at`, or
    /// may yet: the end of the word, or what is typed there, is no reason for text to read on.
    fn then_starts(&self, item: &Item, tok: &Tok, at: usize) -> bool {
        let key = ((item.prod, item.dot), tok.clone());
        let (Some(then), Input::Chars(s)) = (self.t.then.get(&key), self.input) else {
            return true;
        };
        let (rest, typed) = (
            &s[at..],
            self.cursor.and_then(|c| self.input.typed_at(at, c)),
        );
        rest.is_empty()
            || (then.mask & F_ANY) != 0
            || (then.toks.iter())
                .any(|t| t.starts(rest) || typed.is_some_and(|ty| begins(&t.text, ty, t.folds)))
            || ((then.mask & F_DIGIT) != 0
                && rest.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.'))
    }

    fn bind_hole(&self, hole: Option<HoleId>, at: usize, end: usize) -> Vec<Bind> {
        match (hole.filter(|&h| self.c.hole(h).binds()), self.input) {
            (None, _) => Vec::new(),
            (Some(h), Input::Chars(_)) => vec![Bind::new(h, 0, at, end)],
            (Some(h), Input::Words(ws)) => vec![Bind::new(h, at, 0, ws[at].map_or(0, str::len))],
        }
    }

    fn matches(&self, at: usize, item: &Item, term: &Term) -> Vec<(usize, Vec<Bind>)> {
        let one = |h, end: Option<usize>| {
            end.map(|e| (e, self.bind_hole(h, at, e)))
                .into_iter()
                .collect()
        };
        match term {
            Term::Lit(s) => one(None, self.input.match_lit(at, s, true, false)),
            Term::Flag(f) => one(
                None,
                self.input
                    .match_lit(at, &self.c.flag(*f).spelling, true, false),
            ),
            Term::Text => self
                .free_ends(at, item, true)
                .into_iter()
                .map(|e| (e, Vec::new()))
                .collect(),
            Term::Hole(h) => {
                if let Input::Words(ws) = self.input
                    && ws[at].is_none()
                {
                    return one(Some(*h), Some(at + 1));
                }
                match &self.c.hole(*h).lexeme {
                    &Lexeme::Number { fraction } => one(
                        Some(*h),
                        match self.input {
                            Input::Chars(s) => Some(number_len(&s[at..], fraction))
                                .filter(|&len| len > 0)
                                .map(|len| at + len),
                            Input::Words(ws) => ws
                                .get(at)
                                .copied()
                                .flatten()
                                .filter(|w| is_number_word(w, fraction))
                                .map(|_| at + 1),
                        },
                    ),
                    Lexeme::OneOf { words, folds } => {
                        let matched: Vec<_> = (words.iter())
                            .filter_map(|o| {
                                (!o.is_empty())
                                    .then(|| self.input.match_lit(at, o, false, *folds))
                                    .flatten()
                            })
                            .map(|e| (e, self.bind_hole(Some(*h), at, e)))
                            .collect();
                        // A whole word before the cursor that none of the values is, and no part
                        // of the grammar either, is still the hole's: the words after it go on
                        // being read. `--strict` checks the value against the set.
                        match self.input {
                            Input::Words(ws)
                                if self.lenient
                                    && matched.is_empty()
                                    && ws[at].is_some()
                                    && self.cursor.is_none_or(|c| c.at != at)
                                    && !self.structure_at(at) =>
                            {
                                one(Some(*h), Some(at + 1))
                            }
                            _ => matched,
                        }
                    }
                    Lexeme::Free => match self.input {
                        Input::Chars(_) => self
                            .free_ends(at, item, is_text(&self.c.hole(*h).shape))
                            .into_iter()
                            .map(|e| (e, self.bind_hole(Some(*h), at, e)))
                            .collect(),
                        Input::Words(_) => {
                            one(Some(*h), (!self.structure_at(at)).then_some(at + 1))
                        }
                    },
                    Lexeme::Seq(sub) => {
                        let Input::Words(ws) = self.input else {
                            return Vec::new();
                        };
                        if self.c.free_kind(self.t.mode, term) == Some(Granularity::Words)
                            && self.structure_at(at)
                        {
                            return Vec::new();
                        }
                        let Some(inner) = ws[at]
                            .and_then(|w| self.c.parse_table(*sub, Input::Chars(w), None).ok())
                        else {
                            return Vec::new();
                        };
                        // A word before the cursor that doesn't read as its sequence is still the
                        // hole's, as one that is no value of a choice is: what follows is read.
                        if self.lenient
                            && inner.readings.is_empty()
                            && self.cursor.is_none_or(|c| c.at != at)
                            && !self.structure_at(at)
                        {
                            return one(Some(*h), Some(at + 1));
                        }
                        inner
                            .readings
                            .into_iter()
                            .map(|r| {
                                let mut env: Vec<Bind> = r
                                    .bindings
                                    .into_iter()
                                    .map(|b| Bind::new(b.hole, at, b.range.start, b.range.end))
                                    .collect();
                                env.extend(self.bind_hole(Some(*h), at, at + 1));
                                (at + 1, env)
                            })
                            .collect()
                    }
                }
            }
        }
    }

    fn inject(&mut self, at: usize, k: usize, item: &Item, term: &Term) -> Result<(), Overflow> {
        let Some((cursor, typed)) = self
            .cursor
            .filter(|_| item.wild.is_none())
            .and_then(|c| Some((c, self.input.typed_at(at, c)?)))
        else {
            return Ok(());
        };
        let fk = self.c.free_kind(self.t.mode, term);
        if fk == Some(Granularity::Words) && !typed.is_empty() {
            let glued = self.sets[at].items.iter().any(|it| {
                let Some(Sym::T(Term::Hole(h))) = self.next_sym(it) else {
                    return false;
                };
                let Lexeme::Seq(sub) = self.c.hole(*h).lexeme else {
                    return false;
                };
                let lead = self.c.tables[sub.index()]
                    .attached_prefix
                    .as_deref()
                    .or_else(|| self.c.sub_leading_literal(sub));
                lead.is_some_and(|l| typed.starts_with(l) || l.starts_with(typed))
            });
            if glued || self.structure(at).any(|lit| lit.starts_with(typed)) {
                return Ok(());
            }
        }
        // Inside a word, what is typed is matched from its start: a looser match could only
        // drop the literals that place it (`-comm` is no `committerdate`, `lim=1` no `lim=`).
        let from_start = |typed: &str, candidate: &str| candidate.starts_with(typed);
        let fits: &dyn Fn(&str, &str) -> bool = match self.input {
            Input::Chars(_) => &from_start,
            Input::Words(_) => cursor.fits,
        };
        let expect = match term {
            Term::Lit(s) => fits(typed, s).then(|| Expect::Literal(s.clone())),
            Term::Flag(f) => fits(typed, &self.c.flag(*f).spelling).then_some(Expect::Flag(*f)),
            Term::Hole(hole) => {
                let admits = match &self.c.hole(*hole).lexeme {
                    &Lexeme::Number { fraction } => begins_number(typed, fraction),
                    Lexeme::OneOf { words, folds } => words.iter().any(|w| {
                        fits(typed, w)
                            || (*folds
                                && fits(&typed.to_ascii_lowercase(), &w.to_ascii_lowercase()))
                    }),
                    Lexeme::Free if self.t.mode == Granularity::Chars => {
                        let stop = self.stops_for(item);
                        !typed.char_indices().skip(1).any(|(i, _)| {
                            stop.toks.iter().any(|tok| {
                                tok.starts(&typed[i..])
                                    && !(self.t.joining.contains(&tok.text)
                                        && joins_word(typed, i, i + tok.text.len()))
                            })
                        })
                    }
                    Lexeme::Seq(sub) => self.c.tables[sub.index()]
                        .attached_prefix
                        .as_deref()
                        .is_none_or(|pfx| typed.starts_with(pfx)),
                    Lexeme::Free => true,
                };
                admits.then_some(Expect::Hole(*hole))
            }
            Term::Text => None,
        };
        let Some(expect) = expect else { return Ok(()) };

        let ends = match self.input {
            Input::Chars(s) => {
                let after = &s[cursor.at..];
                let mut ends = vec![
                    cursor.at,
                    cursor.at + after.find(|c: char| !is_ident(c)).unwrap_or(after.len()),
                ];
                if fk == Some(Granularity::Chars) {
                    let stop = self.stops_for(item);
                    let next = after
                        .char_indices()
                        .map(|(i, _)| i)
                        .find(|&i| stop.toks.iter().any(|tok| tok.starts(&after[i..])));
                    ends.push(cursor.at + next.unwrap_or(after.len()));
                }
                ends.sort_unstable();
                ends.dedup();
                ends
            }
            Input::Words(_) => vec![cursor.at + 1],
        };
        let link = Link::Wild {
            from: at as u32,
            prev: k as u32,
        };
        for end in ends {
            let key = (at, expect.clone(), end);
            let id = *self.wild_ids.entry(key.clone()).or_insert_with(|| {
                let id = self.wilds.len() as u32;
                self.wilds.push(key);
                id
            });
            self.add(
                end,
                Item {
                    dot: item.dot + 1,
                    wild: Some(id),
                    ..*item
                },
                link,
            )?;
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

    fn collect_readings<'a>(&self, items: impl IntoIterator<Item = &'a Item>) -> Vec<Reading> {
        let mut seen = HashSet::new();
        let mut out: Vec<Reading> = items
            .into_iter()
            .filter(|item| seen.insert(item.env))
            .take(MAX_READINGS)
            .map(|item| {
                let mut bindings: Vec<Binding> = self
                    .envs
                    .latest_first(item.env)
                    .map(|b| Binding {
                        hole: b.hole,
                        atom: b.atom as usize,
                        range: b.start as usize..b.end as usize,
                    })
                    .collect();
                bindings.reverse();
                Reading { bindings }
            })
            .collect();
        out.sort_by_key(|r| Reverse(r.bindings.len()));
        out
    }

    fn derivation(&self) -> Derivation {
        let len = self.len();
        let pick = |at: usize, whole: bool| {
            self.sets[at]
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| {
                    if whole {
                        self.is_whole(it)
                    } else {
                        it.dot > 0 && it.wild.is_none()
                    }
                })
                .max_by_key(|(k, it)| (self.envs.len(it.env), Reverse(*k)))
                .map(|(k, _)| (at, k, whole))
        };
        let Some((end, k, complete)) =
            pick(len, true).or_else(|| (0..=len).rev().find_map(|at| pick(at, false)))
        else {
            return Derivation::default();
        };

        let mut pieces: Vec<(Piece, u32, Option<&'g str>)> = Vec::new();
        let (mut chains, mut instance) = (vec![(end, k, true)], 0u32);
        while let Some((mut set, mut k, spine)) = chains.pop() {
            instance += 1;
            loop {
                let item = &self.sets[set].items[k];
                match self.sets[set].links[k] {
                    Link::Scanned { from, prev } => {
                        let (from, prev) = (from as usize, prev as usize);
                        if let Some(Sym::T(term)) = self.t.prods[item.prod as usize]
                            .rhs
                            .get(usize::from(item.dot) - 1)
                        {
                            let (read, lit) = match term {
                                Term::Lit(s) => (Read::Literal, Some(s.as_str())),
                                Term::Flag(f) => (Read::Flag(*f), None),
                                Term::Hole(h) => (Read::Hole(*h), None),
                                Term::Text => (Read::Text, None),
                            };
                            pieces.push((
                                Piece {
                                    range: from..set,
                                    read,
                                },
                                instance,
                                lit,
                            ));
                        }
                        (set, k) = (from, prev);
                    }
                    Link::Completed { parent, child } => {
                        chains.push((set, child as usize, false));
                        (set, k) = (
                            self.sets[set].items[child as usize].origin as usize,
                            parent as usize,
                        );
                    }
                    Link::Wild { from, prev } => (set, k) = (from as usize, prev as usize),
                    Link::Predicted { parent: Some(p) } if spine && !complete => {
                        (instance, k) = (instance + 1, p as usize)
                    }
                    Link::Predicted { .. } => break,
                }
            }
        }
        pieces.sort_by_key(|(piece, _, _)| piece.range.start);

        let (mut brackets, mut open) = (Vec::new(), HashMap::<u32, Vec<(usize, u8)>>::new());
        for (i, (_, inst, literal)) in pieces.iter().enumerate() {
            let Some(lit) = literal else { continue };
            let stack = open.entry(*inst).or_default();
            if let Some(at) = closing_bracket(lit) {
                let exp = stack.last().map(|&(_, k)| match k {
                    b'(' => b')',
                    b'[' => b']',
                    _ => b'}',
                });
                if exp == Some(lit.as_bytes()[at])
                    && let Some((opened, _)) = stack.pop()
                {
                    brackets.push((opened, i));
                }
            } else if let Some(at) = opening_bracket(lit) {
                stack.push((i, lit.as_bytes()[at]));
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
        let (mut wholes, mut by_wild) = (Vec::new(), HashMap::<u32, Vec<&Item>>::new());
        for item in &last.items {
            match item.wild {
                Some(id) => by_wild.entry(id).or_default().push(item),
                None if self.is_whole(item) => wholes.push(item),
                None => {}
            }
        }
        let mut found: Vec<(usize, Expect, usize, Vec<Reading>)> = Vec::new();
        for (id, (start, expect, end)) in self.wilds.iter().enumerate() {
            let Some(items) = by_wild.get(&(id as u32)) else {
                continue;
            };
            let rs = self.collect_readings(items.iter().copied());
            match found
                .iter_mut()
                .find(|(s, e, _, _)| s == start && e == expect)
            {
                Some(entry) if *end < entry.2 => (entry.2, entry.3) = (*end, rs),
                Some(_) => {}
                None => found.push((*start, expect.clone(), *end, rs)),
            }
        }
        let mut candidates = Vec::with_capacity(found.len());
        for (start, expect, end, readings) in found {
            let (atom, replace) = match (self.input, self.cursor) {
                (Input::Words(ws), Some(cur)) => (cur.at, 0..ws[cur.at].map_or(0, str::len)),
                _ => (0, start..end),
            };
            let nested = match (&expect, self.input, self.cursor) {
                (Expect::Hole(h), Input::Words(ws), Some(cur))
                    if let Lexeme::Seq(sub) = self.c.hole(*h).lexeme =>
                {
                    let word = ws[cur.at].unwrap_or("");
                    let at = word.floor_char_boundary(cur.offset.min(word.len()));
                    Some(Box::new(self.c.parse_table(
                        sub,
                        Input::Chars(word),
                        Some(Cursor { at, ..cur }),
                    )?))
                }
                _ => None,
            };
            candidates.push(Candidate {
                expect,
                atom,
                replace,
                readings,
                nested,
            });
        }
        Ok(Parse {
            complete: !wholes.is_empty(),
            viable: last.items.iter().any(|item| item.wild.is_none()),
            readings: self.collect_readings(wholes),
            candidates,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        TestCatalog, alt_shape, el, grp_el, hole_el, list_shape, lit_el, opt_el, opt_grp, params,
        prefix_fits, rest_hole, seq_shape, sp, spread_el, star_grp, str_hole, switch_el,
        table_shape, tref_el,
    };
    use nu_protocol::{ElementKind, Span, Spanned};

    fn parse_chars(c: &Compiled, text: &str) -> Parse {
        match text.split_once('⌶') {
            Some((b, a)) => c
                .parse(
                    Input::Chars(&format!("{b}{a}")),
                    Some(Cursor {
                        at: b.len(),
                        offset: 0,
                        fits: &prefix_fits,
                    }),
                )
                .expect("ok"),
            None => c.parse(Input::Chars(text), None).expect("ok"),
        }
    }

    fn offered(c: &Compiled, parse: &Parse) -> Vec<String> {
        let mut out: Vec<String> = parse
            .candidates
            .iter()
            .map(|cand| match &cand.expect {
                Expect::Literal(t) => format!("{t:?}@{}..{}", cand.replace.start, cand.replace.end),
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

    /// The values `r` binds, by the names of their holes. Where a `type` is written binds no name.
    fn bound(c: &Compiled, r: &Reading, text: &[&str]) -> Vec<String> {
        r.bindings
            .iter()
            .filter(|b| c.hole(b.hole).of_type.is_none() || c.hole(b.hole).name.is_some())
            .map(|b| {
                format!(
                    "{}={}",
                    c.hole(b.hole).name.as_deref().unwrap_or("_"),
                    &text[b.atom][b.range.clone()]
                )
            })
            .collect()
    }

    #[test]
    fn table_driven_char_and_word_grammars_cover_all_earley_invariants() {
        let mut cat = TestCatalog::default();
        let user_p = cat.add_type(
            1,
            "u",
            seq_shape(vec![opt_grp(vec![str_hole("user"), lit_el("@")])]),
        );
        let port_p = cat.add_type(
            2,
            "p",
            seq_shape(vec![opt_grp(vec![
                lit_el(":"),
                hole_el(Some("port"), SyntaxShape::Int),
            ])]),
        );
        let text_shape = SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text);
        let opt_text = || opt_grp(vec![hole_el(None, text_shape.clone())]);
        let val = nu_protocol::Value::list(
            vec![
                nu_protocol::Value::test_string("http"),
                nu_protocol::Value::test_string("sftp"),
            ],
            Span::unknown(),
        );
        let ssh_s = seq_shape(vec![
            opt_grp(vec![str_hole("user"), lit_el("@")]),
            str_hole("host"),
            opt_grp(vec![lit_el(":"), hole_el(Some("port"), SyntaxShape::Int)]),
        ]);
        let sed_s = seq_shape(vec![
            lit_el("s/"),
            hole_el(None, text_shape.clone()),
            lit_el("/"),
            opt_text(),
            lit_el("/"),
            hole_el(Some("flags"), list_shape(&["g", "i", "p"])),
        ]);
        let url_s = seq_shape(vec![
            hole_el(Some("proto"), table_shape(TableRef::Const(Box::new(val)))),
            lit_el("://"),
            str_hole("host"),
        ]);
        let tgt_s = seq_shape(vec![spread_el(user_p), str_hole("host"), spread_el(port_p)]);
        for (shape, ok, bad, cur, exp_offers, exp_binds) in [
            (
                ssh_s,
                "alice@example:22",
                "alice@example:x",
                "alice@ex⌶",
                &["\":\"@8..8", "host@0..8", "host@6..8"][..],
                &["user=alice", "host=example", "port=22"][..],
            ),
            (
                sed_s,
                "s/a/b/g",
                "s/a/b/x",
                "s/a/b/⌶",
                &["\"/\"@5..6", "flags@6..6"][..],
                &["flags=g"][..],
            ),
            (
                url_s,
                "sftp://box",
                "bogus://box",
                "sf⌶",
                &["proto@0..2"][..],
                &["proto=sftp", "host=box"][..],
            ),
            (
                tgt_s.clone(),
                "user@héllo:8080",
                "user@héllo:xx",
                "al⌶",
                &["\":\"@2..2", "\"@\"@2..2", "host@0..2", "user@0..2"][..],
                &["user=user", "host=héllo", "port=8080"][..],
            ),
        ] {
            let g = Compiled::chars(&cat, &shape, None, &[]);
            let parsed = parse_chars(&g, ok);
            assert!(parsed.complete && !parse_chars(&g, bad).complete);
            assert_eq!(bound(&g, &parsed.readings[0], &[ok]), exp_binds);
            assert_eq!(offered(&g, &parse_chars(&g, cur)), exp_offers);
        }

        let target = Compiled::chars(&cat, &tgt_s, None, &[]);
        let mid = target
            .parse(
                Input::Chars("user@héllo:8080"),
                Some(Cursor {
                    at: 7,
                    offset: 0,
                    fits: &prefix_fits,
                }),
            )
            .expect("mid");
        assert!(offered(&target, &mid).iter().any(|o| o == "host@5..11"));

        let (fmt_id, expr_id) = (TypeAliasId::new(3), TypeAliasId::new(4));
        let text_el = hole_el(None, SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text));
        cat.add_type(
            3,
            "tmux-format",
            seq_shape(vec![star_grp(vec![
                vec![text_el],
                vec![lit_el("#{"), tref_el(expr_id), lit_el("}")],
            ])]),
        );
        let cmp_op = grp_el(Repeat::Once, vec![vec![lit_el("==")], vec![lit_el("!=")]]);
        cat.add_type(
            4,
            "tmux-expr",
            alt_shape(vec![
                vec![str_hole("variable")],
                vec![lit_el("#{"), tref_el(expr_id), lit_el("}")],
                vec![
                    lit_el("?"),
                    tref_el(expr_id),
                    lit_el(","),
                    tref_el(fmt_id),
                    lit_el(","),
                    tref_el(fmt_id),
                ],
                vec![
                    cmp_op,
                    lit_el(":"),
                    tref_el(expr_id),
                    lit_el(","),
                    tref_el(expr_id),
                ],
            ]),
        );
        let tmux = Compiled::for_shape(
            &cat,
            &SyntaxShape::TypeRef(fmt_id),
            None,
            &[],
            false,
            Granularity::Chars,
        );
        let t_in = "#{?#{==:#{pane_current_command},vim},a,b}";
        assert_eq!(
            bound(&tmux, &parse_chars(&tmux, t_in).readings[0], &[t_in]),
            ["variable=pane_current_command", "variable=vim"]
        );
        assert!(
            offered(&tmux, &parse_chars(&tmux, "#{?#{==:#{pane_cur⌶"))
                .contains(&"variable@10..18".into())
        );
        // What a parse does is counted, and is the same each time: one that is let to do as
        // much is read, and one that is let to do less is not, and leaves nothing to be done.
        let mut work = Work::of(MAX_ITEMS);
        let derived = tmux.derive(Input::Chars(t_in), &mut work).expect("derive");
        assert_eq!(derived.brackets.len(), 3);
        let done = MAX_ITEMS - work.0;
        let (mut enough, mut short) = (Work::of(done), Work::of(done - 1));
        assert!(tmux.derive(Input::Chars(t_in), &mut enough).is_ok() && enough.is_spent());
        assert!(tmux.derive(Input::Chars(t_in), &mut short).is_err() && short.is_spent());

        let base = cat.add_type(
            10,
            "base-flags",
            params(seq_shape(vec![switch_el("--shared", None)])),
        );
        let left = cat.add_type(
            11,
            "left-flags",
            params(alt_shape(vec![
                vec![spread_el(base)],
                vec![switch_el("--left", None)],
            ])),
        );
        let right = cat.add_type(
            12,
            "right-flags",
            params(alt_shape(vec![
                vec![spread_el(base)],
                vec![switch_el("--right", None)],
            ])),
        );
        let (cyc_a, cyc_b) = (TypeAliasId::new(13), TypeAliasId::new(14));
        cat.add_type(
            13,
            "cyc-a",
            params(seq_shape(vec![
                spread_el(cyc_b),
                switch_el("--cyc-a", None),
            ])),
        );
        cat.add_type(
            14,
            "cyc-b",
            params(seq_shape(vec![
                spread_el(cyc_a),
                switch_el("--cyc-b", None),
            ])),
        );
        let root = cat.add_type(
            15,
            "diamond",
            params(seq_shape(vec![star_grp(vec![
                vec![spread_el(left)],
                vec![spread_el(right)],
                vec![spread_el(cyc_a)],
            ])])),
        );
        let cw = Compiled::for_words(
            &cat,
            &[rest_hole("expr", SyntaxShape::TypeRef(root))],
            &[],
            false,
        );
        let wp = cw
            .parse(
                Input::Words(&[Some("--left"), Some("--")]),
                Some(Cursor {
                    at: 1,
                    offset: 2,
                    fits: &prefix_fits,
                }),
            )
            .expect("words");
        assert_eq!(
            offered(&cw, &wp),
            ["--cyc-b", "--left", "--right", "--shared"]
        );
        let lf = wp
            .candidates
            .iter()
            .find_map(|c| match c.expect {
                Expect::Flag(f) if cw.flag(f).spelling == "--left" => Some(cw.flag(f)),
                _ => None,
            })
            .expect("left");
        assert_eq!(lf.group_title.as_deref(), Some("left flags"));
        assert!(
            cw.parse(Input::Words(&[Some("--cyc-b"), Some("--cyc-a")]), None)
                .expect("cycle")
                .complete
        );

        // Word-level `--flag=val`, `--flag=` (empty), and `--color[=]: T` optional-attached.
        let opt_att_spec = FlagSpec {
            spelling: vec![SpellingPart::Text(sp("--color".into()))],
            span: Span::unknown(),
            quoted: false,
            short: None,
            aliases: Vec::new(),
            negation: None,
            optional: Some(Spanned {
                item: OptionalValue::Attached,
                span: Span::unknown(),
            }),
            repeatable: None,
            value: FlagValue::Value(sp(list_shape(&["auto", "always", "never"]))),
            ends_options: None,
        };
        let expr_tid = cat.add_type(
            20,
            "find-expr",
            params(seq_shape(vec![star_grp(vec![
                vec![opt_el("--type", Some('t'), list_shape(&["f", "d"]))],
                vec![el(ElementKind::Flag(Box::new(opt_att_spec)))],
                vec![switch_el("--print", None)],
            ])])),
        );
        let holes = [rest_hole("e", SyntaxShape::TypeRef(expr_tid))];
        let gw = Compiled::for_words(&cat, &holes, &[], false);
        for ok_words in [
            &[Some("--type=f"), Some("--print")][..],
            &[Some("-t=d"), Some("--print")],
            &[Some("--type="), Some("--print")],
            &[Some("--color"), Some("--print")],
            &[Some("--color=always"), Some("--print")],
        ] {
            let parsed = gw.parse(Input::Words(ok_words), None).expect("parse");
            assert!(parsed.complete, "{ok_words:?}");
        }
        assert!(
            !gw.parse(Input::Words(&[Some("--type=bad")]), None)
                .expect("bad")
                .complete
        );
        let cur_eq = gw
            .parse(
                Input::Words(&[Some("--type=")]),
                Some(Cursor {
                    at: 0,
                    offset: 7,
                    fits: &prefix_fits,
                }),
            )
            .expect("cur_eq");
        assert!(cur_eq.candidates.iter().any(|c| c.nested.is_some()));
        let cur_flag = gw
            .parse(
                Input::Words(&[Some("--ty")]),
                Some(Cursor {
                    at: 0,
                    offset: 4,
                    fits: &prefix_fits,
                }),
            )
            .expect("cur_flag");
        assert_eq!(offered(&gw, &cur_flag), ["--type"]);
    }
}
