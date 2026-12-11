//! Ephemeral call view of one reading of an [`ExternDecl`] (plus any inherited `@global`
//! options and opened flag-keyed sections), shared `...type` spread splicing, and shape helpers.
//!
//! Built on demand from `nu-protocol` declarations with no intermediate lowering IR, consumed by
//! [`crate::scan`], [`crate::rules`], [`crate::router`], [`crate::values`], and [`crate::highlight`].

use crate::router::{Declarations, TypeDef};
use nu_protocol::{
    BuiltinTable, Completion, Delegation, Element, ElementKind, ExternDecl, ExternReading,
    ExternRule, FlagSpec, FlagValue, Hole, OptionalValue, Repeat, RoutePart, RuleKind, Sequence,
    SpellingPart, SyntaxShape, TableRef, TypeAliasId,
};
use nu_utils::NuCow;
use std::{collections::BTreeSet, sync::Arc};

const BODY_VARIANTS: usize = 64;
const MAX_SPLICED_ELEMENTS: usize = 4096;

pub(crate) fn push_uniq<T: PartialEq>(out: &mut Vec<T>, item: T) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn push_key(keys: &mut Vec<String>, key: Option<&str>) {
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        push_uniq(keys, k.to_owned());
    }
}

/// A `Sequence` with all `ElementKind::Spread` mixins spliced in place.
#[derive(Debug, Clone)]
pub(crate) struct SplicedSeq {
    pub(crate) branches: Vec<Vec<SplicedElement>>,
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
    BackRef(String),
    Terminator,
}

/// A presence rule resolved onto option indices of a [`CallView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleView {
    pub kind: RuleKind,
    pub group: Vec<usize>,
    pub needs: Vec<usize>,
    /// For [`RuleKind::Requires`], the positionals one of which the group asks for.
    pub needs_positionals: Vec<usize>,
    pub label: Option<String>,
}

impl RuleView {
    pub(crate) fn validated(
        kind: RuleKind,
        group: Vec<usize>,
        needs: Vec<usize>,
        label: Option<String>,
    ) -> Option<Self> {
        let min = if matches!(kind, RuleKind::AtLeastOne | RuleKind::Requires) {
            1
        } else {
            2
        };
        (!(kind == RuleKind::Requires && needs.is_empty()) && group.len() >= min).then_some(Self {
            kind,
            group,
            needs,
            needs_positionals: Vec::new(),
            label,
        })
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
    /// is no most: `--arg: [name: T, value: U]`, `--callers-of: [pattern: T, (depth: int)?]`,
    /// `--out: ...T`, and `--out?: ...T`, which may have none.
    Words {
        least: usize,
        most: Option<usize>,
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
    /// Whether the option must be given a value.
    pub fn needs_value(self) -> bool {
        self.least() > 0
    }
    /// Whether the option reads another word as its value after the `given` ones.
    pub fn takes_more(self, given: usize) -> bool {
        match self {
            Self::Words { most, .. } => most.is_none_or(|most| given < most),
            _ => given == 0,
        }
    }
    /// Whether a word that starts an option ends the option's value after the `given` words: one
    /// it may leave out, and a run up to the next option.
    pub fn ends_at_option(self, given: usize) -> bool {
        match self {
            Self::OptionalNext => true,
            Self::Words { least, most } => most.is_none() || given >= least,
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
    pub cwd: bool,
    pub negated_of: Option<usize>,
    pub arity: OptionArity,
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
        let name = if flag.is_glued() {
            flag.text()
        } else {
            leading.clone()
        };
        let (arity, cwd) = match &flag.value {
            FlagValue::Switch => (OptionArity::Switch, false),
            FlagValue::Glued { .. } => (OptionArity::Glued, false),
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
                },
                false,
            ),
            FlagValue::Words(holes) => (
                OptionArity::Words {
                    least: match flag.optional {
                        Some(_) => 0,
                        None => holes.iter().take_while(|h| !h.optional).count().max(1),
                    },
                    most: Some(holes.len().max(1)),
                },
                false,
            ),
        };
        Self {
            name,
            leading,
            short: flag.short.as_ref().map(|s| format!("-{}", s.item)),
            flag: flag.clone(),
            description: (!desc.is_empty()).then(|| desc.to_owned()),
            group_title: group_title.map(str::to_owned),
            once: flag.repeatable.is_none() && !repeated,
            cwd,
            negated_of: None,
            arity,
        }
    }

    fn negated_switch(
        flag: &FlagSpec,
        neg_name: String,
        once: bool,
        group_title: Option<String>,
        base_at: usize,
    ) -> Self {
        let part = SpellingPart::Text(nu_protocol::Spanned {
            item: neg_name.clone(),
            span: flag.span,
        });
        let neg_flag = FlagSpec {
            spelling: vec![part],
            span: flag.span,
            quoted: false,
            short: None,
            aliases: Vec::new(),
            negation: None,
            optional: None,
            repeatable: flag.repeatable,
            value: FlagValue::Switch,
        };
        Self {
            name: neg_name.clone(),
            leading: neg_name,
            short: None,
            flag: neg_flag,
            description: None,
            group_title,
            once,
            cwd: false,
            negated_of: Some(base_at),
            arity: OptionArity::Switch,
        }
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
}

impl PositionalView {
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
    let (mut cur, mut seen) = (id, BTreeSet::new());
    while seen.insert(cur) {
        match catalog.resolve_type(cur)?.shape.strip_completion() {
            SyntaxShape::Sequence(seq) => return Some(seq),
            SyntaxShape::TypeRef(next) => cur = *next,
            _ => return None,
        }
    }
    None
}

struct Splicer<'c> {
    catalog: &'c dyn Declarations,
    visiting: Vec<TypeAliasId>,
    budget: usize,
}

impl Splicer<'_> {
    fn seq(&mut self, seq: &Sequence, desc: &str, title: Option<&str>) -> SplicedSeq {
        let mut branches = Vec::with_capacity(seq.branches.len());
        for branch in &seq.branches {
            if self.budget == 0 {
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
        SplicedSeq { branches }
    }

    fn elements(
        &mut self,
        elements: &[Element],
        inherited: &str,
        title: Option<&str>,
        out: &mut Vec<SplicedElement>,
    ) {
        for element in elements {
            if self.budget == 0 {
                return;
            }
            let desc = if element.description.is_empty() {
                inherited
            } else {
                &element.description
            };
            let mk = |kind, t: Option<&str>| SplicedElement {
                kind,
                description: desc.to_owned(),
                group_title: t.map(str::to_owned),
            };
            if let ElementKind::Spread(spread) = &element.kind {
                if !self.visiting.contains(&spread.item)
                    && let Some(seq) = resolve_spread_sequence(self.catalog, spread.item)
                {
                    let own = spread_group_title(self.catalog, spread.item);
                    let next = own.as_deref().or(title);
                    self.visiting.push(spread.item);
                    let mut spliced = self.seq(seq, desc, next).branches;
                    self.visiting.pop();
                    if spliced.len() == 1 {
                        out.extend(spliced.pop().unwrap_or_default());
                    } else if !spliced.is_empty() {
                        out.push(mk(
                            SplicedKind::Group {
                                repeat: Repeat::Once,
                                body: SplicedSeq { branches: spliced },
                            },
                            next,
                        ));
                    }
                }
                continue;
            }
            self.budget = self.budget.saturating_sub(1);
            let kind = match &element.kind {
                ElementKind::Literal(w) => SplicedKind::Literal(w.clone()),
                ElementKind::Hole(h) => SplicedKind::Hole(h.clone()),
                ElementKind::Flag(f) => SplicedKind::Flag(f.clone()),
                ElementKind::BackRef(n) => SplicedKind::BackRef(n.item.clone()),
                ElementKind::Terminator => SplicedKind::Terminator,
                ElementKind::Group(g) => SplicedKind::Group {
                    repeat: g.repeat,
                    body: self.seq(&g.body, desc, title),
                },
                ElementKind::Spread(_) => unreachable!(),
            };
            out.push(mk(kind, title));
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
        let key = if flag.is_glued() {
            flag.text()
        } else {
            flag.leading_text()
        };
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
/// allowing diamond spreads (`[...a, ...b]` sharing `...base`) while bounding total output size.
pub(crate) fn splice_elements(
    catalog: &dyn Declarations,
    elements: &[Element],
) -> Vec<SplicedElement> {
    let mut out = Vec::new();
    Splicer {
        catalog,
        visiting: Vec::new(),
        budget: MAX_SPLICED_ELEMENTS,
    }
    .elements(elements, "", None, &mut out);
    out
}

/// Expand all `ElementKind::Spread` references in `seq`, flattening single-element multi-branch
/// spreads and deduplicating duplicate single-flag branches across alternations.
pub(crate) fn splice_sequence(catalog: &dyn Declarations, seq: &Sequence) -> SplicedSeq {
    Splicer {
        catalog,
        visiting: Vec::new(),
        budget: MAX_SPLICED_ELEMENTS,
    }
    .seq(seq, "", None)
}

fn is_single_dash(s: &str) -> bool {
    s.starts_with('-') && !s.starts_with("--")
}

/// A rest hole of a body, gathered with the others into the view's one rest positional.
struct Rest {
    hole: Hole,
    description: String,
    least: usize,
}

/// A flat, ephemeral view of one reading of a command route for scanning, rule evaluation,
/// completion, highlighting, and status-line help.
#[derive(Debug, Clone)]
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
    /// True if the route itself has `RoutePart::Terminator` (`"git checkout --"`).
    pub route_after_terminator: bool,
    /// Whether the reading is declared `extern --strict`, which a call is checked against.
    pub strict: bool,
    /// Whether the declaration says what its positionals are: it names one, in any of the
    /// readings its groups split into, or a `--`. One that names none takes any word, as an
    /// `extern` on `main` does.
    pub declares_positionals: bool,
}

impl CallView {
    /// Minimal base [`CallView`] for a route node whose declarations are all flag-keyed sections.
    pub(crate) fn bare(
        route: &[String],
        globals: &[OptionView],
        global_rules: &[RuleView],
    ) -> Self {
        let mut view = Self {
            route: route.to_vec(),
            options: Vec::new(),
            positionals: Vec::new(),
            rules: Vec::new(),
            join_keys: Vec::new(),
            no_terminator: false,
            prefix: false,
            bundle: false,
            options_first: false,
            has_command_wide: false,
            description: String::new(),
            route_after_terminator: false,
            strict: false,
            declares_positionals: false,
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
        let body = splice_elements(catalog, &reading.elements);
        let declares_positionals = names_positionals(&body);
        split_spliced(&body, 0, BODY_VARIANTS)
            .into_iter()
            .map(|body| {
                let mut view = Self::from_spliced_body(catalog, route, decl, reading, &body);
                view.declares_positionals |= declares_positionals;
                view.absorb_globals(globals, global_rules);
                view.map_reading_rules(reading);
                view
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
            options: Vec::new(),
            positionals: Vec::new(),
            rules: Vec::new(),
            join_keys: join_keys_of(catalog, &decl.route, body),
            no_terminator: reading.no_terminator,
            prefix: reading.prefix,
            bundle: reading.bundle,
            options_first: reading.options_first,
            has_command_wide: reading.complete.is_some(),
            description,
            route_after_terminator: false,
            strict: reading.strict,
            declares_positionals: names_positionals(body),
        };
        let mut after_terminator = false;
        for part in &decl.route {
            match part {
                RoutePart::Hole { hole, .. } => {
                    view.declares_positionals = true;
                    view.push_positional(catalog, hole, "", false, false)
                }
                RoutePart::Terminator(_) => {
                    (after_terminator, view.route_after_terminator) = (true, true)
                }
                RoutePart::Word(_) | RoutePart::Type(_) | RoutePart::Flag { .. } => {}
            }
        }
        let (mut rests_before, mut rests_after) = (Vec::new(), Vec::new());
        view.collect_elements(
            catalog,
            body,
            None,
            &mut after_terminator,
            &mut rests_before,
            &mut rests_after,
        );
        view.push_rests(catalog, &rests_before, false);
        view.push_rests(catalog, &rests_after, true);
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
        let mut temp = Self::from_spliced_body(
            catalog,
            &[],
            decl,
            reading,
            &splice_elements(catalog, &reading.elements),
        );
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
        if !self
            .rules
            .iter()
            .any(|r| r.kind == cand.kind && r.group == cand.group && r.needs == cand.needs)
        {
            self.rules.push(cand);
        }
    }

    pub(crate) fn negated_idx(&self, base: usize) -> Option<usize> {
        self.options.iter().position(|o| o.negated_of == Some(base))
    }

    fn collect_elements(
        &mut self,
        catalog: &dyn Declarations,
        elements: &[SplicedElement],
        group: Option<Repeat>,
        after_terminator: &mut bool,
        rests_before: &mut Vec<Rest>,
        rests_after: &mut Vec<Rest>,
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
                    let dst = if *after_terminator {
                        &mut *rests_after
                    } else {
                        &mut *rests_before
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
                SplicedKind::Hole(hole) => {
                    self.push_positional(catalog, hole, desc, optional, *after_terminator)
                }
                SplicedKind::Literal(word) => self.positionals.push(PositionalView {
                    name: word.clone(),
                    kind: if optional {
                        PosKind::Optional
                    } else {
                        PosKind::Required
                    },
                    least: 0,
                    post_terminator: *after_terminator,
                    description: (!desc.is_empty()).then(|| desc.to_owned()),
                    hole_descriptions: Vec::new(),
                    cwd: false,
                    shape: PosShape::Literal(word.clone()),
                }),
                SplicedKind::Group { repeat, body } => {
                    let eff = group.map_or(*repeat, |outer| {
                        Repeat::of(
                            outer.is_optional() || repeat.is_optional(),
                            outer.repeats() || repeat.repeats(),
                        )
                    });
                    for branch in &body.branches {
                        self.collect_elements(
                            catalog,
                            branch,
                            Some(eff),
                            after_terminator,
                            rests_before,
                            rests_after,
                        );
                    }
                }
                SplicedKind::Terminator => *after_terminator = true,
                SplicedKind::BackRef(_) => {}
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
                let once = cand.once;
                self.options[existing] = cand;
                match self.negated_idx(existing) {
                    Some(neg) => {
                        (self.options[neg].once, self.options[neg].group_title) = (once, None)
                    }
                    None => self.ensure_negated(flag, once, None, existing),
                }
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

        let (at, once, title) = (self.options.len(), cand.once, cand.group_title.clone());
        self.options.push(cand);
        self.ensure_negated(flag, once, title, at);
        at
    }

    fn ensure_negated(
        &mut self,
        flag: &FlagSpec,
        once: bool,
        group_title: Option<String>,
        base_at: usize,
    ) {
        let Some(neg_name) = flag.negated() else {
            return;
        };
        if self.option_any(&neg_name).is_none() {
            self.options.push(OptionView::negated_switch(
                flag,
                neg_name,
                once,
                group_title,
                base_at,
            ));
        }
    }

    fn push_positional(
        &mut self,
        catalog: &dyn Declarations,
        hole: &Hole,
        desc: &str,
        optional: bool,
        post_terminator: bool,
    ) {
        let name = hole.name.as_ref().map_or_else(
            || format!("arg{}", self.positionals.len()),
            |n| n.item.clone(),
        );
        self.positionals.push(PositionalView {
            name,
            kind: if hole.optional || optional {
                PosKind::Optional
            } else {
                PosKind::Required
            },
            least: 0,
            post_terminator,
            description: (!desc.is_empty()).then(|| desc.to_owned()),
            hole_descriptions: Vec::new(),
            cwd: names_cwd(catalog, &hole.shape),
            shape: PosShape::Single(hole.shape.clone()),
        });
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
        let name = first
            .name
            .as_ref()
            .map_or_else(|| "rest".to_owned(), |n| n.item.clone());
        // Single char-level sequence rest stays repeatable per-word so flags after it still scan.
        let is_words = rests.len() > 1
            || (is_sequence_shape(catalog, &first.shape)
                && is_word_level_shape(catalog, &first.shape));
        self.positionals.push(PositionalView {
            name,
            kind: PosKind::Rest,
            least: rests.iter().map(|rest| rest.least).max().unwrap_or(0),
            post_terminator,
            description: (!description.is_empty()).then(|| description.clone()),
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
        });
    }

    fn map_extern_rule(&self, rule: &ExternRule) -> Option<RuleView> {
        let map_names = |names: &[String]| {
            let mut out = Vec::new();
            names
                .iter()
                .filter_map(|s| self.option_any(s))
                .for_each(|idx| push_uniq(&mut out, idx));
            out
        };
        let label = (!rule.label.is_empty()).then(|| rule.label.clone());
        // A need that names a positional is the positional's, not an option's.
        let needs_positionals: Vec<usize> = (rule.needs.iter())
            .filter_map(|name| (self.positionals.iter()).position(|p| p.name == *name))
            .collect();
        if rule.kind == RuleKind::Requires && !needs_positionals.is_empty() {
            let group = map_names(&rule.group);
            return (!group.is_empty()).then(|| RuleView {
                kind: rule.kind,
                group,
                needs: map_names(&rule.needs),
                needs_positionals,
                label,
            });
        }
        RuleView::validated(
            rule.kind,
            map_names(&rule.group),
            map_names(&rule.needs),
            label,
        )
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
            let sec = Self::from_spliced_body(
                catalog,
                &self.route,
                section,
                reading,
                &splice_elements(catalog, &reading.elements),
            );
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
            out.declares_positionals |= sec.declares_positionals;
            // A call that opens a section declared `--strict` is checked, as one of the command
            // it is a section of would be; a subcommand only sections declare has no other.
            out.strict |= reading.strict;
            sec.join_keys
                .iter()
                .for_each(|k| push_key(&mut out.join_keys, Some(k)));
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
        self.route
            .iter()
            .cloned()
            .chain(self.options.get(slot).map(|o| o.name.clone()))
            .collect()
    }
    pub fn positional_key(&self, slot: usize) -> Vec<String> {
        self.route
            .iter()
            .cloned()
            .chain(self.positionals.get(slot).map(|p| p.name.clone()))
            .collect()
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

/// Whether a body names a positional, or a `--` that says where they are.
fn names_positionals(body: &[SplicedElement]) -> bool {
    let mut names = false;
    visit_spliced(body, &mut |el| {
        names |= matches!(
            el.kind,
            SplicedKind::Hole(_) | SplicedKind::Literal(_) | SplicedKind::Terminator
        );
    });
    names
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

fn split_spliced(
    elements: &[SplicedElement],
    from: usize,
    budget: usize,
) -> Vec<Vec<SplicedElement>> {
    let split_at = elements.iter().enumerate().skip(from).find_map(|(at, el)| {
        let SplicedKind::Group { repeat, body } = &el.kind else {
            return None;
        };
        (matches!(repeat, Repeat::Once | Repeat::Optional)
            && body.branches.len() > 1
            && spliced_group_flags_and_positionals(body).1)
            .then_some((at, &body.branches))
    });
    let Some((at, branches)) = split_at else {
        return vec![elements.to_vec()];
    };
    if branches.len() > budget {
        return split_spliced(elements, at + 1, budget);
    }
    let (share, mut out) = (budget / branches.len(), Vec::new());
    for branch in branches {
        let mut body = elements.to_vec();
        if let SplicedKind::Group { body: g, .. } = &mut body[at].kind {
            g.branches = vec![branch.clone()];
        }
        out.extend(split_spliced(&body, at + 1, share));
    }
    out
}

fn remap_rules(rules: &[RuleView], map: &[Option<usize>]) -> Vec<RuleView> {
    let remap = |indices: &[usize]| {
        let mut out = Vec::new();
        indices
            .iter()
            .filter_map(|&idx| map.get(idx).copied().flatten())
            .for_each(|m| push_uniq(&mut out, m));
        out
    };
    rules
        .iter()
        .filter_map(|r| {
            RuleView::validated(r.kind, remap(&r.group), remap(&r.needs), r.label.clone())
        })
        .collect()
}

/// Unwrap [`SyntaxShape::WithCompletion`] and follow [`SyntaxShape::TypeRef`] aliases to obtain
/// the underlying shape and outermost completion source.
///
/// Both are borrowed, from `shape` or from the `type`s it names: nothing is copied to look.
pub fn shape_and_completion<'a>(
    catalog: &'a dyn Declarations,
    shape: &'a SyntaxShape,
) -> (&'a SyntaxShape, Option<&'a Completion>) {
    // What a `type` that cannot be resolved, or that only names itself, reads as.
    const UNRESOLVED: &SyntaxShape = &SyntaxShape::String;
    let (mut current, mut completion, mut seen) = (shape, None, BTreeSet::new());
    loop {
        match current {
            SyntaxShape::WithCompletion(inner, comp) => {
                completion.get_or_insert(&comp.item);
                current = inner;
            }
            SyntaxShape::TypeRef(id) if seen.insert(*id) => match catalog.resolve_type(*id) {
                Some(TypeDef { shape, .. }) => current = shape,
                None => return (UNRESOLVED, completion),
            },
            SyntaxShape::TypeRef(_) => return (UNRESOLVED, completion),
            other => return (other, completion),
        }
    }
}

/// Whether `shape` names a `directory@cwd` / `path@cwd` directory rebasing slot.
pub fn names_cwd(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    matches!(
        shape_and_completion(catalog, shape).1,
        Some(Completion::Table(src)) if matches!(src.table, TableRef::Builtin(BuiltinTable::Cwd))
    )
}

/// Whether `shape` reads a structured sequence (sequence literal, non-any list, non-empty record,
/// `OneOf`, or a `TypeRef` resolving to one).
pub fn is_sequence_shape(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    fn inner(
        catalog: &dyn Declarations,
        shape: &SyntaxShape,
        seen: &mut BTreeSet<TypeAliasId>,
    ) -> bool {
        // A union with a source of its own (`oneof<int, string>@[foo bar]`) offers that source,
        // as one value: its variants say what the value may be, not how it is written.
        if let SyntaxShape::WithCompletion(inner, _) = shape
            && matches!(inner.as_ref(), SyntaxShape::OneOf(_))
        {
            return false;
        }
        match shape.strip_completion() {
            SyntaxShape::TypeRef(id) => {
                !seen.insert(*id)
                    || catalog
                        .resolve_type(*id)
                        .is_some_and(|def| inner(catalog, def.shape, seen))
            }
            SyntaxShape::Sequence(_) => true,
            SyntaxShape::Record(fields) => !fields.is_empty(),
            SyntaxShape::List(elem) => {
                !matches!(elem.strip_completion(), SyntaxShape::ExternArgv(_))
                    && !matches!(elem.as_ref(), SyntaxShape::Any)
            }
            SyntaxShape::OneOf(variants) => variants.len() > 1,
            _ => false,
        }
    }
    inner(catalog, shape, &mut BTreeSet::new())
}

/// Whether a sequence shape reads whole argv words rather than characters of a single word.
pub fn is_word_level_shape(catalog: &dyn Declarations, shape: &SyntaxShape) -> bool {
    fn inner(
        catalog: &dyn Declarations,
        shape: &SyntaxShape,
        seen: &mut BTreeSet<TypeAliasId>,
    ) -> bool {
        if matches!(
            shape_and_completion(catalog, shape).1,
            Some(Completion::Delegation(
                Delegation::Command { .. } | Delegation::Script { .. } | Delegation::Remote { .. }
            ))
        ) {
            return true;
        }
        match shape.strip_completion() {
            SyntaxShape::TypeRef(id) => {
                !catalog.type_sections(*id).is_empty()
                    || (seen.insert(*id)
                        && catalog
                            .resolve_type(*id)
                            .is_some_and(|def| inner(catalog, def.shape, seen)))
            }
            SyntaxShape::Sequence(seq) => splice_sequence(catalog, seq)
                .branches
                .iter()
                .any(|b| elems_word_level(catalog, b, seen)),
            _ => false,
        }
    }
    fn elems_word_level(
        catalog: &dyn Declarations,
        elements: &[SplicedElement],
        seen: &mut BTreeSet<TypeAliasId>,
    ) -> bool {
        elements.iter().any(|el| match &el.kind {
            SplicedKind::Flag(_) | SplicedKind::Terminator => true,
            SplicedKind::Hole(hole) => hole.rest || inner(catalog, &hole.shape, seen),
            SplicedKind::Group { repeat, body } => {
                body.branches
                    .iter()
                    .any(|b| elems_word_level(catalog, b, seen))
                    || (matches!(repeat, Repeat::ZeroOrMore | Repeat::OneOrMore)
                        && body.branches.iter().any(|b| {
                            !b.is_empty() && b.iter().all(|e| edge_free(catalog, e, None))
                        }))
            }
            SplicedKind::Literal(_) | SplicedKind::BackRef(_) => false,
        }) || elements.windows(2).any(|w| {
            edge_free(catalog, &w[0], Some(true)) && edge_free(catalog, &w[1], Some(false))
        })
    }
    fn edge_free(catalog: &dyn Declarations, el: &SplicedElement, edge: Option<bool>) -> bool {
        match &el.kind {
            SplicedKind::Hole(h) if !is_sequence_shape(catalog, &h.shape) => {
                match shape_and_completion(catalog, &h.shape) {
                    (_, Some(Completion::List(_)))
                    | (SyntaxShape::Int | SyntaxShape::Boolean, _) => false,
                    (_, Some(Completion::Table(src)))
                        if matches!(src.table, TableRef::Const(_)) =>
                    {
                        false
                    }
                    (SyntaxShape::SequenceBuiltin(b), _) => {
                        matches!(b, nu_protocol::SequenceBuiltin::Text)
                    }
                    _ => true,
                }
            }
            SplicedKind::Group { body, .. } => body.branches.iter().any(|b| match edge {
                None => b.len() == 1 && edge_free(catalog, &b[0], None),
                Some(last) => (if last { b.last() } else { b.first() })
                    .is_some_and(|e| edge_free(catalog, e, edge)),
            }),
            _ => false,
        }
    }
    inner(catalog, shape, &mut BTreeSet::new())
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

/// The join keys of a declaration at `route` whose body splices to `body`: the names of its holes
/// and flags, and the columns their sources and shapes name.
pub(crate) fn join_keys_of(
    catalog: &dyn Declarations,
    route: &[RoutePart],
    body: &[SplicedElement],
) -> Vec<String> {
    let (mut keys, mut seen) = (Vec::new(), BTreeSet::new());
    for part in route {
        if let RoutePart::Hole { hole, .. } = part {
            add_hole_keys(catalog, hole, &mut keys, &mut seen);
        }
    }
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
        SyntaxShape::Record(fields) => {
            for (key, fshape) in fields {
                push_key(keys, Some(key));
                add_shape_keys(catalog, fshape, keys, seen);
            }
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
    let (mut cur, mut seen) = (shape, BTreeSet::new());
    loop {
        match cur.strip_completion() {
            SyntaxShape::Sequence(sequence) => {
                let mut form = Vec::new();
                let sequence = splice_sequence(catalog, sequence);
                spliced_sequence_form(catalog, &sequence, &mut form, &mut 0);
                form.retain(|part| !part.text.is_empty());
                return Some(form);
            }
            SyntaxShape::TypeRef(id) if seen.insert(*id) => {
                cur = catalog.resolve_type(*id)?.shape;
            }
            _ => return None,
        }
    }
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
                    let name = h
                        .name
                        .as_ref()
                        .map_or_else(|| format_shape_label(catalog, &h.shape), |n| n.item.clone());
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
                SplicedKind::BackRef(name) => form.push(text(&format!("${name}"))),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        TestCatalog, alt_shape, extern_decl, seq_shape, spread_el, star_grp, str_hole, switch_el,
    };
    use nu_protocol::GlobalFlags;

    #[test]
    fn spreads_group_titles_diamonds_and_global_short_shadowing() {
        let mut cat = TestCatalog::default();
        let doc = cat.add_type_doc(
            1,
            "git-diff-flags",
            seq_shape(vec![switch_el("--stat", None)]),
            Some("Diff options"),
        );
        let cyc = TypeAliasId::new(2);
        cat.add_type_doc(
            2,
            "common_output-flags",
            seq_shape(vec![switch_el("--json", None), spread_el(cyc)]),
            None,
        );
        let decl = extern_decl(
            "tool",
            &["tool"],
            vec![spread_el(doc), spread_el(cyc), switch_el("--local", None)],
        );
        let views =
            CallView::variants_of(&cat, &["tool".into()], &decl, &decl.readings[0], &[], &[]);
        let titles: Vec<_> = views[0]
            .options
            .iter()
            .map(|o| (o.name.as_str(), o.group_title.as_deref()))
            .collect();
        assert_eq!(
            titles,
            [
                ("--stat", Some("Diff options")),
                ("--json", Some("common output flags")),
                ("--local", None)
            ]
        );

        let base = cat.add_type_doc(
            3,
            "base-flags",
            seq_shape(vec![
                switch_el("--verbose", Some('v')),
                str_hole("shared_pos"),
            ]),
            Some("Base"),
        );
        let left = cat.add_type_doc(
            4,
            "left",
            seq_shape(vec![spread_el(base), switch_el("--alpha", Some('a'))]),
            Some("Left"),
        );
        let right = cat.add_type_doc(
            5,
            "right",
            seq_shape(vec![spread_el(base), switch_el("--beta", Some('b'))]),
            Some("Right"),
        );
        let mixed = cat.add_type(
            6,
            "mixed",
            alt_shape(vec![
                vec![switch_el("--from-file", Some('f'))],
                vec![str_hole("filter")],
            ]),
        );
        let d2 = extern_decl(
            "diamond",
            &["diamond"],
            vec![
                spread_el(left),
                spread_el(right),
                spread_el(mixed),
                star_grp(vec![vec![switch_el("--tag", Some('t'))]]),
            ],
        );
        let v2 = CallView::variants_of(&cat, &["diamond".into()], &d2, &d2.readings[0], &[], &[]);
        let names: Vec<_> = v2[0].options.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(
            (v2.len(), names.as_slice()),
            (
                2,
                &["--verbose", "--alpha", "--beta", "--from-file", "--tag"][..]
            )
        );
        assert_eq!(
            (
                v2[0].positionals.len(),
                v2[1].positionals.len(),
                v2[0].options[4].once
            ),
            (2, 3, false)
        );

        let mut parent = extern_decl(
            "kubectl",
            &["kubectl"],
            vec![switch_el("--verbose", Some('v'))],
        );
        parent.readings[0].global = GlobalFlags::All;
        let (globals, rules) = CallView::global_options_of(&cat, &parent, &parent.readings[0]);
        let child = extern_decl(
            "kubectl version",
            &["kubectl", "version"],
            vec![switch_el("--version", Some('v'))],
        );
        let cv = CallView::variants_of(
            &cat,
            &["kubectl".into(), "version".into()],
            &child,
            &child.readings[0],
            &globals,
            &rules,
        );
        assert_eq!(
            cv[0].options[cv[0].option("-v").expect("-v")].name,
            "--version"
        );
        let verb = &cv[0].options[cv[0].option("--verbose").expect("--verbose")];
        assert_eq!((&verb.short, &verb.flag.short), (&None, &None));
    }
}
