//! First-class `extern` declarations and completion-language AST (`Sequence`, `Element`,
//! `FlagSpec`, `ExternDecl`, `ExternReading`, `ExternRule`, `GlobalFlags`, `RefreshPolicy`).

use crate::{
    CommandWideCompleter, Completion, DeclId, Span, Spanned, SyntaxShape, Type, TypeAliasId, Value,
    VarId,
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, time::Duration};

/// A bracketed sequence `[ … ]`, or the right-hand side of a `type` alias.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sequence {
    pub branches: Vec<Branch>,
    #[serde(default)]
    pub pipes: Vec<Span>,
    pub span: Span,
}

impl Sequence {
    /// Visit every element in every branch (and nested groups) in source order.
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        self.visit_with(&mut Spreads::none(), f);
    }

    /// Like [`Self::visit`], following `...type` spreads as `spreads` allows.
    pub fn visit_with<'a, 's: 'a>(
        &'a self,
        spreads: &mut Spreads<'_, 's>,
        f: &mut impl FnMut(&'a Element),
    ) {
        for element in self.branches.iter().flat_map(|branch| &branch.elements) {
            element.visit_with(spreads, f);
        }
    }
}

/// How the `...type` spreads of one walk over a sequence are followed.
///
/// A spread is followed through `resolve`, never into an alias the walk is already inside (a
/// cycle), and at most [`Spreads::BUDGET`] times in all. Aliases that spread one another twice
/// over (`type t1 = [...t0 ...t0]`, `type t2 = [...t1 ...t1]`, …) would otherwise double the walk
/// at every level; [`Spreads::cut`] says a walk was cut short.
pub struct Spreads<'r, 's> {
    resolve: Option<&'r dyn Fn(TypeAliasId) -> Option<&'s Sequence>>,
    open: Vec<TypeAliasId>,
    left: usize,
    cut: bool,
}

impl<'r, 's> Spreads<'r, 's> {
    /// The most spreads one walk follows.
    pub const BUDGET: usize = 4096;

    /// Follow spreads to the sequences `resolve` gives.
    pub fn new(resolve: &'r dyn Fn(TypeAliasId) -> Option<&'s Sequence>) -> Self {
        Self {
            resolve: Some(resolve),
            open: Vec::new(),
            left: Self::BUDGET,
            cut: false,
        }
    }

    /// Follow no spread.
    pub fn none() -> Self {
        Self {
            resolve: None,
            open: Vec::new(),
            left: 0,
            cut: false,
        }
    }

    /// Mark `id` as already open, so a spread of it inside its own sequence is not followed.
    pub fn inside(mut self, id: TypeAliasId) -> Self {
        self.open.push(id);
        self
    }

    /// Enter the sequence a spread of `id` stands for, unless the alias is no sequence, the walk
    /// is inside it already, or the budget is spent. [`Self::leave`] it once walked.
    pub fn enter(&mut self, id: TypeAliasId) -> Option<&'s Sequence> {
        if self.open.contains(&id) {
            return None;
        }
        let sequence = self.resolve?(id)?;
        let Some(left) = self.left.checked_sub(1) else {
            self.cut = true;
            return None;
        };
        self.left = left;
        self.open.push(id);
        Some(sequence)
    }

    /// Leave the sequence last entered.
    pub fn leave(&mut self) {
        self.open.pop();
    }

    /// Run `walk` over the sequence a spread of `id` stands for, if it can be [entered](Self::enter).
    pub fn follow<T>(
        &mut self,
        id: TypeAliasId,
        walk: impl FnOnce(&mut Self, &'s Sequence) -> T,
    ) -> Option<T> {
        let sequence = self.enter(id)?;
        let walked = walk(self, sequence);
        self.leave();
        Some(walked)
    }

    /// Whether a spread was left out because the budget was spent.
    pub fn cut(&self) -> bool {
        self.cut
    }
}

/// One alternative of a [`Sequence`]: its elements in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    pub elements: Vec<Element>,
    pub span: Span,
}

/// One element of a sequence, with its span and parameter description comments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Element {
    pub kind: ElementKind,
    pub span: Span,
    pub description: String,
}

impl Element {
    /// Visit this element and every element nested in its groups in source order.
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        self.visit_with(&mut Spreads::none(), f);
    }

    /// Like [`Self::visit`], following `...type` spreads as `spreads` allows.
    pub fn visit_with<'a, 's: 'a>(
        &'a self,
        spreads: &mut Spreads<'_, 's>,
        f: &mut impl FnMut(&'a Element),
    ) {
        f(self);
        match &self.kind {
            ElementKind::Group(group) => group.body.visit_with(spreads, f),
            ElementKind::Spread(spread) => {
                spreads.follow(spread.item, |spreads, sequence| {
                    sequence.visit_with(spreads, f)
                });
            }
            _ => {}
        }
    }
}

/// Syntactic category of an [`Element`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ElementKind {
    Literal(String),
    Hole(Hole),
    Flag(Box<FlagSpec>),
    Group(Box<Group>),
    BackRef(Spanned<String>),
    Spread(Spanned<TypeAliasId>),
    Terminator,
}

/// A parenthesized group `( … )` with its cardinality modifier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub body: Sequence,
    pub repeat: Repeat,
    pub repeat_span: Option<Span>,
}

/// Cardinality of a [`Group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    Once,
    Optional,
    ZeroOrMore,
    OneOrMore,
}

/// A typed positional parameter or sub-word sequence hole.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hole {
    pub name: Option<Spanned<String>>,
    pub optional: bool,
    pub rest: bool,
    pub shape: SyntaxShape,
    pub shape_span: Span,
}

impl Hole {
    /// Table join key: explicit hole name, falling back to an attached `@source.column`.
    pub fn join_key(&self) -> Option<&str> {
        self.name
            .as_ref()
            .map(|n| n.item.as_str())
            .or_else(|| self.shape.table_column())
    }
}

/// Builtin character-level holes inside a word (`ws`, `text`, `quoted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceBuiltin {
    Ws,
    Text,
    Quoted,
}

impl SequenceBuiltin {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Ws, "ws"),
        (Self::Text, "text"),
        (Self::Quoted, "quoted"),
    ];

    pub fn from_name(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find_map(|(b, s)| (s.as_bytes() == name).then_some(b))
    }

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

impl fmt::Display for SequenceBuiltin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A flag of an `extern` or `type`, spelled as the external program expects it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagSpec {
    pub spelling: Vec<SpellingPart>,
    pub span: Span,
    #[serde(default)]
    pub quoted: bool,
    pub short: Option<Spanned<char>>,
    pub negatable: Option<Span>,
    pub optional_attached: Option<Span>,
    pub repeatable: Option<Span>,
    pub value: FlagValue,
}

impl FlagSpec {
    /// Spelling without markers (`--track`, `-I<dir>`).
    pub fn text(&self) -> String {
        self.spelling
            .iter()
            .map(|part| match part {
                SpellingPart::Text(text) => text.item.clone(),
                SpellingPart::Hole(hole) => {
                    format!("<{}>", hole.name.as_ref().map_or("", |n| &n.item))
                }
            })
            .collect()
    }

    /// Leading literal text before the first hole (`-I` for `-I<dir>`, `--track` for `--[no-]track`).
    pub fn leading_text(&self) -> String {
        self.spelling
            .iter()
            .map_while(|part| match part {
                SpellingPart::Text(text) => Some(text.item.as_str()),
                SpellingPart::Hole(_) => None,
            })
            .collect()
    }

    /// Glued value hole inside `self.spelling`, if any.
    pub fn value_hole(&self) -> Option<&Hole> {
        match self.value {
            FlagValue::Glued { hole } => match self.spelling.get(hole) {
                Some(SpellingPart::Hole(h)) => Some(h),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the spelling contains inline `<hole>` parts.
    pub fn is_glued(&self) -> bool {
        self.spelling
            .iter()
            .any(|p| matches!(p, SpellingPart::Hole(_)))
    }

    /// Parameter-binding stem (`track`, `exec`, `I`, `std`).
    pub fn name(&self) -> String {
        self.leading_text()
            .trim_start_matches(['-', '+', '/'])
            .trim_end_matches(['=', ':'])
            .to_string()
    }

    /// All spellings naming this flag (`--track`, `--no-track`, `-t`).
    pub fn spellings(&self) -> Vec<String> {
        let text = self.leading_text();
        let mut out = vec![text.clone()];
        if self.negatable.is_some()
            && let Some(name) = text.strip_prefix("--")
        {
            out.push(format!("--no-{name}"));
        }
        if let Some(short) = &self.short {
            out.push(format!("-{}", short.item));
        }
        out
    }

    /// Canonical rule spelling for `written` (`--no-track` stays `--no-track`; `-t` -> `--track`).
    pub fn canonical_spelling(&self, written: &str) -> Option<String> {
        let leading = self.leading_text();
        if self.negatable.is_some()
            && let Some(name) = leading.strip_prefix("--")
        {
            let negated = format!("--no-{name}");
            if written == negated {
                return Some(negated);
            }
        }
        let matches_short = self.short.as_ref().is_some_and(|s| {
            written.len() == 1 + s.item.len_utf8()
                && written.starts_with('-')
                && written.ends_with(s.item)
        });
        (written == leading || matches_short).then_some(leading)
    }

    /// Iterate over every [`Hole`] inside `self.spelling` and `FlagValue::Words`.
    pub fn holes(&self) -> impl Iterator<Item = &Hole> {
        let inline = self.spelling.iter().filter_map(|part| match part {
            SpellingPart::Hole(hole) => Some(hole),
            SpellingPart::Text(_) => None,
        });
        let words = match &self.value {
            FlagValue::Words(holes) => holes.as_slice(),
            _ => &[],
        };
        inline.chain(words)
    }

    /// Direct value shape for `FlagValue::Value` or `FlagValue::Variadic`, if any.
    pub fn direct_shape(&self) -> Option<&SyntaxShape> {
        match &self.value {
            FlagValue::Value(ty) | FlagValue::Variadic(ty) => Some(&ty.item),
            _ => None,
        }
    }

    /// Visit every [`Hole`] and direct value [`SyntaxShape`] carried by this flag.
    pub fn visit_shapes<'a>(
        &'a self,
        mut on_hole: impl FnMut(&'a Hole),
        mut on_shape: impl FnMut(&'a SyntaxShape),
    ) {
        self.holes().for_each(&mut on_hole);
        if let Some(shape) = self.direct_shape() {
            on_shape(shape);
        }
    }
}

/// Piece of a [`FlagSpec`] spelling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SpellingPart {
    Text(Spanned<String>),
    Hole(Hole),
}

/// Argument arity and shape of a [`FlagSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FlagValue {
    Switch,
    Glued { hole: usize },
    Value(Spanned<SyntaxShape>),
    Variadic(Spanned<SyntaxShape>),
    Words(Vec<Hole>),
}

/// Which options of an `extern` inherit down its route tree to subcommands (`@global`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlobalFlags {
    #[default]
    None,
    All,
    Flags(Vec<Spanned<String>>),
}

impl GlobalFlags {
    pub fn is_any(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn matches_flag(&self, flag: &FlagSpec) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Flags(listed) => {
                let spellings = flag.spellings();
                listed
                    .iter()
                    .any(|it| spellings.iter().any(|s| s == &it.item))
            }
        }
    }

    pub fn merge(&mut self, other: Self) {
        match (&mut *self, other) {
            (_, Self::None) | (Self::All, _) => {}
            (_, Self::All) => *self = Self::All,
            (Self::None, other) => *self = other,
            (Self::Flags(existing), Self::Flags(more)) => existing.extend(more),
        }
    }
}

/// Precomputed flag constraint on an [`ExternReading`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternRule {
    pub kind: ExternRuleKind,
    pub label: String,
    pub source: RuleSource,
}

/// Where an [`ExternRule`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleSource {
    /// Read from the shape of the body (`--[no-]x`, a group's alternatives), and read again
    /// whenever the types the body spreads change.
    Body,
    /// Declared by an attribute written at this span.
    Attribute(Span),
}

/// Constraint kind among canonical flag spellings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternRuleKind {
    AtMostOne(Vec<String>),
    AtLeastOne(Vec<String>),
    ExactlyOne(Vec<String>),
    Overrides(Vec<String>),
    Requires {
        when: Vec<String>,
        needs: Vec<String>,
    },
}

/// One symmetric reading of an [`ExternDecl`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternReading {
    pub span: Span,
    pub description: String,
    pub extra_description: String,
    pub strict: bool,
    pub elements: Vec<Element>,
    pub rules: Vec<ExternRule>,
    pub last_wins: Vec<Spanned<String>>,
    pub join_keys: Vec<String>,
    pub complete: Option<CommandWideCompleter>,
}

impl ExternReading {
    pub fn new(elements: Vec<Element>) -> Self {
        Self {
            span: Span::new(0, 0),
            elements,
            ..Self::default()
        }
    }

    pub fn flags(&self) -> Vec<&FlagSpec> {
        self.flags_with(&mut Spreads::none())
    }

    pub fn flags_with<'a>(&'a self, spreads: &mut Spreads<'_, 'a>) -> Vec<&'a FlagSpec> {
        let mut out = Vec::new();
        for element in &self.elements {
            element.visit_with(spreads, &mut |el| {
                if let ElementKind::Flag(flag) = &el.kind {
                    out.push(&**flag);
                }
            });
        }
        out
    }

    pub fn flag(&self, spelling: &str) -> Option<&FlagSpec> {
        self.flag_with(spelling, &mut Spreads::none())
    }

    pub fn flag_with<'a>(
        &'a self,
        spelling: &str,
        spreads: &mut Spreads<'_, 'a>,
    ) -> Option<&'a FlagSpec> {
        self.flags_with(spreads)
            .into_iter()
            .find(|flag| flag.spellings().iter().any(|s| s == spelling))
    }

    pub fn precompute_with<'a>(
        &mut self,
        route: &[RoutePart],
        source_text: impl Fn(Span) -> String,
        resolve_spread: impl Fn(TypeAliasId) -> Option<&'a Sequence>,
    ) {
        let mut rules = Vec::new();
        collect_body_rules_with(
            &self.elements,
            &source_text,
            &mut Spreads::new(&resolve_spread),
            &mut rules,
        );
        rules.append(&mut self.rules);
        let mut deduped = Vec::with_capacity(rules.len());
        for rule in rules {
            if !deduped.contains(&rule) {
                deduped.push(rule);
            }
        }
        self.rules = deduped;
        self.join_keys =
            collect_join_keys(&self.elements, route, &mut Spreads::new(&resolve_spread));
    }
}

/// Full declaration of a `KnownExternal` command across all symmetric readings in scope.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternDecl {
    pub name: String,
    pub route: Vec<RoutePart>,
    pub readings: Vec<ExternReading>,
    pub aliases: Vec<Spanned<String>>,
    pub expand: Option<Spanned<DeclId>>,
    pub prefix: bool,
    pub global: GlobalFlags,
    pub no_terminator: bool,
    pub bundle: bool,
    pub input_output_types: Vec<(Type, Type)>,
}

impl ExternDecl {
    pub fn new(name: String, route: Vec<RoutePart>, elements: Vec<Element>) -> Self {
        Self {
            name,
            route,
            readings: vec![ExternReading::new(elements)],
            ..Self::default()
        }
    }

    pub fn merge_reading(&mut self, other: Self) {
        self.readings.extend(other.readings);
        self.aliases.extend(other.aliases);
        if other.expand.is_some() {
            self.expand = other.expand;
        }
        self.prefix |= other.prefix;
        self.global.merge(other.global);
        self.no_terminator |= other.no_terminator;
        self.bundle |= other.bundle;
        self.input_output_types.extend(other.input_output_types);
    }

    pub fn flags(&self) -> impl Iterator<Item = &FlagSpec> {
        self.readings.iter().flat_map(ExternReading::flags)
    }

    pub fn flag(&self, spelling: &str) -> Option<&FlagSpec> {
        self.readings.iter().find_map(|r| r.flag(spelling))
    }

    pub fn is_section(&self) -> bool {
        self.route
            .iter()
            .any(|p| matches!(p, RoutePart::Flag { .. }))
    }

    pub fn description(&self) -> &str {
        self.readings
            .iter()
            .rev()
            .find_map(|r| (!r.description.is_empty()).then_some(r.description.as_str()))
            .unwrap_or("")
    }

    pub fn extra_description(&self) -> &str {
        self.readings
            .iter()
            .rev()
            .find_map(|r| (!r.extra_description.is_empty()).then_some(r.extra_description.as_str()))
            .unwrap_or("")
    }
}

/// Collect negation and group-cardinality rules from `elements`, returning declared flag spellings.
pub fn collect_body_rules_with(
    elements: &[Element],
    source_text: &impl Fn(Span) -> String,
    spreads: &mut Spreads,
    out: &mut Vec<ExternRule>,
) -> Vec<String> {
    let mut flags = Vec::new();
    for element in elements {
        match &element.kind {
            ElementKind::Flag(flag) => {
                let leading = flag.leading_text();
                if flag.negatable.is_some()
                    && let Some(name) = leading.strip_prefix("--")
                {
                    out.push(ExternRule {
                        kind: ExternRuleKind::Overrides(vec![
                            leading.clone(),
                            format!("--no-{name}"),
                        ]),
                        label: format!("--[no-]{name}"),
                        source: RuleSource::Body,
                    });
                }
                flags.push(leading);
            }
            ElementKind::Group(group) => {
                let is_mixed = is_mixed_group(group, spreads);
                let branches: Vec<Vec<String>> = group
                    .body
                    .branches
                    .iter()
                    .map(|b| collect_body_rules_with(&b.elements, source_text, spreads, out))
                    .filter(|b| !b.is_empty())
                    .collect();
                flags.extend(branches.iter().flatten().cloned());
                if !is_mixed {
                    push_cardinality_rules(
                        group.repeat,
                        &branches,
                        &source_text(element.span),
                        out,
                    );
                }
            }
            ElementKind::Spread(spread) => {
                spreads.follow(spread.item, |spreads, seq| {
                    for branch in &seq.branches {
                        flags.extend(collect_body_rules_with(
                            &branch.elements,
                            source_text,
                            spreads,
                            out,
                        ));
                    }
                });
            }
            _ => {}
        }
    }
    flags
}

/// Whether `group` mixes flags and positionals, following `...type` spreads.
pub fn is_mixed_group(group: &Group, spreads: &mut Spreads) -> bool {
    if !matches!(group.repeat, Repeat::Once | Repeat::Optional) || group.body.branches.len() <= 1 {
        return false;
    }
    let (mut has_flag, mut has_positional) = (false, false);
    group.body.visit_with(spreads, &mut |el| match &el.kind {
        ElementKind::Flag(_) => has_flag = true,
        ElementKind::Hole(_) | ElementKind::Literal(_) => has_positional = true,
        _ => {}
    });
    has_flag && has_positional
}

fn push_unique_strings<'a>(items: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

fn push_cardinality_rules(
    repeat: Repeat,
    branches: &[Vec<String>],
    label: &str,
    out: &mut Vec<ExternRule>,
) {
    let make = |kind| ExternRule {
        kind,
        label: label.to_owned(),
        source: RuleSource::Body,
    };
    let all = push_unique_strings(branches.iter().flatten());
    if branches.len() < 2 && repeat != Repeat::OneOrMore {
        return;
    }
    if branches.iter().all(|b| b.len() == 1) {
        let kind = match repeat {
            Repeat::Once if all.len() > 1 => ExternRuleKind::ExactlyOne(all),
            Repeat::Optional if all.len() > 1 => ExternRuleKind::AtMostOne(all),
            Repeat::OneOrMore if !all.is_empty() => ExternRuleKind::AtLeastOne(all),
            Repeat::ZeroOrMore if all.len() > 1 => ExternRuleKind::Overrides(all),
            _ => return,
        };
        out.push(make(kind));
        return;
    }
    if let Repeat::Once | Repeat::Optional = repeat {
        let mut seen_pairs: Vec<(String, String)> = Vec::new();
        for (i, branch) in branches.iter().enumerate() {
            for other in &branches[i + 1..] {
                for a in branch {
                    for b in other {
                        if a == b {
                            continue;
                        }
                        let pair = if a < b {
                            (a.clone(), b.clone())
                        } else {
                            (b.clone(), a.clone())
                        };
                        let compatible = branches.iter().any(|br| br.contains(a) && br.contains(b));
                        if !compatible && !seen_pairs.contains(&pair) {
                            seen_pairs.push(pair);
                            out.push(make(ExternRuleKind::AtMostOne(vec![a.clone(), b.clone()])));
                        }
                    }
                }
            }
        }
    }
    match repeat {
        Repeat::Once | Repeat::OneOrMore if !all.is_empty() => {
            out.push(make(ExternRuleKind::AtLeastOne(all)));
        }
        Repeat::ZeroOrMore => {
            let firsts = push_unique_strings(branches.iter().filter_map(|b| b.first()));
            if firsts.len() > 1 {
                out.push(make(ExternRuleKind::Overrides(firsts)));
            }
        }
        _ => {}
    }
}

/// The join keys of `elements` under `route`, following `...type` spreads.
pub fn collect_join_keys(
    elements: &[Element],
    route: &[RoutePart],
    spreads: &mut Spreads,
) -> Vec<String> {
    let mut elements_seen = Vec::new();
    for element in elements {
        element.visit_with(spreads, &mut |el| elements_seen.push(el));
    }
    let mut keys = Vec::new();
    for element in elements_seen {
        add_element_keys(element, spreads, &mut keys);
    }
    for part in route {
        if let RoutePart::Hole { hole, .. } = part {
            add_hole_keys(hole, spreads, &mut keys);
        }
    }
    keys
}

fn push_key(keys: &mut Vec<String>, key: &str) {
    if !key.is_empty() && !keys.iter().any(|k| k == key) {
        keys.push(key.to_owned());
    }
}

fn add_element_keys(element: &Element, spreads: &mut Spreads, keys: &mut Vec<String>) {
    match &element.kind {
        ElementKind::Hole(hole) => add_hole_keys(hole, spreads, keys),
        ElementKind::Flag(flag) => {
            push_key(keys, &flag.name());
            flag.holes()
                .for_each(|hole| add_hole_keys(hole, spreads, keys));
            if let Some(shape) = flag.direct_shape() {
                if let Some(col) = shape.table_column() {
                    push_key(keys, col);
                }
                add_shape_keys(shape, spreads, keys);
            }
        }
        _ => {}
    }
}

fn add_hole_keys(hole: &Hole, spreads: &mut Spreads, keys: &mut Vec<String>) {
    if let Some(key) = hole.join_key() {
        push_key(keys, key);
    }
    add_shape_keys(&hole.shape, spreads, keys);
}

fn add_shape_keys(shape: &SyntaxShape, spreads: &mut Spreads, keys: &mut Vec<String>) {
    match shape {
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => {
            add_shape_keys(inner, spreads, keys);
        }
        SyntaxShape::Record(fields) => {
            for (key, field_shape) in fields {
                push_key(keys, key);
                add_shape_keys(field_shape, spreads, keys);
            }
        }
        SyntaxShape::Sequence(sequence) => {
            let mut elements = Vec::new();
            sequence.visit_with(spreads, &mut |el| elements.push(el));
            for element in elements {
                add_element_keys(element, spreads, keys);
            }
        }
        _ => {}
    }
}

/// Part of an `extern`'s declared route name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoutePart {
    Word(Spanned<String>),
    Type(Spanned<TypeAliasId>),
    Flag {
        flag: Spanned<String>,
        value: Option<Spanned<String>>,
    },
    Hole {
        hole: Hole,
        span: Span,
    },
    Terminator(Span),
}

/// Cache invalidation policy for completion providers (`@refresh`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RefreshPolicy {
    #[default]
    Once,
    Live,
    Ttl(Duration),
    Watch {
        paths: Vec<PathBuf>,
        ttl: Option<Duration>,
    },
}

impl RefreshPolicy {
    pub fn ttl(&self) -> Option<Duration> {
        match self {
            Self::Ttl(ttl) => Some(*ttl),
            Self::Watch { ttl, .. } => *ttl,
            Self::Once | Self::Live => None,
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Self::Watch { paths, .. } => paths,
            _ => &[],
        }
    }
}

impl fmt::Display for RefreshPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Once => f.write_str("once"),
            Self::Live => f.write_str("live"),
            Self::Ttl(ttl) => write!(f, "{ttl:?}"),
            Self::Watch { paths, ttl } => {
                f.write_str("--watch [")?;
                for (i, path) in paths.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                f.write_str("]")?;
                match ttl {
                    Some(ttl) => write!(f, " {ttl:?}"),
                    None => Ok(()),
                }
            }
        }
    }
}

/// Table completion source `@source.column(k: v, …)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSource {
    pub table: TableRef,
    pub table_span: Span,
    #[serde(default)]
    pub var_id: Option<VarId>,
    pub column: Option<Spanned<String>>,
    pub fixed: Vec<FixedColumn>,
}

/// Highlighting token inside a `@source` attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceToken {
    Keyword,
    Flag,
    String,
    List,
    Variable(VarId),
}

/// [`Completion`] attached to a [`SyntaxShape`] via `@source` along with its spans.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachedCompletion {
    pub item: Completion,
    pub span: Span,
    #[serde(default)]
    pub tokens: Vec<(Span, SourceToken)>,
}

/// Backing provider of a [`TableSource`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TableRef {
    Provider(DeclId),
    Const(Box<Value>),
    Builtin(BuiltinTable),
}

/// Engine-supplied system tables (`@hosts`, `@users`, `@processes`, `@env`, `@cwd`, `@none`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinTable {
    Hosts,
    Users,
    Groups,
    Signals,
    Processes,
    Env,
    Cwd,
    None,
}

impl BuiltinTable {
    const ALL: [(Self, &'static str); 8] = [
        (Self::Hosts, "hosts"),
        (Self::Users, "users"),
        (Self::Groups, "groups"),
        (Self::Signals, "signals"),
        (Self::Processes, "processes"),
        (Self::Env, "env"),
        (Self::Cwd, "cwd"),
        (Self::None, "none"),
    ];

    pub fn from_name(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find_map(|(t, s)| (s.as_bytes() == name).then_some(t))
    }

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

impl fmt::Display for BuiltinTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Fixed column filter `(column: value)` on a [`TableSource`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedColumn {
    pub column: Spanned<String>,
    pub value: Spanned<String>,
}

/// Delegated completion source (`@command`, `@(argv-of …)`, `@(script …)`, `@(remote …)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Delegation {
    Command {
        until: Vec<String>,
        repeat: bool,
        lazy: bool,
        #[serde(default)]
        placeholder: Option<String>,
    },
    ArgvOf {
        command: Spanned<String>,
        split: Option<String>,
    },
    Script {
        shell: Spanned<String>,
    },
    Remote {
        destination: Option<Spanned<String>>,
    },
}

/// Label ledger (`@(labels NAME [--declare|--consume])`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    pub name: Spanned<String>,
    pub op: LedgerOp,
}

/// Operation performed by a [`Ledger`] hole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedgerOp {
    Available,
    Declare,
    Consume,
}

impl fmt::Display for LedgerOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Available => "available",
            Self::Declare => "declare",
            Self::Consume => "consume",
        })
    }
}
