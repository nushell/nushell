//! First-class `extern` declarations and completion-language AST (`Sequence`, `Element`,
//! `FlagSpec`, `ExternDecl`, `ExternReading`, `ExternRule`, `GlobalFlags`, `RefreshPolicy`).

use crate::{
    CommandWideCompleter, Completion, DeclId, Span, Spanned, SyntaxShape, Type, TypeAliasId, Value,
    VarId,
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, time::Duration};

/// A sequence: the shape of one word, `[ … ]`, or a list of parameters, `( … )`, which reads
/// the words of a call as an extern's body does. Groups and alternatives are sequences too.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sequence {
    pub branches: Vec<Branch>,
    #[serde(default)]
    pub pipes: Vec<Span>,
    pub span: Span,
    /// Whether the sequence lists parameters, written `( … )`, and so reads whole words; one
    /// written `[ … ]` reads the characters of one word.
    #[serde(default)]
    pub words: bool,
}

impl Sequence {
    /// Whether the parameters can only be spread into an extern: they hold an optional or rest
    /// positional (`name?: T`, `...name: T`) or a `--`, which only the top of an extern takes.
    pub fn spread_only(&self) -> bool {
        let mut found = false;
        self.visit(&mut |element| {
            found |= match &element.kind {
                ElementKind::Hole(hole) => hole.optional || hole.rest,
                ElementKind::Terminator => true,
                _ => false,
            };
        });
        found
    }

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

/// A `type` named in a declaration: which one, where its name is written, and as what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeReference {
    pub id: TypeAliasId,
    pub span: Span,
    pub used_as: TypeUse,
}

/// What a declaration names a `type` as, which decides what the `type` may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeUse {
    /// `...name`, its elements spread into a list of parameters (`words`) or a word's shape.
    Spread { words: bool },
    /// The type of a parameter or of a flag's value, which lists no parameters only the top of
    /// an extern takes.
    Parameter,
    /// The type of a part of a word, which lists no parameters at all.
    Part,
    /// What a `type` is written as, by a `type` further on, which is a sequence.
    Ahead,
    /// What a `type` is written as, by one already declared.
    Shape,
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

impl Repeat {
    /// The cardinality of a group a line may leave out when `optional`, and may take more than
    /// once when `repeats`.
    pub fn of(optional: bool, repeats: bool) -> Self {
        match (optional, repeats) {
            (false, false) => Self::Once,
            (true, false) => Self::Optional,
            (true, true) => Self::ZeroOrMore,
            (false, true) => Self::OneOrMore,
        }
    }

    /// Whether a line may leave the group out (`?`, `*`).
    pub fn is_optional(self) -> bool {
        matches!(self, Self::Optional | Self::ZeroOrMore)
    }

    /// Whether a line may take the group more than once (`*`, `+`).
    pub fn repeats(self) -> bool {
        matches!(self, Self::ZeroOrMore | Self::OneOrMore)
    }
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
    pub fn name(&self) -> Option<&str> {
        self.name.as_ref().map(|name| name.item.as_str())
    }

    /// Table join key: explicit hole name, falling back to an attached `@source.column`.
    pub fn join_key(&self) -> Option<&str> {
        self.name().or_else(|| self.shape.table_column())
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
    /// The flag's other spellings, written in its parentheses beside the short one:
    /// `--hotkey-file(--hf)`, `--screen-mode(-sm)`, `--fixed-strings(-F -s --string-mode)`.
    #[serde(default)]
    pub aliases: Vec<Spanned<String>>,
    /// What negates the flag, written in brackets after its dashes: `no-` of `--[no-]track`, `no`
    /// of `--[no]home_rc`, as Bazel spells it.
    pub negation: Option<Spanned<String>>,
    /// How the value may be left out, and the marker that says so.
    pub optional: Option<Spanned<OptionalValue>>,
    pub repeatable: Option<Span>,
    pub value: FlagValue,
    /// A `--` among the flag's words, after which every word is the flag's, options too, as R's
    /// `--args: (--, ...args: string)` takes the rest of the call.
    #[serde(default)]
    pub ends_options: Option<Span>,
}

/// How a flag's value may be left out, as getopt's optional arguments and clap's
/// `num_args(0..=1)` are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionalValue {
    /// `--color[=]: T`: a value only when attached, `--color=always`; the next word is not it.
    Attached,
    /// `--bin?: T`: a value attached, or in the next word unless that word is an option, as
    /// `cargo build --bin demo` and `git branch --merged main` read.
    Next,
}

impl FlagSpec {
    /// Spelling without markers (`--track`, `-I<dir>`).
    pub fn text(&self) -> String {
        self.spelling
            .iter()
            .map(|part| match part {
                SpellingPart::Text(text) => text.item.clone(),
                SpellingPart::Hole(hole) => {
                    format!("<{}>", hole.name().unwrap_or_default())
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
        unglued(&self.leading_text())
            .trim_start_matches(['-', '+', '/'])
            .to_string()
    }

    /// The negation of a negatable flag: `--no-track` of `--[no-]track`.
    pub fn negated(&self) -> Option<String> {
        let prefix = &self.negation.as_ref()?.item;
        let name = self.leading_text().strip_prefix("--")?.to_owned();
        Some(format!("--{prefix}{name}"))
    }

    /// All spellings naming this flag on a command line (`--track`, `--no-track`, `-t`, and its
    /// [aliases](Self::aliases)).
    pub fn spellings(&self) -> Vec<String> {
        let leading = self.leading_text();
        let negation = self.negated();
        let short = self.short.as_ref().map(|s| format!("-{}", s.item));
        let aliases = self.aliases.iter().map(|alias| alias.item.clone());
        std::iter::once(leading)
            .chain(negation)
            .chain(short)
            .chain(aliases)
            .collect()
    }

    /// Whether `spelling` is one of the flag's [aliases](Self::aliases).
    pub fn has_alias(&self, spelling: &str) -> bool {
        self.aliases.iter().any(|alias| alias.item == spelling)
    }

    /// The spelling rules keep for this flag when a declaration names it `written`, if that names
    /// it: its leading text for one of its [spellings](Self::spellings), or for that text without
    /// the `=` or `:` that glues a value to it (`--color` for `--color=<when>`), and `--no-x` for
    /// the negation of `--[no-]x`.
    pub fn canonical_spelling(&self, written: &str) -> Option<String> {
        let leading = self.leading_text();
        if self.negated().is_some_and(|negation| negation == written) {
            return Some(written.to_owned());
        }
        let short = self.short.as_ref().is_some_and(|short| {
            written.strip_prefix('-') == Some(short.item.encode_utf8(&mut [0; 4]))
        });
        (short || written == leading || written == unglued(&leading) || self.has_alias(written))
            .then_some(leading)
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
}

/// A flag's leading text without the `=` or `:` that glues a value to it (`--color` for
/// `--color=`): the flag's name where a declaration names it.
fn unglued(leading: &str) -> &str {
    leading.trim_end_matches(['=', ':'])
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
    /// The flags listed, by their [canonical spellings](FlagSpec::canonical_spelling).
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
            Self::Flags(listed) => listed
                .iter()
                .any(|it| flag.canonical_spelling(&it.item).is_some()),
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

/// What a presence rule asks of the flags in its group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RuleKind {
    /// At least one of the group is written.
    AtLeastOne,
    /// At most one of the group is written.
    AtMostOne,
    /// Exactly one of the group is written.
    ExactlyOne,
    /// Any of the group may be written, and the last one written wins.
    Overrides,
    /// When one of the group is written, so is one of the rule's `needs`.
    Requires,
}

impl RuleKind {
    /// The name messages give the rule (`at-most-one`).
    pub fn name(self) -> &'static str {
        match self {
            Self::AtLeastOne => "at-least-one",
            Self::AtMostOne => "at-most-one",
            Self::ExactlyOne => "exactly-one",
            Self::Overrides => "overrides",
            Self::Requires => "requires",
        }
    }
}

impl fmt::Display for RuleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A rule an attribute declares on an [`ExternReading`] (`@at-most-one`, `@requires`), over the
/// flags' [canonical spellings](FlagSpec::canonical_spelling). The rules the shape of a body
/// implies are read where a call is checked, from the body as its spreads expand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternRule {
    pub kind: RuleKind,
    pub group: Vec<String>,
    /// For [`RuleKind::Requires`], the flags one of which the group asks for, or the names of
    /// positionals (`@requires [--edit-page] [command]`); empty otherwise.
    pub needs: Vec<String>,
    /// The attribute as written (`@at-most-one [--a --b]`).
    pub label: String,
    /// Where the attribute is written.
    pub span: Span,
}

/// One symmetric reading of an [`ExternDecl`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternReading {
    pub span: Span,
    pub description: String,
    pub extra_description: String,
    pub strict: bool,
    pub elements: Vec<Element>,
    /// The `type`s the elements name, where they name them.
    #[serde(default)]
    pub types: Vec<TypeReference>,
    pub rules: Vec<ExternRule>,
    pub complete: Option<CommandWideCompleter>,
    /// The flags of this reading that may follow the command's subcommands: `@global`.
    #[serde(default)]
    pub global: GlobalFlags,
    /// Whether a unique prefix stands for a long flag or a subcommand: `@prefix`.
    #[serde(default)]
    pub prefix: bool,
    /// Whether `--` does not end the options: `@no-terminator`.
    #[serde(default)]
    pub no_terminator: bool,
    /// Whether the first word may pack option letters without a dash: `@bundle`.
    #[serde(default)]
    pub bundle: bool,
    /// Whether the first positional ends the options, so that the words after it are the
    /// arguments of what it names (`python script.py --port 80`): `@options-first`.
    #[serde(default)]
    pub options_first: bool,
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

    /// The flags of this reading its `@global` marks, found through `spreads`.
    pub fn global_flags_with<'a>(&'a self, spreads: &mut Spreads<'_, 'a>) -> Vec<&'a FlagSpec> {
        let mut flags = self.flags_with(spreads);
        flags.retain(|flag| self.global.matches_flag(flag));
        flags
    }

    /// Whether the reading declares a positional named `name` (`command` of `[command?: string]`),
    /// in its groups or in the `type`s it spreads, as `spreads` finds them.
    pub fn declares_positional(&self, name: &str, spreads: &mut Spreads<'_, '_>) -> bool {
        let mut found = false;
        for element in &self.elements {
            element.visit_with(spreads, &mut |element| {
                found |= matches!(&element.kind, ElementKind::Hole(hole) if hole.name() == Some(name));
            });
        }
        found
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

    /// The flag a declaration names `spelling` (`@at-most-one`, `@global`, a section's route):
    /// the one spelled so, or else the one it names without the `=` or `:` that glues a value
    /// (`--color` for `--color=<when>`, when no flag is spelled `--color`).
    pub fn flag_with<'a>(
        &'a self,
        spelling: &str,
        spreads: &mut Spreads<'_, 'a>,
    ) -> Option<&'a FlagSpec> {
        let flags = self.flags_with(spreads);
        let spelled = flags
            .iter()
            .find(|flag| flag.spellings().iter().any(|s| s == spelling));
        spelled
            .or_else(|| {
                flags
                    .iter()
                    .find(|flag| flag.canonical_spelling(spelling).is_some())
            })
            .copied()
    }
}

/// Full declaration of a `KnownExternal` command across all symmetric readings in scope.
///
/// What an attribute says of how words are read belongs to the reading it is written on; the
/// command's other names (`"git checkout(co)"`, `@expand`) are the command's, whichever reading
/// names them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternDecl {
    pub name: String,
    pub route: Vec<RoutePart>,
    pub readings: Vec<ExternReading>,
    /// Other names of the subcommand's last word, in parentheses after it: `co` of
    /// `extern "git checkout(co)"`.
    pub aliases: Vec<Spanned<String>>,
    pub expand: Option<Spanned<DeclId>>,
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
        self.input_output_types.extend(other.input_output_types);
    }

    pub fn flags(&self) -> impl Iterator<Item = &FlagSpec> {
        self.readings.iter().flat_map(ExternReading::flags)
    }

    /// Whether a call may write only what the readings declare: one says `extern --strict`, and
    /// calls are checked against those that do.
    pub fn is_strict(&self) -> bool {
        self.readings.iter().any(|reading| reading.strict)
    }

    /// The externs this one hands words to: the commands its `@(argv-of …)` sources name,
    /// which may be another module's.
    pub fn handed_to(&self) -> Vec<String> {
        fn named(shape: &SyntaxShape, out: &mut Vec<String>) {
            match shape {
                SyntaxShape::WithCompletion(inner, completion) => {
                    if let Completion::Delegation(Delegation::ArgvOf { command, .. }) =
                        &completion.item
                    {
                        out.push(command.item.clone());
                    }
                    named(inner, out);
                }
                SyntaxShape::List(inner) => named(inner, out),
                SyntaxShape::OneOf(shapes) => shapes.iter().for_each(|shape| named(shape, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for element in self.readings.iter().flat_map(|reading| &reading.elements) {
            element.visit_with(&mut Spreads::none(), &mut |element| match &element.kind {
                ElementKind::Hole(hole) => named(&hole.shape, &mut out),
                ElementKind::Flag(flag) => {
                    if let FlagValue::Value(shape) | FlagValue::Variadic(shape) = &flag.value {
                        named(&shape.item, &mut out);
                    }
                    flag.holes().for_each(|hole| named(&hole.shape, &mut out));
                }
                _ => {}
            });
        }
        out.sort();
        out.dedup();
        out
    }

    /// Whether a unique prefix stands for a subcommand: a reading says `@prefix`.
    pub fn prefix(&self) -> bool {
        self.readings.iter().any(|reading| reading.prefix)
    }

    /// Whether a reading marks flags `@global`, which its subcommands then take.
    pub fn has_global(&self) -> bool {
        self.readings.iter().any(|reading| reading.global.is_any())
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

/// Part of an `extern`'s declared route name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoutePart {
    Word(Spanned<String>),
    Flag {
        flag: Spanned<String>,
        value: Option<Spanned<String>>,
    },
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

/// Engine-supplied system tables (`@hosts`, `@users`, `@processes`, `@env`, `@cwd`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinTable {
    Hosts,
    Users,
    Groups,
    Signals,
    Processes,
    Env,
    Cwd,
}

impl BuiltinTable {
    const ALL: [(Self, &'static str); 7] = [
        (Self::Hosts, "hosts"),
        (Self::Users, "users"),
        (Self::Groups, "groups"),
        (Self::Signals, "signals"),
        (Self::Processes, "processes"),
        (Self::Env, "env"),
        (Self::Cwd, "cwd"),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// How many elements a walk from `types[from]` meets, and whether it was cut short, when
    /// `types[i]` spreads the types it lists.
    fn walk(types: &[&[usize]], from: usize) -> (usize, bool) {
        let span = Span::unknown();
        let sequences: Vec<_> = types
            .iter()
            .map(|spread| {
                let elements = spread.iter().map(|id| Element {
                    kind: ElementKind::Spread(Spanned {
                        item: TypeAliasId::new(*id),
                        span,
                    }),
                    span,
                    description: String::new(),
                });
                let elements = elements.collect();
                Sequence {
                    branches: vec![Branch { elements, span }],
                    pipes: vec![],
                    span,
                    words: true,
                }
            })
            .collect();
        let resolve = |id: TypeAliasId| sequences.get(id.get());
        let mut spreads = Spreads::new(&resolve);
        let mut met = 0;
        sequences[from].visit_with(&mut spreads, &mut |_| met += 1);
        (met, spreads.cut())
    }

    #[test]
    fn a_walk_follows_spreads_to_the_end_but_no_cycle_and_no_doubling() {
        // A spread of the type a walk is inside is met and not followed, one beside it is again.
        assert_eq!(walk(&[&[], &[0, 0], &[1, 0, 2]], 2), (3 + 2 + 3 + 2, false));
        // Each type spreads the one before it twice, which would be 2^40 elements.
        let doubling: Vec<Vec<usize>> = (0..40usize)
            .map(|i| i.checked_sub(1).map_or(vec![], |before| vec![before; 2]))
            .collect();
        let doubling: Vec<&[usize]> = doubling.iter().map(Vec::as_slice).collect();
        let (met, cut) = walk(&doubling, 39);
        assert!(cut);
        assert!(met <= 2 * Spreads::BUDGET + 2, "{met}");
    }
}
