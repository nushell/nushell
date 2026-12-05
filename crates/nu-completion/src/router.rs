//! The declarative completion router built directly over `nu-protocol` [`ExternDecl`]s.
//!
//! One [`Router`] constructs a [`RouteTree`] per family head and produces:
//! - a structured [`Answer`] used for live completions and `completion why` / `preview` / `inspect`;
//! - a syntax-only [`CallHelp`] used for status-line signature help (never running providers).

use crate::{
    call_view::{
        CallView, OptionArity, OptionView, PosKind, PosShape, RuleKind, RuleView,
        effective_placeholder, format_shape_label, is_sequence_shape, list_words,
        parse_terminators, shape_and_completion,
    },
    earley::{Compiled, Cursor, Expect, Granularity, Input},
    scan::{
        Kind, Scan, argv_of_words_command, cluster_mentions_option, is_leader, positionals_for,
        spelling_of, starts_option,
    },
    script::{Quoting, encode_for_quoting, split_simple_command},
    table::Table,
    values::{
        BoundVal, Call, Given, option_given, provider_params, superseded_switches, switch_given,
        values_for_join,
    },
};
use nu_protocol::{
    BuiltinTable, Completion, DeclId, Delegation, ElementKind, ExternDecl, RoutePart, Signature,
    SyntaxShape, TableRef, TableSource, TypeAliasId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
    sync::Arc,
};

/// The most options a typed name may mean for their values to be offered with it.
const MAX_JOINED_OPTIONS: usize = 3;
pub(crate) const MAX_DEPTH: usize = 8;

/// Where a command runs: here, or the remote world a destination was admitted as.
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

/// What a remote destination (`ssh prod`) was admitted as (`completion admit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Known(World),
    Denied,
    Unresolved,
    Ambiguous(Vec<World>),
}

/// Host-supplied declarations, type aliases, providers, and system tables for [`Router`].
pub trait Catalog {
    /// All visible extern declarations in the family headed by `head`.
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>>;

    /// Resolve a `TypeAliasId` to its `(name, shape)`.
    fn resolve_type(&self, _id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        None
    }

    /// Flag-keyed extern sections scoped to a word-level type (`"ff-output -f mp4"`).
    fn type_sections(&self, _id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        Vec::new()
    }

    /// The world a remote destination was admitted as.
    fn world(&self, _destination: &str) -> Admission {
        Admission::Unresolved
    }

    /// Built-in host system values (`users`, `groups`, `processes`, `signals`, `env`, `hosts`).
    fn system(
        &self,
        _table: BuiltinTable,
        _world: &World,
    ) -> Option<Vec<(String, Option<String>)>> {
        None
    }

    /// Commands available to run in `world` (`PATH` executables and visible known externs) that
    /// match `fits(typed, name)`, for resolving the first word of `string@command` / command-line
    /// delegations. Returning `None` leaves the slot as `Verdict::Deferred(Deferred::CommandLine)`.
    fn commands(
        &self,
        _world: &World,
        _typed: &str,
        _fits: &dyn Fn(&str, &str) -> bool,
    ) -> Option<Vec<(String, Option<String>)>> {
        None
    }

    /// The signature of a provider declaration, used for its name and parameter metadata.
    fn provider_signature(&self, _decl_id: DeclId) -> Option<Arc<Signature>> {
        None
    }

    /// Run provider `decl_id` in the local world with parameters bound by name and `asked`.
    fn provide_table(
        &self,
        _decl_id: DeclId,
        _params: &[(String, Vec<String>)],
        _asked: &Asked<'_>,
    ) -> Option<Provided> {
        None
    }

    /// True when bare provider `decl_id` returned a custom-completer envelope (`{builtin: ...}`,
    /// `{delegate: ...}`, `{completions: ..., options: ...}`, or `null`) rather than a table.
    fn is_custom_envelope(
        &self,
        _decl_id: DeclId,
        _params: &[(String, Vec<String>)],
        _asked: &Asked<'_>,
    ) -> bool {
        false
    }

    /// `@expand`: words an unknown subcommand `word` stands for (`co` -> `["checkout"]`).
    fn expand(&self, _provider: DeclId, _word: &str) -> Option<Vec<String>> {
        None
    }

    /// `@expand`: all expandable alias names and optional descriptions offered at dispatch (Gap 8).
    fn expand_names(&self, _provider: DeclId) -> Vec<(String, Option<String>)> {
        Vec::new()
    }

    /// Cached fresh rows for `decl_id` with no parameters in `cwd` (without running it).
    fn kept_table(&self, _decl_id: DeclId, _cwd: Option<&str>) -> Option<Arc<Table>> {
        None
    }
}

/// Whether provider `decl_id` declares `token` (matching what is typed itself).
pub(crate) fn provider_narrows(catalog: &dyn Catalog, decl_id: DeclId) -> bool {
    catalog.provider_signature(decl_id).is_some_and(|sig| {
        (sig.required_positional.iter())
            .chain(&sig.optional_positional)
            .any(|p| p.name == "token")
            || sig.named.iter().any(|f| f.long == "token")
    })
}

/// Display name of provider `decl_id`, for explanations and witnesses.
pub(crate) fn provider_name(catalog: &dyn Catalog, decl_id: DeclId) -> String {
    catalog
        .provider_signature(decl_id)
        .map(|sig| sig.name.clone())
        .unwrap_or_else(|| format!("decl#{}", decl_id.get()))
}

/// How fresh a provider's answer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Freshness {
    #[default]
    Fresh,
    Stale,
    Refreshing,
    Live,
}

impl fmt::Display for Freshness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Refreshing => "refreshing",
            Self::Live => "live",
        })
    }
}

/// A table a provider answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provided {
    pub table: Arc<Table>,
    pub freshness: Freshness,
}

/// What a provider is asked besides its inputs: what is typed and the call it is typed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked<'a> {
    pub typed: &'a str,
    pub words: Vec<&'a str>,
    pub span: Range<usize>,
    pub cwd: Option<&'a str>,
}

impl<'a> Asked<'a> {
    pub(crate) fn at(atoms: &[Atom<'a>], hole: usize, range: Range<usize>, typed: &'a str) -> Self {
        let mut words: Vec<&'a str> = atoms[..hole].iter().map(|a| a.text.unwrap_or("")).collect();
        words.push(typed_prefix(
            atoms[hole].text.unwrap_or(""),
            range.start + typed.len(),
        ));
        Self {
            typed,
            words,
            span: sub_range(&atoms[hole], range),
            cwd: None,
        }
    }
}

// --- Input Atom & Output Answer ---

/// One word of a call passed to [`Router::answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom<'a> {
    pub text: Option<&'a str>,
    pub spread: bool,
    pub span: Range<usize>,
    pub inner: Option<Range<usize>>,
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
    /// True when this offer is the short spelling (`-f`) of an option that also has a long name
    /// (`--foo`). The line editor hides redundant short siblings at bare `-` (matching
    /// `Source::Flags`) while keeping them when the user specifically types `-f`.
    pub short_of_long: bool,
    /// True when a provider declaring `token` already narrowed its own candidates.
    pub pre_filtered: bool,
    /// True when a bare whole-word `@provider` returned an already-quoted custom-completer string.
    pub raw_custom: bool,
    /// True when this offer is an empty-range sequence literal following an open/unmatched hole
    /// (kept only when no primary offers or deferred completions exist for the cursor).
    pub(crate) fallback_literal: bool,
}

impl Offer {
    pub(crate) fn new(
        value: String,
        insert: String,
        replace: Range<usize>,
        description: Option<String>,
        kind: Part,
    ) -> Self {
        Self {
            value,
            insert,
            replace,
            description,
            kind,
            short_of_long: false,
            pre_filtered: false,
            raw_custom: false,
            fallback_literal: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Blocked {
        candidate: String,
        rule: RuleKind,
        other: String,
        label: Option<String>,
    },
    AlreadyGiven(String),
    MissingObligation(RuleKind, Vec<String>),
    Spent {
        candidate: String,
    },
    Reading {
        index: usize,
        of: usize,
    },
    Opened(String),
    Joined {
        source: String,
        column: String,
        filters: Vec<(String, String)>,
        rows: usize,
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
    Custom(DeclId),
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
    /// True when this section resolved the head word of a delegated command line
    /// (`string@command` / `string@(command ...)`).
    pub delegated: bool,
}

impl Section {
    pub(crate) fn new(
        key: Vec<String>,
        part: Part,
        replace: Option<Range<usize>>,
        verdict: Verdict,
    ) -> Self {
        Self {
            owner: Owner { key, part },
            replace,
            witness: None,
            notes: Vec::new(),
            offers: Vec::new(),
            verdict,
            delegated: false,
        }
    }

    pub(crate) fn opaque(key: Vec<String>, part: Part, reason: &str) -> Self {
        Self::new(key, part, None, Verdict::Opaque(reason.into()))
    }

    pub(crate) fn finish_offers(&mut self) {
        if self.offers.is_empty() {
            self.verdict = Verdict::Empty("no-match");
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub sections: Vec<Section>,
}

impl Answer {
    pub fn offers(&self) -> impl Iterator<Item = (&Owner, &Offer)> {
        self.sections
            .iter()
            .flat_map(|s| s.offers.iter().map(move |o| (&s.owner, o)))
    }

    /// Format structured evidence lines for `completion why` and `completion preview`.
    pub fn lines(&self, text: &str) -> Vec<String> {
        use std::fmt::Write as _;
        let mut out = Vec::new();
        for s in &self.sections {
            let mut head = format!("owner={}/{}", s.owner.key.join("/"), s.owner.part);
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
                Verdict::Deferred(Deferred::Custom(id)) => {
                    let _ = write!(head, " defer=custom({})", id.get());
                }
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
                out.push(match note {
                    Note::Blocked {
                        candidate,
                        rule,
                        other,
                        label: Some(label),
                    } => format!("blocked={candidate} rule={rule}({other}) by={label}"),
                    Note::Blocked {
                        candidate,
                        rule,
                        other,
                        label: None,
                    } => format!("blocked={candidate} rule={rule}({other})"),
                    Note::AlreadyGiven(c) => format!("already-given={c}"),
                    Note::MissingObligation(r, g) => format!("pending={r}({})", g.join(",")),
                    Note::Spent { candidate } => format!("spent={candidate}"),
                    Note::Reading { index, of } => format!("reading={index}/{of}"),
                    Note::Opened(section) => format!("section={section}"),
                    Note::Joined {
                        source,
                        column,
                        filters,
                        rows,
                    } => {
                        let filters: Vec<String> =
                            filters.iter().map(|(k, v)| format!("{k}={v}")).collect();
                        format!(
                            "join={source}.{column} where {} rows={rows}",
                            filters.join(",")
                        )
                    }
                });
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

// --- Syntax-only CallHelp for Status Line (Lead Req #1) ---

/// Summary of one positional slot in a reading's signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSummary {
    pub name: String,
    pub shape: String,
    pub optional: bool,
    pub rest: bool,
    pub description: Option<String>,
}

/// The active slot directly under the cursor in one reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveSlot {
    /// Cursor is at a flag's value (`-t <target-session>` or `--color=<when>`).
    FlagValue {
        spelling: String,
        shape: String,
        description: Option<String>,
        optional_attached: bool,
    },
    /// Cursor is at a positional slot.
    Positional(SlotSummary),
    /// Cursor is inside a sequence-typed slot or glued flag, showing what pieces are expected.
    Sequence {
        slot_name: String,
        expected: Vec<String>,
        description: Option<String>,
    },
    /// Cursor is at a subcommand dispatch position.
    Subcommand { choices: Vec<String> },
    /// Cursor is typing an option name (`-` or `--...`).
    OptionName,
    /// Cursor is inside a delegated command line (`sudo git ...`).
    Delegated,
    /// No further positional slot is declared by this reading.
    None,
}

/// Syntax-only help for one alive reading at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingHelp {
    pub active: ActiveSlot,
    /// Remaining positional slots after `active` (excluding already-satisfied ones).
    pub remaining: Vec<SlotSummary>,
    pub description: String,
}

/// Syntax-only signature help at the cursor derived directly from [`ExternDecl`] readings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallHelp {
    pub route: Vec<String>,
    pub readings: Vec<ReadingHelp>,
}

/// Wrapper that exposes only syntax (`family`, `resolve_type`, `type_sections`) so status-line
/// inspection and highlighting can never run providers or touch system/world state.
#[derive(Clone, Copy)]
pub(crate) struct SyntaxOnlyCatalog<'c>(pub(crate) &'c dyn Catalog);

impl Catalog for SyntaxOnlyCatalog<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.0.family(head)
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<(String, SyntaxShape)> {
        self.0.resolve_type(id)
    }
    fn type_sections(&self, id: TypeAliasId) -> Vec<Arc<ExternDecl>> {
        self.0.type_sections(id)
    }
}

// --- Router ---

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Inherited<'a> {
    pub(crate) cwd: Option<&'a str>,
    pub(crate) values: &'a [BoundVal],
}

pub struct Router<'a> {
    pub catalog: &'a dyn Catalog,
    pub world: &'a World,
}

impl<'a> Router<'a> {
    /// Route a call represented by `atoms` with cursor inside atom `hole` at decoded offset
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
        let has_primary = sections.iter().any(|sec| {
            sec.delegated
                || matches!(sec.verdict, Verdict::Deferred(_))
                || sec.offers.iter().any(|o| !o.fallback_literal)
        });
        if has_primary {
            for sec in &mut sections {
                sec.offers.retain(|o| !o.fallback_literal);
            }
            sections
                .retain(|sec| !sec.offers.is_empty() || !matches!(sec.verdict, Verdict::Offered));
        }
        Answer { sections }
    }

    /// Syntax-only signature help at the cursor, derived directly from [`ExternDecl`] readings.
    /// Never runs providers or shell hooks.
    pub fn describe_at(
        &self,
        atoms: &[Atom<'_>],
        hole: usize,
        typed_in_hole: usize,
    ) -> Option<CallHelp> {
        let syntax = SyntaxOnlyCatalog(self.catalog);
        describe_call(&syntax, atoms, 0, hole, typed_in_hole, 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn route_call(
        &self,
        atoms: &[Atom<'_>],
        base: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        resolve_route(
            self.catalog,
            atoms,
            base,
            hole,
            depth,
            true,
            &mut |atoms, words, route, hole, depth| {
                let typed = typed_prefix(words[hole].unwrap_or(""), typed_in_hole);
                let option_like = |word: &str| {
                    route
                        .readings
                        .iter()
                        .any(|r| starts_option(&r.view, word) || is_leader(&r.view, word))
                        || word == "-"
                };
                let selector_names: BTreeSet<String> =
                    route.selectors.iter().map(|(s, _)| s.clone()).collect();
                if !route.node_claims_hole && !route.selectors.is_empty() && !option_like(typed) {
                    let replace = atoms[hole].span.clone();
                    let mut section = Section::new(
                        route.route_key.clone(),
                        Part::Dispatch,
                        Some(replace.clone()),
                        Verdict::Offered,
                    );
                    for (sel, desc) in &route.selectors {
                        if fits(typed, sel) {
                            section.offers.push(Offer::new(
                                sel.clone(),
                                sel.clone(),
                                replace.clone(),
                                desc.clone(),
                                Part::Dispatch,
                            ));
                        }
                    }
                    if !section.offers.is_empty() {
                        sections.push(section);
                    }
                }

                let inherited = Inherited {
                    cwd: route.root_cwd,
                    values: &route.ancestors,
                };
                let check_alive = route.readings.len() > 1;
                let answers = route
                    .readings
                    .iter()
                    .map(|reading| {
                        let (view, scan) = (&reading.view, &reading.scan);
                        let call = Call {
                            view,
                            atoms,
                            words,
                            scan,
                            hole,
                            fits,
                            inherited,
                            depth,
                        };
                        let alive = !check_alive || ruled_out(&call, self.catalog).is_none();
                        let mut own = Vec::new();
                        self.answer_site(&call, typed_in_hole, &selector_names, &mut own);
                        harvest_section_values(
                            view,
                            &route.keyed,
                            atoms,
                            scan,
                            hole,
                            typed_in_hole,
                            fits,
                            &mut own,
                        );
                        for section in &mut own {
                            section.notes.extend(
                                reading.opened.iter().map(|s| Note::Opened(route_label(s))),
                            );
                        }
                        (own, alive)
                    })
                    .collect();
                merge_readings(answers, sections);
            },
        );
    }

    fn answer_options_and_value(&self, cx: &Call<'_, '_>, at: usize, sections: &mut Vec<Section>) {
        self.answer_options(cx, at, sections);
        self.answer_option_word_as_value(cx, at, sections);
    }

    fn answer_site(
        &self,
        cx: &Call<'_, '_>,
        typed_in_hole: usize,
        selectors: &BTreeSet<String>,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole) = (cx.view, cx.atoms, cx.words, cx.scan, cx.hole);
        let value = words[hole].unwrap_or("");
        let at = typed_in_hole.min(value.len());
        let whole = 0..value.len();
        let ev = scan.at(hole, at).cloned();
        match ev.map(|e| (e.kind, e.sub)) {
            Some((Kind::Tail { slot }, _)) => {
                if is_leader(view, value) && scan.options_allowed_at_hole {
                    self.answer_options_and_value(cx, at, sections);
                } else {
                    self.answer_tail(cx, slot, typed_in_hole, sections);
                }
            }
            Some((Kind::Body { slot }, _)) => self.answer_body(cx, slot, typed_in_hole, sections),
            Some((Kind::Operand { slot }, _))
                if let Some(holes) = view.options[slot].word_holes() =>
            {
                let run = cx.operand_run(slot, hole);
                let key = view.option_key(slot);
                self.answer_words(cx, &key, holes, run, typed_in_hole, sections);
            }
            Some((Kind::Attached { slot }, _)) if view.options[slot].is_glued() => {
                self.answer_glued(cx, slot, at, sections);
            }
            Some((kind @ (Kind::Operand { slot } | Kind::Attached { slot }), sub)) => {
                let range = if matches!(kind, Kind::Attached { .. }) {
                    sub
                } else {
                    whole
                };
                let key = view.option_key(slot);
                let opt = &view.options[slot];
                let bind_key = opt.bind_key();
                if let Some(shape) = opt.value_shape() {
                    self.answer_shape(
                        cx,
                        &key,
                        shape,
                        None,
                        Some(&bind_key),
                        range,
                        at,
                        Part::Value,
                        &BTreeSet::new(),
                        sections,
                    );
                } else {
                    sections.push(Section::new(
                        key,
                        Part::Value,
                        Some(sub_range(&atoms[hole], range)),
                        Verdict::Deferred(Deferred::Fallback),
                    ));
                }
            }
            Some((Kind::Positional { slot: Some(slot) }, _)) => {
                if is_leader(view, value) && scan.options_allowed_at_hole {
                    self.answer_options_and_value(cx, at, sections);
                } else {
                    // A word that could be an optional positional could as well be any one after
                    // it, up to and including the first that must be written:
                    // `(revision)? file` offers revisions and files alike. A rest after it is
                    // only reached once the optional ones are filled, as Nushell reads them.
                    let (active, _) = active_positionals(view, scan, hole);
                    let mut slots = vec![slot];
                    if let Some(mut idx) = active.iter().position(|&p| p == slot) {
                        while view.positionals[active[idx]].kind == PosKind::Optional
                            && let Some(&next) = active.get(idx + 1)
                            && view.positionals[next].kind != PosKind::Rest
                        {
                            slots.push(next);
                            idx += 1;
                        }
                    }
                    for slot in slots {
                        let pos = &view.positionals[slot];
                        let key = view.positional_key(slot);
                        match &pos.shape {
                            PosShape::Literal(word) => {
                                let typed = value.get(..at).unwrap_or("");
                                offer_literal(
                                    key,
                                    &atoms[hole],
                                    &whole,
                                    word,
                                    pos.description.clone(),
                                    !selectors.contains(word) && (cx.fits)(typed, word),
                                    true,
                                    sections,
                                );
                            }
                            PosShape::Single(shape) => {
                                self.answer_shape(
                                    cx,
                                    &key,
                                    shape,
                                    Some(&pos.name),
                                    Some(pos.bind_key()),
                                    whole.clone(),
                                    at,
                                    Part::Positional,
                                    selectors,
                                    sections,
                                );
                            }
                            PosShape::Words(holes) => {
                                self.answer_words(
                                    cx,
                                    &key,
                                    holes,
                                    hole..words.len(),
                                    typed_in_hole,
                                    sections,
                                );
                            }
                        }
                    }
                }
            }
            Some((Kind::Positional { slot: None }, _)) => {
                // A truly bare `extern foo []` (no options, no positionals, no subcommands) or
                // a command-wide `@complete` defers to fallback/files (stray_paths.rs); an extern
                // that declared specific flags/positionals owns the call and does not fall back.
                if (view.is_bare_empty() && selectors.is_empty()) || view.has_command_wide {
                    sections.push(Section::new(
                        view.route.clone(),
                        Part::Positional,
                        Some(sub_range(&atoms[hole], whole)),
                        Verdict::Deferred(Deferred::Fallback),
                    ));
                }
            }
            Some((Kind::Option { .. } | Kind::Name, _)) => {
                self.answer_options_and_value(cx, at, sections);
            }
            Some((Kind::Unproved, _)) if starts_option(view, value) => {
                self.answer_options_and_value(cx, at, sections);
            }
            Some((Kind::Unproved, _)) => {
                sections.push(Section::opaque(
                    view.route.clone(),
                    Part::Call,
                    "unproved-preceding-word",
                ));
            }
            _ => {}
        }
    }

    fn answer_options(&self, cx: &Call<'_, '_>, at: usize, sections: &mut Vec<Section>) {
        let (view, atoms, scan, hole, fits) = (cx.view, cx.atoms, cx.scan, cx.hole, cx.fits);
        let value = atoms[hole].text.unwrap_or("");
        let name_end = spelling_of(value).len();
        let typed = typed_prefix(value, at.min(name_end));
        let replace = sub_range(&atoms[hole], 0..name_end);

        let written = written_options(scan, hole);
        let standing = view.standing(&written);
        let is_single_use = |idx: usize| {
            view.options[idx].once
                || view.rules.iter().any(|r| {
                    matches!(r.kind, RuleKind::AtMostOne | RuleKind::ExactlyOne)
                        && r.group.contains(&idx)
                })
        };

        let mut section = Section::new(
            view.route.clone(),
            Part::OptionName,
            Some(replace.clone()),
            Verdict::Offered,
        );
        section.notes = standing
            .missing
            .iter()
            .map(|(r, g)| Note::MissingObligation(*r, g.iter().map(|s| (*s).to_owned()).collect()))
            .collect();

        let mut valued: Vec<(usize, &str)> = Vec::new();
        let mut glued_at_leader: Vec<usize> = Vec::new();

        for (idx, opt) in view.options.iter().enumerate() {
            if is_single_use(idx) && written.contains(&idx) {
                section.notes.push(Note::AlreadyGiven(opt.name.clone()));
                continue;
            }
            if let Some((rule, other)) = view.blocked_by(&written, idx) {
                section.notes.push(Note::Blocked {
                    candidate: opt.name.clone(),
                    rule: rule.kind,
                    other: other.to_owned(),
                    label: rule.label.clone(),
                });
                continue;
            }
            // When typing the leading literal of a glued option (`+` of `+<toolchain>`, `-I` of
            // `-I<dir>`), complete its glued hole directly.
            if opt.is_glued() && !typed.is_empty() && typed == opt.leading {
                glued_at_leader.push(idx);
                continue;
            }
            let has_long = opt.leading.starts_with("--");
            let short_typed = typed.len() > 1 && typed.starts_with('-') && !typed.starts_with("--");
            let prefer_short =
                short_typed && opt.short.as_deref().is_some_and(|s| s.starts_with(typed));
            let spellings = if prefer_short {
                [opt.short.as_deref(), Some(opt.leading.as_str())]
            } else {
                [Some(opt.leading.as_str()), opt.short.as_deref()]
            };
            let fitting = spellings.into_iter().flatten().filter(|s| {
                if typed.starts_with("--") {
                    s.starts_with("--") && fits(typed, s)
                } else {
                    (typed == "-" && s.starts_with('-')) || fits(typed, s)
                }
            });
            for spelling in fitting.take(if typed == "-" { usize::MAX } else { 1 }) {
                if opt.takes_value() {
                    valued.push((idx, spelling));
                }
                let mut offer = Offer::new(
                    spelling.to_owned(),
                    spelling.to_owned(),
                    replace.clone(),
                    opt.description.clone(),
                    Part::OptionName,
                );
                offer.short_of_long = has_long && opt.short.as_deref() == Some(spelling);
                section.offers.push(offer);
            }
        }

        let joined: Vec<(usize, &str, &str)> = valued
            .into_iter()
            .filter_map(|(idx, spelling)| match spelling.starts_with("--") {
                true => (typed.len() > 2).then_some((idx, spelling, "=")),
                false => (spelling == typed).then_some((idx, spelling, "")),
            })
            .collect();
        if joined.len() <= MAX_JOINED_OPTIONS {
            for (idx, spelling, joiner) in joined {
                let described = &view.options[idx].description;
                for (val, description) in self.option_values(view, idx) {
                    let form = format!("{spelling}{joiner}{val}");
                    if fits(typed, &form) {
                        push_offer(
                            &mut section,
                            &atoms[hole],
                            &(0..name_end),
                            &form,
                            description.or_else(|| described.clone()),
                            Part::OptionName,
                        );
                    }
                }
            }
        }

        for idx in glued_at_leader {
            self.answer_glued(cx, idx, at, sections);
        }

        // Extend a valid multi-letter short switch cluster (`pm -Sy⌶` -> `-Syu`, `-Syy`).
        if section.offers.is_empty()
            && typed.len() > 2
            && typed.starts_with('-')
            && !typed.starts_with("--")
            && !typed.contains('=')
        {
            let hole_slots: Vec<usize> = scan
                .of_atom(hole)
                .map(|ev| match ev.kind {
                    Kind::Option { slot } if view.options[slot].arity == OptionArity::Switch => {
                        Some(slot)
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            if !hole_slots.is_empty() {
                let cluster_written: Vec<usize> =
                    written.iter().copied().chain(hole_slots).collect();
                for (idx, opt) in view.options.iter().enumerate() {
                    let Some(letter) = (opt.arity == OptionArity::Switch)
                        .then(|| {
                            opt.short_letter()
                                .or_else(|| opt.leading.strip_prefix('-'))
                                .filter(|s| s.chars().count() == 1)
                        })
                        .flatten()
                    else {
                        continue;
                    };
                    if (is_single_use(idx) && cluster_written.contains(&idx))
                        || view.blocked_by(&cluster_written, idx).is_some()
                    {
                        continue;
                    }
                    push_offer(
                        &mut section,
                        &atoms[hole],
                        &(0..name_end),
                        &format!("{typed}{letter}"),
                        opt.description.clone(),
                        Part::OptionName,
                    );
                }
            }
        }

        if !section.offers.is_empty() || !section.notes.is_empty() || sections.is_empty() {
            if section.notes.is_empty() {
                section.finish_offers();
            }
            sections.push(section);
        }
    }

    fn option_values(&self, view: &CallView, opt_idx: usize) -> Vec<(String, Option<String>)> {
        let Some(shape) = view.options[opt_idx].value_shape() else {
            return Vec::new();
        };
        let (base, completion) = shape_and_completion(self.catalog, shape);
        match (completion, base) {
            (Some(Completion::List(words)), _) => {
                list_words(&words).into_iter().map(|w| (w, None)).collect()
            }
            (Some(Completion::Table(source)), _) => match &source.table {
                TableRef::Builtin(BuiltinTable::Cwd | BuiltinTable::None) => Vec::new(),
                TableRef::Builtin(table) => {
                    self.catalog.system(*table, self.world).unwrap_or_default()
                }
                _ => Vec::new(),
            },
            (None, SyntaxShape::Boolean) => {
                vec![("true".into(), None), ("false".into(), None)]
            }
            _ => Vec::new(),
        }
    }

    fn answer_option_word_as_value(
        &self,
        cx: &Call<'_, '_>,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole, fits) =
            (cx.view, cx.atoms, cx.words, cx.scan, cx.hole, cx.fits);
        let (positionals, taken) = active_positionals(view, scan, hole);
        let rest = positionals
            .last()
            .copied()
            .filter(|&p| view.positionals[p].kind == PosKind::Rest);
        let Some(slot) = positionals.get(taken).copied().or(rest) else {
            return;
        };

        let pos = &view.positionals[slot];
        let hole_word = words[hole].unwrap_or("");

        // Gap 7: at bare `-` (or any `-...` word), a word-level sequence rest (e.g. `find-expr`)
        // offers its flags and `-`-prefixed literals with descriptions, without delegating a
        // trailing `...command` (so `sudo --back` stays on `sudo`'s options).
        if let PosShape::Words(holes) = &pos.shape {
            let run_start = scan.tail_start().unwrap_or(hole);
            let Some(rel_hole) = hole.checked_sub(run_start) else {
                return;
            };
            let inline = !(holes.len() == 1
                && matches!(holes[0].shape.strip_completion(), SyntaxShape::TypeRef(_)));
            let compiled = Compiled::for_words(self.catalog, holes, &cx.view.join_keys, inline);
            let cursor = Cursor {
                at: rel_hole,
                offset: at,
                fits,
            };
            let Ok(parse) = compiled.parse(Input::Words(&words[run_start..]), Some(cursor)) else {
                return;
            };
            let mut sec = Section::new(
                view.positional_key(slot),
                Part::OptionName,
                None,
                Verdict::Offered,
            );
            for cand in &parse.candidates {
                let range = cand.replace.clone();
                let typed = hole_word
                    .get(range.start..at.max(range.start))
                    .unwrap_or("");
                match &cand.expect {
                    Expect::Flag(flag) => {
                        let flag = compiled.flag(*flag);
                        push_offer(
                            &mut sec,
                            &atoms[hole],
                            &range,
                            &flag.spelling,
                            flag.description.clone(),
                            Part::OptionName,
                        );
                    }
                    Expect::Literal(text)
                        if text.starts_with('-') && typed != text && fits(typed, text) =>
                    {
                        push_offer(&mut sec, &atoms[hole], &range, text, None, Part::Value);
                    }
                    _ => {}
                }
            }
            if !sec.offers.is_empty() {
                sec.replace = sec.offers.first().map(|o| o.replace.clone());
                sections.push(sec);
            }
            return;
        }

        if let Some(command) = argv_of_words_command(view, self.catalog, slot) {
            let start = scan.tail_start().unwrap_or(hole);
            self.answer_argv_of_words(cx, &command, start, at, sections);
            return;
        }

        let rest_started = pos.kind == PosKind::Rest
            && scan
                .events
                .iter()
                .any(|ev| ev.atom < hole && ev.kind == Kind::Positional { slot: Some(slot) });
        let takes_dashes = match &pos.shape {
            PosShape::Literal(w) => w.starts_with('-'),
            PosShape::Single(shape) => match shape_and_completion(self.catalog, shape).1 {
                Some(Completion::Command(decl_id)) => {
                    rest_started || provider_narrows(self.catalog, decl_id)
                }
                Some(Completion::Table(source)) => match source.table {
                    TableRef::Provider(decl_id) => provider_narrows(self.catalog, decl_id),
                    _ => false,
                },
                Some(Completion::List(words)) => {
                    list_words(&words).iter().any(|w| w.starts_with('-'))
                }
                _ => false,
            },
            PosShape::Words(_) => true,
        };
        if takes_dashes || !hole_word.starts_with('-') {
            let whole = 0..hole_word.len();
            let key = view.positional_key(slot);
            match &pos.shape {
                PosShape::Single(shape) => {
                    self.answer_shape(
                        cx,
                        &key,
                        shape,
                        Some(&pos.name),
                        Some(pos.bind_key()),
                        whole,
                        at,
                        Part::Positional,
                        &BTreeSet::new(),
                        sections,
                    );
                }
                PosShape::Literal(w) => {
                    let typed = hole_word.get(..at).unwrap_or("");
                    offer_literal(
                        key,
                        &atoms[hole],
                        &whole,
                        w,
                        pos.description.clone(),
                        fits(typed, w),
                        false,
                        sections,
                    );
                }
                PosShape::Words(_) => {}
            }
        }
    }

    fn answer_tail(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole, fits, depth) = (
            cx.view, cx.atoms, cx.words, cx.scan, cx.hole, cx.fits, cx.depth,
        );
        let Some(start) = scan.tail_start() else {
            return;
        };
        let pos = &view.positionals[slot];
        let key = view.positional_key(slot);
        match &pos.shape {
            PosShape::Words(holes) => {
                self.answer_words(cx, &key, holes, start..words.len(), typed_in_hole, sections);
            }
            PosShape::Single(shape) => match shape_and_completion(self.catalog, shape).1 {
                Some(Completion::Delegation(Delegation::Command { until, .. })) => {
                    let start =
                        last_terminated(words, &until, start, hole).map_or(start, |i| i + 1);
                    self.answer_delegated_command(
                        key,
                        Part::Positional,
                        atoms,
                        start,
                        hole,
                        typed_in_hole,
                        fits,
                        depth,
                        sections,
                    );
                }
                Some(Completion::Delegation(
                    delegation @ (Delegation::Remote { .. } | Delegation::Script { .. }),
                )) => {
                    let remote_world = if let Delegation::Remote {
                        destination: Some(dest),
                    } = delegation
                        && let Some(wslot) = view.positional_by_name(&dest.item)
                    {
                        let admission = bound_positional_value(words, scan, wslot, hole)
                            .map(|d| world_key(self.catalog, view, wslot, d))
                            .map(|d| self.catalog.world(d));
                        match admission {
                            Some(Admission::Known(w)) => Some(w),
                            None | Some(Admission::Unresolved) if view.has_command_wide => {
                                sections.push(Section::new(
                                    key,
                                    Part::Positional,
                                    Some(atoms[hole].span.clone()),
                                    Verdict::Deferred(Deferred::Fallback),
                                ));
                                return;
                            }
                            other => {
                                let reason = match other {
                                    Some(Admission::Denied) => "world-denied",
                                    Some(Admission::Ambiguous(_)) => "world-ambiguous",
                                    _ => "world-unresolved",
                                };
                                sections.push(Section::opaque(key, Part::Positional, reason));
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    self.answer_script(
                        key,
                        remote_world.as_ref().unwrap_or(self.world),
                        atoms,
                        start,
                        hole,
                        typed_in_hole,
                        fits,
                        depth,
                        sections,
                    );
                }
                Some(Completion::Delegation(Delegation::ArgvOf {
                    command,
                    split: None,
                })) => {
                    self.answer_argv_of_words(cx, &command.item, start, typed_in_hole, sections);
                }
                _ => {}
            },
            PosShape::Literal(_) => {}
        }
    }

    /// Build synthetic call atoms by prepending `command`'s whitespace-separated words before `rest`.
    fn answer_argv_of_words(
        &self,
        cx: &Call<'_, '_>,
        command: &str,
        start: usize,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let Some(offset) = cx.hole.checked_sub(start) else {
            return;
        };
        let (synthetic, prefix) = argv_of_atoms(command, &cx.atoms[start..]);
        if prefix == 0 {
            return;
        }
        self.route_call(
            &synthetic,
            0,
            prefix + offset,
            typed_in_hole,
            cx.fits,
            cx.depth + 1,
            sections,
        );
    }

    fn answer_body(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole, fits, depth) = (
            cx.view, cx.atoms, cx.words, cx.scan, cx.hole, cx.fits, cx.depth,
        );
        let Some((until, placeholder)) = body_command_spec(self.catalog, &view.options[slot])
        else {
            return;
        };
        let range = body_range(scan, slot, hole, atoms.len());
        let key = view.option_key(slot);
        self.answer_delegated_command(
            key.clone(),
            Part::Value,
            &atoms[..range.end],
            range.start,
            hole,
            typed_in_hole,
            fits,
            depth,
            sections,
        );
        if hole > range.start {
            let value = words[hole].unwrap_or("");
            push_body_terminators(
                key,
                &until,
                placeholder.as_deref(),
                &words[range.start..hole],
                &atoms[hole],
                0..value.len(),
                typed_prefix(value, typed_in_hole),
                fits,
                sections,
            );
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
        let mut text = String::new();
        let mut segs: Vec<(Range<usize>, usize)> = Vec::new();
        for (idx, atom) in atoms.iter().enumerate().skip(start) {
            if idx > start {
                text.push(' ');
            }
            let Some(s) = atom.text else {
                sections.push(Section::opaque(key, Part::Positional, "dynamic-script"));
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
            sections.push(Section::opaque(
                key,
                Part::Positional,
                "unproved-shell-fragment",
            ));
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
        sub_router.answer_delegated_command(
            key.clone(),
            Part::Positional,
            &inner_atoms,
            0,
            shole,
            inner_typed,
            fits,
            depth,
            sections,
        );
        if let Some(sec) = sections.get_mut(before)
            && matches!(sec.verdict, Verdict::Deferred(Deferred::CommandLine { .. }))
        {
            sec.replace = Some(atoms[hole].span.clone());
            sec.verdict = Verdict::Deferred(Deferred::CommandLine {
                from_atom: start,
                byte_start: atoms[start].span.start,
            });
        }
    }

    /// Resolve the first word of a delegated command line (`hole == start`) via `Catalog::commands`.
    /// Returns `false` when the catalog leaves command-head resolution deferred or when `typed` is
    /// path-like (`./script`, `/bin/ls`).
    pub(crate) fn offer_command_head(
        &self,
        section: &mut Section,
        atom: &Atom<'_>,
        range: Range<usize>,
        typed: &str,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> bool {
        if typed.starts_with(['.', '~', '/']) || typed.contains(std::path::is_separator) {
            return false;
        }
        let Some(commands) = self.catalog.commands(self.world, typed, fits) else {
            return false;
        };
        section.delegated = true;
        let mut seen = BTreeSet::new();
        for (name, desc) in commands {
            if fits(typed, &name) && seen.insert(name.clone()) {
                push_offer(section, atom, &range, &name, desc, Part::Dispatch);
            }
        }
        section.finish_offers();
        true
    }

    /// Route a delegated command slice `atoms[start..]` with cursor at `hole`, resolving its first
    /// word via [`Self::offer_command_head`] when `hole == start`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_delegated_command(
        &self,
        key: Vec<String>,
        part: Part,
        atoms: &[Atom<'_>],
        start: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        if hole == start {
            let value = atoms[hole].text.unwrap_or("");
            let mut sec = Section::new(
                key.clone(),
                part.clone(),
                Some(atoms[hole].span.clone()),
                Verdict::Offered,
            );
            if self.offer_command_head(
                &mut sec,
                &atoms[hole],
                0..value.len(),
                typed_prefix(value, typed_in_hole),
                fits,
            ) {
                sections.push(sec);
                return;
            }
        }
        let before = sections.len();
        self.route_call(atoms, start, hole, typed_in_hole, fits, depth + 1, sections);
        if sections.len() == before {
            sections.push(Section::new(
                key,
                part,
                Some(atoms[hole].span.clone()),
                Verdict::Deferred(Deferred::CommandLine {
                    from_atom: start,
                    byte_start: atoms[start].span.start,
                }),
            ));
        }
    }
}

fn world_key<'d>(catalog: &dyn Catalog, view: &CallView, pos_idx: usize, dest: &'d str) -> &'d str {
    let PosShape::Single(shape) = &view.positionals[pos_idx].shape else {
        return dest;
    };
    if !is_sequence_shape(catalog, shape) {
        return dest;
    }
    let compiled = Compiled::for_shape(
        catalog,
        shape,
        Some(&view.positionals[pos_idx].name),
        &view.join_keys,
        true,
        Granularity::Chars,
    );
    let Ok(parse) = compiled.parse(Input::Chars(dest), None) else {
        return dest;
    };
    (parse.readings.iter())
        .find_map(|reading| reading.keyed(&compiled, "host").next())
        .and_then(|binding| dest.get(binding.range.clone()))
        .unwrap_or(dest)
}

pub(crate) fn sub_range(atom: &Atom<'_>, decoded: Range<usize>) -> Range<usize> {
    if let Some(inner) = &atom.inner {
        let start = (inner.start + decoded.start).min(inner.end);
        let end = (inner.start + decoded.end).min(inner.end);
        start..end
    } else {
        atom.span.clone()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_body_terminators(
    key: Vec<String>,
    until: &[String],
    placeholder: Option<&str>,
    body_words: &[Option<&str>],
    atom: &Atom<'_>,
    range: Range<usize>,
    typed: &str,
    fits: &dyn Fn(&str, &str) -> bool,
    sections: &mut Vec<Section>,
) {
    let mut tsec = Section::new(
        key,
        Part::Terminator,
        Some(sub_range(atom, range.clone())),
        Verdict::Offered,
    );
    for (word, is_ph) in body_expectations(until, placeholder, body_words) {
        if fits(typed, &word) {
            let (desc, part) = if is_ph {
                (
                    (word == "{}").then(|| "matched path placeholder".to_owned()),
                    Part::Value,
                )
            } else {
                (None, Part::Terminator)
            };
            push_offer(&mut tsec, atom, &range, &word, desc, part);
        }
    }
    if !tsec.offers.is_empty() {
        sections.push(tsec);
    }
}

pub(crate) fn push_offer(
    section: &mut Section,
    atom: &Atom<'_>,
    decoded: &Range<usize>,
    candidate: &str,
    description: Option<String>,
    kind: Part,
) {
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
    section.offers.push(Offer::new(
        candidate.to_owned(),
        insert,
        replace,
        description,
        kind,
    ));
}

/// The directory a call runs in: the last `cwd`-annotated option/positional, else inherited.
pub(crate) fn call_cwd<'a>(
    view: &CallView,
    words: &[Option<&'a str>],
    scan: &Scan,
    hole: usize,
    inherited: Option<&'a str>,
) -> Option<&'a str> {
    (view.options.iter().enumerate().rev())
        .find(|(_, opt)| opt.cwd)
        .and_then(|(idx, _)| bound_option_value(words, scan, idx, hole))
        .or_else(|| {
            (view.positionals.iter().enumerate().rev())
                .find(|(_, pos)| pos.cwd)
                .and_then(|(idx, _)| bound_positional_value(words, scan, idx, hole))
        })
        .or(inherited)
}

fn bound_option_value<'a>(
    words: &[Option<&'a str>],
    scan: &Scan,
    opt_idx: usize,
    hole: usize,
) -> Option<&'a str> {
    (scan.events.iter().rev())
        .filter(|ev| ev.atom != hole)
        .find_map(|ev| match ev.kind {
            Kind::Operand { slot } if slot == opt_idx => words[ev.atom],
            Kind::Attached { slot } if slot == opt_idx => {
                words[ev.atom].and_then(|w| w.get(ev.sub.clone()))
            }
            _ => None,
        })
}

fn bound_positional_value<'a>(
    words: &[Option<&'a str>],
    scan: &Scan,
    pos_idx: usize,
    hole: usize,
) -> Option<&'a str> {
    (scan.events.iter().rev())
        .filter(|ev| ev.atom != hole)
        .find_map(|ev| match ev.kind {
            Kind::Positional { slot: Some(s) } if s == pos_idx => words[ev.atom],
            _ => None,
        })
}

fn given_by_options(view: &CallView, words: &[Option<&str>], scan: &Scan, upto: usize) -> Given {
    let mut out = Given::new();
    let superseded = superseded_switches(view, scan);
    for ev in scan.events.iter().filter(|ev| ev.atom < upto) {
        let (slot, value) = match ev.kind {
            Kind::Option { slot }
                if !view.options[slot].takes_value() && !view.options[slot].is_glued() =>
            {
                if !superseded.contains(&ev.atom) {
                    out.push(switch_given(view, slot));
                }
                continue;
            }
            Kind::Operand { slot } => (slot, words[ev.atom]),
            Kind::Attached { slot } if !view.options[slot].is_glued() => {
                (slot, words[ev.atom].and_then(|w| w.get(ev.sub.clone())))
            }
            _ => continue,
        };
        if let Some(value) = value {
            out.push(option_given(&view.options[slot], value));
        }
    }
    out
}

fn route_label(decl: &ExternDecl) -> String {
    decl.route
        .iter()
        .map(|part| match part {
            RoutePart::Word(w) => w.item.clone(),
            RoutePart::Type(_) => "<type>".to_owned(),
            RoutePart::Flag {
                flag,
                value: Some(v),
            } => format!("{} {}", flag.item, v.item),
            RoutePart::Flag { flag, value: None } => flag.item.clone(),
            RoutePart::Hole { hole: h, .. } => {
                format!("<{}>", h.name.as_ref().map_or("_", |n| n.item.as_str()))
            }
            RoutePart::Terminator(_) => "--".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn given_to<'w>(
    view: &CallView,
    words: &[Option<&'w str>],
    scan: &Scan,
    name: &str,
    hole: usize,
) -> Vec<&'w str> {
    let Some(slot) = view.option_any(name) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ev in scan.events.iter().filter(|ev| ev.atom != hole) {
        match ev.kind {
            Kind::Option { slot: s } if s == slot && !view.options[slot].takes_value() => {
                out.push("");
            }
            Kind::Operand { slot: s } if s == slot => out.extend(words[ev.atom]),
            Kind::Attached { slot: s } if s == slot => {
                out.extend(words[ev.atom].and_then(|w| w.get(ev.sub.clone())));
            }
            // Gap 4: a short cluster like `-Syu` mentions `-S` before `"pm -S"` opens.
            Kind::Unknown
                if !view.options[slot].takes_value()
                    && words[ev.atom].is_some_and(|w| cluster_mentions_option(view, w, slot)) =>
            {
                out.push("");
            }
            _ => {}
        }
    }
    out
}

// --- RouteTree & Routing ---

struct RouteNode {
    word: String,
    decls: Vec<Arc<ExternDecl>>,
    sections: Vec<Arc<ExternDecl>>,
    children: BTreeMap<String, RouteNode>,
    aliases: Vec<String>,
    prefix: bool,
    expand: Option<DeclId>,
}

impl RouteNode {
    fn new(word: String) -> Self {
        Self {
            word,
            decls: Vec::new(),
            sections: Vec::new(),
            children: BTreeMap::new(),
            aliases: Vec::new(),
            prefix: false,
            expand: None,
        }
    }

    fn description(&self) -> Option<String> {
        self.decls
            .iter()
            .find_map(|d| (!d.description().is_empty()).then(|| d.description().to_owned()))
    }

    fn match_child(&self, word: &str) -> Option<&RouteNode> {
        self.children
            .get(word)
            .or_else(|| {
                self.children
                    .values()
                    .find(|child| child.aliases.iter().any(|a| a == word))
            })
            .or_else(|| {
                if !self.prefix || word.is_empty() {
                    return None;
                }
                let mut matches = self.children.values().filter(|child| {
                    child.word.starts_with(word)
                        || child.aliases.iter().any(|a| a.starts_with(word))
                });
                match (matches.next(), matches.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            })
    }
}

struct RouteTree {
    root: RouteNode,
}

impl RouteTree {
    fn build(head: &str, family: &[Arc<ExternDecl>]) -> Self {
        let mut root = RouteNode::new(head.to_owned());
        for decl in family {
            if matches!(decl.route.first(), Some(RoutePart::Type(_))) {
                continue;
            }
            let words: Vec<String> = decl
                .route
                .iter()
                .filter_map(|part| match part {
                    RoutePart::Word(w) => Some(w.item.clone()),
                    _ => None,
                })
                .collect();
            let mut node = &mut root;
            for w in words.iter().skip(1) {
                node = node
                    .children
                    .entry(w.clone())
                    .or_insert_with(|| RouteNode::new(w.clone()));
            }
            if decl.is_section() {
                node.sections.push(Arc::clone(decl));
            } else {
                node.prefix |= decl.prefix;
                if let Some(expand) = &decl.expand {
                    node.expand = Some(expand.item);
                }
                for alias in &decl.aliases {
                    if !node.aliases.contains(&alias.item) {
                        node.aliases.push(alias.item.clone());
                    }
                }
                node.decls.push(Arc::clone(decl));
            }
        }
        Self { root }
    }
}

pub(crate) enum Routed<'w> {
    Unknown,
    Again { sub_start: usize, end: usize },
    Expanded { at: usize, expansion: Vec<String> },
    Call(Route<'w>),
}

pub(crate) struct Route<'w> {
    pub(crate) route_key: Vec<String>,
    pub(crate) node_claims_hole: bool,
    pub(crate) selectors: Vec<(String, Option<String>)>,
    pub(crate) readings: Vec<RouteReading>,
    pub(crate) keyed: Vec<Arc<ExternDecl>>,
    pub(crate) root_cwd: Option<&'w str>,
    pub(crate) ancestors: Given,
    pub(crate) route_words: Vec<usize>,
    pub(crate) leading: Vec<(CallView, Scan, Range<usize>)>,
}

pub(crate) struct RouteReading {
    pub(crate) view: CallView,
    pub(crate) opened: Vec<Arc<ExternDecl>>,
    pub(crate) scan: Scan,
}

/// Find `--until ... --repeat` terminators anywhere in `family` (`tmux neww ; splitw`).
fn family_repeat_until(catalog: &dyn Catalog, family: &[Arc<ExternDecl>]) -> Option<Vec<String>> {
    let mut found = None;
    for el in family
        .iter()
        .flat_map(|d| &d.readings)
        .flat_map(|r| &r.elements)
    {
        el.visit(&mut |e| {
            if found.is_none()
                && let ElementKind::Hole(h) = &e.kind
                && h.rest
                && let Some(Completion::Delegation(Delegation::Command {
                    until,
                    repeat: true,
                    ..
                })) = shape_and_completion(catalog, &h.shape).1
                && !until.is_empty()
            {
                found = Some(until);
            }
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Route the call of `words` whose head is word `base`, up to word `hole`.
pub(crate) fn route<'w>(
    catalog: &dyn Catalog,
    words: &[Option<&'w str>],
    spreads: &[bool],
    base: usize,
    hole: usize,
    expand: bool,
) -> Routed<'w> {
    let Some(head) = words[base] else {
        return Routed::Unknown;
    };
    let family = catalog.family(head);
    if family.is_empty() {
        return Routed::Unknown;
    }

    let tree = RouteTree::build(head, &family);
    let mut node = &tree.root;
    let mut route_key = vec![head.to_owned()];
    let mut scan_from = base + 1;
    let mut inherited_globals: Vec<OptionView> = Vec::new();
    let mut inherited_global_rules: Vec<RuleView> = Vec::new();
    let mut ancestors: Given = Vec::new();
    let mut root_cwd: Option<&'w str> = None;
    let mut leading: Vec<(CallView, Scan, Range<usize>)> = Vec::new();
    let mut route_words: Vec<usize> = Vec::new();
    let mut at_root = true;

    loop {
        // Build views for all readings at this node (with currently inherited globals).
        let mut node_views: Vec<CallView> = Vec::new();
        for decl in &node.decls {
            for reading in &decl.readings {
                node_views.extend(CallView::variants_of(
                    catalog,
                    &route_key,
                    decl,
                    reading,
                    &inherited_globals,
                    &inherited_global_rules,
                ));
            }
        }

        // Scan each reading from `scan_from` to measure leading option reach & whether any
        // reading claims the cursor as a flag's value (Gap B + Gap F at every depth!).
        let mut node_claims_hole = false;
        let mut best_parent: Option<(CallView, Scan, usize)> = None;
        let mut max_reach = scan_from;
        for view in &node_views {
            let scan = Scan::of(view, catalog, words, spreads, scan_from, hole);
            let reach = options_reach(&scan, scan_from, hole);
            if reach >= hole
                && (scan.pending.is_some()
                    || scan.events.iter().any(|ev| {
                        ev.atom == hole
                            && matches!(ev.kind, Kind::Operand { .. } | Kind::Attached { .. })
                    }))
            {
                node_claims_hole = true;
            }
            if best_parent.is_none() || reach > max_reach {
                max_reach = reach;
                best_parent = Some((view.clone(), scan, reach));
            }
        }

        // Check `(command --until [";"] --repeat)` right after root's leading options.
        if at_root
            && let Some(until) = family_repeat_until(catalog, &family)
            && let Some(end) = last_terminated(words, &until, max_reach, hole)
        {
            return Routed::Again {
                sub_start: max_reach,
                end,
            };
        }

        // Check `@expand` before descending if the next word is unknown to this node's children.
        if expand
            && !node_claims_hole
            && let Some(provider) = node.expand
            && max_reach < hole
            && let Some(word) = words[max_reach]
            && node.match_child(word).is_none()
            && let Some(expansion) = catalog.expand(provider, word)
            && !expansion.is_empty()
        {
            return Routed::Expanded {
                at: max_reach,
                expansion,
            };
        }

        // Try descending into a child subcommand at `max_reach`.
        if !node_claims_hole
            && max_reach < hole
            && let Some(word) = words[max_reach]
            && let Some(child) = node.match_child(word)
        {
            if let Some((parent_view, parent_scan, reach)) = best_parent {
                if root_cwd.is_none() {
                    root_cwd = call_cwd(&parent_view, words, &parent_scan, hole, None);
                }
                ancestors.extend(given_by_options(&parent_view, words, &parent_scan, reach));
                if scan_from < reach {
                    leading.push((parent_view, parent_scan, scan_from..reach));
                }
            }
            // Collect `@global` flags from this node to inherit to descendants.
            for (decl, reading) in node
                .decls
                .iter()
                .filter(|d| d.global.is_any())
                .flat_map(|d| d.readings.iter().map(move |r| (d, r)))
            {
                let (g_opts, g_rules) = CallView::global_options_of(catalog, decl, reading);
                let offset = inherited_globals.len();
                inherited_globals.extend(g_opts.into_iter().map(|mut opt| {
                    opt.negated_of = opt.negated_of.map(|i| i + offset);
                    opt
                }));
                inherited_global_rules.extend(g_rules.into_iter().map(|mut rule| {
                    rule.group.iter_mut().for_each(|i| *i += offset);
                    rule.needs.iter_mut().for_each(|i| *i += offset);
                    rule
                }));
            }
            route_words.push(max_reach);
            route_key.push(child.word.clone());
            scan_from = max_reach + 1;
            node = child;
            at_root = false;
            continue;
        }

        // Stopped at `node`: gather child selectors + `@expand` names if cursor is at dispatch.
        let mut selectors: Vec<(String, Option<String>)> = Vec::new();
        if !node_claims_hole && max_reach == hole {
            let mut seen_sel = BTreeSet::new();
            for child in node.children.values() {
                if seen_sel.insert(child.word.clone()) {
                    selectors.push((child.word.clone(), child.description()));
                }
            }
            // Gap 8: offer `@expand` names at dispatch.
            if expand && let Some(provider) = node.expand {
                for (name, desc) in catalog.expand_names(provider) {
                    if seen_sel.insert(name.clone()) {
                        selectors.push((name, desc));
                    }
                }
            }
        }

        // Open flag-keyed sections for each reading of `node`.
        let readings: Vec<RouteReading> = node_views
            .into_iter()
            .map(|view| {
                let (view, opened) = open_sections(
                    &view,
                    &node.sections,
                    catalog,
                    words,
                    spreads,
                    scan_from,
                    hole,
                );
                let scan = Scan::of(&view, catalog, words, spreads, scan_from, hole);
                RouteReading { view, opened, scan }
            })
            .collect();

        return Routed::Call(Route {
            route_key,
            node_claims_hole,
            selectors,
            readings,
            keyed: node.sections.clone(),
            root_cwd,
            ancestors,
            route_words,
            leading,
        });
    }
}

fn options_reach(scan: &Scan, from: usize, hole: usize) -> usize {
    (scan.events.iter())
        .take_while(|ev| {
            ev.atom < hole
                && matches!(
                    ev.kind,
                    Kind::Option { .. } | Kind::Attached { .. } | Kind::Operand { .. }
                )
        })
        .fold(from, |reach, ev| reach.max(ev.atom + 1))
}

pub fn open_sections(
    reading: &CallView,
    keyed: &[Arc<ExternDecl>],
    catalog: &dyn Catalog,
    words: &[Option<&str>],
    spreads: &[bool],
    from: usize,
    hole: usize,
) -> (CallView, Vec<Arc<ExternDecl>>) {
    if keyed.is_empty() {
        return (reading.clone(), Vec::new());
    }
    let mut opened: Vec<Arc<ExternDecl>> = Vec::new();
    let mut view = reading.clone();
    for _ in 0..=keyed.len() {
        let scan = Scan::of(&view, catalog, words, spreads, from, hole);
        let now: Vec<Arc<ExternDecl>> = (keyed.iter())
            .filter(|section| {
                section.route.iter().all(|part| match part {
                    RoutePart::Flag { flag, value } => {
                        let given = given_to(&view, words, &scan, &flag.item, hole);
                        match value {
                            None => {
                                !given.is_empty()
                                    || view.option_any(&flag.item).is_some_and(|slot| {
                                        words.get(hole).copied().flatten().is_some_and(|w| {
                                            scan.of_atom(hole).any(|ev| {
                                                matches!(ev.kind, Kind::Name | Kind::Option { .. })
                                            }) && cluster_mentions_option(&view, w, slot)
                                        })
                                    })
                            }
                            Some(value)
                                if (reading.last_wins.iter()).any(|w| {
                                    reading
                                        .option_any(w)
                                        .is_some_and(|s| reading.option_any(&flag.item) == Some(s))
                                }) =>
                            {
                                given.last() == Some(&value.item.as_str())
                            }
                            Some(value) => given.contains(&value.item.as_str()),
                        }
                    }
                    _ => true,
                })
            })
            .cloned()
            .collect();
        if now.len() == opened.len() && now.iter().zip(&opened).all(|(a, b)| Arc::ptr_eq(a, b)) {
            break;
        }
        opened = now;
        view = reading.with_sections(catalog, &opened);
    }
    (view, opened)
}

/// Why the line rules a reading out, if it does (the word at the cursor aside).
pub(crate) fn ruled_out(call: &Call<'_, '_>, catalog: &dyn Catalog) -> Option<&'static str> {
    let (view, words, scan, hole) = (call.view, call.words, call.scan, call.hole);
    let given = std::cell::OnceCell::new();
    let cwd = call_cwd(view, words, scan, hole, call.inherited.cwd);
    for ev in scan.events.iter().filter(|ev| ev.atom != hole) {
        match ev.kind {
            Kind::Unknown => return Some("unknown-option"),
            Kind::Positional { slot: None } => return Some("extra-word"),
            Kind::Operand { slot } | Kind::Attached { slot } => {
                if view.options[slot].is_glued() && matches!(ev.kind, Kind::Attached { .. }) {
                    continue;
                }
                let text = match ev.kind {
                    Kind::Attached { .. } => words[ev.atom].and_then(|w| w.get(ev.sub.clone())),
                    _ => words[ev.atom],
                };
                let (Some(shape), Some(text)) = (view.options[slot].value_shape(), text) else {
                    continue;
                };
                if let Some(reason) = value_ruled_out(
                    catalog,
                    view,
                    shape,
                    None,
                    Some(&view.options[slot].bind_key()),
                    text,
                    cwd,
                    &given,
                    call,
                ) {
                    return Some(reason);
                }
            }
            Kind::Positional { slot: Some(slot) } => {
                let Some(text) = words[ev.atom] else { continue };
                let pos = &view.positionals[slot];
                match &pos.shape {
                    PosShape::Literal(expected) if text != expected => {
                        return Some("unreadable-value");
                    }
                    PosShape::Single(shape) => {
                        if let Some(reason) = value_ruled_out(
                            catalog,
                            view,
                            shape,
                            Some(&pos.name),
                            Some(pos.bind_key()),
                            text,
                            cwd,
                            &given,
                            call,
                        ) {
                            return Some(reason);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (!view
        .standing(&written_options(scan, hole))
        .broken
        .is_empty())
    .then_some("broken-rule")
}

#[allow(clippy::too_many_arguments)]
fn value_ruled_out(
    catalog: &dyn Catalog,
    view: &CallView,
    shape: &SyntaxShape,
    slot_name: Option<&str>,
    bind_key: Option<&str>,
    text: &str,
    cwd: Option<&str>,
    given: &std::cell::OnceCell<Given>,
    call: &Call<'_, '_>,
) -> Option<&'static str> {
    if is_sequence_shape(catalog, shape) {
        let compiled = Compiled::for_shape(
            catalog,
            shape,
            slot_name,
            &view.join_keys,
            true,
            Granularity::Chars,
        );
        if !compiled
            .parse(Input::Chars(text), None)
            .is_ok_and(|p| p.complete)
        {
            return Some("unreadable-value");
        }
        return None;
    }
    if let Some(Completion::Table(source)) = shape_and_completion(catalog, shape).1
        && !fits_table_source(
            &source,
            bind_key,
            &view.join_keys,
            text,
            catalog,
            cwd,
            given.get_or_init(|| call.declared(catalog)),
        )
    {
        return Some("unknown-value");
    }
    None
}

fn fits_table_source(
    source: &TableSource,
    own_key: Option<&str>,
    scope_keys: &[String],
    text: &str,
    catalog: &dyn Catalog,
    cwd: Option<&str>,
    given: &Given,
) -> bool {
    let Some(column) = source.column.as_ref().map(|c| c.item.as_str()) else {
        return true;
    };
    let rows = match &source.table {
        TableRef::Const(val) => match Table::from_value(val) {
            Some(t) => Arc::new(t),
            None => return true,
        },
        TableRef::Provider(decl_id) if provider_params(catalog, *decl_id).is_empty() => {
            match catalog.kept_table(*decl_id, cwd) {
                Some(rows) => rows,
                None => return true,
            }
        }
        TableRef::Provider(_) | TableRef::Builtin(_) => return true,
    };
    if rows.column(column).is_none() {
        return true;
    }
    let own = own_key.map(|k| k.trim_start_matches(['-', '+', '/']));
    let active_joins: Vec<(&str, Vec<&str>)> = scope_keys
        .iter()
        .map(String::as_str)
        .filter(|&k| Some(k) != own && k != column && rows.column(k).is_some())
        .filter_map(|k| {
            let values = values_for_join(given, k);
            (!values.is_empty()).then_some((k, values))
        })
        .collect();
    rows.rows().iter().any(|row| {
        rows.cell(row, column) == Some(text)
            && source
                .fixed
                .iter()
                .all(|f| rows.cell(row, &f.column.item) == Some(f.value.item.as_str()))
            && active_joins
                .iter()
                .all(|(k, values)| rows.cell(row, k).is_some_and(|c| values.contains(&c)))
    })
}

#[allow(clippy::too_many_arguments)]
fn harvest_section_values(
    view: &CallView,
    keyed: &[Arc<ExternDecl>],
    atoms: &[Atom<'_>],
    scan: &Scan,
    hole: usize,
    typed_in_hole: usize,
    fits: &dyn Fn(&str, &str) -> bool,
    sections: &mut Vec<Section>,
) {
    let word = atoms[hole].text.unwrap_or("");
    let at = typed_prefix(word, typed_in_hole).len();
    let Some(ev) = scan.at(hole, at) else { return };
    let (slot, range) = match ev.kind {
        Kind::Operand { slot } => (slot, 0..word.len()),
        Kind::Attached { slot } => (slot, ev.sub.clone()),
        _ => return,
    };
    let flag = &view.options[slot];
    let typed = word.get(range.start..at.max(range.start)).unwrap_or("");
    let mut values: Vec<&str> = Vec::new();
    for part in keyed.iter().flat_map(|s| &s.route) {
        if let RoutePart::Flag {
            flag: fname,
            value: Some(value),
        } = part
            && (fname.item == flag.leading
                || fname.item == flag.name
                || flag.short.as_deref() == Some(fname.item.as_str()))
            && fits(typed, &value.item)
            && !values.contains(&value.item.as_str())
        {
            values.push(&value.item);
        }
    }
    if values.is_empty() {
        return;
    }
    let key = view.option_key(slot);
    let mut fresh = None;
    let section = match sections
        .iter_mut()
        .find(|s| s.owner.key == key && s.owner.part == Part::Value)
    {
        Some(existing) => existing,
        None => fresh.insert(Section::new(
            key,
            Part::Value,
            Some(sub_range(&atoms[hole], range.clone())),
            Verdict::Offered,
        )),
    };
    for value in values {
        if !section.offers.iter().any(|o| o.value == value) {
            push_offer(section, &atoms[hole], &range, value, None, Part::Value);
        }
    }
    section.verdict = Verdict::Offered;
    if let Some(sec) = fresh {
        sections.push(sec);
    }
}

fn merge_readings(answers: Vec<(Vec<Section>, bool)>, sections: &mut Vec<Section>) {
    let of = answers.len();
    let any_alive = answers.iter().any(|(_, alive)| *alive);
    let offers = |own: &[Section]| own.iter().any(|s| !s.offers.is_empty());
    let joined_away = |own: &[Section]| {
        !offers(own)
            && own
                .iter()
                .any(|s| s.verdict == Verdict::Empty("join-empty"))
    };
    let pool: Vec<(usize, Vec<Section>)> = (answers.into_iter().enumerate())
        .filter(|(_, (_, alive))| *alive || !any_alive)
        .map(|(i, (own, _))| (i, own))
        .collect();
    let some_offer = pool.iter().any(|(_, own)| offers(own));
    let pool: Vec<(usize, Vec<Section>)> = (pool.into_iter())
        .filter(|(_, own)| !(some_offer && joined_away(own)))
        .collect();
    let labelled = pool.len() > 1;
    for (index, own) in pool {
        for mut section in own {
            let same = |other: &Section| {
                other.owner == section.owner
                    && other.replace == section.replace
                    && other.offers == section.offers
                    && other.verdict == section.verdict
            };
            if sections.iter().any(same) {
                continue;
            }
            if labelled {
                section.notes.push(Note::Reading {
                    index: index + 1,
                    of,
                });
            }
            sections.push(section);
        }
    }
}

// --- Shared routing, positional, and delegated-body helpers ---

pub(crate) fn typed_prefix(word: &str, at: usize) -> &str {
    &word[..word.floor_char_boundary(at.min(word.len()))]
}

fn written_options(scan: &Scan, hole: usize) -> Vec<usize> {
    scan.events
        .iter()
        .filter(|e| e.atom != hole)
        .filter_map(|e| match e.kind {
            Kind::Option { slot } => Some(slot),
            _ => None,
        })
        .collect()
}

/// Route a call, handling `--repeat` restarting and `@expand` alias expansion recursively so
/// completion answering and syntax-only signature help share one routing entry point.
fn resolve_route<R>(
    catalog: &dyn Catalog,
    atoms: &[Atom<'_>],
    base: usize,
    hole: usize,
    depth: usize,
    expand: bool,
    f: &mut impl for<'w> FnMut(&[Atom<'w>], &[Option<&'w str>], Route<'w>, usize, usize) -> R,
) -> Option<R> {
    if depth >= MAX_DEPTH || hole <= base || hole >= atoms.len() {
        return None;
    }
    let words: Vec<Option<&str>> = atoms.iter().map(|a| a.text).collect();
    let spreads: Vec<bool> = atoms.iter().map(|a| a.spread).collect();
    match route(catalog, &words, &spreads, base, hole, expand) {
        Routed::Unknown => None,
        Routed::Again { sub_start, end } => {
            let again: Vec<Atom<'_>> = (atoms[base..sub_start].iter().cloned())
                .chain(atoms[end + 1..].iter().cloned())
                .collect();
            let hole = hole - (end + 1) + (sub_start - base);
            resolve_route(catalog, &again, 0, hole, depth + 1, expand, f)
        }
        Routed::Expanded { at, expansion } => {
            let alias = &atoms[at];
            let expanded: Vec<Atom<'_>> = (atoms[..at].iter().cloned())
                .chain(expansion.iter().map(|w| Atom {
                    text: Some(w),
                    spread: false,
                    span: alias.span.clone(),
                    inner: None,
                    quoting: alias.quoting,
                }))
                .chain(atoms[at + 1..].iter().cloned())
                .collect();
            let hole = hole + expansion.len() - 1;
            resolve_route(catalog, &expanded, base, hole, depth + 1, expand, f)
        }
        Routed::Call(route) => Some(f(atoms, &words, route, hole, depth)),
    }
}

/// Reachable positionals for the side of `--` containing `hole`, plus how many non-rest
/// positionals from that list were consumed before `hole`.
fn active_positionals(view: &CallView, scan: &Scan, hole: usize) -> (Vec<usize>, usize) {
    let after_term = scan
        .events
        .iter()
        .any(|e| e.atom < hole && e.kind == Kind::Terminator);
    let positionals = positionals_for(view, after_term);
    let taken = scan
        .events
        .iter()
        .filter(|e| e.atom < hole)
        .filter(|e| {
            matches!(
                e.kind,
                Kind::Positional { slot: Some(s) }
                    if view.positionals[s].kind != PosKind::Rest && positionals.contains(&s)
            )
        })
        .count();
    (positionals, taken)
}

#[allow(clippy::too_many_arguments)]
fn offer_literal(
    key: Vec<String>,
    atom: &Atom<'_>,
    whole: &Range<usize>,
    word: &str,
    description: Option<String>,
    matched: bool,
    emit_empty: bool,
    sections: &mut Vec<Section>,
) {
    if !matched && !emit_empty {
        return;
    }
    let mut sec = Section::new(
        key,
        Part::Positional,
        Some(sub_range(atom, whole.clone())),
        Verdict::Offered,
    );
    if matched {
        push_offer(&mut sec, atom, whole, word, description, Part::Positional);
    }
    sec.finish_offers();
    sections.push(sec);
}

fn last_terminated(
    words: &[Option<&str>],
    until: &[String],
    start: usize,
    hole: usize,
) -> Option<usize> {
    if until.is_empty() {
        return None;
    }
    let terms = parse_terminators(until);
    (start..hole)
        .rev()
        .find(|&i| words[i].is_some_and(|w| terms.iter().any(|t| t.ends(w, &words[start..i]))))
}

fn body_range(scan: &Scan, slot: usize, hole: usize, len: usize) -> Range<usize> {
    let is_body = |i: usize| scan.of_atom(i).any(|e| e.kind == Kind::Body { slot });
    let start = (0..hole)
        .rev()
        .take_while(|&i| is_body(i))
        .last()
        .unwrap_or(hole);
    let end = (hole..len).find(|&i| !is_body(i)).unwrap_or(len);
    start..end
}

fn body_command_spec(
    catalog: &dyn Catalog,
    opt: &OptionView,
) -> Option<(Vec<String>, Option<String>)> {
    match shape_and_completion(catalog, opt.value_shape()?).1 {
        Some(Completion::Delegation(Delegation::Command {
            until, placeholder, ..
        })) => Some((until, placeholder)),
        _ => None,
    }
}

/// Ordered `(token, is_placeholder)` expectations inside a terminated command body (`-exec`).
fn body_expectations(
    until: &[String],
    placeholder: Option<&str>,
    body_words: &[Option<&str>],
) -> Vec<(String, bool)> {
    let ph = effective_placeholder(until, placeholder);
    let has_ph = ph.as_deref().is_some_and(|p| body_words.contains(&Some(p)));
    let mut out: Vec<(String, bool)> = Vec::new();
    let push_ph = |out: &mut Vec<(String, bool)>| {
        if let Some(p) = &ph
            && !out.iter().any(|(w, _)| w == p)
        {
            out.push((p.clone(), true));
        }
    };
    let push_terms = |out: &mut Vec<(String, bool)>| {
        for term in parse_terminators(until)
            .into_iter()
            .filter(|t| t.may_follow(body_words))
        {
            if !out.iter().any(|(w, _)| w == &term.word) {
                out.push((term.word, false));
            }
        }
    };
    if has_ph {
        push_terms(&mut out);
        push_ph(&mut out);
    } else {
        push_ph(&mut out);
        push_terms(&mut out);
    }
    out
}

/// Prepend `command`'s whitespace-separated words before `rest`, returning the combined call
/// atoms and the number of prepended words.
pub(crate) fn argv_of_atoms<'a>(command: &'a str, rest: &[Atom<'a>]) -> (Vec<Atom<'a>>, usize) {
    let mut synthetic: Vec<Atom<'a>> = command
        .split_whitespace()
        .map(|word| Atom::bare(word, 0..0))
        .collect();
    let prefix = synthetic.len();
    synthetic.extend(rest.iter().cloned());
    (synthetic, prefix)
}

// --- Syntax-only CallHelp implementation ---

fn describe_call(
    catalog: &SyntaxOnlyCatalog<'_>,
    atoms: &[Atom<'_>],
    base: usize,
    hole: usize,
    typed_in_hole: usize,
    depth: usize,
) -> Option<CallHelp> {
    resolve_route(
        catalog,
        atoms,
        base,
        hole,
        depth,
        false,
        &mut |atoms, words, route, hole, depth| {
            let fits_all = |_: &str, _: &str| true;
            let inherited = Inherited {
                cwd: route.root_cwd,
                values: &route.ancestors,
            };
            let check_alive = route.readings.len() > 1;
            let value = words[hole].unwrap_or("");
            let at = typed_in_hole.min(value.len());
            let mut evaluated: Vec<(ReadingHelp, bool)> = Vec::new();
            for reading in &route.readings {
                let (view, scan) = (&reading.view, &reading.scan);
                let call = Call {
                    view,
                    atoms,
                    words,
                    scan,
                    hole,
                    fits: &fits_all,
                    inherited,
                    depth,
                };
                let alive = !check_alive || ruled_out(&call, catalog).is_none();
                if let Some(delegated) =
                    describe_delegated(catalog, &call, value, at, typed_in_hole)
                {
                    return delegated;
                }
                let help = describe_reading(catalog, view, words, scan, hole, at, &route.selectors);
                evaluated.push((help, alive));
            }

            let any_alive = evaluated.iter().any(|(_, alive)| *alive);
            let mut readings: Vec<ReadingHelp> = evaluated
                .into_iter()
                .filter(|(_, alive)| *alive || !any_alive)
                .map(|(h, _)| h)
                .collect();
            readings.dedup();
            if readings
                .iter()
                .any(|r| !matches!(r.active, ActiveSlot::None))
            {
                readings.retain(|r| !matches!(r.active, ActiveSlot::None));
            }
            if readings.is_empty() && !route.selectors.is_empty() {
                readings.push(ReadingHelp {
                    active: ActiveSlot::Subcommand {
                        choices: route.selectors.iter().map(|(s, _)| s.clone()).collect(),
                    },
                    remaining: Vec::new(),
                    description: String::new(),
                });
            }
            CallHelp {
                route: route.route_key,
                readings,
            }
        },
    )
}

fn describe_delegated(
    catalog: &SyntaxOnlyCatalog<'_>,
    cx: &Call<'_, '_>,
    value: &str,
    at: usize,
    typed_in_hole: usize,
) -> Option<CallHelp> {
    let (view, atoms, words, scan, hole, depth) =
        (cx.view, cx.atoms, cx.words, cx.scan, cx.hole, cx.depth);
    match scan.at(hole, at)?.kind {
        Kind::Tail { slot } if !(is_leader(view, value) && scan.options_allowed_at_hole) => {
            let start = scan.tail_start()?;
            let pos = &view.positionals[slot];
            match &pos.shape {
                PosShape::Single(shape) => match shape_and_completion(catalog, shape).1 {
                    Some(Completion::Delegation(Delegation::Command { .. })) if hole > start => {
                        describe_call(catalog, atoms, start, hole, typed_in_hole, depth + 1)
                    }
                    Some(Completion::Delegation(Delegation::ArgvOf {
                        command,
                        split: None,
                    })) => {
                        let (synthetic, prefix) = argv_of_atoms(&command.item, &atoms[start..]);
                        let offset = hole.checked_sub(start)?;
                        (prefix > 0)
                            .then(|| {
                                describe_call(
                                    catalog,
                                    &synthetic,
                                    0,
                                    prefix + offset,
                                    typed_in_hole,
                                    depth + 1,
                                )
                            })
                            .flatten()
                    }
                    _ => None,
                },
                PosShape::Words(holes) if hole > start => {
                    let body = delegated_command_in_words(
                        catalog,
                        holes,
                        &view.join_keys,
                        words,
                        start,
                        hole,
                        at,
                        &pos.name,
                    )?;
                    Some(describe_delegated_body(
                        catalog,
                        view,
                        atoms,
                        words,
                        hole,
                        typed_in_hole,
                        depth,
                        body,
                    ))
                }
                _ => None,
            }
        }
        Kind::Body { slot } => {
            let opt = &view.options[slot];
            let range = body_range(scan, slot, hole, atoms.len());
            let (until, placeholder) = body_command_spec(catalog, opt).unwrap_or_default();
            Some(describe_delegated_body(
                catalog,
                view,
                &atoms[..range.end],
                &words[..range.end],
                hole,
                typed_in_hole,
                depth,
                DelegatedBody {
                    cmd_start: range.start,
                    slot_name: opt.name.clone(),
                    until,
                    placeholder,
                    description: opt.description.clone(),
                },
            ))
        }
        _ => None,
    }
}

fn describe_reading(
    catalog: &SyntaxOnlyCatalog<'_>,
    view: &CallView,
    words: &[Option<&str>],
    scan: &Scan,
    hole: usize,
    at: usize,
    selectors: &[(String, Option<String>)],
) -> ReadingHelp {
    let summarize = |p: &crate::call_view::PositionalView| -> SlotSummary {
        let shape = match &p.shape {
            PosShape::Single(s) => format_shape_label(catalog, s),
            PosShape::Literal(w) => format!("\"{w}\""),
            PosShape::Words(holes) => holes
                .iter()
                .map(|h| format_shape_label(catalog, &h.shape))
                .collect::<Vec<_>>()
                .join(" "),
        };
        SlotSummary {
            name: p.name.clone(),
            shape,
            optional: p.kind == PosKind::Optional,
            rest: p.kind == PosKind::Rest,
            description: p.description.clone(),
        }
    };
    let seq_slot = |slot_name: &str, expected: Vec<String>, description: &Option<String>| {
        ActiveSlot::Sequence {
            slot_name: slot_name.to_owned(),
            expected,
            description: description.clone(),
        }
    };
    let seq_for_shape = |shape: &SyntaxShape, word: &str, cursor: usize| -> Option<Vec<String>> {
        if word.is_empty() || !is_sequence_shape(catalog, shape) {
            return None;
        }
        let compiled = Compiled::for_shape(
            catalog,
            shape,
            None,
            &view.join_keys,
            true,
            Granularity::Chars,
        );
        let exp = expected_in_parse(
            catalog,
            &compiled,
            Input::Chars(word),
            typed_prefix(word, cursor).len(),
            0,
        );
        (!exp.is_empty()).then_some(exp)
    };
    let describe_pos = |pos: &crate::call_view::PositionalView, value: &str| match &pos.shape {
        PosShape::Single(shape) if let Some(exp) = seq_for_shape(shape, value, at) => {
            seq_slot(&pos.name, exp, &pos.description)
        }
        _ => ActiveSlot::Positional(summarize(pos)),
    };

    let (side_positionals, taken_count) = active_positionals(view, scan, hole);
    let remaining_from = |from_pos_idx: Option<usize>| -> Vec<SlotSummary> {
        let start = match from_pos_idx {
            Some(idx) => side_positionals
                .iter()
                .position(|&p| p == idx)
                .map_or(side_positionals.len(), |i| i + 1),
            None => taken_count.min(side_positionals.len()),
        };
        side_positionals[start..]
            .iter()
            .map(|&p| summarize(&view.positionals[p]))
            .collect()
    };

    let value = words[hole].unwrap_or("");
    let (active, remaining) = match scan.at(hole, at).map(|e| (e.kind, e.sub.clone())) {
        Some((kind @ (Kind::Operand { slot } | Kind::Attached { slot }), sub)) => {
            let opt = &view.options[slot];
            let (val_text, val_at) = if matches!(kind, Kind::Attached { .. }) {
                (
                    value.get(sub.start..).unwrap_or(""),
                    at.saturating_sub(sub.start),
                )
            } else {
                (value, at)
            };
            let active = if opt.is_glued() {
                let compiled = Compiled::for_glued(catalog, &opt.flag, &view.join_keys, true);
                let exp = expected_in_parse(
                    catalog,
                    &compiled,
                    Input::Chars(value),
                    typed_prefix(value, at).len(),
                    0,
                );
                seq_slot(&opt.name, exp, &opt.description)
            } else if let Some(exp) = opt
                .value_shape()
                .and_then(|s| seq_for_shape(s, val_text, val_at))
            {
                seq_slot(&opt.name, exp, &opt.description)
            } else {
                let shape = match &opt.flag.value {
                    nu_protocol::FlagValue::Value(ty) | nu_protocol::FlagValue::Variadic(ty) => {
                        format_shape_label(catalog, &ty.item)
                    }
                    nu_protocol::FlagValue::Words(holes) => holes
                        .iter()
                        .map(|h| {
                            let n = h.name.as_ref().map_or("_", |x| x.item.as_str());
                            format!("{n}: {}", format_shape_label(catalog, &h.shape))
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                    _ => String::new(),
                };
                ActiveSlot::FlagValue {
                    spelling: opt.name.clone(),
                    shape,
                    description: opt.description.clone(),
                    optional_attached: opt.flag.optional_attached.is_some(),
                }
            };
            (active, remaining_from(None))
        }
        Some((Kind::Positional { slot: Some(slot) }, _)) => {
            if is_leader(view, value) && scan.options_allowed_at_hole {
                (ActiveSlot::OptionName, remaining_from(None))
            } else if !selectors.is_empty() && value.is_empty() && taken_count == 0 {
                (
                    ActiveSlot::Subcommand {
                        choices: selectors.iter().map(|(s, _)| s.clone()).collect(),
                    },
                    remaining_from(Some(slot)),
                )
            } else {
                (
                    describe_pos(&view.positionals[slot], value),
                    remaining_from(Some(slot)),
                )
            }
        }
        Some((Kind::Tail { slot }, _)) => {
            let pos = &view.positionals[slot];
            let active = match &pos.shape {
                PosShape::Words(holes) => {
                    let start = scan.tail_start().unwrap_or(hole);
                    let compiled = Compiled::for_words(catalog, holes, &view.join_keys, true);
                    let exp = expected_in_parse(
                        catalog,
                        &compiled,
                        Input::Words(&words[start..]),
                        hole - start,
                        at,
                    );
                    seq_slot(&pos.name, exp, &pos.description)
                }
                PosShape::Single(shape)
                    if matches!(
                        shape_and_completion(catalog, shape).1,
                        Some(Completion::Delegation(
                            Delegation::Command { .. }
                                | Delegation::Script { .. }
                                | Delegation::Remote { .. }
                        ))
                    ) && scan.tail_start().is_some_and(|start| hole > start) =>
                {
                    ActiveSlot::Delegated
                }
                _ => describe_pos(pos, value),
            };
            (active, Vec::new())
        }
        Some((Kind::Option { .. } | Kind::Name, _)) => {
            (ActiveSlot::OptionName, remaining_from(None))
        }
        _ => {
            let choices: Vec<String> = selectors
                .iter()
                .filter(|(s, _)| value.is_empty() || s.starts_with(value))
                .map(|(s, _)| s.clone())
                .collect();
            if !choices.is_empty() {
                (ActiveSlot::Subcommand { choices }, remaining_from(None))
            } else {
                (ActiveSlot::None, Vec::new())
            }
        }
    };

    ReadingHelp {
        active,
        remaining,
        description: view.description.clone(),
    }
}

fn expected_in_parse(
    catalog: &SyntaxOnlyCatalog<'_>,
    compiled: &Compiled,
    input: Input<'_>,
    at: usize,
    offset: usize,
) -> Vec<String> {
    let fits = |typed: &str, cand: &str| cand.starts_with(typed);
    let cursor = Cursor {
        at,
        offset,
        fits: &fits,
    };
    let Ok(parse) = compiled.parse(input, Some(cursor)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cand in &parse.candidates {
        let label = match &cand.expect {
            Expect::Literal(lit) => format!("\"{lit}\""),
            Expect::Flag(fid) => compiled.flag(*fid).spelling.clone(),
            Expect::Hole(hid) => {
                let h = compiled.hole(*hid);
                let shape = format_shape_label(catalog, &h.shape);
                match h.name.as_deref() {
                    Some(name) if name != shape && !shape.is_empty() => {
                        format!("<{name}: {shape}>")
                    }
                    Some(name) => format!("<{name}>"),
                    None => format!("<{shape}>"),
                }
            }
        };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

struct DelegatedBody {
    cmd_start: usize,
    slot_name: String,
    until: Vec<String>,
    placeholder: Option<String>,
    description: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn delegated_command_in_words(
    catalog: &SyntaxOnlyCatalog<'_>,
    holes: &[nu_protocol::Hole],
    scope_keys: &[String],
    words: &[Option<&str>],
    start: usize,
    hole: usize,
    at: usize,
    fallback_slot: &str,
) -> Option<DelegatedBody> {
    let tail = words.get(start..)?;
    let rel_hole = hole.checked_sub(start)?;
    let compiled = Compiled::for_words(catalog, holes, scope_keys, true);
    let fits = |typed: &str, cand: &str| cand.starts_with(typed);
    let cursor = Cursor {
        at: rel_hole,
        offset: at,
        fits: &fits,
    };
    let parse = compiled.parse(Input::Words(tail), Some(cursor)).ok()?;
    for cand in &parse.candidates {
        if let Expect::Hole(hid) = cand.expect
            && let Some(Completion::Delegation(Delegation::Command {
                until, placeholder, ..
            })) = shape_and_completion(catalog, &compiled.hole(hid).shape).1
        {
            let raw_start = start + crate::values::command_start(cand, hid, rel_hole);
            let cmd_start =
                last_terminated(words, &until, raw_start, hole).map_or(raw_start, |i| i + 1);
            let preceding_flag = cmd_start
                .checked_sub(1)
                .filter(|&i| i >= start)
                .and_then(|i| words.get(i).copied().flatten())
                .filter(|w| w.starts_with('-'));
            let description = preceding_flag
                .and_then(|flag| compiled.flag_description(flag))
                .map(str::to_owned);
            let slot_name = preceding_flag
                .map(str::to_owned)
                .or_else(|| compiled.hole(hid).name.clone())
                .unwrap_or_else(|| fallback_slot.to_owned());
            return Some(DelegatedBody {
                cmd_start,
                slot_name,
                until,
                placeholder,
                description,
            });
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn describe_delegated_body(
    catalog: &SyntaxOnlyCatalog<'_>,
    view: &CallView,
    atoms: &[Atom<'_>],
    words: &[Option<&str>],
    hole: usize,
    typed_in_hole: usize,
    depth: usize,
    body: DelegatedBody,
) -> CallHelp {
    let reading_of = |active| ReadingHelp {
        active,
        remaining: Vec::new(),
        description: view.description.clone(),
    };
    if hole <= body.cmd_start {
        return CallHelp {
            route: view.route.clone(),
            readings: vec![reading_of(ActiveSlot::Sequence {
                slot_name: body.slot_name,
                expected: vec!["<command>".to_owned()],
                description: body.description,
            })],
        };
    }
    let body_expected: Vec<String> = body_expectations(
        &body.until,
        body.placeholder.as_deref(),
        &words[body.cmd_start..hole],
    )
    .into_iter()
    .map(|(w, _)| w)
    .collect();
    let body_reading = (!body_expected.is_empty()).then(|| {
        reading_of(ActiveSlot::Sequence {
            slot_name: body.slot_name,
            expected: body_expected,
            description: body.description,
        })
    });
    if let Some(mut inner) = describe_call(
        catalog,
        atoms,
        body.cmd_start,
        hole,
        typed_in_hole,
        depth + 1,
    ) {
        if let Some(body) = body_reading
            && !inner.readings.contains(&body)
        {
            inner.readings.push(body);
        }
        return inner;
    }
    CallHelp {
        route: view.route.clone(),
        readings: vec![body_reading.unwrap_or_else(|| reading_of(ActiveSlot::Delegated))],
    }
}
