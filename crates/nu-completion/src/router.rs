//! World-scoped relations, inventory, and the unified declarative completion router.
//!
//! One router produces a structured [`Answer`] used both for live completions and for
//! `completion why` / `completion preview` / `completion check`.

use crate::{
    grammar::{Alphabet, Grammar, Pool},
    scan::{Kind, Scan, is_dashed, spelling_of},
    script::{Quoting, encode_for_quoting, split_simple_command},
    spec::{Domain, Lookup, Mount, Provider, RuleKind, SlotKind, Spec},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    ops::Range,
    sync::{Arc, PoisonError, RwLock},
};

pub const MAX_ROWS: usize = 4096;
pub const MAX_VALUES: usize = 1024;
pub const MAX_WORD: usize = 256;
/// The most options a typed name may mean for their values to be offered with it.
const MAX_JOINED_OPTIONS: usize = 3;
const MAX_DEPTH: usize = 8;

// --- Relations, Worlds & Inventory ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelationError {
    Revision,
    Keys,
    Rows,
    Row(usize),
    Duplicate(usize),
}

impl fmt::Display for RelationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Revision => f.write_str("relation revision must be a non-empty word"),
            Self::Keys => f.write_str("relation keys must be distinct non-empty words"),
            Self::Rows => write!(f, "relation exceeds {MAX_ROWS} rows"),
            Self::Row(r) => write!(f, "invalid row {r}"),
            Self::Duplicate(r) => write!(f, "duplicate key at row {r}"),
        }
    }
}

impl std::error::Error for RelationError {}

fn is_word(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_WORD && !s.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    revision: String,
    keys: Vec<String>,
    rows: BTreeMap<Vec<String>, Vec<String>>,
}

impl Relation {
    pub fn new(
        revision: impl Into<String>,
        keys: Vec<String>,
        rows: impl IntoIterator<Item = (Vec<String>, Vec<String>)>,
    ) -> Result<Self, RelationError> {
        let revision = revision.into();
        if !is_word(&revision) {
            return Err(RelationError::Revision);
        }
        let distinct = keys
            .iter()
            .enumerate()
            .all(|(i, k)| is_word(k) && !keys[..i].contains(k));
        if keys.len() > crate::spec::MAX_INPUTS || !distinct {
            return Err(RelationError::Keys);
        }
        let mut map = BTreeMap::new();
        for (i, (k, vs)) in rows.into_iter().enumerate() {
            if i == MAX_ROWS {
                return Err(RelationError::Rows);
            }
            if k.len() != keys.len()
                || vs.len() > MAX_VALUES
                || !k.iter().all(|s| is_word(s))
                || !vs.iter().all(|s| is_word(s))
            {
                return Err(RelationError::Row(i));
            }
            if map.insert(k, vs).is_some() {
                return Err(RelationError::Duplicate(i));
            }
        }
        Ok(Self {
            revision,
            keys,
            rows: map,
        })
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn row(&self, key: &[&str]) -> Option<&[String]> {
        let k: Vec<String> = key.iter().map(|s| (*s).to_owned()).collect();
        self.rows.get(&k).map(Vec::as_slice)
    }

    pub fn rows(&self) -> impl Iterator<Item = (&[String], &[String])> {
        self.rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum World {
    #[default]
    Local,
    Named(String),
}

impl fmt::Display for World {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::Named(n) => f.write_str(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found<'a> {
    Known(&'a Relation),
    Missing,
    Denied,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Known(World),
    Denied,
    Unresolved,
    Ambiguous(Vec<World>),
}

#[derive(Debug, Default, Clone)]
pub struct Published {
    pub generation: u64,
    pub relations: HashMap<(World, String), Arc<Relation>>,
    pub admissions: HashMap<String, Admission>,
}

/// Thread-safe shared inventory of published relations and admitted worlds.
#[derive(Default, Clone)]
pub struct Inventory(Arc<RwLock<Published>>);

impl fmt::Debug for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Inventory").finish_non_exhaustive()
    }
}

impl Inventory {
    pub fn publish(&self, world: World, name: String, relation: Relation) -> u64 {
        let mut guard = self.0.write().unwrap_or_else(PoisonError::into_inner);
        guard.relations.insert((world, name), Arc::new(relation));
        guard.generation += 1;
        guard.generation
    }

    pub fn admit(&self, destination: String, admission: Admission) -> u64 {
        let mut guard = self.0.write().unwrap_or_else(PoisonError::into_inner);
        guard.admissions.insert(destination, admission);
        guard.generation += 1;
        guard.generation
    }

    pub fn withdraw(&self, world: &World, name: &str) -> bool {
        let mut guard = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let removed = guard
            .relations
            .remove(&(world.clone(), name.to_owned()))
            .is_some();
        if removed {
            guard.generation += 1;
        }
        removed
    }

    pub fn snapshot(&self) -> Published {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn generation(&self) -> u64 {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .generation
    }
}

pub trait Catalog {
    fn family(&self, head: &str) -> Vec<&Spec>;
    fn relation(&self, world: &World, name: &str) -> Found<'_>;
    fn world(&self, destination: &str) -> Admission;
    /// Evaluate a dynamic Nushell provider (`by command`) in the local world, with the inputs the
    /// call gives and what it is `asked`.
    fn provide(
        &self,
        _command: &str,
        _inputs: &[(String, String)],
        _asked: &Asked<'_>,
    ) -> Option<Vec<(String, Option<String>)>> {
        None
    }
    /// Whether the provider `command` narrows what it offers against the typed text itself, as
    /// one that is handed it may: substring or fuzzy, rather than the router's prefix match.
    fn narrows(&self, _command: &str) -> bool {
        false
    }
    /// Supply built-in host system values (`users`, `groups`, `processes`, `pids`, `signals`,
    /// `env`, `env-assign`, `hosts`) without adding OS dependencies to `nu-completion`.
    fn system(&self, _kind: &str, _world: &World) -> Option<Vec<(String, Option<String>)>> {
        None
    }
}

/// What a provider is asked besides its inputs: what is typed and the call it is typed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked<'a> {
    /// The text typed before the cursor in the part of the word being completed.
    pub typed: &'a str,
    /// The words of the call up to the cursor, the last one the word being completed as typed
    /// so far.
    pub words: Vec<&'a str>,
    /// Where the part of the word being completed is in the line.
    pub span: Range<usize>,
    /// The directory the call runs in when it names one (`git -C dir`), as written.
    pub cwd: Option<&'a str>,
}

impl<'a> Asked<'a> {
    /// What is asked at `hole`, where `typed` is typed in `range` of the word.
    fn at(atoms: &[Atom<'a>], hole: usize, range: Range<usize>, typed: &'a str) -> Self {
        let mut words: Vec<&'a str> = atoms[..hole].iter().map(|a| a.text.unwrap_or("")).collect();
        let word = atoms[hole].text.unwrap_or("");
        let end = (range.start + typed.len()).min(word.len());
        words.push(word.get(..word.floor_char_boundary(end)).unwrap_or(""));
        Self {
            typed,
            words,
            span: sub_range(&atoms[hole], range),
            cwd: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Unpublished;

impl Catalog for Unpublished {
    fn family(&self, _: &str) -> Vec<&Spec> {
        Vec::new()
    }
    fn relation(&self, _: &World, _: &str) -> Found<'_> {
        Found::Missing
    }
    fn world(&self, _: &str) -> Admission {
        Admission::Unresolved
    }
}

// --- Input Atom & Output Answer ---

/// One word of a call passed to [`Router::answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom<'a> {
    /// Decoded literal text, or `None` for dynamic expressions / spreads.
    pub text: Option<&'a str>,
    /// True if this atom is a `...spread`.
    pub spread: bool,
    /// Document byte range of this atom (empty range at cursor for a trailing gap).
    pub span: Range<usize>,
    /// Inner writable range (excluding surrounding quotes) when uniformly quoted or bare.
    pub inner: Option<Range<usize>>,
    /// Quote style of this atom for safe sub-word editing.
    pub quoting: Quoting,
}

impl<'a> Atom<'a> {
    pub fn bare(text: &'a str, span: Range<usize>) -> Self {
        Self {
            text: Some(text),
            spread: false,
            inner: Some(span.clone()),
            span,
            quoting: Quoting::Bare,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Part {
    Call,
    Dispatch,
    OptionName,
    Positional,
    Value,
    Capture(String),
    Terminator,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Call => f.write_str("call"),
            Self::Dispatch => f.write_str("dispatch"),
            Self::OptionName => f.write_str("option-name"),
            Self::Positional => f.write_str("positional"),
            Self::Value => f.write_str("value"),
            Self::Capture(c) => f.write_str(c),
            Self::Terminator => f.write_str("terminator"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Owner {
    pub key: Vec<String>,
    pub part: Part,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub value: String,
    pub insert: String,
    pub replace: Range<usize>,
    pub description: Option<String>,
    pub kind: Part,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Blocked {
        candidate: String,
        rule: RuleKind,
        other: String,
    },
    AlreadyGiven(String),
    MissingObligation(RuleKind, Vec<String>),
    Spent {
        candidate: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Witness {
    pub relation: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deferred {
    Paths {
        dirs: bool,
        replace: Range<usize>,
        cwd: Option<String>,
    },
    Fallback,
    CommandLine {
        from_atom: usize,
        byte_start: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Offered,
    Text,
    Deferred(Deferred),
    Empty(&'static str),
    Opaque(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub owner: Owner,
    pub replace: Option<Range<usize>>,
    pub witness: Option<Witness>,
    pub notes: Vec<Note>,
    pub offers: Vec<Offer>,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub sections: Vec<Section>,
}

impl Answer {
    pub fn is_owned(&self) -> bool {
        !self.sections.is_empty()
    }

    pub fn offers(&self) -> impl Iterator<Item = (&Owner, &Offer)> {
        self.sections
            .iter()
            .flat_map(|s| s.offers.iter().map(move |o| (&s.owner, o)))
    }

    pub fn deferred(&self) -> Option<&Deferred> {
        self.sections.iter().find_map(|s| match &s.verdict {
            Verdict::Deferred(d) => Some(d),
            _ => None,
        })
    }

    /// Format structured evidence lines for `completion why` and `completion preview`.
    pub fn lines(&self, text: &str) -> Vec<String> {
        use std::fmt::Write as _;
        let mut out = Vec::new();
        for s in &self.sections {
            let key = s.owner.key.join("/");
            let mut head = format!("owner={key}/{}", s.owner.part);
            if let Some(r) = &s.replace {
                let _ = write!(head, " range={}..{}", r.start, r.end);
            }
            match &s.verdict {
                Verdict::Text => head.push_str(" result=text"),
                Verdict::Deferred(Deferred::Paths { dirs: true, .. }) => {
                    head.push_str(" defer=dir")
                }
                Verdict::Deferred(Deferred::Paths { dirs: false, .. }) => {
                    head.push_str(" defer=path")
                }
                Verdict::Deferred(Deferred::Fallback) => head.push_str(" defer=fallback"),
                Verdict::Deferred(Deferred::CommandLine { .. }) => {
                    head.push_str(" defer=command-line")
                }
                Verdict::Empty(why) => {
                    let _ = write!(head, " result=empty reason={why}");
                }
                Verdict::Opaque(why) => {
                    let _ = write!(head, " result=opaque reason={why}");
                }
                Verdict::Offered => {}
            }
            out.push(head);
            if let Some(w) = &s.witness {
                out.push(format!(
                    "witness relation={} status={}",
                    w.relation, w.status
                ));
            }
            for note in &s.notes {
                match note {
                    Note::Blocked {
                        candidate,
                        rule,
                        other,
                    } => {
                        out.push(format!("blocked={candidate} rule={rule}({other})"));
                    }
                    Note::AlreadyGiven(c) => out.push(format!("already-given={c}")),
                    Note::MissingObligation(r, g) => {
                        out.push(format!("pending={r}({})", g.join(",")));
                    }
                    Note::Spent { candidate } => out.push(format!("spent={candidate}")),
                }
            }
            for offer in &s.offers {
                let mut edited = text.to_owned();
                if offer.replace.start <= offer.replace.end && offer.replace.end <= edited.len() {
                    edited.replace_range(offer.replace.clone(), &offer.insert);
                }
                out.push(format!("offer={} edited={:?}", offer.value, edited));
            }
        }
        out
    }
}

// --- Router ---

pub struct Router<'a> {
    pub catalog: &'a dyn Catalog,
    pub world: &'a World,
}

impl<'a> Router<'a> {
    /// Route a call represented by `atoms` with the cursor inside atom `hole` at decoded offset
    /// `typed_in_hole`.
    pub fn answer(
        &self,
        atoms: &[Atom<'_>],
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Answer {
        let mut sections = Vec::new();
        self.route_call(atoms, 0, hole, typed_in_hole, fits, 0, &mut sections);
        Answer { sections }
    }

    /// Answer a single known spec directly (used for native Nushell commands lowered via `spec_of`).
    pub fn answer_spec(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        from: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Answer {
        let words: Vec<Option<&str>> = atoms.iter().map(|a| a.text).collect();
        let spreads: Vec<bool> = atoms.iter().map(|a| a.spread).collect();
        let scan = Scan::of(spec, &words, &spreads, from, hole);
        let mut sections = Vec::new();
        self.answer_site(
            spec,
            atoms,
            &words,
            &scan,
            hole,
            typed_in_hole,
            &BTreeSet::new(),
            None,
            fits,
            0,
            &mut sections,
        );
        Answer { sections }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_call(
        &self,
        atoms: &[Atom<'_>],
        base: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        if depth >= MAX_DEPTH || hole <= base || hole >= atoms.len() {
            return;
        }
        let words: Vec<Option<&str>> = atoms.iter().map(|a| a.text).collect();
        let spreads: Vec<bool> = atoms.iter().map(|a| a.spread).collect();
        let Some(head) = words[base] else { return };
        let family = self.catalog.family(head);
        if family.is_empty() {
            return;
        }

        // Skip leading global options belonging to the root spec (`git -C /repo switch ...`,
        // `tmux -L sock kill-pane ...`, `virsh -c uri start ...`) to find where subcommand
        // routing begins!
        let root_spec = family.iter().copied().find(|s| s.route().len() == 1);
        let mut sub_start = base + 1;
        let mut root_cwd: Option<&str> = None;
        let mut root_claims_hole = false;
        if let Some(root) = root_spec {
            let root_scan = Scan::of(root, &words, &spreads, base + 1, hole);
            root_claims_hole = root_scan.pending.is_some()
                || root_scan.events.iter().any(|ev| {
                    ev.atom == hole
                        && matches!(ev.kind, Kind::Operand { .. } | Kind::Attached { .. })
                });
            // Advance past leading options & their operands that precede the first positional.
            for ev in &root_scan.events {
                if ev.atom >= hole {
                    break;
                }
                match ev.kind {
                    Kind::Option { .. } | Kind::Attached { .. } | Kind::Operand { .. } => {
                        sub_start = sub_start.max(ev.atom + 1);
                    }
                    _ => break,
                }
            }
            root_cwd = root
                .slots()
                .iter()
                .enumerate()
                .rev()
                .find(|(_, sl)| sl.cwd)
                .and_then(|(s, _)| bound_slot_value(&words, &root_scan, s, hole));
        }

        // Past the options a call of `route` gives before its next word, from `from`: a
        // subcommand may follow its parent's options (`git config -f x.cfg get`).
        let past_options = |route: &[String], from: usize| -> usize {
            let Some(parent) = family.iter().find(|s| s.route() == route) else {
                return from;
            };
            let mut next = from;
            for ev in &Scan::of(parent, &words, &spreads, from, hole).events {
                if ev.atom >= hole {
                    break;
                }
                match ev.kind {
                    Kind::Option { .. } | Kind::Attached { .. } | Kind::Operand { .. } => {
                        next = next.max(ev.atom + 1);
                    }
                    _ => break,
                }
            }
            next
        };
        // How many words of `spec`'s route the call gives before `hole` (with `head` as word 0),
        // and where the next one would be.
        let matched = |spec: &Spec| -> (usize, usize) {
            let r = spec.route();
            if r.is_empty() {
                return (0, sub_start);
            }
            let (mut m, mut next) = (1, sub_start);
            for (k, word) in r.iter().enumerate().skip(1) {
                if next < hole && words.get(next).copied().flatten() == Some(word.as_str()) {
                    m += 1;
                    next = past_options(&r[..=k], next + 1);
                } else {
                    break;
                }
            }
            (m, next)
        };

        let hole_text = words[hole].unwrap_or("");
        let typed = &hole_text[..hole_text.floor_char_boundary(typed_in_hole.min(hole_text.len()))];

        // Subcommand selectors valid right at `hole`.
        let mut selectors: BTreeSet<&str> = BTreeSet::new();
        if hole >= sub_start {
            for spec in &family {
                let (m, next) = matched(spec);
                if spec.route().len() > m && next == hole {
                    selectors.insert(spec.route()[m].as_str());
                }
            }
        }
        if !root_claims_hole && !selectors.is_empty() && !is_dashed(typed) && typed != "-" {
            let mut key = vec![head.to_owned()];
            for w in words.iter().take(hole).skip(sub_start).flatten() {
                key.push((*w).to_owned());
            }
            let replace = atoms[hole].span.clone();
            let mut section = Section {
                owner: Owner {
                    key,
                    part: Part::Dispatch,
                },
                replace: Some(replace.clone()),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Offered,
            };
            for &sel in &selectors {
                if fits(typed, sel) {
                    section.offers.push(Offer {
                        value: sel.to_owned(),
                        insert: sel.to_owned(),
                        replace: replace.clone(),
                        description: None,
                        kind: Part::Dispatch,
                    });
                }
            }
            if !section.offers.is_empty() {
                sections.push(section);
            }
        }

        // Longest fully committed spec whose route matches before `hole`.
        let committed = family
            .iter()
            .copied()
            .filter(|s| matched(s).0 == s.route().len())
            .max_by_key(|s| s.route().len());

        if let Some(spec) = committed {
            // Right after the last word of the route, which the parents' options may have moved.
            let scan_from = if spec.route().len() == 1 {
                base + 1
            } else {
                let route = spec.route();
                let mut at = sub_start;
                for k in 1..route.len() - 1 {
                    at = past_options(&route[..=k], at + 1);
                }
                at + 1
            };
            let scan = Scan::of(spec, &words, &spreads, scan_from, hole);
            self.answer_site(
                spec,
                atoms,
                &words,
                &scan,
                hole,
                typed_in_hole,
                &selectors,
                root_cwd,
                fits,
                depth,
                sections,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_site(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        hole: usize,
        typed_in_hole: usize,
        selectors: &BTreeSet<&str>,
        inherited_cwd: Option<&str>,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        let value = words[hole].unwrap_or("");
        let at = typed_in_hole.min(value.len());
        let whole = 0..value.len();
        let ev = scan.at(hole, at).cloned();
        match ev.map(|e| (e.kind, e.sub)) {
            Some((Kind::Tail { slot }, _)) => {
                // `sudo`/`env`: if the cursor is right on the first word of the command tail and
                // typing `-`, offer wrapper options when options are still allowed.
                if value == "-" && scan.options_allowed_at_hole {
                    self.answer_options(spec, atoms, scan, hole, at, fits, sections);
                } else {
                    self.answer_tail(
                        spec,
                        atoms,
                        words,
                        scan,
                        slot,
                        hole,
                        typed_in_hole,
                        fits,
                        depth,
                        sections,
                    );
                }
            }
            Some((Kind::Assignment, _)) => {
                if let Some(items) = self.catalog.system("env-assign", self.world) {
                    let end = value.floor_char_boundary(at.min(value.len()));
                    let typed = &value[..end];
                    let mut section = Section {
                        owner: Owner {
                            key: spec.route().to_vec(),
                            part: Part::Value,
                        },
                        replace: Some(atoms[hole].span.clone()),
                        witness: None,
                        notes: Vec::new(),
                        offers: Vec::new(),
                        verdict: Verdict::Offered,
                    };
                    for (cand, desc) in items {
                        if fits(typed, &cand) {
                            push_offer(
                                &mut section,
                                &atoms[hole],
                                &whole,
                                &cand,
                                desc,
                                Part::Value,
                            );
                        }
                    }
                    if section.offers.is_empty() {
                        section.verdict = Verdict::Empty("no-match");
                    }
                    sections.push(section);
                }
            }
            Some((Kind::Body { slot }, _)) => {
                self.answer_body(
                    spec,
                    atoms,
                    words,
                    scan,
                    slot,
                    hole,
                    typed_in_hole,
                    fits,
                    depth,
                    sections,
                );
            }
            Some((Kind::Operand { slot }, _)) => {
                self.answer_value(
                    spec,
                    atoms,
                    words,
                    scan,
                    slot,
                    whole,
                    Part::Value,
                    hole,
                    at,
                    &BTreeSet::new(),
                    inherited_cwd,
                    fits,
                    sections,
                );
            }
            Some((Kind::Attached { slot }, sub)) => {
                self.answer_value(
                    spec,
                    atoms,
                    words,
                    scan,
                    slot,
                    sub,
                    Part::Value,
                    hole,
                    at,
                    &BTreeSet::new(),
                    inherited_cwd,
                    fits,
                    sections,
                );
            }
            Some((Kind::Positional { slot: Some(slot) }, _)) => {
                if value == "-" && scan.options_allowed_at_hole {
                    self.answer_options(spec, atoms, scan, hole, at, fits, sections);
                } else {
                    self.answer_value(
                        spec,
                        atoms,
                        words,
                        scan,
                        slot,
                        whole,
                        Part::Positional,
                        hole,
                        at,
                        selectors,
                        inherited_cwd,
                        fits,
                        sections,
                    );
                }
            }
            Some((Kind::Option { .. } | Kind::Name, _)) => {
                self.answer_options(spec, atoms, scan, hole, at, fits, sections);
                self.answer_dashed_by_provider(
                    spec,
                    atoms,
                    words,
                    scan,
                    hole,
                    at,
                    inherited_cwd,
                    fits,
                    sections,
                );
            }
            Some((Kind::Unproved, _)) if is_dashed(value) => {
                self.answer_options(spec, atoms, scan, hole, at, fits, sections);
                self.answer_dashed_by_provider(
                    spec,
                    atoms,
                    words,
                    scan,
                    hole,
                    at,
                    inherited_cwd,
                    fits,
                    sections,
                );
            }
            Some((Kind::Unproved, _)) => {
                sections.push(Section {
                    owner: Owner {
                        key: spec.route().to_vec(),
                        part: Part::Call,
                    },
                    replace: None,
                    witness: None,
                    notes: Vec::new(),
                    offers: Vec::new(),
                    verdict: Verdict::Opaque("unproved-preceding-word".into()),
                });
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_options(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        scan: &Scan,
        hole: usize,
        at: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        sections: &mut Vec<Section>,
    ) {
        let value = atoms[hole].text.unwrap_or("");
        let name_end = spelling_of(value).len();
        let typed = &value[..value.floor_char_boundary(at.min(name_end))];
        let replace = sub_range(&atoms[hole], 0..name_end);

        // Options already present before/around `hole` (excluding the option currently being edited).
        let written: Vec<usize> = scan
            .events
            .iter()
            .filter(|e| e.atom != hole)
            .filter_map(|e| match e.kind {
                Kind::Option { slot } => Some(slot),
                _ => None,
            })
            .collect();
        let standing = spec.standing(&written);

        let mut section = Section {
            owner: Owner {
                key: spec.route().to_vec(),
                part: Part::OptionName,
            },
            replace: Some(replace.clone()),
            witness: None,
            notes: standing
                .missing
                .iter()
                .map(|(r, g)| {
                    Note::MissingObligation(*r, g.iter().map(|s| (*s).to_owned()).collect())
                })
                .collect(),
            offers: Vec::new(),
            verdict: Verdict::Offered,
        };

        let mut offered_any = false;
        // The options offered that take a value, which a bare name may be written with.
        let mut valued: Vec<(usize, &str)> = Vec::new();
        for (idx, slot) in spec.slots().iter().enumerate() {
            if slot.kind != SlotKind::Option {
                continue;
            }
            let single_use = slot.once
                || spec.rules().iter().any(|r| {
                    matches!(
                        r.kind,
                        RuleKind::AtMostOne | RuleKind::ExactlyOne | RuleKind::Terminal
                    ) && r.group.contains(&idx)
                });
            if single_use && written.contains(&idx) {
                section.notes.push(Note::AlreadyGiven(slot.name.clone()));
                continue;
            }
            if let Some((rule, other)) = spec.blocked_by(&written, idx) {
                section.notes.push(Note::Blocked {
                    candidate: slot.name.clone(),
                    rule,
                    other: other.to_owned(),
                });
                continue;
            }
            // Match either long (`--foo`) or short (`-f`): a lone `-` starts either, so both are
            // offered; past it, the first spelling that fits, long before short.
            let spellings = [Some(slot.name.as_str()), slot.short.as_deref()];
            let mut fitting = spellings.into_iter().flatten().filter(|s| {
                if typed.starts_with("--") {
                    s.starts_with("--") && fits(typed, s)
                } else {
                    typed == "-" || fits(typed, s)
                }
            });
            let chosen: Vec<&str> = match typed {
                "-" => fitting.collect(),
                _ => fitting.next().into_iter().collect(),
            };
            for spelling in chosen {
                if slot.takes_value() {
                    valued.push((idx, spelling));
                }
                offered_any = true;
                section.offers.push(Offer {
                    value: spelling.to_owned(),
                    insert: spelling.to_owned(),
                    replace: replace.clone(),
                    description: slot.description.clone(),
                    kind: Part::OptionName,
                });
            }
        }
        // A name typed far enough to say which option is meant offers its values written with
        // it (`--pre` → `--pretty=oneline`, `-X` → `-Xtheirs`), as long as few options are meant.
        let lexing = &spec.profile().lexing;
        let joined: Vec<(usize, &str, &str)> = (valued.into_iter())
            .filter_map(|(idx, spelling)| match spelling.starts_with("--") {
                true => (lexing.long_equals && typed.len() > 2).then_some((idx, spelling, "=")),
                false => (lexing.clusters && spelling == typed).then_some((idx, spelling, "")),
            })
            .collect();
        if joined.len() <= MAX_JOINED_OPTIONS {
            for (idx, spelling, joiner) in joined {
                let described = spec.slots()[idx].description.clone();
                for (value, description) in self.option_values(spec, atoms, scan, idx, hole) {
                    let form = format!("{spelling}{joiner}{value}");
                    if fits(typed, &form) {
                        let description = description.or_else(|| described.clone());
                        push_offer(
                            &mut section,
                            &atoms[hole],
                            &(0..name_end),
                            &form,
                            description,
                            Part::OptionName,
                        );
                        offered_any = true;
                    }
                }
            }
        }
        if !offered_any && section.notes.is_empty() {
            section.verdict = Verdict::Empty("no-match");
        }
        sections.push(section);
    }

    /// The values option `slot` takes, where they are known without what is typed: a list of
    /// words, a provider or system values. Others, such as paths, are left to the value itself.
    fn option_values(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        scan: &Scan,
        slot: usize,
        hole: usize,
    ) -> Vec<(String, Option<String>)> {
        match spec.domain(slot) {
            Some(Domain::Words(items)) => (items.iter())
                .map(|item| (item.value.clone(), item.description.clone()))
                .collect(),
            Some(Domain::Provider(provider)) if *self.world == World::Local => {
                let words: Vec<Option<&str>> = atoms.iter().map(|a| a.text).collect();
                let inputs = given_slot_inputs(spec, &words, scan, &provider.inputs, hole);
                let asked = Asked::at(atoms, hole, 0..0, "");
                (self.catalog)
                    .provide(&provider.command, &inputs, &asked)
                    .unwrap_or_default()
            }
            Some(Domain::System(kind)) => self.catalog.system(kind, self.world).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// A dashed word where the next positional is answered by a provider handed the token: the
    /// provider reads what is typed itself, so it may know options the spec doesn't (the flags
    /// of the command an alias stands for), and answers beside the spec's own.
    #[allow(clippy::too_many_arguments)]
    fn answer_dashed_by_provider(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        hole: usize,
        at: usize,
        inherited_cwd: Option<&str>,
        fits: &dyn Fn(&str, &str) -> bool,
        sections: &mut Vec<Section>,
    ) {
        let positionals: Vec<usize> = spec.positionals().collect();
        let taken = (scan.events.iter())
            .filter(|event| event.atom < hole)
            .filter(|event| matches!(event.kind, Kind::Positional { slot: Some(slot) } if spec.slots()[slot].kind != SlotKind::Rest))
            .count();
        let rest =
            (positionals.last().copied()).filter(|&slot| spec.slots()[slot].kind == SlotKind::Rest);
        let Some(slot) = positionals.get(taken).copied().or(rest) else {
            return;
        };
        let narrows = matches!(
            spec.domain(slot),
            Some(Domain::Provider(provider)) if self.catalog.narrows(&provider.command)
        );
        if narrows {
            let whole = 0..words[hole].map_or(0, str::len);
            self.answer_value(
                spec,
                atoms,
                words,
                scan,
                slot,
                whole,
                Part::Positional,
                hole,
                at,
                &BTreeSet::new(),
                inherited_cwd,
                fits,
                sections,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_value(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        slot: usize,
        range: Range<usize>,
        part: Part,
        hole: usize,
        at: usize,
        skip: &BTreeSet<&str>,
        inherited_cwd: Option<&str>,
        fits: &dyn Fn(&str, &str) -> bool,
        sections: &mut Vec<Section>,
    ) {
        let Some(domain) = spec.domain(slot) else {
            sections.push(Section {
                owner: Owner {
                    key: spec.key(slot),
                    part,
                },
                replace: Some(sub_range(&atoms[hole], range)),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Deferred(Deferred::Fallback),
            });
            return;
        };
        let value = words[hole].unwrap_or("");
        let typed = value
            .get(range.start..at.clamp(range.start, range.end))
            .unwrap_or("");
        let replace = sub_range(&atoms[hole], range.clone());
        let mut section = Section {
            owner: Owner {
                key: spec.key(slot),
                part: part.clone(),
            },
            replace: Some(replace.clone()),
            witness: None,
            notes: Vec::new(),
            offers: Vec::new(),
            verdict: Verdict::Offered,
        };

        match domain {
            Domain::Words(items) => {
                let given: BTreeSet<&str> = if spec.slots()[slot].once {
                    scan.events
                        .iter()
                        .filter(|e| {
                            e.atom < hole && e.kind == Kind::Positional { slot: Some(slot) }
                        })
                        .filter_map(|e| words[e.atom])
                        .collect()
                } else {
                    BTreeSet::new()
                };
                for item in items {
                    if !skip.contains(item.value.as_str())
                        && !given.contains(item.value.as_str())
                        && fits(typed, &item.value)
                    {
                        push_offer(
                            &mut section,
                            &atoms[hole],
                            &range,
                            &item.value,
                            item.description.clone(),
                            part.clone(),
                        );
                    }
                }
                if section.offers.is_empty() {
                    section.verdict = Verdict::Empty("no-match");
                }
            }
            Domain::Text => section.verdict = Verdict::Text,
            Domain::Fallback => section.verdict = Verdict::Deferred(Deferred::Fallback),
            Domain::Path | Domain::Dir => {
                let cwd = call_cwd(spec, words, scan, hole, inherited_cwd).map(str::to_owned);
                section.verdict = match self.world {
                    World::Local => Verdict::Deferred(Deferred::Paths {
                        dirs: matches!(domain, Domain::Dir),
                        replace,
                        cwd,
                    }),
                    World::Named(_) => Verdict::Opaque("remote-path".into()),
                };
            }
            Domain::System(kind) => {
                let Some(items) = self.catalog.system(kind, self.world) else {
                    section.verdict = Verdict::Opaque(format!("system-unavailable:{kind}"));
                    sections.push(section);
                    return;
                };
                let value = words[hole].unwrap_or("");
                let end = value.floor_char_boundary(at.clamp(range.start, range.end));
                let typed = value.get(range.start..end).unwrap_or("");
                let part = section.owner.part.clone();
                for (cand, desc) in items {
                    if !skip.contains(cand.as_str()) && fits(typed, &cand) {
                        push_offer(
                            &mut section,
                            &atoms[hole],
                            &range,
                            &cand,
                            desc,
                            part.clone(),
                        );
                    }
                }
                if section.offers.is_empty() {
                    section.verdict = Verdict::Empty("no-match");
                }
            }
            Domain::Lookup(lookup) => {
                self.answer_lookup(
                    &mut section,
                    spec,
                    atoms,
                    words,
                    scan,
                    lookup,
                    &range,
                    hole,
                    at,
                    skip,
                    fits,
                );
            }
            Domain::Provider(provider) => {
                self.answer_provider(
                    &mut section,
                    spec,
                    atoms,
                    words,
                    scan,
                    provider,
                    &range,
                    hole,
                    at,
                    skip,
                    call_cwd(spec, words, scan, hole, inherited_cwd),
                    fits,
                );
            }
            Domain::Grammar { grammar, mounts } => {
                self.answer_grammar(
                    &mut section,
                    grammar,
                    mounts,
                    atoms,
                    words,
                    scan,
                    spec,
                    &range,
                    hole,
                    at,
                    fits,
                );
            }
            Domain::Command { .. } | Domain::Script { .. } => {
                section.verdict = Verdict::Opaque("word-view-in-scalar-slot".into());
            }
        }
        sections.push(section);
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_lookup(
        &self,
        section: &mut Section,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        lookup: &Lookup,
        range: &Range<usize>,
        hole: usize,
        at: usize,
        skip: &BTreeSet<&str>,
        fits: &dyn Fn(&str, &str) -> bool,
    ) {
        let Some(bound) = collect_slot_inputs(spec, words, scan, &lookup.inputs, hole) else {
            section.witness = Some(Witness {
                relation: lookup.relation.clone(),
                status: "missing-input".into(),
            });
            section.verdict = Verdict::Empty("missing-input");
            return;
        };
        let rel = match self.catalog.relation(self.world, &lookup.relation) {
            Found::Known(r) => r,
            Found::Missing => {
                section.witness = Some(Witness {
                    relation: lookup.relation.clone(),
                    status: "missing".into(),
                });
                section.verdict = Verdict::Opaque("missing-relation".into());
                return;
            }
            Found::Denied => {
                section.witness = Some(Witness {
                    relation: lookup.relation.clone(),
                    status: "denied".into(),
                });
                section.verdict = Verdict::Opaque("denied".into());
                return;
            }
            Found::Unavailable => {
                section.witness = Some(Witness {
                    relation: lookup.relation.clone(),
                    status: "unavailable".into(),
                });
                section.verdict = Verdict::Opaque("unavailable".into());
                return;
            }
        };
        let key_vals: Option<Vec<&str>> = rel
            .keys()
            .iter()
            .map(|k| {
                bound
                    .iter()
                    .find(|(bk, _)| bk == k)
                    .map(|(_, v)| v.as_str())
            })
            .collect();
        let Some(key_vals) = key_vals else {
            section.verdict = Verdict::Opaque("misbound-inputs".into());
            return;
        };
        let Some(row) = rel.row(&key_vals) else {
            section.witness = Some(Witness {
                relation: lookup.relation.clone(),
                status: "unindexed".into(),
            });
            section.verdict = Verdict::Opaque("unindexed-key".into());
            return;
        };
        section.witness = Some(Witness {
            relation: lookup.relation.clone(),
            status: format!("known@{}", rel.revision()),
        });
        if row.is_empty() {
            section.verdict = Verdict::Empty("empty-row");
            return;
        }
        if let Some((grammar, role)) = &lookup.within {
            let pool = Pool { role, values: row };
            self.run_chars_grammar(section, grammar, Some(pool), &atoms[hole], range, at, fits);
        } else {
            let value = words[hole].unwrap_or("");
            let typed = value
                .get(range.start..at.clamp(range.start, range.end))
                .unwrap_or("");
            let part = section.owner.part.clone();
            for cand in row {
                if !skip.contains(cand.as_str()) && fits(typed, cand) {
                    push_offer(section, &atoms[hole], range, cand, None, part.clone());
                }
            }
            if section.offers.is_empty() {
                section.verdict = Verdict::Empty("no-match");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_provider(
        &self,
        section: &mut Section,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        provider: &Provider,
        range: &Range<usize>,
        hole: usize,
        at: usize,
        skip: &BTreeSet<&str>,
        cwd: Option<&str>,
        fits: &dyn Fn(&str, &str) -> bool,
    ) {
        if *self.world != World::Local {
            section.verdict = Verdict::Opaque("local-provider-in-remote-world".into());
            return;
        }
        let inputs = given_slot_inputs(spec, words, scan, &provider.inputs, hole);
        let value = words[hole].unwrap_or("");
        let typed = value
            .get(range.start..value.floor_char_boundary(at.clamp(range.start, range.end)))
            .unwrap_or("");
        let asked = Asked {
            cwd,
            ..Asked::at(atoms, hole, range.clone(), typed)
        };
        let Some(items) = self.catalog.provide(&provider.command, &inputs, &asked) else {
            section.verdict = Verdict::Opaque(format!("provider-unavailable:{}", provider.command));
            return;
        };
        if let Some((grammar, role)) = &provider.within {
            let vals: Vec<String> = items.iter().map(|(v, _)| v.clone()).collect();
            let pool = Pool {
                role,
                values: &vals,
            };
            self.run_chars_grammar(section, grammar, Some(pool), &atoms[hole], range, at, fits);
        } else {
            let value = words[hole].unwrap_or("");
            let typed = value
                .get(range.start..at.clamp(range.start, range.end))
                .unwrap_or("");
            let part = section.owner.part.clone();
            let narrowed = self.catalog.narrows(&provider.command);
            for (cand, desc) in items {
                if !skip.contains(cand.as_str()) && (narrowed || fits(typed, &cand)) {
                    push_offer(section, &atoms[hole], range, &cand, desc, part.clone());
                }
            }
            if section.offers.is_empty() {
                section.verdict = Verdict::Empty("no-match");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_grammar(
        &self,
        section: &mut Section,
        grammar: &Grammar,
        mounts: &[(String, Mount)],
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        spec: &Spec,
        range: &Range<usize>,
        hole: usize,
        at: usize,
        fits: &dyn Fn(&str, &str) -> bool,
    ) {
        let value = words[hole].unwrap_or("");
        let text = value.get(range.clone()).unwrap_or("");
        let cursor = at.clamp(range.start, range.end) - range.start;
        let roles = grammar.roles(text, cursor);

        // Pick the unique offering mount matching one of the active roles at cursor.
        let matching: Vec<&(String, Mount)> = mounts
            .iter()
            .filter(|(cap, m)| {
                roles.contains(&cap.as_str())
                    && !matches!(m, Mount::Declares(_) | Mount::Consumes(_))
            })
            .collect();

        if matching.len() != 1 {
            self.run_chars_grammar(section, grammar, None, &atoms[hole], range, at, fits);
            return;
        }
        let (role, mount) = matching[0];
        let captured = grammar.captures(text).unwrap_or_default();
        let vals = match mount {
            Mount::Available(ledger) => Some(available_ledger(ledger, spec, words, scan, hole)),
            _ => {
                let typed = text.get(..text.floor_char_boundary(cursor)).unwrap_or("");
                let asked = Asked::at(atoms, hole, range.clone(), typed);
                self.eval_mount(mount, text, cursor, &captured, &asked)
            }
        };
        let Some(vals) = vals else {
            section.owner.part = Part::Capture(role.clone());
            section.verdict = Verdict::Opaque("mount-unreadable".into());
            return;
        };
        let pool = Pool {
            role,
            values: &vals,
        };
        self.run_chars_grammar(section, grammar, Some(pool), &atoms[hole], range, at, fits);
    }

    fn eval_mount(
        &self,
        mount: &Mount,
        text: &str,
        cursor: usize,
        captured: &[crate::grammar::Captured<'_>],
        asked: &Asked<'_>,
    ) -> Option<Vec<String>> {
        let key_cap = |by: &str, next: bool| -> Option<&str> {
            let mut iter = captured.iter().filter(|c| c.name == by);
            let found = if next {
                iter.find(|c| c.span.start >= cursor)
            } else {
                iter.rfind(|c| c.span.end <= cursor)
            };
            found.and_then(|c| text.get(c.span.clone()))
        };
        match mount {
            Mount::From(rel) => match self.catalog.relation(self.world, rel) {
                Found::Known(r) => r.row(&[]).map(<[String]>::to_vec),
                _ => None,
            },
            Mount::By(cmd) => {
                if *self.world != World::Local {
                    return None;
                }
                self.catalog
                    .provide(cmd, &[], asked)
                    .map(|items| items.into_iter().map(|(v, _)| v).collect())
            }
            Mount::System(kind) => self
                .catalog
                .system(kind, self.world)
                .map(|items| items.into_iter().map(|(v, _)| v).collect()),
            Mount::Keyed { relation, by, next } => {
                let k = key_cap(by, *next)?;
                match self.catalog.relation(self.world, relation) {
                    Found::Known(r) => r.row(&[k]).map(<[String]>::to_vec),
                    _ => None,
                }
            }
            Mount::Table {
                rows,
                by,
                fold,
                next,
            } => {
                let k = key_cap(by, *next)?;
                rows.iter()
                    .find(|(rk, _)| {
                        if *fold {
                            rk.eq_ignore_ascii_case(k)
                        } else {
                            rk == k
                        }
                    })
                    .map(|(_, vs)| vs.clone())
            }
            Mount::Meet(ms) => {
                let mut acc: Option<Vec<String>> = None;
                for m in ms {
                    let vs = self.eval_mount(m, text, cursor, captured, asked)?;
                    acc = Some(match acc {
                        None => vs,
                        Some(prev) => prev.into_iter().filter(|v| vs.contains(v)).collect(),
                    });
                }
                acc
            }
            Mount::Declares(_) | Mount::Consumes(_) | Mount::Available(_) => Some(Vec::new()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_chars_grammar(
        &self,
        section: &mut Section,
        grammar: &Grammar,
        pool: Option<Pool<'_>>,
        atom: &Atom<'_>,
        range: &Range<usize>,
        at: usize,
        fits: &dyn Fn(&str, &str) -> bool,
    ) {
        let Some(text) = atom.text.and_then(|s| s.get(range.clone())) else {
            section.verdict = Verdict::Opaque("dynamic-atom".into());
            return;
        };
        let cursor = at.clamp(range.start, range.end) - range.start;
        let Some(comp) = grammar.complete(text, cursor, pool, fits) else {
            section.verdict = Verdict::Opaque("outside-grammar".into());
            return;
        };
        if let Some(role) = comp.role {
            section.owner.part = Part::Capture(role.to_owned());
        }
        let lift = |r: &Range<usize>| (range.start + r.start)..(range.start + r.end);
        section.replace = Some(sub_range(atom, lift(&comp.range)));
        let part = section.owner.part.clone();
        // When a non-empty typed fragment is actively being extended (e.g. `forma` -> `format`),
        // don't clutter the menu with zero-width follow-on delimiters at the cursor (`;`, `[`).
        let extending = comp
            .proved
            .iter()
            .any(|(c, r)| r.start < cursor && text.get(r.clone()) != Some(c.as_str()));
        for (cand, rep) in comp.proved {
            if extending && rep.start == cursor && rep.end == cursor {
                continue;
            }
            push_offer(section, atom, &lift(&rep), &cand, None, part.clone());
        }
        if section.offers.is_empty() {
            section.verdict = Verdict::Empty("no-match");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_tail(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        slot: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        let Some(start) = scan.tail_start() else {
            return;
        };
        let Some(domain) = spec.domain(slot) else {
            return;
        };
        // If a `terminal` option (e.g. `sudo -e`, `sudo -v`) was already given, don't delegate
        // the tail as a nested command line.
        let written: Vec<usize> = scan
            .events
            .iter()
            .filter(|e| e.atom != hole)
            .filter_map(|e| match e.kind {
                Kind::Option { slot } => Some(slot),
                _ => None,
            })
            .collect();
        let terminal_active = spec
            .rules()
            .iter()
            .any(|r| r.kind == RuleKind::Terminal && r.group.iter().any(|g| written.contains(g)));
        if terminal_active {
            sections.push(Section {
                owner: Owner {
                    key: spec.key(slot),
                    part: Part::Positional,
                },
                replace: Some(atoms[hole].span.clone()),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Empty("terminal-option-active"),
            });
            return;
        }
        match domain {
            Domain::Command { .. } => {
                let mut inner = Vec::new();
                self.route_call(
                    atoms,
                    start,
                    hole,
                    typed_in_hole,
                    fits,
                    depth + 1,
                    &mut inner,
                );
                if inner.is_empty() {
                    sections.push(Section {
                        owner: Owner {
                            key: spec.key(slot),
                            part: Part::Positional,
                        },
                        replace: Some(atoms[hole].span.clone()),
                        witness: None,
                        notes: Vec::new(),
                        offers: Vec::new(),
                        verdict: Verdict::Deferred(Deferred::CommandLine {
                            from_atom: start,
                            byte_start: atoms[start].span.start,
                        }),
                    });
                } else {
                    sections.extend(inner);
                }
            }
            Domain::Script { world, .. } => {
                let target_world = match world {
                    Some(wslot) => {
                        let dest = bound_slot_value(words, scan, *wslot, hole);
                        match dest.map(|d| self.catalog.world(d)) {
                            Some(Admission::Known(w)) => w,
                            Some(Admission::Denied) => {
                                sections.push(opaque(spec.key(slot), "world-denied"));
                                return;
                            }
                            Some(Admission::Ambiguous(_)) => {
                                sections.push(opaque(spec.key(slot), "world-ambiguous"));
                                return;
                            }
                            _ => {
                                sections.push(opaque(spec.key(slot), "world-unresolved"));
                                return;
                            }
                        }
                    }
                    None => self.world.clone(),
                };
                self.answer_script(
                    spec.key(slot),
                    &target_world,
                    atoms,
                    start,
                    hole,
                    typed_in_hole,
                    fits,
                    depth,
                    sections,
                );
            }
            Domain::Grammar { grammar, .. } if grammar.alphabet() == Alphabet::Argv => {
                let tail_words = &words[start..];
                let rel_hole = hole - start;
                let value = words[hole].unwrap_or("");
                let typed = &value[..value.floor_char_boundary(typed_in_hole.min(value.len()))];
                let mut section = Section {
                    owner: Owner {
                        key: spec.key(slot),
                        part: Part::Positional,
                    },
                    replace: Some(atoms[hole].span.clone()),
                    witness: None,
                    notes: Vec::new(),
                    offers: Vec::new(),
                    verdict: Verdict::Offered,
                };
                if let Some(wc) = grammar.complete_word(tail_words, rel_hole, typed, None, fits) {
                    if let Some(role) = wc.role {
                        section.owner.part = Part::Capture(role.to_owned());
                    }
                    let part = section.owner.part.clone();
                    for cand in wc.proved {
                        push_offer(
                            &mut section,
                            &atoms[hole],
                            &(0..value.len()),
                            &cand,
                            None,
                            part.clone(),
                        );
                    }
                }
                if section.offers.is_empty() {
                    section.verdict = Verdict::Empty("no-match");
                }
                sections.push(section);
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_body(
        &self,
        spec: &Spec,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        scan: &Scan,
        slot: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        let Some(Domain::Command { until }) = spec.domain(slot) else {
            return;
        };
        let is_body = |i: usize| scan.of_atom(i).any(|e| e.kind == Kind::Body { slot });
        let start = (0..hole)
            .rev()
            .take_while(|&i| is_body(i))
            .last()
            .unwrap_or(hole);
        let end = (hole..atoms.len())
            .find(|&i| !is_body(i))
            .unwrap_or(atoms.len());
        let mut inner = Vec::new();
        self.route_call(
            &atoms[..end],
            start,
            hole,
            typed_in_hole,
            fits,
            depth + 1,
            &mut inner,
        );
        if inner.is_empty() {
            sections.push(Section {
                owner: Owner {
                    key: spec.key(slot),
                    part: Part::Value,
                },
                replace: Some(atoms[hole].span.clone()),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Deferred(Deferred::CommandLine {
                    from_atom: start,
                    byte_start: atoms[start].span.start,
                }),
            });
        } else {
            sections.extend(inner);
        }
        // Offer valid body terminators (`;`, `+` after `{}`) once a command is present.
        if hole > start {
            let body_words = &words[start..hole];
            let value = words[hole].unwrap_or("");
            let typed = &value[..value.floor_char_boundary(typed_in_hole.min(value.len()))];
            let mut tsec = Section {
                owner: Owner {
                    key: spec.key(slot),
                    part: Part::Terminator,
                },
                replace: Some(atoms[hole].span.clone()),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Offered,
            };
            for term in until.iter().filter(|t| t.may_follow(body_words)) {
                if fits(typed, &term.word) {
                    push_offer(
                        &mut tsec,
                        &atoms[hole],
                        &(0..value.len()),
                        &term.word,
                        None,
                        Part::Terminator,
                    );
                }
            }
            if !tsec.offers.is_empty() {
                sections.push(tsec);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_script(
        &self,
        key: Vec<String>,
        target_world: &World,
        atoms: &[Atom<'_>],
        start: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        // Join tail atoms with spaces, tracking each atom's offset into the script string.
        let mut text = String::new();
        let mut segs: Vec<(Range<usize>, usize)> = Vec::new();
        for (idx, atom) in atoms.iter().enumerate().skip(start) {
            if idx > start {
                text.push(' ');
            }
            let Some(s) = atom.text else {
                sections.push(opaque(key, "dynamic-script"));
                return;
            };
            let from = text.len();
            text.push_str(s);
            segs.push((from..text.len(), idx));
        }
        let Some((hole_seg, _)) = segs.iter().find(|(_, i)| *i == hole) else {
            return;
        };
        let cursor = hole_seg.start + typed_in_hole;
        let Ok(mut swords) = split_simple_command(&text) else {
            sections.push(opaque(key, "unproved-shell-fragment"));
            return;
        };
        let shole = match swords
            .iter()
            .position(|w| w.written.start <= cursor && cursor <= w.written.end)
        {
            Some(i) => i,
            None => {
                let pos = swords.iter().take_while(|w| w.written.end < cursor).count();
                swords.insert(
                    pos,
                    crate::script::ScriptWord {
                        said: String::new(),
                        written: cursor..cursor,
                        quoting: Quoting::Bare,
                        inner: Some(cursor..cursor),
                    },
                );
                pos
            }
        };
        let lift_range = |r: Range<usize>| -> Option<Range<usize>> {
            let (seg, atom_idx) = segs
                .iter()
                .find(|(s, _)| s.start <= r.start && r.end <= s.end)?;
            let rel = (r.start - seg.start)..(r.end - seg.start);
            Some(sub_range(&atoms[*atom_idx], rel))
        };
        let inner_atoms: Vec<Atom<'_>> = swords
            .iter()
            .map(|w| Atom {
                text: Some(w.said.as_str()),
                spread: false,
                span: lift_range(w.written.clone()).unwrap_or(atoms[hole].span.clone()),
                inner: w.inner.clone().and_then(lift_range),
                quoting: w.quoting,
            })
            .collect();
        let inner_typed = swords[shole]
            .inner
            .as_ref()
            .map_or(0, |inn| cursor.saturating_sub(inn.start));
        let sub_router = Router {
            catalog: self.catalog,
            world: target_world,
        };
        let before = sections.len();
        sub_router.route_call(
            &inner_atoms,
            0,
            shole,
            inner_typed,
            fits,
            depth + 1,
            sections,
        );
        if sections.len() == before {
            sections.push(Section {
                owner: Owner {
                    key,
                    part: Part::Positional,
                },
                replace: Some(atoms[hole].span.clone()),
                witness: None,
                notes: Vec::new(),
                offers: Vec::new(),
                verdict: Verdict::Deferred(Deferred::CommandLine {
                    from_atom: start,
                    byte_start: atoms[start].span.start,
                }),
            });
        }
    }
}

fn opaque(key: Vec<String>, reason: &str) -> Section {
    Section {
        owner: Owner {
            key,
            part: Part::Positional,
        },
        replace: None,
        witness: None,
        notes: Vec::new(),
        offers: Vec::new(),
        verdict: Verdict::Opaque(reason.into()),
    }
}

fn sub_range(atom: &Atom<'_>, decoded: Range<usize>) -> Range<usize> {
    if let Some(inner) = &atom.inner {
        let start = (inner.start + decoded.start).min(inner.end);
        let end = (inner.start + decoded.end).min(inner.end);
        start..end
    } else {
        atom.span.clone()
    }
}

fn push_offer(
    section: &mut Section,
    atom: &Atom<'_>,
    decoded: &Range<usize>,
    candidate: &str,
    description: Option<String>,
    kind: Part,
) {
    // Requote a whole word cleanly in single or double quotes, replacing its outer quotes too.
    let requoted = |word: &str| {
        if !word.contains('\'') {
            format!("'{word}'")
        } else {
            format!("\"{}\"", word.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    let (replace, insert) = match encode_for_quoting(candidate, atom.quoting) {
        Some(encoded) => (sub_range(atom, decoded.clone()), encoded),
        None if decoded.start == 0 && atom.text.is_some_and(|t| decoded.end == t.len()) => {
            (atom.span.clone(), requoted(candidate))
        }
        // A part of the word, as an item of a comma list (`bug,he`), that the word cannot hold
        // as it is quoted: the whole word is requoted with it in place.
        None => {
            let Some(text) = atom.text else { return };
            let (Some(before), Some(after)) = (text.get(..decoded.start), text.get(decoded.end..))
            else {
                return;
            };
            (
                atom.span.clone(),
                requoted(&format!("{before}{candidate}{after}")),
            )
        }
    };
    section.offers.push(Offer {
        value: candidate.to_owned(),
        insert,
        replace,
        description,
        kind,
    });
}

/// The directory a call runs in: the value of the last slot of `spec` that rebases the
/// directory (`-C: dir cwd`), else the one its parent call named.
fn call_cwd<'a>(
    spec: &Spec,
    words: &[Option<&'a str>],
    scan: &Scan,
    hole: usize,
    inherited: Option<&'a str>,
) -> Option<&'a str> {
    (spec.slots().iter().enumerate().rev())
        .find(|(_, slot)| slot.cwd)
        .and_then(|(slot, _)| bound_slot_value(words, scan, slot, hole))
        .or(inherited)
}

fn bound_slot_value<'a>(
    words: &[Option<&'a str>],
    scan: &Scan,
    slot: usize,
    hole: usize,
) -> Option<&'a str> {
    let mut found = None;
    for ev in &scan.events {
        if ev.atom == hole {
            continue;
        }
        let val = match ev.kind {
            Kind::Operand { slot: s } | Kind::Positional { slot: Some(s) } if s == slot => {
                words[ev.atom]
            }
            Kind::Attached { slot: s } if s == slot => {
                words[ev.atom].and_then(|w| w.get(ev.sub.clone()))
            }
            _ => continue,
        };
        if let Some(v) = val {
            found = Some(v);
        }
    }
    found
}

fn collect_slot_inputs(
    spec: &Spec,
    words: &[Option<&str>],
    scan: &Scan,
    inputs: &[(String, usize)],
    hole: usize,
) -> Option<Vec<(String, String)>> {
    inputs
        .iter()
        .map(|(k, slot)| Some((k.clone(), slot_input(spec, words, scan, *slot, hole)?)))
        .collect()
}

/// The inputs of a provider that the call gives, leaving out the ones it does not: a provider
/// reads what it is handed, and an input left out is one it was not.
fn given_slot_inputs(
    spec: &Spec,
    words: &[Option<&str>],
    scan: &Scan,
    inputs: &[(String, usize)],
    hole: usize,
) -> Vec<(String, String)> {
    inputs
        .iter()
        .filter_map(|(k, slot)| Some((k.clone(), slot_input(spec, words, scan, *slot, hole)?)))
        .collect()
}

/// What the call gives `slot`: the value of an option or positional, or `true` for a switch that
/// is written. A word under the cursor gives nothing, being unfinished.
fn slot_input(
    spec: &Spec,
    words: &[Option<&str>],
    scan: &Scan,
    slot: usize,
    hole: usize,
) -> Option<String> {
    if spec.slots().get(slot)?.takes_value() {
        return bound_slot_value(words, scan, slot, hole).map(str::to_owned);
    }
    scan.events
        .iter()
        .any(|ev| ev.atom != hole && ev.kind == Kind::Option { slot })
        .then(|| "true".to_owned())
}

/// Linear pad/label ledger across all grammar-mounted occurrences in a call (e.g. `ffmpeg` `[pad]`).
fn available_ledger(
    ledger: &str,
    spec: &Spec,
    words: &[Option<&str>],
    scan: &Scan,
    hole: usize,
) -> Vec<String> {
    let mut declared: Vec<String> = Vec::new();
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    for ev in &scan.events {
        let slot = match ev.kind {
            Kind::Operand { slot }
            | Kind::Attached { slot }
            | Kind::Positional { slot: Some(slot) } => slot,
            _ => continue,
        };
        let Some(Domain::Grammar { grammar, mounts }) = spec.domain(slot) else {
            continue;
        };
        let Some(text) = words[ev.atom].and_then(|w| w.get(ev.sub.clone())) else {
            continue;
        };
        let Some(caps) = grammar.captures(text) else {
            continue;
        };
        for cap in caps {
            let Some(val) = text.get(cap.span) else {
                continue;
            };
            for (cname, mount) in mounts {
                if cname != cap.name {
                    continue;
                }
                match mount {
                    Mount::Declares(l) if l == ledger => declared.push(val.to_owned()),
                    Mount::Consumes(l) | Mount::Available(l) if l == ledger && ev.atom != hole => {
                        consumed.insert(val.to_owned());
                    }
                    _ => {}
                }
            }
        }
    }
    declared
        .into_iter()
        .filter(|name| !consumed.contains(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Spec;

    struct Shelf {
        specs: Vec<Spec>,
        inventory: Inventory,
    }

    impl Catalog for Shelf {
        fn family(&self, head: &str) -> Vec<&Spec> {
            self.specs
                .iter()
                .filter(|s| s.route().first().map(String::as_str) == Some(head))
                .collect()
        }
        fn relation(&self, world: &World, name: &str) -> Found<'_> {
            let _ = (world, name);
            Found::Missing
        }
        fn world(&self, dest: &str) -> Admission {
            self.inventory
                .snapshot()
                .admissions
                .get(dest)
                .cloned()
                .unwrap_or(Admission::Unresolved)
        }
    }

    /// A catalog whose one provider answers with what it was given.
    struct Echo(Spec);

    impl Catalog for Echo {
        fn family(&self, head: &str) -> Vec<&Spec> {
            (self.0.route().first().map(String::as_str) == Some(head))
                .then_some(&self.0)
                .into_iter()
                .collect()
        }
        fn relation(&self, _: &World, _: &str) -> Found<'_> {
            Found::Missing
        }
        fn world(&self, _: &str) -> Admission {
            Admission::Unresolved
        }
        fn provide(
            &self,
            _command: &str,
            inputs: &[(String, String)],
            _asked: &Asked<'_>,
        ) -> Option<Vec<(String, Option<String>)>> {
            let given = inputs
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>();
            Some(vec![(given.join(","), None)])
        }
    }

    fn echoed(spec: &str, line: &[&str]) -> Vec<String> {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let catalog = Echo(Spec::parse(spec, &none).expect("spec"));
        let mut at = 0;
        let atoms: Vec<Atom<'_>> = line
            .iter()
            .map(|word| {
                let atom = Atom::bare(word, at..at + word.len());
                at += word.len() + 1;
                atom
            })
            .collect();
        let hole = atoms.len() - 1;
        Router {
            catalog: &catalog,
            world: &World::Local,
        }
        .answer(&atoms, hole, 0, &|_, _| true)
        .offers()
        .map(|(_, offer)| offer.value.clone())
        .collect()
    }

    /// A provider sees the switches the call gives, and an input the call leaves out is left out
    /// on its own: the others still reach the provider.
    #[test]
    fn providers_see_given_switches_and_lose_only_missing_inputs() {
        let spec = "export complete [git restore] [
            ...paths: by files [staged: --staged, source: --source]
            --staged(-S)
            --source(-s): text
        ]";
        assert_eq!(
            echoed(spec, &["git", "restore", "--staged", ""]),
            ["staged=true"]
        );
        assert_eq!(echoed(spec, &["git", "restore", "-S", ""]), ["staged=true"]);
        assert_eq!(
            echoed(spec, &["git", "restore", "-s", "HEAD", ""]),
            ["source=HEAD"]
        );
        assert_eq!(echoed(spec, &["git", "restore", ""]), [""]);
    }

    /// A subcommand may follow its parent's options, which routing steps over.
    #[test]
    fn options_before_a_nested_subcommand_still_route() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let parse = |src: &str| Spec::parse(src, &none).expect("spec");
        let shelf = Shelf {
            specs: vec![
                parse("export complete [git] [command?: words [config notes]]"),
                parse("export complete [git config] [--file(-f): path]"),
                parse("export complete [git config get] [key: words [user.name user.email]]"),
                parse("export complete [git notes] [--ref: text]"),
                parse("export complete [git notes add] [rev?: words [v1.0]]"),
            ],
            inventory: Inventory::default(),
        };
        let offered = |line: &[&str]| -> Vec<String> {
            let mut at = 0;
            let atoms: Vec<Atom<'_>> = line
                .iter()
                .map(|word| {
                    let atom = Atom::bare(word, at..at + word.len());
                    at += word.len() + 1;
                    atom
                })
                .collect();
            let hole = atoms.len() - 1;
            let typed = line[hole].len();
            Router {
                catalog: &shelf,
                world: &World::Local,
            }
            .answer(&atoms, hole, typed, &|t, c| c.starts_with(t))
            .offers()
            .map(|(_, offer)| offer.value.clone())
            .collect()
        };
        assert_eq!(
            offered(&["git", "config", "-f", "x.cfg", "get", "user.n"]),
            ["user.name"]
        );
        assert_eq!(
            offered(&["git", "notes", "--ref", "foo", "add", ""]),
            ["v1.0"]
        );
        assert_eq!(offered(&["git", "config", "-f", "x.cfg", "g"]), ["get"]);
    }

    /// A lone `-` starts a long or a short option, so both spellings are offered.
    #[test]
    fn a_lone_dash_offers_long_and_short_options() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let spec = Spec::parse(
            "export complete [gh pr view] [--web(-w) # Open in the browser\n--comments]",
            &none,
        )
        .expect("spec");
        let shelf = Shelf {
            specs: vec![spec],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("gh", 0..2),
            Atom::bare("pr", 3..5),
            Atom::bare("view", 6..10),
            Atom::bare("-", 11..12),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 3, 1, &|t, c| c.starts_with(t));
        let vals: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(vals, ["--web", "-w", "--comments"]);
    }

    #[test]
    fn a_flag_typed_bare_offers_its_values() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let spec = Spec::parse(
            "export complete [git log] [--pretty: words [oneline short] --untracked-files(-u): words [no all]]",
            &none,
        )
        .expect("spec");
        let shelf = Shelf {
            specs: vec![spec],
            inventory: Inventory::default(),
        };
        let offered = |word: &'static str| -> Vec<String> {
            let atoms = [
                Atom::bare("git", 0..3),
                Atom::bare("log", 4..7),
                Atom::bare(word, 8..8 + word.len()),
            ];
            let ans = Router {
                catalog: &shelf,
                world: &World::Local,
            }
            .answer(&atoms, 2, word.len(), &|t, c| c.starts_with(t));
            ans.offers().map(|(_, o)| o.value.clone()).collect()
        };
        assert_eq!(
            offered("--pre"),
            ["--pretty", "--pretty=oneline", "--pretty=short"]
        );
        assert_eq!(offered("-u"), ["-u", "-uno", "-uall"]);
        assert_eq!(offered("--"), ["--pretty", "--untracked-files"]);
    }

    #[test]
    fn tar_rules_suppress_conflicting_modes() {
        let none = |_: &str| None;
        let spec = Spec::parse(
            "export complete [tar] [--create(-c) --extract(-x) --list(-t) --verbose(-v)] where { exactly-one [--create --extract --list] }",
            &none,
        )
        .expect("parses");
        let shelf = Shelf {
            specs: vec![spec],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("tar", 0..3),
            Atom::bare("-c", 4..6),
            Atom::bare("--", 7..9),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 2, &|t, c| c.starts_with(t));
        let offered: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(offered, ["--verbose"]);
    }

    #[test]
    fn global_parent_options_route_to_subcommand() {
        let none = |_: &str| None;
        let root = Spec::parse("export complete [git] [-C: dir --no-pager]", &none).expect("root");
        let sub = Spec::parse(
            "export complete [git switch] [--create(-c) --detach(-d) branch: words [main dev]]",
            &none,
        )
        .expect("sub");
        let shelf = Shelf {
            specs: vec![root, sub],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("git", 0..3),
            Atom::bare("-C", 4..6),
            Atom::bare("/tmp", 7..11),
            Atom::bare("switch", 12..18),
            Atom::bare("m", 19..20),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 4, 1, &|t, c| c.starts_with(t));
        let offered: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(offered, ["main"]);
    }

    #[test]
    fn tmux_target_grammar_completes_capture_subspan() {
        let g = Arc::new(
            Grammar::parse(
                r#"syntax tmux.target over chars {
                    root = (session: until ":." ":")? (window: until ":.")? ("." pane: until ":.")?
                }"#,
            )
            .expect("grammar"),
        );
        let lookup = |name: &str| (name == "tmux.target").then(|| Arc::clone(&g));
        let spec = Spec::parse(
            "export complete [tmux kill-pane] [-a -t: tmux.target]",
            &lookup,
        )
        .expect("spec");
        assert!(g.accepts("work:editor.1"));
        let caps = g.captures("work:editor.1").expect("captures");
        assert_eq!(caps.len(), 3);
        assert_eq!(spec.route(), ["tmux", "kill-pane"]);
    }

    #[test]
    fn find_exec_body_completes_nested_command_and_terminators() {
        let none = |_: &str| None;
        let find = Spec::parse(
            r#"export complete [find] profile single-dash-v1 [-name: text -exec: command until [";" "+" after "{}"] -print]"#,
            &none,
        )
        .expect("find");
        let cat =
            Spec::parse("export complete [cat] [--number(-n) ...files: path]", &none).expect("cat");
        let shelf = Shelf {
            specs: vec![find, cat],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("find", 0..4),
            Atom::bare(".", 5..6),
            Atom::bare("-exec", 7..12),
            Atom::bare("cat", 13..16),
            Atom::bare("--n", 17..20),
            Atom::bare("{}", 21..23),
            Atom::bare("+", 24..25),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 4, 3, &|t, c| c.starts_with(t));
        let offered: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(offered, ["--number"]);
    }

    #[test]
    fn ssh_script_view_completes_remote_ffmpeg_grammar_in_admitted_world() {
        let g = Arc::new(
            Grammar::parse(
                r#"syntax ffmpeg.graph over chars {
                    root   = chain (";" chain)*
                    chain  = ("[" in: until "]" "]")* filter ("," filter)* ("[" out: until "]" "]")*
                    filter = name: ident ("=" args: until ",;[")?
                }"#,
            )
            .expect("grammar"),
        );
        let lookup = |name: &str| (name == "ffmpeg.graph").then(|| Arc::clone(&g));
        let ffmpeg = Spec::parse(
            "export complete [ffmpeg] profile ffmpeg-v1 [-i: path -filter_complex: from ffmpeg.filters within ffmpeg.graph at filter.name ...outputs: path]",
            &lookup,
        )
        .expect("ffmpeg");
        let ssh = Spec::parse(
            "export complete [ssh] profile openssh-v1 [destination: text ...command: script at destination]",
            &lookup,
        )
        .expect("ssh");
        struct RemoteShelf {
            specs: Vec<Spec>,
            rel: Relation,
        }
        impl Catalog for RemoteShelf {
            fn family(&self, head: &str) -> Vec<&Spec> {
                self.specs
                    .iter()
                    .filter(|s| s.route().first().map(String::as_str) == Some(head))
                    .collect()
            }
            fn relation(&self, world: &World, name: &str) -> Found<'_> {
                if *world == World::Named("render".into()) && name == "ffmpeg.filters" {
                    Found::Known(&self.rel)
                } else {
                    Found::Missing
                }
            }
            fn world(&self, dest: &str) -> Admission {
                if dest == "render" {
                    Admission::Known(World::Named("render".into()))
                } else {
                    Admission::Unresolved
                }
            }
        }
        let rel = Relation::new("1", vec![], [(vec![], vec!["format".into(), "fps".into()])])
            .expect("rel");
        let shelf = RemoteShelf {
            specs: vec![ffmpeg, ssh],
            rel,
        };
        let script_str = r#"ffmpeg -i in.mov -filter_complex "[0:v]scale=640:-2[small];[small]forma[out]" out.mov"#;
        let line = format!("ssh render '{script_str}'");
        let script_start = "ssh render '".len();
        let atoms = [
            Atom::bare("ssh", 0..3),
            Atom::bare("render", 4..10),
            Atom {
                text: Some(script_str),
                spread: false,
                span: (script_start - 1)..(script_start + script_str.len() + 1),
                inner: Some(script_start..(script_start + script_str.len())),
                quoting: Quoting::Single,
            },
        ];
        let cursor_in_script = script_str.find("forma").expect("forma") + "forma".len();
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, cursor_in_script, &|t, c| c.starts_with(t));
        let offers: Vec<(&str, &str)> = ans
            .offers()
            .map(|(_, o)| (o.value.as_str(), o.insert.as_str()))
            .collect();
        assert_eq!(offers, [("format", "format")]);
        let offer = ans.offers().next().expect("one offer").1;
        let mut edited = line.clone();
        edited.replace_range(offer.replace.clone(), &offer.insert);
        assert!(edited.contains("[small]format[out]"), "{edited}");
    }

    #[test]
    fn wrappers_assignments_numbers_bundled_and_system_domains() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let sudo = Spec::parse(
            "export complete [sudo] profile posix-assign-v1 [
                --user(-u): users
                --host(-h)?: text
                --preserve-env(-E)
                --edit(-e)
                ...command: command
            ] where { terminal [--edit] }",
            &none,
        )
        .expect("sudo");
        let nice = Spec::parse(
            "export complete [nice] profile posix-numbers-v1 [
                --adjustment(-n): text
                ...command: command
            ]",
            &none,
        )
        .expect("nice");
        let tar = Spec::parse(
            "export complete [tar] profile bundled-v1 [
                --create(-c)
                --extract(-x)
                --gzip(-z)
                --file(-f): path
                --directory(-C): dir cwd
                ...files: path
            ] where { at-most-one [--create --extract] }",
            &none,
        )
        .expect("tar");

        struct HostShelf(Vec<Spec>);
        impl Catalog for HostShelf {
            fn family(&self, head: &str) -> Vec<&Spec> {
                self.0.iter().filter(|s| s.route()[0] == head).collect()
            }
            fn relation(&self, _: &World, _: &str) -> Found<'_> {
                Found::Missing
            }
            fn world(&self, _: &str) -> Admission {
                Admission::Unresolved
            }
            fn system(&self, kind: &str, _: &World) -> Option<Vec<(String, Option<String>)>> {
                match kind {
                    "users" => Some(vec![("root".into(), None), ("alice".into(), None)]),
                    _ => None,
                }
            }
        }
        let shelf = HostShelf(vec![sudo, nice, tar]);
        let fits = |t: &str, c: &str| c.starts_with(t);

        // 1. `sudo -u ro` -> system users domain
        let atoms = [
            Atom::bare("sudo", 0..4),
            Atom::bare("-u", 5..7),
            Atom::bare("ro", 8..10),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 2, &fits);
        let vals: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(vals, ["root"]);

        // 2. `sudo -E FOO=1 git` -> CommandLine starting at atom 3 (`git`)
        let atoms = [
            Atom::bare("sudo", 0..4),
            Atom::bare("-E", 5..7),
            Atom::bare("FOO=1", 8..13),
            Atom::bare("git", 14..17),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 3, 3, &fits);
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::CommandLine {
                from_atom: 3,
                byte_start: 14
            }))
        ));

        // 3. `sudo -e file` -> terminal option blocks command delegation
        let atoms = [
            Atom::bare("sudo", 0..4),
            Atom::bare("-e", 5..7),
            Atom::bare("file", 8..12),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 4, &fits);
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Empty("terminal-option-active"))
        ));

        // 4. `nice -10 git` -> numeric option skipped, CommandLine at atom 2
        let atoms = [
            Atom::bare("nice", 0..4),
            Atom::bare("-10", 5..8),
            Atom::bare("git", 9..12),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 3, &fits);
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::CommandLine {
                from_atom: 2,
                byte_start: 9
            }))
        ));

        // 5. `tar czf out.tar -C /tmp ` -> bundled-v1 recognizes `c` (so `-x` suppressed), `f`, and `-C /tmp` rebases cwd!
        let atoms = [
            Atom::bare("tar", 0..3),
            Atom::bare("czf", 4..7),
            Atom::bare("out.tar", 8..15),
            Atom::bare("-C", 16..18),
            Atom::bare("/tmp", 19..23),
            Atom::bare("", 24..24),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 5, 0, &fits);
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::Paths { dirs: false, cwd: Some(c), .. })) if c == "/tmp"
        ));
    }

    #[test]
    fn short_only_options_offer_when_typing_single_dash() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let doas = Spec::parse(
            "export complete [doas] profile posix-v1 [
                -u: users # Run as user
                -C: path  # Check config
                -L        # Clear authorizations
                -n        # Non-interactive
                -s        # Run shell
                ...command: command
            ]",
            &none,
        )
        .expect("doas");
        let shelf = Shelf {
            specs: vec![doas],
            inventory: Inventory::default(),
        };
        let atoms = [Atom::bare("doas", 0..4), Atom::bare("-", 5..6)];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 1, 1, &|t, c| c.starts_with(t));
        let vals: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
        assert_eq!(vals, ["-u", "-C", "-L", "-n", "-s"]);
    }

    #[test]
    fn attach_accepts_with_and_without_complete_prefix_and_omitted_slots_fallback() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let base = Spec::of_signature(
            vec!["deploy".into()],
            vec![
                crate::spec::Slot::option("--env", Some("-e".into()), true),
                crate::spec::Slot::option("--dry-run", None, false),
                crate::spec::Slot::option("--force", None, false),
                crate::spec::Slot::valued("target", SlotKind::Required),
            ],
        );
        let attached_plain = base
            .attach(
                "[ --env: words [dev prod] ] where { at-most-one [--dry-run --force] }",
                &none,
            )
            .expect("attach without @complete");
        let attached_prefixed = base
            .attach(
                "@complete [ --env: words [dev prod] ] where { at-most-one [--dry-run --force] }",
                &none,
            )
            .expect("attach with @complete");
        assert_eq!(
            attached_plain.slots().len(),
            attached_prefixed.slots().len()
        );

        let shelf = Shelf {
            specs: vec![attached_plain],
            inventory: Inventory::default(),
        };
        // Omitted positional `target` has no domain -> Deferred::Fallback (keeps legacy completer).
        let atoms = [Atom::bare("deploy", 0..6), Atom::bare("", 7..7)];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 1, 0, &|t, c| c.starts_with(t));
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::Fallback))
        ));
    }

    #[test]
    fn find_exec_multiple_braces_and_unclosed_script_quote_and_requote_and_cwd_inheritance() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        // 1. Multiple `{}` in `-exec cp {} {}.bak +` still offers `+` terminator.
        let find = Spec::parse(
            r#"export complete [find] profile single-dash-v1 [
                -exec: command until [";" "+" after "{}"]
            ]"#,
            &none,
        )
        .expect("find");
        let shelf = Shelf {
            specs: vec![find],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("find", 0..4),
            Atom::bare("-exec", 5..10),
            Atom::bare("cp", 11..13),
            Atom::bare("{}", 14..16),
            Atom::bare("{}.bak", 17..23),
            Atom::bare("{}", 24..26),
            Atom::bare("", 27..27),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 6, 0, &|t, c| c.starts_with(t));
        let terms: Vec<&str> = ans
            .offers()
            .filter(|(_, o)| o.kind == Part::Terminator)
            .map(|(_, o)| o.value.as_str())
            .collect();
        assert_eq!(terms, [";", "+"]);

        // 2. Unclosed quote in `split_simple_command` (`ffmpeg -vf "forma`) still parses cleanly.
        let words = crate::script::split_simple_command(r#"ffmpeg -vf "forma"#)
            .expect("unclosed quote tolerated");
        assert_eq!(words.len(), 3);
        assert_eq!(words[2].said, "forma");
        assert_eq!(words[2].quoting, Quoting::Double);

        // 3. Requoting a whole single-quoted atom replaces the outer quotes too.
        let spec = Spec::parse(r#"export complete [pick] [ name: words ["bob's"] ]"#, &none)
            .expect("pick");
        let shelf = Shelf {
            specs: vec![spec],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("pick", 0..4),
            Atom {
                text: Some("bob"),
                spread: false,
                span: 5..9, // `'bob`
                inner: Some(6..9),
                quoting: Quoting::Single,
            },
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 1, 3, &|t, c| c.starts_with(t));
        let offer = ans.offers().next().expect("offer").1;
        assert_eq!(offer.replace, 5..9);
        assert_eq!(offer.insert, "\"bob's\"");

        // 4. Root `-C <dir> cwd` inherits into subcommands (`git -C /repo add <tab>`).
        let git = Spec::parse("export complete [git] [ -C: dir cwd ]", &none).expect("git");
        let git_add =
            Spec::parse("export complete [git add] [ ...files: path ]", &none).expect("git add");
        let shelf = Shelf {
            specs: vec![git, git_add],
            inventory: Inventory::default(),
        };
        let atoms = [
            Atom::bare("git", 0..3),
            Atom::bare("-C", 4..6),
            Atom::bare("/repo", 7..12),
            Atom::bare("add", 13..16),
            Atom::bare("", 17..17),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 4, 0, &|t, c| c.starts_with(t));
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::Paths { dirs: false, cwd: Some(c), .. })) if c == "/repo"
        ));

        // 5. Mid-UTF8 cursor clamping never panics.
        let atoms = [
            Atom::bare("git", 0..3),
            Atom::bare("add", 4..7),
            Atom::bare("é", 8..10),
        ];
        let _ = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 1, &|t, c| c.starts_with(t));
    }

    #[test]
    fn answer_script_falls_back_to_command_line_when_remote_command_has_no_spec() {
        let none = |_: &str| -> Option<Arc<Grammar>> { None };
        let ssh = Spec::parse(
            "export complete [ssh] profile openssh-v1 [
                dest: text
                ...cmd: script at dest
            ]",
            &none,
        )
        .expect("ssh");
        let inv = Inventory::default();
        inv.admit("box".into(), Admission::Known(World::Named("box".into())));
        let shelf = Shelf {
            specs: vec![ssh],
            inventory: inv,
        };
        let atoms = [
            Atom::bare("ssh", 0..3),
            Atom::bare("box", 4..7),
            Atom::bare("ls", 8..10),
        ];
        let ans = Router {
            catalog: &shelf,
            world: &World::Local,
        }
        .answer(&atoms, 2, 2, &|t, c| c.starts_with(t));
        assert!(matches!(
            ans.sections.first().map(|s| &s.verdict),
            Some(Verdict::Deferred(Deferred::CommandLine {
                from_atom: 2,
                byte_start: 8
            }))
        ));
    }
}
