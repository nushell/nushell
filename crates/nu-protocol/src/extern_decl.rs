//! First-class `extern` declarations and completion-language AST (`Sequence`, `Element`,
//! `FlagSpec`, `ExternDecl`, `ExternReading`, `ExternRule`, `GlobalFlags`, `RefreshPolicy`).
//!
//! An `extern` declaration is stored directly on `KnownExternal` as an [`ExternDecl`], keeping its
//! parsed route, all symmetric readings declared in scope, precomputed flag rules and join keys,
//! and family-level attributes. [`Signature`] holds no completion-language fields; `KnownExternal`
//! projects a [`Signature`] lazily for `help` and `scope commands`.

use crate::{
    CommandWideCompleter, Completion, DeclId, Span, Spanned, SyntaxShape, Type, TypeAliasId, Value,
    VarId,
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, time::Duration};

/// A bracketed sequence `[ … ]`, or the right-hand side of a `type` alias.
///
/// The branches are alternatives (`[a] | [b]` on the right of a `type`, `( a | b )` in a group).
/// A sequence without alternatives has one branch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sequence {
    pub branches: Vec<Branch>,
    /// Spans of the `|` separators written between consecutive `branches`.
    #[serde(default)]
    pub pipes: Vec<Span>,
    pub span: Span,
}

impl Sequence {
    /// Call `f` on every element of every branch, and on the elements nested in their groups,
    /// in the order written. Sequences inside types are not entered: they belong to the hole.
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        for branch in &self.branches {
            for element in &branch.elements {
                element.visit(f);
            }
        }
    }
}

/// One alternative of a [`Sequence`]: its elements in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    pub elements: Vec<Element>,
    pub span: Span,
}

/// One element of a sequence, with the span it was written at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Element {
    pub kind: ElementKind,
    pub span: Span,
    /// The comments written beside or below the element, as for a parameter.
    pub description: String,
}

impl Element {
    /// Call `f` on this element and every element nested in its groups, in the order written.
    /// Sequences inside types are not entered: they belong to the hole.
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        f(self);
        if let ElementKind::Group(group) = &self.kind {
            group.body.visit(f);
        }
    }
}

/// What an [`Element`] is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ElementKind {
    /// Text that is written as is: `"@"`, `'#{'`.
    Literal(String),
    /// A typed value: `name: TYPE`, `TYPE`, `name?: TYPE`, `...name: TYPE`.
    Hole(Hole),
    /// A flag spelled the way the program spells it.
    Flag(Box<FlagSpec>),
    /// `( … )`, `( … )?`, `( … )*` or `( … )+`.
    Group(Box<Group>),
    /// `$name`: the same text the earlier hole `name` matched.
    BackRef(Spanned<String>),
    /// A literal `--` in an `extern`: positionals before it are written before the program's
    /// `--`, those after it after.
    Terminator,
}

/// A parenthesized group with its cardinality.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub body: Sequence,
    pub repeat: Repeat,
    /// The span of the `?`, `*` or `+` after the closing parenthesis.
    pub repeat_span: Option<Span>,
}

/// How often a [`Group`] matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    /// `( … )`: exactly once.
    Once,
    /// `( … )?`: at most once.
    Optional,
    /// `( … )*`: any number of times.
    ZeroOrMore,
    /// `( … )+`: at least once.
    OneOrMore,
}

/// A typed value in a sequence: a parameter of an `extern`, or a hole in a word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hole {
    /// The name, which binds provider parameters and joins table rows; none for `TYPE` alone.
    pub name: Option<Spanned<String>>,
    /// Written `name?: TYPE`: an optional positional of an `extern`.
    pub optional: bool,
    /// Written `...name: TYPE`: a rest positional, read word by word.
    pub rest: bool,
    /// The type of the hole, including any `@source` via [`SyntaxShape::WithCompletion`].
    pub shape: SyntaxShape,
    /// The span of the type (without its `@source`).
    pub shape_span: Span,
}

impl Hole {
    /// The name rows of a table join on: the hole's name, or for a hole without one, the column
    /// its source offers (`-u: list<string@procs.user>` joins as `user`).
    pub fn join_key(&self) -> Option<&str> {
        self.name
            .as_ref()
            .map(|name| name.item.as_str())
            .or_else(|| self.shape.table_column())
    }
}

/// The holes the completion language defines for text inside a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceBuiltin {
    /// `ws`: optional whitespace.
    Ws,
    /// `text`: one or more characters, up to the next literal that can follow.
    Text,
    /// `quoted`: a quoted string.
    Quoted,
}

impl SequenceBuiltin {
    /// The builtin hole a word names.
    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"ws" => Some(Self::Ws),
            b"text" => Some(Self::Text),
            b"quoted" => Some(Self::Quoted),
            _ => None,
        }
    }

    /// The name the builtin is written with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::Text => "text",
            Self::Quoted => "quoted",
        }
    }
}

impl fmt::Display for SequenceBuiltin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A flag of an `extern` or a `type`, spelled the way the program spells it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagSpec {
    /// The spelling, with the man-page holes of a glued value: `-I<dir>` is the text `-I` and
    /// the hole `dir`. It starts with `-`, `+` or `/`. The parts' spans don't overlap each
    /// other or the markers: `--[no-]track(-t)` is the texts `--` and `track`.
    pub spelling: Vec<SpellingPart>,
    /// The span of the whole spelling, including any markers.
    pub span: Span,
    /// Whether the spelling was written inside quotes (`"-c:<stream: string>"`).
    #[serde(default)]
    pub quoted: bool,
    /// The short alternative written `(-s)` after a long spelling.
    pub short: Option<Spanned<char>>,
    /// `--[no-]name`: the span of `[no-]`. The flag and its negation override each other.
    pub negatable: Option<Span>,
    /// `--name[=]`: the span of `[=]`. The value is optional and only `=`-attached.
    pub optional_attached: Option<Span>,
    /// `-name*`: the span of `*`. The flag may be given more than once.
    pub repeatable: Option<Span>,
    pub value: FlagValue,
}

impl FlagSpec {
    /// The spelling as written, without markers: `--track`, `-I<dir>`.
    pub fn text(&self) -> String {
        self.spelling
            .iter()
            .map(|part| match part {
                SpellingPart::Text(text) => text.item.clone(),
                SpellingPart::Hole(hole) => {
                    format!("<{}>", hole.name.as_ref().map_or("", |name| &name.item))
                }
            })
            .collect()
    }

    /// The spelling's text before its first hole: `-I` for `-I<dir>`, all of `--track`
    /// (written in parts around its markers, `--[no-]track`).
    pub fn leading_text(&self) -> String {
        self.spelling
            .iter()
            .map_while(|part| match part {
                SpellingPart::Text(text) => Some(text.item.as_str()),
                SpellingPart::Hole(_) => None,
            })
            .collect()
    }

    /// The hole of the spelling that holds the flag's glued value, if it has one.
    pub fn value_hole(&self) -> Option<&Hole> {
        match self.value {
            FlagValue::Glued { hole } => match self.spelling.get(hole) {
                Some(SpellingPart::Hole(hole)) => Some(hole),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the spelling has holes (`-I<dir>`, `-c:<stream: string>`).
    pub fn is_glued(&self) -> bool {
        self.spelling
            .iter()
            .any(|part| matches!(part, SpellingPart::Hole(_)))
    }

    /// The name the flag binds provider parameters by: the leading text without its leader
    /// and a trailing `=` or `:` (`track`, `exec`, `I`, `std`).
    pub fn name(&self) -> String {
        self.leading_text()
            .trim_start_matches(['-', '+', '/'])
            .trim_end_matches(['=', ':'])
            .to_string()
    }

    /// Every spelling that names this flag, without glued holes: `--track`, `--no-track` and
    /// `-t` for `--[no-]track(-t)`.
    pub fn spellings(&self) -> Vec<String> {
        let text = self.leading_text();
        let mut out = vec![text.to_string()];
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

    /// The canonical spelling for a written alias of this flag (`--no-track` stays `--no-track`;
    /// `-t` normalizes to `--track`).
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
        if written == leading
            || self.short.as_ref().is_some_and(|s| {
                written.len() == 2 && written.starts_with('-') && written.ends_with(s.item)
            })
        {
            return Some(leading);
        }
        None
    }
}

/// A part of a [`FlagSpec`]'s spelling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SpellingPart {
    Text(Spanned<String>),
    /// A named hole in the spelling. `<name: TYPE>` is part of the flag's name, and a value
    /// after `:` is the next word (`"-c:<stream: string@[v a]>": string`). `<name>` has no
    /// type of its own: it is the flag's value, typed after `:` (`-I<dir>: directory`), see
    /// [`FlagValue::Glued`].
    Hole(Hole),
}

/// What a flag takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FlagValue {
    /// Nothing: a switch.
    Switch,
    /// The value is glued to the spelling, in the hole that had no type of its own (`-I<dir>:
    /// directory` reads `-I/usr/include`, no next word). `hole` indexes [`FlagSpec::spelling`];
    /// that hole carries the shape written after `:`.
    Glued { hole: usize },
    /// One value: `-p: int`. The span covers the type without its `@source`.
    Value(Spanned<SyntaxShape>),
    /// `--files: ...path`: several words, up to the next flag.
    Variadic(Spanned<SyntaxShape>),
    /// `--arg: [name: T, value: U]`: a fixed number of words, one per hole.
    Words(Vec<Hole>),
}

/// Which options of an `extern` inherit down its route tree to subcommands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlobalFlags {
    /// No options inherit to subcommands.
    #[default]
    None,
    /// Every option of this extern inherits to subcommands (`@global`).
    All,
    /// Only the listed options inherit to subcommands (`@global [-n --context]`).
    Flags(Vec<Spanned<String>>),
}

impl GlobalFlags {
    /// Whether any options of this extern are marked global.
    pub fn is_any(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether `flag` is marked global by this setting.
    pub fn matches_flag(&self, flag: &FlagSpec) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Flags(listed) => {
                let spellings = flag.spellings();
                listed
                    .iter()
                    .any(|item| spellings.iter().any(|s| s == &item.item))
            }
        }
    }

    /// Combine two `@global` settings across attributes or readings of the same extern.
    pub fn merge(&mut self, other: Self) {
        match (&mut *self, other) {
            (_, Self::None) | (Self::All, _) => {}
            (_, Self::All) => *self = Self::All,
            (Self::None, other) => *self = other,
            (Self::Flags(existing), Self::Flags(more)) => existing.extend(more),
        }
    }
}

/// A flag constraint precomputed on an [`ExternReading`] from groups, `--[no-]x`, `@at-most-one`,
/// and `@requires`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternRule {
    pub kind: ExternRuleKind,
    /// Written form shown in diagnostics and `completion why` explanations.
    pub label: String,
    /// Span of the attribute that introduced this rule (`@at-most-one`, `@requires`), if any.
    pub span: Option<Span>,
}

/// What an [`ExternRule`] requires or forbids among flag spellings (canonical `leading_text()`,
/// plus `--no-<name>` for negatable flags).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternRuleKind {
    /// At most one of these flags may be given (`@at-most-one [...]`, `(--a | --b)?`).
    AtMostOne(Vec<String>),
    /// At least one of these flags must be given (`(--a | --b)+`).
    AtLeastOne(Vec<String>),
    /// Exactly one of these flags must be given (`(--a | --b)`).
    ExactlyOne(Vec<String>),
    /// Later flags in the set override earlier ones (`--[no-]x`, `(--a | --b)*`).
    Overrides(Vec<String>),
    /// Giving any flag in `when` requires at least one flag in `needs` (`@requires [--a] [--b]`).
    Requires {
        when: Vec<String>,
        needs: Vec<String>,
    },
}

/// One reading of an [`ExternDecl`]: its body elements, precomputed flag rules and join keys,
/// description, and source span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternReading {
    /// Span of the `extern` statement that declared this reading.
    pub span: Span,
    pub description: String,
    pub extra_description: String,
    pub strict: bool,
    /// The body's elements in the order written: flags in any order, positionals in sequence.
    pub elements: Vec<Element>,
    /// Cardinality, negation, `@at-most-one`, and `@requires` rules precomputed at parse time.
    pub rules: Vec<ExternRule>,
    /// `@last-wins [-m]`: flags whose later value replaces earlier occurrences.
    pub last_wins: Vec<Spanned<String>>,
    /// Join keys bound by this reading's flags, holes, and route holes, precomputed at parse time.
    pub join_keys: Vec<String>,
    /// Command-wide `@complete` or `@complete external` attribute, if declared.
    pub complete: Option<CommandWideCompleter>,
}

impl ExternReading {
    /// A new reading with `elements` and no attributes or precomputed metadata yet.
    pub fn new(elements: Vec<Element>) -> Self {
        Self {
            span: Span::unknown(),
            description: String::new(),
            extra_description: String::new(),
            strict: false,
            elements,
            rules: Vec::new(),
            last_wins: Vec::new(),
            join_keys: Vec::new(),
            complete: None,
        }
    }

    /// All flags declared in this reading, including those inside groups, in source order.
    pub fn flags(&self) -> Vec<&FlagSpec> {
        let mut out = Vec::new();
        for element in &self.elements {
            element.visit(&mut |element| {
                if let ElementKind::Flag(flag) = &element.kind {
                    out.push(&**flag);
                }
            });
        }
        out
    }

    /// The flag one of whose [spellings](FlagSpec::spellings) matches `spelling`.
    pub fn flag(&self, spelling: &str) -> Option<&FlagSpec> {
        self.flags()
            .into_iter()
            .find(|flag| flag.spellings().iter().any(|s| s == spelling))
    }

    /// Compute negation and group-cardinality rules (preserving any attribute rules already on
    /// `self.rules`) and `self.join_keys` from `self.elements` and `route`.
    pub fn precompute(&mut self, route: &[RoutePart], source_text: impl Fn(Span) -> String) {
        let mut rules = Vec::new();
        collect_body_rules(&self.elements, &source_text, &mut rules);
        rules.append(&mut self.rules);
        self.rules = rules;
        self.join_keys = collect_join_keys(&self.elements, route);
    }
}

/// The full declaration of a `KnownExternal` command: its parsed route, all symmetric readings
/// declared under the same name in scope, and family-level attributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternDecl {
    /// Command name as bound (`git`, `git switch`, `iptables -m state`, `main`).
    pub name: String,
    /// The declared name parsed into route parts: words, section flags, route holes, `--`, or a
    /// type scope.
    pub route: Vec<RoutePart>,
    /// All symmetric readings declared for this extern in scope (evaluation is order-independent).
    pub readings: Vec<ExternReading>,
    /// `@alias [neww]`: other names of the last route word.
    pub aliases: Vec<Spanned<String>>,
    /// `@expand PROVIDER`: provider expanding user-defined words into command lines.
    pub expand: Option<Spanned<DeclId>>,
    /// `@prefix`: unique prefixes of options and subcommands bind.
    pub prefix: bool,
    /// `@global` / `@global [-n --context]`: options that inherit to subcommands down the route tree.
    pub global: GlobalFlags,
    /// `@no-terminator`: `--` does not end the options.
    pub no_terminator: bool,
    /// `@bundle`: short-option clusters queue values in order (`tar -cf file`).
    pub bundle: bool,
    /// Declared `: input -> output` type pairs on the extern, if any.
    pub input_output_types: Vec<(Type, Type)>,
}

impl ExternDecl {
    /// A single-reading declaration with `route` and `elements` and default attributes.
    pub fn new(name: String, route: Vec<RoutePart>, elements: Vec<Element>) -> Self {
        Self {
            name,
            route,
            readings: vec![ExternReading::new(elements)],
            aliases: Vec::new(),
            expand: None,
            prefix: false,
            global: GlobalFlags::None,
            no_terminator: false,
            bundle: false,
            input_output_types: Vec::new(),
        }
    }

    /// Merge another reading of the same extern into `self` symmetrically (keeping the same
    /// `DeclId` and combining family-level attributes regardless of declaration order).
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

    /// All flags declared across all readings of this extern, in source order.
    pub fn flags(&self) -> impl Iterator<Item = &FlagSpec> {
        self.readings.iter().flat_map(ExternReading::flags)
    }

    /// The first flag across all readings one of whose [spellings](FlagSpec::spellings) matches
    /// `spelling`.
    pub fn flag(&self, spelling: &str) -> Option<&FlagSpec> {
        self.readings.iter().find_map(|r| r.flag(spelling))
    }

    /// Whether the route has a flag part, making the declaration a section of its parent.
    pub fn is_section(&self) -> bool {
        self.route
            .iter()
            .any(|part| matches!(part, RoutePart::Flag { .. }))
    }

    /// Primary description for `help` and `scope commands` (the first non-empty reading
    /// description, falling back to empty).
    pub fn description(&self) -> &str {
        self.readings
            .iter()
            .rev()
            .find_map(|r| (!r.description.is_empty()).then_some(r.description.as_str()))
            .unwrap_or("")
    }

    /// Extra description for `help` and `scope commands`.
    pub fn extra_description(&self) -> &str {
        self.readings
            .iter()
            .rev()
            .find_map(|r| (!r.extra_description.is_empty()).then_some(r.extra_description.as_str()))
            .unwrap_or("")
    }
}

/// Collect negation and group-cardinality rules from `elements`, returning the canonical flag
/// spellings declared in `elements` for enclosing group rules.
fn collect_body_rules(
    elements: &[Element],
    source_text: &impl Fn(Span) -> String,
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
                        span: None,
                    });
                }
                flags.push(leading);
            }
            ElementKind::Group(group) => {
                let is_mixed = is_mixed_group(group);
                let branches: Vec<Vec<String>> = group
                    .body
                    .branches
                    .iter()
                    .map(|branch| collect_body_rules(&branch.elements, source_text, out))
                    .filter(|branch| !branch.is_empty())
                    .collect();
                flags.extend(branches.iter().flatten().cloned());
                if !is_mixed {
                    let label = source_text(element.span);
                    push_cardinality_rules(group.repeat, &branches, &label, out);
                }
            }
            _ => {}
        }
    }
    flags
}

/// Whether `group` alternates flags with positionals/literals under `Once` or `Optional`
/// cardinality (`(--from-file(-f): path | filter: jq-expr)`), which splits into separate readings.
pub fn is_mixed_group(group: &Group) -> bool {
    if !matches!(group.repeat, Repeat::Once | Repeat::Optional) || group.body.branches.len() <= 1 {
        return false;
    }
    let (mut has_flag, mut has_positional) = (false, false);
    group.body.visit(&mut |element| match &element.kind {
        ElementKind::Flag(_) => has_flag = true,
        ElementKind::Hole(_) | ElementKind::Literal(_) => has_positional = true,
        _ => {}
    });
    has_flag && has_positional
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
        span: None,
    };
    let all: Vec<String> = branches.iter().flatten().cloned().collect();
    // A group of one branch only groups, unless it repeats at least once.
    if branches.len() < 2 && repeat != Repeat::OneOrMore {
        return;
    }
    if branches.iter().all(|branch| branch.len() == 1) {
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
    if matches!(repeat, Repeat::Once | Repeat::Optional) {
        for (i, branch) in branches.iter().enumerate() {
            for other in &branches[i + 1..] {
                for a in branch {
                    for b in other {
                        out.push(make(ExternRuleKind::AtMostOne(vec![a.clone(), b.clone()])));
                    }
                }
            }
        }
    }
    match repeat {
        Repeat::Once | Repeat::OneOrMore => out.push(make(ExternRuleKind::AtLeastOne(all))),
        Repeat::ZeroOrMore => {
            let firsts = branches.iter().filter_map(|b| b.first().cloned()).collect();
            out.push(make(ExternRuleKind::Overrides(firsts)));
        }
        Repeat::Optional => {}
    }
}

/// Collect the join keys bound by `elements` and route holes (walking inline sequences, lists,
/// and records, but not into named `TypeRef` aliases which are separate declarations).
pub fn collect_join_keys(elements: &[Element], route: &[RoutePart]) -> Vec<String> {
    let mut keys = Vec::new();
    for element in elements {
        element.visit(&mut |element| match &element.kind {
            ElementKind::Hole(hole) => add_hole_keys(hole, &mut keys),
            ElementKind::Flag(flag) => add_flag_keys(flag, &mut keys),
            _ => {}
        });
    }
    for part in route {
        if let RoutePart::Hole { hole, .. } = part {
            add_hole_keys(hole, &mut keys);
        }
    }
    keys
}

/// Collect join keys bound inside a [`Sequence`].
pub fn collect_sequence_join_keys(sequence: &Sequence) -> Vec<String> {
    let mut keys = Vec::new();
    sequence.visit(&mut |element| match &element.kind {
        ElementKind::Hole(hole) => add_hole_keys(hole, &mut keys),
        ElementKind::Flag(flag) => add_flag_keys(flag, &mut keys),
        _ => {}
    });
    keys
}

fn push_key(keys: &mut Vec<String>, key: &str) {
    if !key.is_empty() && !keys.iter().any(|k| k == key) {
        keys.push(key.to_owned());
    }
}

fn add_hole_keys(hole: &Hole, keys: &mut Vec<String>) {
    if let Some(key) = hole.join_key() {
        push_key(keys, key);
    }
    add_shape_keys(&hole.shape, keys);
}

fn add_flag_keys(flag: &FlagSpec, keys: &mut Vec<String>) {
    push_key(keys, &flag.name());
    for part in &flag.spelling {
        if let SpellingPart::Hole(hole) = part {
            add_hole_keys(hole, keys);
        }
    }
    match &flag.value {
        // The value is an unnamed hole: it also binds by its source's column
        // (`-u: list<string@procs.user>` holds users).
        FlagValue::Value(ty) | FlagValue::Variadic(ty) => {
            if let Some(column) = ty.item.table_column() {
                push_key(keys, column);
            }
            add_shape_keys(&ty.item, keys);
        }
        FlagValue::Words(holes) => {
            for hole in holes {
                add_hole_keys(hole, keys);
            }
        }
        FlagValue::Switch | FlagValue::Glued { .. } => {}
    }
}

/// Collect join keys nested inside a [`SyntaxShape`] (lists, records, inline sequences).
pub fn add_shape_keys(shape: &SyntaxShape, keys: &mut Vec<String>) {
    match shape {
        SyntaxShape::WithCompletion(inner, _) | SyntaxShape::List(inner) => {
            add_shape_keys(inner, keys);
        }
        SyntaxShape::Record(fields) => {
            for (key, field_shape) in fields {
                push_key(keys, key);
                add_shape_keys(field_shape, keys);
            }
        }
        SyntaxShape::Sequence(sequence) => {
            for key in collect_sequence_join_keys(sequence) {
                push_key(keys, &key);
            }
        }
        _ => {}
    }
}

/// A part of an `extern`'s declared name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoutePart {
    /// The command or a subcommand word.
    Word(Spanned<String>),
    /// A word-level `type` the section is scoped to (`"ff-output -f mp4"`); only first.
    Type(Spanned<TypeAliasId>),
    /// A flag declared on the parent, with an optional literal value: `-m state`.
    Flag {
        flag: Spanned<String>,
        value: Option<Spanned<String>>,
    },
    /// `<name: TYPE>`: a hole in the name, with `span` covering the angle brackets.
    Hole { hole: Hole, span: Span },
    /// `--`: the reading after the program's own `--` (`"git checkout --"`).
    Terminator(Span),
}

/// When a provider's rows go stale, from its `@refresh` attribute or inferred from its body.
/// Whatever it says, a change to a file the source was seen to read makes them stale too.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RefreshPolicy {
    /// `@refresh once`: kept until what they were asked with changes.
    #[default]
    Once,
    /// `@refresh live`: never kept from one request to the next.
    Live,
    /// `@refresh 30sec`: stale after the duration, then refreshed in the background.
    Ttl(Duration),
    /// `@refresh --watch [paths]` (optionally with a duration): stale when one of the files
    /// changes, and after `ttl` if given.
    Watch {
        paths: Vec<PathBuf>,
        ttl: Option<Duration>,
    },
}

impl RefreshPolicy {
    /// The duration after which kept rows go stale, if any.
    pub fn ttl(&self) -> Option<Duration> {
        match self {
            Self::Ttl(ttl) => Some(*ttl),
            Self::Watch { ttl, .. } => *ttl,
            Self::Once | Self::Live => None,
        }
    }

    /// The paths explicitly watched for changes (`@refresh --watch [..]`).
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Self::Watch { paths, .. } => paths,
            _ => &[],
        }
    }

    /// This policy for rows whose reads could not be traced: they go stale after `ttl` at
    /// the latest.
    pub fn untraced(self, ttl: Duration) -> Self {
        match self {
            Self::Once => Self::Ttl(ttl),
            Self::Ttl(own) => Self::Ttl(own.min(ttl)),
            Self::Watch { paths, ttl: own } => Self::Watch {
                paths,
                ttl: Some(own.map_or(ttl, |own| own.min(ttl))),
            },
            Self::Live => Self::Live,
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

/// A table source: `@source.column(k: v, …)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSource {
    pub table: TableRef,
    /// The span of the source's name (`git-refs`, `$tbl`, `hosts`).
    pub table_span: Span,
    /// Variable ID of the `$const` binding when `table` is [`TableRef::Const`], if known.
    #[serde(default)]
    pub var_id: Option<VarId>,
    /// The column offered; without one, the single column, or the column named like the hole.
    pub column: Option<Spanned<String>>,
    /// `(k: v, …)`: columns fixed to a value.
    pub fixed: Vec<FixedColumn>,
}

/// A token recorded while parsing a `@source` attachment (`@[a b]`, `@(command --until [";"])`,
/// `@$const`) so syntax flattening reads spans directly from the AST without re-lexing bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceToken {
    /// A form keyword (`command`, `argv-of`, `script`, `remote`, `labels`).
    Keyword,
    /// A form flag (`--until`, `--repeat`, `--declare`, `--split`, `--placeholder`).
    Flag,
    /// A word inside `@[…]` or an argument inside `@(…)`.
    String,
    /// A `[` or `]` bracket of a word list.
    List,
    /// A `$const` variable reference.
    Variable(VarId),
}

/// A [`Completion`] attached to a [`SyntaxShape`] via `@source`, together with its full span
/// (starting at `@`) and any inner token spans recorded at parse time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachedCompletion {
    pub item: Completion,
    pub span: Span,
    #[serde(default)]
    pub tokens: Vec<(Span, SourceToken)>,
}

/// Where a [`TableSource`]'s rows come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TableRef {
    /// A `def` whose pipeline ends in a list or table.
    Provider(DeclId),
    /// A `const` table or list, evaluated when the declaration was parsed.
    Const(Box<Value>),
    /// A table the engine provides.
    Builtin(BuiltinTable),
}

/// The tables the engine provides for `@NAME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinTable {
    Hosts,
    Users,
    Groups,
    Signals,
    /// Running processes' ids, described by their names.
    Processes,
    /// Environment variable names.
    Env,
    /// Entries of the working directory.
    Cwd,
    /// Nothing: the hole offers no values.
    None,
}

impl BuiltinTable {
    /// The builtin table a source name means.
    pub fn from_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"hosts" => Self::Hosts,
            b"users" => Self::Users,
            b"groups" => Self::Groups,
            b"signals" => Self::Signals,
            b"processes" => Self::Processes,
            b"env" => Self::Env,
            b"cwd" => Self::Cwd,
            b"none" => Self::None,
            _ => return None,
        })
    }

    /// The name the table is written with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Hosts => "hosts",
            Self::Users => "users",
            Self::Groups => "groups",
            Self::Signals => "signals",
            Self::Processes => "processes",
            Self::Env => "env",
            Self::Cwd => "cwd",
            Self::None => "none",
        }
    }
}

impl fmt::Display for BuiltinTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// `(k: v)` in a table source: rows whose column `k` is `v`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedColumn {
    pub column: Spanned<String>,
    pub value: Spanned<String>,
}

/// A value that is itself something else to complete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Delegation {
    /// `@command` or `@(command --until [";"] --repeat --lazy --placeholder "{}")`: the rest is
    /// a command line. `until` words end it, `repeat` starts another after them, `lazy` lets the
    /// wrapper's own options still bind after its fixed positionals, and `placeholder` names a
    /// word offered inside the command body (such as `find -exec`'s `{}`).
    Command {
        until: Vec<String>,
        repeat: bool,
        lazy: bool,
        #[serde(default)]
        placeholder: Option<String>,
    },
    /// `@(argv-of CMD --split ",")`: the word, split, is `CMD`'s command line.
    ArgvOf {
        command: Spanned<String>,
        split: Option<String>,
    },
    /// `@(script sh)`: shell code in a word.
    Script { shell: Spanned<String> },
    /// `@remote` or `@(remote destination)`: paths in the world the named hole points to.
    Remote {
        destination: Option<Spanned<String>>,
    },
}

/// `(labels NAME)`: labels declared on the line and not yet consumed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    pub name: Spanned<String>,
    pub op: LedgerOp,
}

/// What a [`Ledger`] hole does with its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedgerOp {
    /// `(labels NAME)`: offers the labels available.
    Available,
    /// `(labels NAME --declare)`: declares a new label.
    Declare,
    /// `(labels NAME --consume)`: offers and consumes one.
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
