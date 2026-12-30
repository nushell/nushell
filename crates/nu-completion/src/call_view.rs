//! Ephemeral call view of one reading of an [`ExternDecl`] (plus any inherited `@global`
//! options and opened flag-keyed sections), shared `...type` spread splicing, and shape helpers.
//!
//! Built on demand from `nu-protocol` declarations with no intermediate lowering IR, consumed by
//! [`crate::scan`], [`crate::rules`], [`crate::router`], [`crate::values`], and [`crate::highlight`].

use crate::{
    earley::{Compiled, Grammar, Reader},
    router::{Declarations, TypeDef},
};
use nu_protocol::{
    BuiltinTable, Completion, Delegation, Element, ElementKind, ExternDecl, ExternReading,
    ExternRule, FlagSpec, FlagValue, Hole, OptionalValue, Repeat, RuleKind, Sequence, SpellingPart,
    SyntaxShape, TableRef, TypeAliasId,
};
use nu_utils::NuCow;
use std::{collections::BTreeSet, rc::Rc, sync::Arc};

const BODY_VARIANTS: usize = 64;
const MAX_SPLICED_ELEMENTS: usize = 4096;

pub(crate) fn push_uniq<T: PartialEq>(out: &mut Vec<T>, item: T) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn push_key(keys: &mut Vec<String>, key: Option<&str>) {
    if let Some(key) = key.filter(|key| !key.is_empty() && !keys.iter().any(|k| k == key)) {
        keys.push(key.to_owned());
    }
}

/// `text`, or none when nothing is written.
pub(crate) fn written(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// A `Sequence` with all `ElementKind::Spread` mixins spliced in place.
#[derive(Debug, Clone, Default)]
pub(crate) struct SplicedSeq {
    pub(crate) branches: Vec<Vec<SplicedElement>>,
    /// Whether elements were left out, more than [`MAX_SPLICED_ELEMENTS`] in all: what is read
    /// by what is left may not be what is declared.
    pub(crate) cut: bool,
}

/// One element after `ElementKind::Spread` expansion, carrying its inherited spread group title.
#[derive(Debug, Clone)]
pub(crate) struct SplicedElement {
    pub(crate) kind: SplicedKind,
    pub(crate) description: String,
    pub(crate) group_title: Option<String>,
}

/// Spread-free element payload shared by [`CallView`] and [`crate::earley::Compiled`].
#[derive(Debug, Clone)]
pub(crate) enum SplicedKind {
    Literal(String),
    Hole(Hole),
    Flag(Box<FlagSpec>),
    Group { repeat: Repeat, body: SplicedSeq },
    Terminator,
}

/// What a [`RuleKind::Requires`] asks for: an option, or a positional, of a [`CallView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    Option(usize),
    Positional(usize),
}

/// A presence rule resolved onto the options and positionals of a [`CallView`]. Two rules that
/// say the same are equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleView {
    pub kind: RuleKind,
    pub group: Vec<usize>,
    /// For a rule that asks for one of its group at most, the options of each alternative it is
    /// written as, where one of them has several (`(--a --b | --c)`): a call writes those of one
    /// alternative. Empty where each option of the group is an alternative of its own.
    pub branches: Vec<Vec<usize>>,
    /// For [`RuleKind::Requires`], what the group asks for, one of which the call gives.
    pub needs: Vec<Need>,
    pub label: Option<String>,
}

impl RuleView {
    /// A rule of `kind` over the options of `group`, which needs nothing and has no label.
    pub(crate) fn of(kind: RuleKind, group: Vec<usize>) -> Self {
        Self {
            kind,
            group,
            branches: Vec::new(),
            needs: Vec::new(),
            label: None,
        }
    }

    /// The rule, if the options that are left of its group are enough for it to say something.
    fn meaningful(self) -> Option<Self> {
        let least = match self.kind {
            RuleKind::Requires if self.needs.is_empty() => return None,
            RuleKind::AtLeastOne | RuleKind::Requires => 1,
            _ => 2,
        };
        (self.group.len() >= least).then_some(self)
    }

    /// The rule with its options moved as `map` moves them, those it doesn't move left out.
    pub(crate) fn moved(&self, map: impl Fn(usize) -> Option<usize>) -> Self {
        let options = |indices: &[usize]| {
            let mut out = Vec::new();
            indices
                .iter()
                .filter_map(|&idx| map(idx))
                .for_each(|moved| push_uniq(&mut out, moved));
            out
        };
        let needs = (self.needs.iter()).filter_map(|need| match *need {
            Need::Option(idx) => map(idx).map(Need::Option),
            positional => Some(positional),
        });
        Self {
            kind: self.kind,
            group: options(&self.group),
            branches: self.branches.iter().map(|branch| options(branch)).collect(),
            needs: needs.collect(),
            label: self.label.clone(),
        }
    }
}

/// How an option takes values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionArity {
    Switch,
    Glued,
    One,
    /// A value only when attached: `--color[=]: T`.
    OptionalAttached,
    /// A value attached, or in the next word unless it is an option: `--bin?: T`.
    OptionalNext,
    /// A run of at least `least` words and at most `most`, or up to the next option when there
    /// is no most: `--arg: (name: T, value: U)`, `--callers-of: (pattern: T, depth?: int)`,
    /// `--out: ...T`, and `--out?: ...T`, which may have none. Where `to_end`, the run takes
    /// every word after it, options too: `--args: (--, ...args: string)`.
    Words {
        least: usize,
        most: Option<usize>,
        to_end: bool,
    },
}

impl OptionArity {
    pub fn takes_value(self) -> bool {
        !matches!(self, Self::Switch | Self::Glued)
    }
    /// Whether the option reads the next word as its value, when it isn't attached.
    pub fn expects_operand(self) -> bool {
        matches!(self, Self::One | Self::OptionalNext | Self::Words { .. })
    }
    /// How many words of value the option must be given, when it isn't attached.
    pub fn least(self) -> usize {
        match self {
            Self::One => 1,
            Self::Words { least, .. } => least,
            _ => 0,
        }
    }
    /// Whether the option reads another word as its value after the `given` ones.
    pub fn takes_more(self, given: usize) -> bool {
        match self {
            Self::Words { most, .. } => most.is_none_or(|most| given < most),
            _ => given == 0,
        }
    }
    /// Whether the option reads the next word as its value after the `given` ones, when the next
    /// word isn't an option it ends at: an attached value is the first.
    pub fn owes(self, given: usize) -> bool {
        self.expects_operand() && self.takes_more(given)
    }
    /// Whether a word that starts an option ends the option's value after the `given` words: one
    /// it may leave out, and a run up to the next option.
    pub fn ends_at_option(self, given: usize) -> bool {
        match self {
            Self::OptionalNext => true,
            Self::Words {
                least,
                most,
                to_end,
            } => !to_end && (most.is_none() || given >= least),
            _ => false,
        }
    }
}

/// One option slot in a [`CallView`].
#[derive(Debug, Clone)]
pub struct OptionView {
    pub name: String,
    pub leading: String,
    pub short: Option<String>,
    pub flag: FlagSpec,
    pub description: Option<String>,
    /// Group header inherited from a `...type` spread (from its doc comment or humanized name).
    pub group_title: Option<String>,
    pub once: bool,
    /// Whether a later value replaces an earlier one, though the option may come again: one a
    /// `( … )*` group repeats, where the last one wins, as ffmpeg's `-f` of each output does.
    pub overrides: bool,
    pub cwd: bool,
    pub negated_of: Option<usize>,
    pub arity: OptionArity,
    spelling_grammar: Grammar,
    value_grammar: Grammar,
}

impl OptionView {
    fn from_flag(
        catalog: &dyn Declarations,
        flag: &FlagSpec,
        desc: &str,
        group_title: Option<&str>,
        repeated: bool,
    ) -> Self {
        let leading = flag.leading_text();
        let name = flag.text();
        let (arity, cwd) = match &flag.value {
            FlagValue::Switch => (OptionArity::Switch, false),
            // `-C<dir>: directory@cwd`, whose word ends with the directory.
            FlagValue::Glued { hole } => (
                OptionArity::Glued,
                hole + 1 == flag.spelling.len()
                    && flag
                        .value_hole()
                        .is_some_and(|h| names_cwd(catalog, &h.shape)),
            ),
            FlagValue::Value(ty) => (
                match flag.optional.map(|o| o.item) {
                    Some(OptionalValue::Attached) => OptionArity::OptionalAttached,
                    Some(OptionalValue::Next) => OptionArity::OptionalNext,
                    None => OptionArity::One,
                },
                names_cwd(catalog, &ty.item),
            ),
            FlagValue::Variadic(_) => (
                OptionArity::Words {
                    least: usize::from(flag.optional.is_none()),
                    most: None,
                    to_end: false,
                },
                false,
            ),
            FlagValue::Words(holes) => (
                OptionArity::Words {
                    least: match flag.optional {
                        Some(_) => 0,
                        None => (holes.iter())
                            .take_while(|h| !h.optional && !h.rest)
                            .count()
                            .max(1),
                    },
                    most: (!holes.iter().any(|h| h.rest)).then_some(holes.len().max(1)),
                    to_end: flag.ends_options.is_some(),
                },
                false,
            ),
        };
        Self {
            name,
            leading,
            short: flag.short.as_ref().map(|s| format!("-{}", s.item)),
            flag: flag.clone(),
            description: written(desc),
            group_title: group_title.map(str::to_owned),
            once: flag.repeatable.is_none() && !repeated,
            overrides: repeated && flag.repeatable.is_none(),
            cwd,
            negated_of: None,
            arity,
            spelling_grammar: Grammar::default(),
            value_grammar: Grammar::default(),
        }
    }

    /// The switch that negates `self`, the option at `base_at`, and is spelled `neg_name`.
    fn negated(&self, neg_name: String, base_at: usize) -> Self {
        let flag = &self.flag;
        let part = SpellingPart::Text(nu_protocol::Spanned {
            item: neg_name.clone(),
            span: flag.span,
        });
        // The flag's other long spellings are negated as it is: `--nocolour` of
        // `--[no]color(--colour)`.
        let aliases = flag.negation.as_ref().map_or_else(Vec::new, |prefix| {
            (flag.aliases.iter())
                .filter_map(|alias| alias.item.strip_prefix("--"))
                .map(|name| nu_protocol::Spanned {
                    item: format!("--{}{name}", prefix.item),
                    span: flag.span,
                })
                .collect()
        });
        let neg_flag = FlagSpec {
            spelling: vec![part],
            span: flag.span,
            quoted: false,
            short: None,
            aliases,
            negation: None,
            optional: None,
            repeatable: flag.repeatable,
            value: FlagValue::Switch,
            ends_options: None,
        };
        Self {
            name: neg_name.clone(),
            leading: neg_name,
            short: None,
            flag: neg_flag,
            description: (self.description.as_ref())
                .map(|said| format!("Opposite of {}: {said}", self.name)),
            group_title: self.group_title.clone(),
            once: self.once,
            overrides: false,
            cwd: false,
            negated_of: Some(base_at),
            arity: OptionArity::Switch,
            spelling_grammar: Grammar::default(),
            value_grammar: Grammar::default(),
        }
    }

    /// The grammar of the option's own word, where its spelling has holes in it: `-F<of: format>`.
    pub(crate) fn spelling_grammar(&self, reader: &Reader<'_>) -> Option<&Compiled> {
        (self.spelling_grammar).get_or_compile(|| {
            (self.is_glued()).then(|| Compiled::for_spelling(reader, &self.flag))
        })
    }

    /// The grammar of the option's value: of the words after it where it takes several, or of a
    /// word that is a sequence. A plain value has none, nor has one that the spelling holds.
    pub(crate) fn value_grammar(&self, reader: &Reader<'_>) -> Option<&Compiled> {
        (self.value_grammar).get_or_compile(|| match &self.flag.value {
            FlagValue::Words(holes) => Some(Compiled::for_words(reader, holes)),
            FlagValue::Value(ty) | FlagValue::Variadic(ty) => {
                Compiled::of_sequence(reader, &ty.item, None)
            }
            FlagValue::Glued { .. } | FlagValue::Switch => None,
        })
    }

    fn clear_short(&mut self) {
        (self.short, self.flag.short) = (None, None);
    }

    fn same_primary(&self, other: &Self) -> bool {
        self.name == other.name
            || (!self.is_glued() && !other.is_glued() && self.leading == other.leading)
    }

    pub fn bind_key(&self) -> String {
        if self.negated_of.is_some() {
            self.name.trim_start_matches('-').to_owned()
        } else {
            self.flag.name()
        }
    }
    pub fn short_letter(&self) -> Option<&str> {
        self.short.as_deref().map(|s| s.trim_start_matches('-'))
    }
    pub fn takes_value(&self) -> bool {
        self.arity.takes_value()
    }
    pub fn is_glued(&self) -> bool {
        self.flag.is_glued()
    }
    pub fn value_shape(&self) -> Option<&SyntaxShape> {
        match &self.flag.value {
            FlagValue::Value(ty) | FlagValue::Variadic(ty) => Some(&ty.item),
            _ => None,
        }
    }
    pub fn word_holes(&self) -> Option<&[Hole]> {
        match &self.flag.value {
            FlagValue::Words(holes) => Some(holes),
            _ => None,
        }
    }
}

/// Kind of positional parameter in a [`CallView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PosKind {
    Required,
    Optional,
    Rest,
}

/// What a positional slot reads.
#[derive(Debug, Clone)]
pub enum PosShape {
    Single(SyntaxShape),
    Literal(String),
    Words(Vec<Hole>),
}

/// One positional slot in a [`CallView`].
#[derive(Debug, Clone)]
pub struct PositionalView {
    pub name: String,
    pub kind: PosKind,
    /// How many words a rest must be given: one for what a `( … )+` repeats.
    pub least: usize,
    pub post_terminator: bool,
    pub description: Option<String>,
    /// For a tail of several holes ([`PosShape::Words`]), the description of each.
    pub hole_descriptions: Vec<String>,
    pub cwd: bool,
    pub shape: PosShape,
    grammar: Grammar,
}

impl PositionalView {
    /// The grammar of the words of a tail, and of a word that is a sequence. A plain value and a
    /// literal have none.
    pub(crate) fn grammar(&self, reader: &Reader<'_>) -> Option<&Compiled> {
        (self.grammar).get_or_compile(|| match &self.shape {
            PosShape::Single(shape) => Compiled::of_sequence(reader, shape, Some(&self.name)),
            PosShape::Words(holes) => Some(Compiled::for_words(reader, holes)),
            PosShape::Literal(_) => None,
        })
    }

    pub fn bind_key(&self) -> &str {
        self.name.trim_start_matches('-')
    }
}

/// A terminator word for `Delegation::Command` (`;`, `+`, or two-word `{} +`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminator {
    pub word: String,
    pub after: Option<String>,
}

impl Terminator {
    pub fn ends(&self, word: &str, body: &[Option<&str>]) -> bool {
        word == self.word && self.may_follow(body)
    }

    pub fn may_follow(&self, body: &[Option<&str>]) -> bool {
        match &self.after {
            None => !body.is_empty(),
            Some(after) => body.len() > 1 && body.last() == Some(&Some(after.as_str())),
        }
    }
}

/// Parse `--until` strings into [`Terminator`]s; `" {} + "` becomes `"+"` after `"{}"`.
pub fn parse_terminators(until: &[String]) -> Vec<Terminator> {
    until
        .iter()
        .filter_map(|raw| {
            let mut parts = raw.split_whitespace();
            let first = parts.next()?.to_owned();
            Some(match parts.next() {
                Some(second) => Terminator {
                    word: second.to_owned(),
                    after: Some(first),
                },
                None => Terminator {
                    word: first,
                    after: None,
                },
            })
        })
        .collect()
}

/// Placeholder word offered inside a `--until` command body (`--placeholder`, `"{} +"`, or `find -exec`).
pub fn effective_placeholder(until: &[String], placeholder: Option<&str>) -> Option<String> {
    placeholder
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| parse_terminators(until).into_iter().find_map(|t| t.after))
        .or_else(|| {
            (until.iter().any(|u| u == ";") && until.iter().any(|u| u == "+")).then(|| "{}".into())
        })
}

/// Group title for options spliced from `...type`: its doc comment, or humanized alias name.
pub fn spread_group_title(catalog: &dyn Declarations, id: TypeAliasId) -> Option<String> {
    let def = catalog.resolve_type(id)?;
    if let Some(line) = def
        .description
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
    {
        return Some(line.to_owned());
    }
    let humanized = def.name.replace(['-', '_'], " ");
    (!humanized.trim().is_empty()).then_some(humanized)
}

fn resolve_spread_sequence(catalog: &dyn Declarations, id: TypeAliasId) -> Option<&Sequence> {
    match resolve(catalog, catalog.resolve_type(id)?.shape).0? {
        SyntaxShape::Sequence(seq) => Some(seq),
        _ => None,
    }
}

struct Splicer<'c> {
    catalog: &'c dyn Declarations,
    visiting: Vec<TypeAliasId>,
    budget: usize,
    /// Whether elements were left out because the budget was spent.
    cut: bool,
}

impl<'c> Splicer<'c> {
    fn new(catalog: &'c dyn Declarations) -> Self {
        Self {
            catalog,
            visiting: Vec::new(),
            budget: MAX_SPLICED_ELEMENTS,
            cut: false,
        }
    }

    /// Whether the budget is spent, which leaves out what is still to splice.
    fn spent(&mut self) -> bool {
        self.cut |= self.budget == 0;
        self.cut
    }

    fn seq(&mut self, seq: &Sequence, desc: &str, title: Option<&str>) -> SplicedSeq {
        let mut branches = Vec::with_capacity(seq.branches.len());
        for branch in &seq.branches {
            if self.spent() {
                break;
            }
            let mut elems = Vec::new();
            self.elements(&branch.elements, desc, title, &mut elems);
            // A branch that is one choice, `[(--a | --b)]`, is its alternatives; a group of one,
            // `[(--x: T)]`, stays the group that makes its flag required.
            if elems.len() == 1
                && matches!(
                    &elems[0].kind,
                    SplicedKind::Group {
                        repeat: Repeat::Once,
                        body,
                    } if body.branches.len() > 1
                )
                && let Some(SplicedElement {
                    kind: SplicedKind::Group { body, .. },
                    ..
                }) = elems.pop()
            {
                branches.extend(body.branches);
            } else {
                branches.push(elems);
            }
        }
        if branches.len() > 1 {
            dedup_flag_branches(&mut branches);
        }
        SplicedSeq {
            branches,
            cut: self.cut,
        }
    }

    fn elements(
        &mut self,
        elements: &[Element],
        inherited: &str,
        title: Option<&str>,
        out: &mut Vec<SplicedElement>,
    ) {
        for element in elements {
            if self.spent() {
                return;
            }
            let desc = if element.description.is_empty() {
                inherited
            } else {
                &element.description
            };
            // A spread costs too: types that spread one another twice over double at each level,
            // even where none of them holds anything.
            self.budget = self.budget.saturating_sub(1);
            let kind = match &element.kind {
                ElementKind::Literal(w) => SplicedKind::Literal(w.clone()),
                ElementKind::Hole(h) => SplicedKind::Hole(h.clone()),
                ElementKind::Flag(f) => SplicedKind::Flag(f.clone()),
                ElementKind::Terminator => SplicedKind::Terminator,
                ElementKind::Group(g) => SplicedKind::Group {
                    repeat: g.repeat,
                    body: self.seq(&g.body, desc, title),
                },
                ElementKind::Spread(spread) => {
                    self.spread(spread.item, desc, title, out);
                    continue;
                }
            };
            out.push(SplicedElement {
                kind,
                description: desc.to_owned(),
                group_title: title.map(str::to_owned),
            });
        }
    }

    /// Push what the type `id` holds: its elements, or where it is a choice, a group of its
    /// alternatives.
    fn spread(
        &mut self,
        id: TypeAliasId,
        desc: &str,
        title: Option<&str>,
        out: &mut Vec<SplicedElement>,
    ) {
        let Some(seq) =
            resolve_spread_sequence(self.catalog, id).filter(|_| !self.visiting.contains(&id))
        else {
            return;
        };
        let title = spread_group_title(self.catalog, id).or_else(|| title.map(str::to_owned));
        self.visiting.push(id);
        let mut spliced = self.seq(seq, desc, title.as_deref());
        self.visiting.pop();
        match spliced.branches.len() {
            0 => {}
            1 => out.extend(spliced.branches.pop().unwrap_or_default()),
            _ => out.push(SplicedElement {
                kind: SplicedKind::Group {
                    repeat: Repeat::Once,
                    body: spliced,
                },
                description: desc.to_owned(),
                group_title: title,
            }),
        }
    }
}

fn dedup_flag_branches(branches: &mut Vec<Vec<SplicedElement>>) {
    let (mut seen_primary, mut seen_shorts) = (BTreeSet::new(), BTreeSet::new());
    branches.retain_mut(|branch| {
        let [
            SplicedElement {
                kind: SplicedKind::Flag(flag),
                ..
            },
        ] = branch.as_mut_slice()
        else {
            return true;
        };
        let key = flag.text();
        if !seen_primary.insert(key.clone()) {
            return false;
        }
        if !flag.is_glued() && is_single_dash(&key) {
            seen_shorts.insert(key);
        }
        if let Some(short) = flag.short.as_ref().map(|s| format!("-{}", s.item))
            && (!seen_shorts.insert(short.clone()) || seen_primary.contains(&short))
        {
            flag.short = None;
        }
        true
    });
}

/// Expand all `ElementKind::Spread` references in `elements` using a cycle-safe recursion stack,
/// allowing diamond spreads (`[...a, ...b]` sharing `...base`) while bounding total output size,
/// and whether elements were left out to bound it.
pub(crate) fn splice_elements(
    catalog: &dyn Declarations,
    elements: &[Element],
) -> (Vec<SplicedElement>, bool) {
    let (mut splicer, mut out) = (Splicer::new(catalog), Vec::new());
    splicer.elements(elements, "", None, &mut out);
    (out, splicer.cut)
}

/// Expand all `ElementKind::Spread` references in `seq`, flattening single-element multi-branch
/// spreads and deduplicating duplicate single-flag branches across alternations.
pub(crate) fn splice_sequence(catalog: &dyn Declarations, seq: &Sequence) -> SplicedSeq {
    Splicer::new(catalog).seq(seq, "", None)
}

fn is_single_dash(s: &str) -> bool {
    s.starts_with('-') && !s.starts_with("--")
}

/// What reading a body's elements gathers beside the positionals it pushes in place.
#[derive(Default)]
struct Collected {
    after_terminator: bool,
    rests_before: Vec<Rest>,
    rests_after: Vec<Rest>,
    /// The positionals after the rest before `--`, which take the last of its words.
    tails: Vec<PositionalView>,
}

/// A rest hole of a body, gathered with the others into the view's one rest positional.
struct Rest {
    hole: Hole,
    description: String,
    least: usize,
}

/// A flat, ephemeral view of one reading of a command route for scanning, rule evaluation,
/// completion, highlighting, and status-line help.
#[derive(Debug, Clone, Default)]
pub struct CallView {
    pub route: Vec<String>,
    pub options: Vec<OptionView>,
    pub positionals: Vec<PositionalView>,
    pub rules: Vec<RuleView>,
    pub join_keys: Vec<String>,
    pub no_terminator: bool,
    pub prefix: bool,
    pub bundle: bool,
    /// Whether the first positional ends the options: `@options-first`.
    pub options_first: bool,
    pub has_command_wide: bool,
    pub description: String,
    /// Whether the reading is declared `extern --strict`, which a call is checked against.
    pub strict: bool,
    /// What the reading declares that none of its views do.
    pub unread: Unread,
}

/// What a reading declares beyond the views of it. A call that fits none of its views may fit
/// what is left out of them.
#[derive(Debug, Clone, Default)]
pub enum Unread {
    #[default]
    Nothing,
    /// The forms past [`BODY_VARIANTS`]. Their options are among those of this view, which
    /// reads the alternatives of every form together.
    Forms(Rc<CallView>),
    /// What its spreads splice past [`MAX_SPLICED_ELEMENTS`], which may be anything.
    Elements,
}

impl CallView {
    /// The view that has every option of the reading, whichever of its forms this one is, unless
    /// there are more than are read.
    pub(crate) fn all_options(&self) -> Option<&Self> {
        match &self.unread {
            Unread::Nothing => Some(self),
            Unread::Forms(all) => Some(all),
            Unread::Elements => None,
        }
    }

    /// Whether the command spells flags with one dash and a name (`-csv`, `-name`): a word with
    /// one dash is then one flag, never letters clustered or a value glued to a letter.
    pub(crate) fn names_flags(&self) -> bool {
        (self.options.iter()).any(|o| is_single_dash(&o.leading) && o.leading.chars().count() > 2)
    }

    /// Minimal base [`CallView`] for a route node whose declarations are all flag-keyed sections.
    pub(crate) fn bare(
        route: &[String],
        globals: &[OptionView],
        global_rules: &[RuleView],
    ) -> Self {
        let mut view = Self {
            route: route.to_vec(),
            ..Self::default()
        };
        view.absorb_globals(globals, global_rules);
        view
    }

    /// Build one [`CallView`] per split-group variant of `(decl, reading)` at `route`, inheriting
    /// `globals` from ancestor routes (child options shadow inherited globals of the same spelling).
    pub fn variants_of(
        catalog: &dyn Declarations,
        route: &[String],
        decl: &ExternDecl,
        reading: &ExternReading,
        globals: &[OptionView],
        global_rules: &[RuleView],
    ) -> Vec<Self> {
        let view_of = |body: &[SplicedElement]| {
            let mut view = Self::from_spliced_body(catalog, route, decl, reading, body);
            view.absorb_globals(globals, global_rules);
            view.map_reading_rules(reading);
            view
        };
        let (body, cut) = splice_elements(catalog, &reading.elements);
        let mut forms = Forms {
            room: BODY_VARIANTS,
            cut: false,
        };
        let mut bodies = Vec::new();
        forms.split(body.clone(), 0, &mut bodies);
        let unread = match (cut, forms.cut) {
            (true, _) => Unread::Elements,
            (false, true) => Unread::Forms(Rc::new(view_of(&body))),
            (false, false) => Unread::Nothing,
        };
        (bodies.iter())
            .map(|body| Self {
                unread: unread.clone(),
                ..view_of(body)
            })
            .collect()
    }

    fn from_spliced_body(
        catalog: &dyn Declarations,
        route: &[String],
        decl: &ExternDecl,
        reading: &ExternReading,
        body: &[SplicedElement],
    ) -> Self {
        let description = if reading.description.is_empty() {
            decl.description().to_owned()
        } else {
            reading.description.clone()
        };
        let mut view = Self {
            route: route.to_vec(),
            join_keys: join_keys_of(catalog, body),
            no_terminator: reading.no_terminator,
            prefix: reading.prefix,
            bundle: reading.bundle,
            options_first: reading.options_first,
            has_command_wide: reading.complete.is_some(),
            description,
            strict: reading.strict,
            ..Self::default()
        };
        let mut collected = Collected::default();
        view.collect_elements(catalog, body, None, &mut collected);
        view.push_rests(catalog, &collected.rests_before, false);
        view.positionals.extend(collected.tails);
        view.push_rests(catalog, &collected.rests_after, true);
        view.body_rules(body)
            .into_iter()
            .for_each(|rule| view.push_unique_rule(rule));
        view
    }

    /// Add the rules `reading` declares (`@at-most-one`, `@requires`), once every option they may
    /// name is in the view: the reading's own, and those it inherits or opens.
    fn map_reading_rules(&mut self, reading: &ExternReading) {
        for rule in &reading.rules {
            if let Some(rule) = self.map_extern_rule(rule) {
                self.push_unique_rule(rule);
            }
        }
    }

    /// Collect the options `reading` of `decl` marks global together with their rules.
    pub fn global_options_of(
        catalog: &dyn Declarations,
        decl: &ExternDecl,
        reading: &ExternReading,
    ) -> (Vec<OptionView>, Vec<RuleView>) {
        if !reading.global.is_any() {
            return (Vec::new(), Vec::new());
        }
        let (body, _) = splice_elements(catalog, &reading.elements);
        let mut temp = Self::from_spliced_body(catalog, &[], decl, reading, &body);
        temp.map_reading_rules(reading);
        let (mut kept, mut map) = (Vec::new(), vec![None; temp.options.len()]);
        for (i, opt) in temp.options.into_iter().enumerate() {
            let neg = opt.negated_of.and_then(|base| map[base]);
            if opt
                .negated_of
                .map_or_else(|| reading.global.matches_flag(&opt.flag), |_| neg.is_some())
            {
                map[i] = Some(kept.len());
                kept.push(OptionView {
                    negated_of: neg,
                    ..opt
                });
            }
        }
        // How global options go together holds below too, but what the reading needs written
        // is its own call's: a group it needs exactly one of is one a subcommand may give one of.
        let rules = remap_rules(&temp.rules, &map)
            .into_iter()
            .filter_map(|mut rule| match rule.kind {
                RuleKind::AtLeastOne => None,
                RuleKind::ExactlyOne => {
                    rule.kind = RuleKind::AtMostOne;
                    Some(rule)
                }
                _ => Some(rule),
            })
            .collect();
        (kept, rules)
    }

    fn push_unique_rule(&mut self, cand: RuleView) {
        push_uniq(&mut self.rules, cand);
    }

    pub(crate) fn negated_idx(&self, base: usize) -> Option<usize> {
        self.options.iter().position(|o| o.negated_of == Some(base))
    }

    fn collect_elements(
        &mut self,
        catalog: &dyn Declarations,
        elements: &[SplicedElement],
        group: Option<Repeat>,
        collected: &mut Collected,
    ) {
        let optional = group.is_some_and(Repeat::is_optional);
        let repeated = group.is_some_and(Repeat::repeats);
        for el in elements {
            let desc = el.description.as_str();
            match &el.kind {
                SplicedKind::Flag(f) => {
                    _ = self.push_flag(catalog, f, desc, el.group_title.as_deref(), repeated)
                }
                SplicedKind::Hole(hole) if hole.rest || repeated => {
                    let dst = if collected.after_terminator {
                        &mut collected.rests_after
                    } else {
                        &mut collected.rests_before
                    };
                    dst.push(Rest {
                        hole: Hole {
                            rest: true,
                            ..hole.clone()
                        },
                        description: desc.to_owned(),
                        // What a `( … )+` repeats is given once at least.
                        least: usize::from(group == Some(Repeat::OneOrMore)),
                    });
                }
                // A positional after a rest takes the last words, as `cp`'s destination does.
                SplicedKind::Hole(hole)
                    if !collected.after_terminator && !collected.rests_before.is_empty() =>
                {
                    let tail = self.positional(catalog, hole, desc, optional, false);
                    collected.tails.push(tail);
                }
                SplicedKind::Hole(hole) => {
                    let positional =
                        self.positional(catalog, hole, desc, optional, collected.after_terminator);
                    self.positionals.push(positional);
                }
                SplicedKind::Literal(word) => self.positionals.push(PositionalView {
                    name: word.clone(),
                    kind: if optional {
                        PosKind::Optional
                    } else {
                        PosKind::Required
                    },
                    least: 0,
                    post_terminator: collected.after_terminator,
                    description: written(desc),
                    hole_descriptions: Vec::new(),
                    cwd: false,
                    shape: PosShape::Literal(word.clone()),
                    grammar: Grammar::default(),
                }),
                SplicedKind::Group { repeat, body } => {
                    let eff = group.map_or(*repeat, |outer| {
                        Repeat::of(
                            outer.is_optional() || repeat.is_optional(),
                            outer.repeats() || repeat.repeats(),
                        )
                    });
                    for branch in &body.branches {
                        self.collect_elements(catalog, branch, Some(eff), collected);
                    }
                }
                SplicedKind::Terminator => collected.after_terminator = true,
            }
        }
    }

    fn claim_short(
        &mut self,
        short: &str,
        except: Option<usize>,
        can_reclaim_spread: bool,
    ) -> bool {
        let Some(other) = self.option(short).filter(|&i| Some(i) != except) else {
            return true;
        };
        let reclaim = can_reclaim_spread && self.options[other].group_title.is_some();
        if reclaim {
            self.options[other].clear_short();
        }
        reclaim
    }

    fn push_flag(
        &mut self,
        catalog: &dyn Declarations,
        flag: &FlagSpec,
        desc: &str,
        group_title: Option<&str>,
        repeated: bool,
    ) -> usize {
        let mut cand = OptionView::from_flag(catalog, flag, desc, group_title, repeated);
        let is_direct = group_title.is_none();

        if let Some(existing) = self
            .options
            .iter()
            .position(|o| o.negated_of.is_none() && o.same_primary(&cand))
        {
            if self.options[existing].group_title.is_some() && is_direct {
                if let Some(s) = cand.short.clone()
                    && !self.claim_short(&s, Some(existing), true)
                {
                    cand.clear_short();
                }
                self.options[existing] = cand;
                self.ensure_negated(existing);
            } else {
                self.options[existing].once &= cand.once;
                if let Some(neg) = self.negated_idx(existing) {
                    self.options[neg].once &= cand.once;
                }
            }
            return existing;
        }

        if let Some(s) = cand.short.clone()
            && !self.claim_short(&s, None, is_direct)
        {
            cand.clear_short();
        }
        if cand.short.is_none()
            && !cand.is_glued()
            && is_single_dash(&cand.leading)
            && !self.claim_short(&cand.leading, None, is_direct)
            && let Some(other) = self.option(&cand.leading)
        {
            self.options[other].once &= cand.once;
            return other;
        }

        let at = self.options.len();
        self.options.push(cand);
        self.ensure_negated(at);
        at
    }

    /// Has the option at `base_at` be followed by the one that negates it, where it has one.
    fn ensure_negated(&mut self, base_at: usize) {
        let base = &self.options[base_at];
        let Some(neg_name) = base.flag.negated() else {
            return;
        };
        let named = self.option_any(&neg_name).is_some();
        let negated = base.negated(neg_name, base_at);
        match self.negated_idx(base_at) {
            Some(at) => self.options[at] = negated,
            None if named => {}
            None => self.options.push(negated),
        }
    }

    /// The positional `hole` reads, named as it is, or by its place.
    fn positional(
        &self,
        catalog: &dyn Declarations,
        hole: &Hole,
        desc: &str,
        optional: bool,
        post_terminator: bool,
    ) -> PositionalView {
        let name =
            (hole.name()).map_or_else(|| format!("arg{}", self.positionals.len()), str::to_owned);
        PositionalView {
            name,
            kind: if hole.optional || optional {
                PosKind::Optional
            } else {
                PosKind::Required
            },
            least: 0,
            post_terminator,
            description: written(desc),
            hole_descriptions: Vec::new(),
            cwd: names_cwd(catalog, &hole.shape),
            shape: PosShape::Single(hole.shape.clone()),
            grammar: Grammar::default(),
        }
    }

    fn push_rests(&mut self, catalog: &dyn Declarations, rests: &[Rest], post_terminator: bool) {
        let Some(Rest {
            hole: first,
            description,
            ..
        }) = rests.first()
        else {
            return;
        };
        // Single char-level sequence rest stays repeatable per-word so flags after it still scan.
        let is_words = rests.len() > 1
            || (is_sequence_shape(catalog, &first.shape)
                && is_word_level_shape(catalog, &first.shape));
        self.positionals.push(PositionalView {
            name: first.name().unwrap_or("rest").to_owned(),
            kind: PosKind::Rest,
            least: rests.iter().map(|rest| rest.least).max().unwrap_or(0),
            post_terminator,
            description: written(description),
            hole_descriptions: if is_words {
                rests.iter().map(|rest| rest.description.clone()).collect()
            } else {
                Vec::new()
            },
            cwd: rests.len() == 1 && names_cwd(catalog, &first.shape),
            shape: if is_words {
                PosShape::Words(rests.iter().map(|rest| rest.hole.clone()).collect())
            } else {
                PosShape::Single(first.shape.clone())
            },
            grammar: Grammar::default(),
        });
    }

    fn map_extern_rule(&self, rule: &ExternRule) -> Option<RuleView> {
        let mut group = Vec::new();
        (rule.group.iter())
            .filter_map(|s| self.option_any(s))
            .for_each(|idx| push_uniq(&mut group, idx));
        let mut needs = Vec::new();
        (rule.needs.iter())
            .filter_map(|name| {
                (self.option_any(name).map(Need::Option))
                    .or_else(|| self.positional_by_name(name).map(Need::Positional))
            })
            .for_each(|need| push_uniq(&mut needs, need));
        RuleView {
            needs,
            label: written(&rule.label),
            ..RuleView::of(rule.kind, group)
        }
        .meaningful()
    }

    /// Inherit global options from ancestor routes without shadowing child spellings; when only a
    /// short flag collides, keep the inherited long option with `short = None`.
    fn absorb_globals(&mut self, globals: &[OptionView], global_rules: &[RuleView]) {
        let mut map = vec![None; globals.len()];
        for (i, opt) in globals.iter().enumerate() {
            let neg = match opt.negated_of {
                Some(base) => match map[base] {
                    Some(b) => Some(b),
                    None => continue,
                },
                None => None,
            };
            if let Some(existing) = self.option_any(&opt.leading) {
                map[i] = Some(existing);
                continue;
            }
            let mut cloned = OptionView {
                negated_of: neg,
                ..opt.clone()
            };
            if neg.is_none()
                && opt
                    .short
                    .as_deref()
                    .is_some_and(|s| self.option_any(s).is_some())
            {
                cloned.clear_short();
            }
            map[i] = Some(self.options.len());
            self.options.push(cloned);
        }
        remap_rules(global_rules, &map)
            .into_iter()
            .for_each(|c| self.push_unique_rule(c));
    }

    /// Return this reading augmented with opened flag-keyed section declarations.
    pub fn with_sections(&self, catalog: &dyn Declarations, sections: &[Arc<ExternDecl>]) -> Self {
        let mut out = self.clone();
        for (section, reading) in sections
            .iter()
            .flat_map(|s| s.readings.iter().map(move |r| (s, r)))
        {
            let (body, _) = splice_elements(catalog, &reading.elements);
            let sec = Self::from_spliced_body(catalog, &self.route, section, reading, &body);
            let moved: Vec<Option<usize>> = sec
                .options
                .into_iter()
                .map(|opt| {
                    let existing = out.options.iter().position(|o| o.same_primary(&opt));
                    let own_short = (!opt.is_glued() && is_single_dash(&opt.leading))
                        .then_some(opt.leading.as_str());
                    for claim in [opt.short.as_deref(), own_short].into_iter().flatten() {
                        out.options
                            .iter_mut()
                            .enumerate()
                            .filter(|(idx, p)| {
                                Some(*idx) != existing && p.short.as_deref() == Some(claim)
                            })
                            .for_each(|(_, p)| p.clear_short());
                    }
                    match existing {
                        Some(idx) => {
                            out.options[idx] = opt;
                            Some(idx)
                        }
                        None => {
                            out.options.push(opt);
                            Some(out.options.len() - 1)
                        }
                    }
                })
                .collect();
            for &at in moved.iter().flatten() {
                out.options[at].negated_of = out.options[at].negated_of.and_then(|of| moved[of]);
            }
            out.positionals.extend(sec.positionals);
            // A call that opens a section declared `--strict` is checked, as one of the command
            // it is a section of would be; a subcommand only sections declare has no other.
            out.strict |= reading.strict;
            for key in sec.join_keys {
                push_uniq(&mut out.join_keys, key);
            }
            out.rules.extend(remap_rules(&sec.rules, &moved));
            out.map_reading_rules(reading);
        }
        out
    }

    fn find_option(&self, spelling: &str, glued_lead: bool) -> Option<usize> {
        self.options.iter().position(|o| {
            o.name == spelling
                || ((glued_lead || !o.is_glued()) && o.leading == spelling)
                || o.short.as_deref() == Some(spelling)
                || o.flag.has_alias(spelling)
        })
    }

    pub fn option(&self, spelling: &str) -> Option<usize> {
        self.find_option(spelling, false)
    }
    /// The option a declaration names `spelling` (a rule, a section): as it is spelled, or a glued
    /// one without the `=` that glues its value (`-std` of `-std=<std>`).
    pub fn option_any(&self, spelling: &str) -> Option<usize> {
        self.find_option(spelling, true).or_else(|| {
            (self.options.iter())
                .position(|o| o.is_glued() && o.flag.canonical_spelling(spelling).is_some())
        })
    }
    pub fn is_bare_empty(&self) -> bool {
        self.options.is_empty() && self.positionals.is_empty()
    }
    pub fn option_key(&self, slot: usize) -> Vec<String> {
        self.key_of(self.options.get(slot).map(|o| &o.name))
    }
    pub fn positional_key(&self, slot: usize) -> Vec<String> {
        self.key_of(self.positionals.get(slot).map(|p| &p.name))
    }
    fn key_of(&self, name: Option<&String>) -> Vec<String> {
        self.route.iter().chain(name).cloned().collect()
    }
    pub fn option_names(&self, group: &[usize]) -> Vec<&str> {
        group
            .iter()
            .filter_map(|&idx| self.options.get(idx).map(|o| o.name.as_str()))
            .collect()
    }
    pub fn positional_by_name(&self, name: &str) -> Option<usize> {
        self.positionals.iter().position(|p| p.name == name)
    }
}

pub(crate) fn visit_spliced(elements: &[SplicedElement], f: &mut impl FnMut(&SplicedElement)) {
    for el in elements {
        f(el);
        if let SplicedKind::Group { body, .. } = &el.kind {
            body.branches.iter().for_each(|b| visit_spliced(b, f));
        }
    }
}

fn spliced_group_flags_and_positionals(body: &SplicedSeq) -> (bool, bool) {
    let (mut has_flag, mut has_positional) = (false, false);
    for branch in &body.branches {
        visit_spliced(branch, &mut |el| match &el.kind {
            SplicedKind::Flag(_) => has_flag = true,
            SplicedKind::Hole(_) | SplicedKind::Literal(_) => has_positional = true,
            _ => {}
        });
    }
    (has_flag, has_positional)
}

/// Whether `el` is read as several forms of the command: a choice of positionals, or a group
/// that holds one, `("set" ("a" | "b" value: string))`.
fn splits(el: &SplicedElement) -> bool {
    let SplicedKind::Group { repeat, body } = &el.kind else {
        return false;
    };
    matches!(repeat, Repeat::Once | Repeat::Optional)
        && spliced_group_flags_and_positionals(body).1
        && (body.branches.len() > 1 || body.branches.iter().flatten().any(splits))
}

/// How many more forms of a reading are read, and whether some were left out.
struct Forms {
    room: usize,
    cut: bool,
}

impl Forms {
    /// Push to `out` the forms of the command that `elements` are, whose groups before `from`
    /// are each one of them already: one for each choice of the alternatives of each group that
    /// [`splits`], as long as there is room. Each form chooses one alternative of every group,
    /// so that no form reads two alternatives as one.
    fn split(
        &mut self,
        elements: Vec<SplicedElement>,
        from: usize,
        out: &mut Vec<Vec<SplicedElement>>,
    ) {
        if self.room == 0 {
            self.cut = true;
            return;
        }
        let at =
            (elements.iter().enumerate().skip(from)).find_map(|(at, el)| splits(el).then_some(at));
        let Some(at) = at else {
            self.room -= 1;
            return out.push(elements);
        };
        let SplicedKind::Group { body, .. } = &elements[at].kind else {
            return;
        };
        for branch in body.branches.clone() {
            // A group inside the branch splits too: `"set" ("a" | "b" val: string)` is two forms.
            let mut inner = Self {
                room: self.room,
                cut: false,
            };
            let mut choices = Vec::new();
            inner.split(branch, 0, &mut choices);
            self.cut |= inner.cut;
            for choice in choices {
                let mut form = elements.clone();
                if let SplicedKind::Group { body, .. } = &mut form[at].kind {
                    body.branches = vec![choice];
                }
                self.split(form, at + 1, out);
            }
        }
    }
}

/// `rules` over the options as `map` moves them. A rule that asks for a positional is about the
/// call it was declared for, whose positionals aren't moved.
fn remap_rules(rules: &[RuleView], map: &[Option<usize>]) -> Vec<RuleView> {
    (rules.iter())
        .filter(|rule| !(rule.needs.iter()).any(|need| matches!(need, Need::Positional(_))))
        .filter_map(|rule| {
            rule.moved(|idx| map.get(idx).copied().flatten())
                .meaningful()
        })
        .collect()
}

/// The shape that `shape` is once its [`SyntaxShape::WithCompletion`] is unwrapped and the
/// `type`s it names are followed, and its outermost completion source. There is no shape where a
/// `type` cannot be resolved, or only names itself.
///
/// Both are borrowed, from `shape` or from the `type`s it names: nothing is copied to look.
fn resolve<'a>(
    catalog: &'a dyn Declarations,
    shape: &'a SyntaxShape,
) -> (Option<&'a SyntaxShape>, Option<&'a Completion>) {
    let (mut current, mut completion, mut seen) = (shape, None, BTreeSet::new());
    loop {
        match current {
            SyntaxShape::WithCompletion(inner, comp) => {
                completion.get_or_insert(&comp.item);
                current = inner;
            }
            SyntaxShape::TypeRef(id) => {
                match catalog.resolve_type(*id).filter(|_| seen.insert(*id)) {
                    Some(TypeDef { shape, .. }) => current = shape,
                    None => return (None, completion),
                }
            }
            other => return (Some(other), completion),
        }
    }
}

/// The underlying shape and outermost completion source of `shape`. A `type` that cannot be
/// resolved, or that only names itself, reads as a string.
pub fn shape_and_completion<'a>(
    catalog: &'a dyn Declarations,
    shape: &'a SyntaxShape,
) -> (&'a SyntaxShape, Option<&'a Completion>) {
    let (resolved, completion) = resolve(catalog, shape);
    (resolved.unwrap_or(&SyntaxShape::String), completion)
}

/// Whether `shape` names a `directory@cwd` / `path@cwd` directory rebasing slot.
pub fn names_cwd(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    matches!(
        shape_and_completion(catalog, shape).1,
        Some(Completion::Table(src)) if matches!(src.table, TableRef::Builtin(BuiltinTable::Cwd))
    )
}

/// Whether `shape` reads a structured sequence (sequence literal, non-any list,
/// `OneOf`, or a `TypeRef` resolving to one).
pub fn is_sequence_shape(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    match resolve(catalog, shape).0 {
        Some(SyntaxShape::Sequence(_)) => true,
        Some(SyntaxShape::List(elem)) => !matches!(elem.as_ref(), SyntaxShape::Any),
        Some(SyntaxShape::OneOf(variants)) => variants.len() > 1,
        _ => false,
    }
}

/// Whether a shape reads whole words rather than the characters of one: a list of parameters,
/// `( … )`, or a command line.
pub fn is_word_level_shape(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    match resolve(catalog, shape) {
        (
            _,
            Some(Completion::Delegation(
                Delegation::Command { .. } | Delegation::Script { .. } | Delegation::Remote { .. },
            )),
        ) => true,
        (Some(SyntaxShape::Sequence(seq)), _) => seq.words,
        _ => false,
    }
}

/// Extract static list words from a [`NuCow`] list completion.
pub fn list_words(words: &NuCow<&'static [&'static str], Vec<String>>) -> Vec<String> {
    match words {
        NuCow::Borrowed(words) => words.iter().map(|w| (*w).to_owned()).collect(),
        NuCow::Owned(words) => words.clone(),
    }
}

/// Whether `shape` is a choice of values, `A | B`: a `oneof`, or a sequence whose alternatives
/// are each one unnamed hole (`[A | B]`). Its holes read in the scope of where it is used.
pub(crate) fn is_union(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    match shape.strip_completion() {
        SyntaxShape::OneOf(variants) => variants.len() > 1,
        SyntaxShape::Sequence(seq) => {
            let spliced = splice_sequence(catalog, seq);
            spliced.branches.len() > 1 && spliced.branches.iter().all(|b| {
                matches!(b.as_slice(), [SplicedElement { kind: SplicedKind::Hole(h), .. }] if h.name.is_none() && !h.rest)
            })
        }
        _ => false,
    }
}

pub(crate) fn shape_is_inline(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    match shape.strip_completion() {
        SyntaxShape::TypeRef(id) => catalog
            .resolve_type(*id)
            .is_some_and(|def| is_union(catalog, def.shape)),
        _ => true,
    }
}

pub(crate) fn words_are_inline(holes: &[Hole]) -> bool {
    !(holes.len() == 1 && matches!(holes[0].shape.strip_completion(), SyntaxShape::TypeRef(_)))
}

/// Collect join keys for a `SyntaxShape`, expanding any `...type` spreads through `catalog`.
pub fn shape_join_keys_with(catalog: &dyn Declarations, shape: &SyntaxShape) -> Vec<String> {
    let mut keys = Vec::new();
    add_shape_keys(catalog, shape, &mut keys, &mut BTreeSet::new());
    keys
}

fn add_hole_keys(
    catalog: &dyn Declarations,
    hole: &Hole,
    keys: &mut Vec<String>,
    seen: &mut BTreeSet<TypeAliasId>,
) {
    push_key(keys, hole.join_key());
    add_shape_keys(catalog, &hole.shape, keys, seen);
}

/// The join keys of a declaration whose body splices to `body`: the names of its holes and flags,
/// and the columns their sources and shapes name.
pub(crate) fn join_keys_of(catalog: &dyn Declarations, body: &[SplicedElement]) -> Vec<String> {
    let (mut keys, mut seen) = (Vec::new(), BTreeSet::new());
    add_spliced_keys(catalog, body, &mut keys, &mut seen);
    keys
}

fn add_spliced_keys(
    catalog: &dyn Declarations,
    elements: &[SplicedElement],
    keys: &mut Vec<String>,
    seen: &mut BTreeSet<TypeAliasId>,
) {
    visit_spliced(elements, &mut |el| match &el.kind {
        SplicedKind::Hole(hole) => add_hole_keys(catalog, hole, keys, seen),
        SplicedKind::Flag(flag) => {
            push_key(keys, Some(&flag.name()));
            for hole in flag.holes() {
                add_hole_keys(catalog, hole, keys, seen);
            }
            if let Some(shape) = flag.direct_shape() {
                push_key(keys, shape.table_column());
                add_shape_keys(catalog, shape, keys, seen);
            }
        }
        _ => {}
    });
}

/// Add the keys the holes of `shape` join on, those of the `type`s it names among them: a word
/// written in named parts (`[sess ":" window: …]`) joins as the same word written in one does.
fn add_shape_keys(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
    keys: &mut Vec<String>,
    seen: &mut BTreeSet<TypeAliasId>,
) {
    match shape {
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => {
            add_shape_keys(catalog, inner, keys, seen)
        }
        SyntaxShape::OneOf(variants) => variants
            .iter()
            .for_each(|v| add_shape_keys(catalog, v, keys, seen)),
        SyntaxShape::Sequence(seq) => {
            splice_sequence(catalog, seq)
                .branches
                .iter()
                .for_each(|b| add_spliced_keys(catalog, b, keys, seen));
        }
        SyntaxShape::TypeRef(id) if seen.insert(*id) => {
            if let Some(def) = catalog.resolve_type(*id) {
                add_shape_keys(catalog, def.shape, keys, seen);
            }
        }
        _ => {}
    }
}

/// One piece of how a word with a grammar is written: text written as is, or a hole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormPart {
    pub text: String,
    /// For a hole, which part of the form it is: the holes are numbered in order, as the grammar
    /// of the word numbers them (see [`crate::earley::CompiledHole::part`]).
    pub part: Option<u32>,
}

/// How a word with a grammar is written, its holes named and optional parts bracketed:
/// `[<user>@]<host>[:<port>]`. None for a shape that is not a sequence of its own.
pub fn word_form(catalog: &dyn Declarations, shape: &SyntaxShape) -> Option<Vec<FormPart>> {
    let SyntaxShape::Sequence(sequence) = resolve(catalog, shape).0? else {
        return None;
    };
    let (sequence, mut form) = (splice_sequence(catalog, sequence), Vec::new());
    spliced_sequence_form(catalog, &sequence, &mut form, &mut 0);
    form.retain(|part| !part.text.is_empty());
    Some(form)
}

fn spliced_sequence_form(
    catalog: &dyn Declarations,
    seq: &SplicedSeq,
    form: &mut Vec<FormPart>,
    parts: &mut u32,
) {
    let text = |t: &str| FormPart {
        text: t.to_owned(),
        part: None,
    };
    for (at, branch) in seq.branches.iter().enumerate() {
        if at > 0 {
            form.push(text("|"));
        }
        for el in branch {
            match &el.kind {
                SplicedKind::Literal(lit) => form.push(text(lit)),
                SplicedKind::Hole(h) => {
                    let name = (h.name())
                        .map_or_else(|| format_shape_label(catalog, &h.shape), str::to_owned);
                    form.push(FormPart {
                        text: format!("<{name}>"),
                        part: Some(*parts),
                    });
                    *parts += 1;
                }
                SplicedKind::Group { repeat, body } => {
                    let (open, close) = match repeat {
                        Repeat::Once if body.branches.len() > 1 => ("(", ")"),
                        Repeat::Once => ("", ""),
                        Repeat::Optional => ("[", "]"),
                        Repeat::ZeroOrMore => ("[", "]…"),
                        Repeat::OneOrMore => ("(", ")…"),
                    };
                    form.push(text(open));
                    spliced_sequence_form(catalog, body, form, parts);
                    form.push(text(close));
                }
                SplicedKind::Flag(flag) => form.push(text(&flag.leading_text())),
                SplicedKind::Terminator => form.push(text("--")),
            }
        }
    }
}

/// Human-readable short type label for a [`SyntaxShape`] (used by status-line signature help).
pub fn format_shape_label(catalog: &dyn Declarations, shape: &SyntaxShape) -> String {
    match shape {
        SyntaxShape::WithCompletion(inner, comp) => match &comp.item {
            Completion::List(words) => {
                let items = list_words(words);
                if items.len() <= 5 {
                    items.join("|")
                } else {
                    format!("{}|…", items[..4].join("|"))
                }
            }
            Completion::Delegation(Delegation::Command { .. }) => "command".into(),
            // With no host to run it on, it is one of this machine's shell.
            Completion::Delegation(Delegation::Remote { destination: None }) => "script:sh".into(),
            Completion::Delegation(Delegation::Remote { .. }) => "remote-cmd".into(),
            Completion::Delegation(Delegation::Script { shell }) => {
                format!("script:{}", shell.item)
            }
            Completion::Delegation(Delegation::ArgvOf { command, .. }) => {
                format!("argv({})", command.item)
            }
            Completion::Table(src) if let TableRef::Builtin(b) = &src.table => b.name().to_owned(),
            _ => format_shape_label(catalog, inner),
        },
        SyntaxShape::TypeRef(id) => catalog
            .resolve_type(*id)
            .map_or_else(|| "type".into(), |def| def.name.to_owned()),
        SyntaxShape::List(inner) => format!("list<{}>", format_shape_label(catalog, inner)),
        SyntaxShape::Record(fields) if !fields.is_empty() => {
            let names: Vec<&str> = fields.iter().take(4).map(|(k, _)| k.as_str()).collect();
            format!(
                "record<{}{}>",
                names.join(", "),
                if fields.len() > 4 { ", …" } else { "" }
            )
        }
        SyntaxShape::OneOf(shapes) => shapes
            .iter()
            .map(|s| format_shape_label(catalog, s))
            .collect::<Vec<_>>()
            .join(" | "),
        SyntaxShape::ExternalArgument => "external-arg".into(),
        other => other.to_string(),
    }
}
