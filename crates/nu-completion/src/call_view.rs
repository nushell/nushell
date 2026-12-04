//! Ephemeral call view of one reading of an [`ExternDecl`] (plus any inherited `@global`
//! options and opened flag-keyed sections).
//!
//! Built on demand from `nu-protocol` declarations with no intermediate lowering IR, consumed by
//! [`crate::scan`], [`crate::rules`], [`crate::router`], [`crate::values`], and
//! [`crate::highlight`].

use crate::router::Catalog;
use nu_protocol::{
    BuiltinTable, Completion, Delegation, Element, ElementKind, ExternDecl, ExternReading,
    ExternRule, ExternRuleKind, FlagSpec, FlagValue, Hole, Repeat, RoutePart, SpellingPart,
    SyntaxShape, TableRef, TypeAliasId,
};
use nu_utils::NuCow;
use std::{collections::BTreeSet, fmt, sync::Arc};

/// The most readings one extern is split into by groups that alternate flags with positionals.
const BODY_VARIANTS: usize = 64;

/// A presence rule kind evaluated by [`crate::rules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleKind {
    AtLeastOne,
    AtMostOne,
    ExactlyOne,
    Excludes,
    Overrides,
    Requires,
}

impl RuleKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::AtLeastOne => "at-least-one",
            Self::AtMostOne => "at-most-one",
            Self::ExactlyOne => "exactly-one",
            Self::Excludes => "excludes",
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

/// A presence rule resolved onto option indices of a [`CallView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleView {
    pub kind: RuleKind,
    /// Primary flag group (for `Requires`, the `when` trigger flags).
    pub group: Vec<usize>,
    /// For `Requires`, the flags required when any flag in `group` is present.
    pub needs: Vec<usize>,
    /// Written form shown in diagnostics and `completion why`.
    pub label: Option<String>,
}

/// How an option takes values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionArity {
    /// Switch taking no value (`--verbose`, `-v`).
    Switch,
    /// Glued value inside the option's own word (`-I<dir>`, `+<toolchain>`, `-std=<std>`).
    Glued,
    /// One value (attached with `=`/cluster or next word).
    One,
    /// Optional value only when attached with `=` (`--color[=]`).
    OptionalAttached,
    /// Fixed number of separate words (`--arg: [name: T, value: U]`).
    Words(usize),
    /// Any number of words up to the next option (`--files: ...path`).
    UntilOption,
}

impl OptionArity {
    /// Whether the option consumes a separate value (attached or following word).
    pub fn takes_value(self) -> bool {
        !matches!(self, Self::Switch | Self::Glued)
    }

    /// Whether the option requires at least one following word when written standalone.
    pub fn expects_operand(self) -> bool {
        matches!(self, Self::One | Self::Words(_) | Self::UntilOption)
    }
}

/// One option slot in a [`CallView`].
#[derive(Debug, Clone)]
pub struct OptionView {
    /// Display/canonical name (`--track`, `-I<dir>`, `+toolchain`, `/MIR`, `--no-track`).
    pub name: String,
    /// Leading literal prefix for scanning (`--track`, `-I`, `+`, `/MIR`, `--no-track`).
    pub leading: String,
    /// Short alternative spelling (`-t`), if any.
    pub short: Option<String>,
    /// Underlying [`FlagSpec`] (for glued spelling compilation and value shape).
    pub flag: FlagSpec,
    /// Description written beside the flag.
    pub description: Option<String>,
    /// True unless written repeatable (`-I*`) or inside a repeating group.
    pub once: bool,
    /// True when the value rebases `cwd` (`-C: directory@cwd`).
    pub cwd: bool,
    /// If this is the generated `--no-x` negation of option index `i`.
    pub negated_of: Option<usize>,
    pub arity: OptionArity,
}

impl OptionView {
    /// Key used to bind provider parameters and table joins (`--profile` -> `profile`).
    pub fn bind_key(&self) -> String {
        if self.negated_of.is_some() {
            self.name.trim_start_matches('-').to_owned()
        } else {
            self.flag.name()
        }
    }

    /// Short letter without leading `-`, if this option has one.
    pub fn short_letter(&self) -> Option<&str> {
        self.short.as_deref().map(|s| s.trim_start_matches('-'))
    }

    /// Whether this option takes a value (excluding pure switches and self-contained glued flags).
    pub fn takes_value(&self) -> bool {
        self.arity.takes_value()
    }

    /// Whether this option's spelling has glued holes (`-I<dir>`, `"-c:<stream>"`).
    pub fn is_glued(&self) -> bool {
        self.flag.is_glued()
    }

    /// The value shape of a `FlagValue::Value` or `FlagValue::Variadic` option.
    pub fn value_shape(&self) -> Option<&SyntaxShape> {
        match &self.flag.value {
            FlagValue::Value(ty) | FlagValue::Variadic(ty) => Some(&ty.item),
            _ => None,
        }
    }

    /// The word holes of a `FlagValue::Words` option.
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
    /// A single shape (scalar, `@source`, char-level sequence, delegation, etc.).
    Single(SyntaxShape),
    /// A literal keyword positional (`ElementKind::Literal`).
    Literal(String),
    /// A word-level sequence of one or more rest holes (`find [...start: path, ...expr: find-expr]`).
    Words(Vec<Hole>),
}

/// One positional slot in a [`CallView`].
#[derive(Debug, Clone)]
pub struct PositionalView {
    pub name: String,
    pub kind: PosKind,
    pub post_terminator: bool,
    pub description: Option<String>,
    pub cwd: bool,
    pub shape: PosShape,
}

impl PositionalView {
    /// Key used to bind provider parameters and table joins.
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
        let Some(after) = &self.after else {
            return !body.is_empty();
        };
        body.len() > 1 && body.last() == Some(&Some(after.as_str()))
    }
}

/// Parse `--until` strings into [`Terminator`]s; a two-word entry like `"{} +"` becomes a
/// terminator `"+"` that requires `"{}"` immediately before it.
pub fn parse_terminators(until: &[String]) -> Vec<Terminator> {
    until
        .iter()
        .filter_map(|raw| {
            let mut parts = raw.split_whitespace();
            let first = parts.next()?;
            match parts.next() {
                Some(second) => Some(Terminator {
                    word: second.to_owned(),
                    after: Some(first.to_owned()),
                }),
                None => Some(Terminator {
                    word: first.to_owned(),
                    after: None,
                }),
            }
        })
        .collect()
}

/// The placeholder word offered inside a `--until` command body, if any.
///
/// Uses an explicit `--placeholder`, a multi-word terminator prefix (`"{} +"` -> `"{}"`), or the
/// POSIX `find -exec` convention (`--until [";" "+"]` -> `"{}"`).
pub fn effective_placeholder(until: &[String], placeholder: Option<&str>) -> Option<String> {
    placeholder
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| parse_terminators(until).into_iter().find_map(|t| t.after))
        .or_else(|| {
            (until.iter().any(|u| u == ";") && until.iter().any(|u| u == "+"))
                .then(|| "{}".to_owned())
        })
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
    pub last_wins: Vec<String>,
    pub has_command_wide: bool,
    pub description: String,
    /// True if the route itself has `RoutePart::Terminator` (`"git checkout --"`).
    pub route_after_terminator: bool,
}

impl CallView {
    /// Build one [`CallView`] per mixed-group variant of `(decl, reading)` at `route`, inheriting
    /// `globals` from ancestor routes (child options shadow inherited globals of the same spelling).
    pub fn variants_of(
        catalog: &dyn Catalog,
        route: &[String],
        decl: &ExternDecl,
        reading: &ExternReading,
        globals: &[OptionView],
        global_rules: &[RuleView],
    ) -> Vec<Self> {
        split_mixed(&reading.elements, 0, BODY_VARIANTS)
            .into_iter()
            .map(|body| {
                let mut view = Self::from_body(catalog, route, decl, reading, &body);
                view.absorb_globals(globals, global_rules);
                view
            })
            .collect()
    }

    fn from_body(
        catalog: &dyn Catalog,
        route: &[String],
        decl: &ExternDecl,
        reading: &ExternReading,
        body: &[Element],
    ) -> Self {
        let mut view = Self {
            route: route.to_vec(),
            options: Vec::new(),
            positionals: Vec::new(),
            rules: Vec::new(),
            join_keys: reading.join_keys.clone(),
            no_terminator: decl.no_terminator,
            prefix: decl.prefix,
            bundle: decl.bundle,
            last_wins: reading.last_wins.iter().map(|s| s.item.clone()).collect(),
            has_command_wide: reading.complete.is_some(),
            description: if reading.description.is_empty() {
                decl.description().to_owned()
            } else {
                reading.description.clone()
            },
            route_after_terminator: false,
        };

        let mut after_terminator = false;
        for part in &decl.route {
            match part {
                RoutePart::Hole { hole, .. } => {
                    view.push_positional(catalog, hole, "", false, false);
                }
                RoutePart::Terminator(_) => {
                    after_terminator = true;
                    view.route_after_terminator = true;
                }
                _ => {}
            }
        }

        let mut rests_before: Vec<(Hole, String)> = Vec::new();
        let mut rests_after: Vec<(Hole, String)> = Vec::new();
        view.collect_elements(
            catalog,
            body,
            None,
            "",
            &mut after_terminator,
            &mut rests_before,
            &mut rests_after,
        );
        view.push_rests(catalog, &rests_before, false);
        view.push_rests(catalog, &rests_after, true);
        view.rules = reading
            .rules
            .iter()
            .filter_map(|r| view.map_extern_rule(r))
            .collect();
        view
    }

    /// Collect all options marked global on `(decl, reading)` together with their negation rules.
    pub fn global_options_of(
        catalog: &dyn Catalog,
        decl: &ExternDecl,
        reading: &ExternReading,
    ) -> (Vec<OptionView>, Vec<RuleView>) {
        if !decl.global.is_any() {
            return (Vec::new(), Vec::new());
        }
        let temp = Self::from_body(catalog, &[], decl, reading, &reading.elements);
        let mut kept_opts = Vec::new();
        let mut old_to_new: Vec<Option<usize>> = vec![None; temp.options.len()];
        for (i, opt) in temp.options.iter().enumerate() {
            let neg = opt
                .negated_of
                .and_then(|base| old_to_new.get(base).copied().flatten());
            let keep = match opt.negated_of {
                Some(_) => neg.is_some(),
                None => decl.global.matches_flag(&opt.flag),
            };
            if keep {
                let mut cloned = opt.clone();
                cloned.negated_of = neg;
                old_to_new[i] = Some(kept_opts.len());
                kept_opts.push(cloned);
            }
        }
        (kept_opts, remap_rules(&temp.rules, &old_to_new))
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_elements(
        &mut self,
        catalog: &dyn Catalog,
        elements: &[Element],
        group: Option<Repeat>,
        group_desc: &str,
        after_terminator: &mut bool,
        rests_before: &mut Vec<(Hole, String)>,
        rests_after: &mut Vec<(Hole, String)>,
    ) {
        let optional = matches!(group, Some(Repeat::Optional | Repeat::ZeroOrMore));
        let repeated = matches!(group, Some(Repeat::ZeroOrMore | Repeat::OneOrMore));
        for element in elements {
            let desc = if element.description.is_empty() {
                group_desc
            } else {
                element.description.as_str()
            };
            match &element.kind {
                ElementKind::Flag(flag) => {
                    self.push_flag(catalog, flag, desc, repeated);
                }
                ElementKind::Hole(hole) if hole.rest || repeated => {
                    let mut rest = hole.clone();
                    rest.rest = true;
                    if *after_terminator {
                        rests_after.push((rest, desc.to_owned()));
                    } else {
                        rests_before.push((rest, desc.to_owned()));
                    }
                }
                ElementKind::Hole(hole) => {
                    self.push_positional(catalog, hole, desc, optional, *after_terminator);
                }
                ElementKind::Literal(word) => {
                    self.positionals.push(PositionalView {
                        name: word.clone(),
                        kind: if optional {
                            PosKind::Optional
                        } else {
                            PosKind::Required
                        },
                        post_terminator: *after_terminator,
                        description: (!desc.is_empty()).then(|| desc.to_owned()),
                        cwd: false,
                        shape: PosShape::Literal(word.clone()),
                    });
                }
                ElementKind::Group(inner) => {
                    for branch in &inner.body.branches {
                        self.collect_elements(
                            catalog,
                            &branch.elements,
                            Some(inner.repeat),
                            desc,
                            after_terminator,
                            rests_before,
                            rests_after,
                        );
                    }
                }
                ElementKind::Terminator => *after_terminator = true,
                ElementKind::BackRef(_) => {}
            }
        }
    }

    fn push_flag(
        &mut self,
        catalog: &dyn Catalog,
        flag: &FlagSpec,
        description: &str,
        repeated: bool,
    ) -> usize {
        let leading = flag.leading_text();
        let name = if flag.is_glued() {
            flag.text()
        } else {
            leading.clone()
        };
        let short = flag.short.as_ref().map(|s| format!("-{}", s.item));
        let (arity, cwd) = match &flag.value {
            FlagValue::Switch => (OptionArity::Switch, false),
            FlagValue::Glued { .. } => (OptionArity::Glued, false),
            FlagValue::Value(ty) => (
                if flag.optional_attached.is_some() {
                    OptionArity::OptionalAttached
                } else {
                    OptionArity::One
                },
                names_cwd(catalog, &ty.item),
            ),
            FlagValue::Variadic(_) => (OptionArity::UntilOption, false),
            FlagValue::Words(holes) => (OptionArity::Words(holes.len().max(1)), false),
        };
        let once = flag.repeatable.is_none() && !repeated;
        let at = self.options.len();
        self.options.push(OptionView {
            name,
            leading: leading.clone(),
            short,
            flag: flag.clone(),
            description: (!description.is_empty()).then(|| description.to_owned()),
            once,
            cwd,
            negated_of: None,
            arity,
        });
        if flag.negatable.is_some()
            && let Some(stripped) = leading.strip_prefix("--")
        {
            let neg_name = format!("--no-{stripped}");
            let neg_flag = FlagSpec {
                spelling: vec![SpellingPart::Text(nu_protocol::Spanned {
                    item: neg_name.clone(),
                    span: flag.span,
                })],
                span: flag.span,
                quoted: false,
                short: None,
                negatable: None,
                optional_attached: None,
                repeatable: flag.repeatable,
                value: FlagValue::Switch,
            };
            self.options.push(OptionView {
                name: neg_name.clone(),
                leading: neg_name,
                short: None,
                flag: neg_flag,
                description: None,
                once,
                cwd: false,
                negated_of: Some(at),
                arity: OptionArity::Switch,
            });
        }
        at
    }

    fn push_positional(
        &mut self,
        catalog: &dyn Catalog,
        hole: &Hole,
        description: &str,
        optional: bool,
        post_terminator: bool,
    ) {
        let name = hole
            .name
            .as_ref()
            .map(|n| n.item.clone())
            .unwrap_or_else(|| format!("arg{}", self.positionals.len()));
        let kind = if hole.optional || optional {
            PosKind::Optional
        } else {
            PosKind::Required
        };
        self.positionals.push(PositionalView {
            name,
            kind,
            post_terminator,
            description: (!description.is_empty()).then(|| description.to_owned()),
            cwd: names_cwd(catalog, &hole.shape),
            shape: PosShape::Single(hole.shape.clone()),
        });
    }

    fn push_rests(
        &mut self,
        catalog: &dyn Catalog,
        rests: &[(Hole, String)],
        post_terminator: bool,
    ) {
        let Some((first, description)) = rests.first() else {
            return;
        };
        let name = first
            .name
            .as_ref()
            .map(|n| n.item.clone())
            .unwrap_or_else(|| "rest".to_owned());
        // A single rest whose shape is a char-level sequence (no flags, no nested commands,
        // no adjacent free holes, no type-scoped sections) is kept as a repeatable per-word
        // positional so each word parses as characters and flags still parse after it (Gaps 6 & G).
        let is_words = rests.len() > 1
            || (is_sequence_shape(catalog, &first.shape)
                && is_word_level_shape(catalog, &first.shape));
        let shape = if is_words {
            PosShape::Words(rests.iter().map(|(h, _)| h.clone()).collect())
        } else {
            PosShape::Single(first.shape.clone())
        };
        self.positionals.push(PositionalView {
            name,
            kind: PosKind::Rest,
            post_terminator,
            description: (!description.is_empty()).then(|| description.clone()),
            cwd: rests.len() == 1 && names_cwd(catalog, &first.shape),
            shape,
        });
    }

    fn map_extern_rule(&self, rule: &ExternRule) -> Option<RuleView> {
        let map_names = |names: &[String]| -> Vec<usize> {
            let mut out = Vec::new();
            for spelling in names {
                if let Some(idx) = self.option(spelling)
                    && !out.contains(&idx)
                {
                    out.push(idx);
                }
            }
            out
        };
        let label = (!rule.label.is_empty()).then(|| rule.label.clone());
        let (kind, group, needs, min_len) = match &rule.kind {
            ExternRuleKind::AtMostOne(n) => (RuleKind::AtMostOne, map_names(n), Vec::new(), 2),
            ExternRuleKind::AtLeastOne(n) => (RuleKind::AtLeastOne, map_names(n), Vec::new(), 1),
            ExternRuleKind::ExactlyOne(n) => (RuleKind::ExactlyOne, map_names(n), Vec::new(), 2),
            ExternRuleKind::Overrides(n) => (RuleKind::Overrides, map_names(n), Vec::new(), 2),
            ExternRuleKind::Requires { when, needs } => {
                let needs = map_names(needs);
                if needs.is_empty() {
                    return None;
                }
                (RuleKind::Requires, map_names(when), needs, 1)
            }
        };
        (group.len() >= min_len).then_some(RuleView {
            kind,
            group,
            needs,
            label,
        })
    }

    /// Inherit global options from ancestor routes, without shadowing any spelling this reading
    /// already declares.
    fn absorb_globals(&mut self, globals: &[OptionView], global_rules: &[RuleView]) {
        let mut old_to_new: Vec<Option<usize>> = vec![None; globals.len()];
        for (i, opt) in globals.iter().enumerate() {
            let neg = match opt.negated_of {
                Some(base) => match old_to_new.get(base).copied().flatten() {
                    Some(new_base) => Some(new_base),
                    None => continue,
                },
                None => None,
            };
            let shadowed = self.option(&opt.leading).is_some()
                || (neg.is_none()
                    && opt
                        .short
                        .as_deref()
                        .is_some_and(|s| self.option(s).is_some()));
            if shadowed {
                continue;
            }
            let mut cloned = opt.clone();
            cloned.negated_of = neg;
            old_to_new[i] = Some(self.options.len());
            self.options.push(cloned);
        }
        self.rules.extend(remap_rules(global_rules, &old_to_new));
    }

    /// Return this reading augmented with opened flag-keyed section declarations (section options
    /// override parent options of the same spelling).
    pub fn with_sections(&self, catalog: &dyn Catalog, sections: &[Arc<ExternDecl>]) -> Self {
        let mut out = self.clone();
        for section in sections {
            for reading in &section.readings {
                let sec_view =
                    Self::from_body(catalog, &self.route, section, reading, &reading.elements);
                let mut moved: Vec<Option<usize>> = Vec::with_capacity(sec_view.options.len());
                for opt in sec_view.options {
                    let at = match out.option(&opt.leading) {
                        Some(existing) => {
                            out.options[existing] = opt;
                            existing
                        }
                        None => {
                            let at = out.options.len();
                            out.options.push(opt);
                            at
                        }
                    };
                    moved.push(Some(at));
                }
                for &at in moved.iter().flatten() {
                    let neg = out.options[at].negated_of;
                    out.options[at].negated_of =
                        neg.and_then(|of| moved.get(of).copied().flatten());
                }
                out.positionals.extend(sec_view.positionals);
                for key in sec_view.join_keys {
                    if !out.join_keys.contains(&key) {
                        out.join_keys.push(key);
                    }
                }
                out.rules.extend(remap_rules(&sec_view.rules, &moved));
            }
        }
        out
    }

    /// Find option index by exact name, leading literal, or short spelling.
    pub fn option(&self, spelling: &str) -> Option<usize> {
        self.options.iter().position(|o| {
            o.name == spelling
                || (!o.is_glued() && o.leading == spelling)
                || o.short.as_deref() == Some(spelling)
        })
    }

    /// Find option index by any of its spellings (including glued leading prefix).
    pub fn option_any(&self, spelling: &str) -> Option<usize> {
        self.options.iter().position(|o| {
            o.name == spelling || o.leading == spelling || o.short.as_deref() == Some(spelling)
        })
    }

    /// True for a bare placeholder `extern foo []` with no options or positionals at all.
    pub fn is_bare_empty(&self) -> bool {
        self.options.is_empty() && self.positionals.is_empty()
    }

    /// Key identifying an option slot in [`crate::Owner`].
    pub fn option_key(&self, slot: usize) -> Vec<String> {
        self.route
            .iter()
            .cloned()
            .chain(self.options.get(slot).map(|o| o.name.clone()))
            .collect()
    }

    /// Key identifying a positional slot in [`crate::Owner`].
    pub fn positional_key(&self, slot: usize) -> Vec<String> {
        self.route
            .iter()
            .cloned()
            .chain(self.positionals.get(slot).map(|p| p.name.clone()))
            .collect()
    }

    /// Canonical names of a group of option indices.
    pub fn option_names(&self, group: &[usize]) -> Vec<&str> {
        group
            .iter()
            .filter_map(|&idx| self.options.get(idx).map(|o| o.name.as_str()))
            .collect()
    }

    /// Resolve a `Delegation::Remote { destination }` slot name to its positional index.
    pub fn positional_by_name(&self, name: &str) -> Option<usize> {
        self.positionals.iter().position(|p| p.name == name)
    }
}

/// Split mixed groups (`(--from-file(-f): path | filter: jq-expr)`) into separate reading bodies.
fn split_mixed(elements: &[Element], from: usize, budget: usize) -> Vec<Vec<Element>> {
    let mixed = (elements.iter().enumerate().skip(from)).find_map(|(at, element)| {
        let ElementKind::Group(group) = &element.kind else {
            return None;
        };
        nu_protocol::is_mixed_group(group).then_some((at, &group.body.branches))
    });
    let Some((at, branches)) = mixed else {
        return vec![elements.to_vec()];
    };
    if branches.len() > budget {
        return split_mixed(elements, at + 1, budget);
    }
    let share = budget / branches.len();
    let mut out = Vec::new();
    for branch in branches {
        let mut chosen = elements[at].clone();
        if let ElementKind::Group(group) = &mut chosen.kind {
            group.body.branches = vec![branch.clone()];
        }
        let body: Vec<Element> = (elements[..at].iter().cloned())
            .chain(std::iter::once(chosen))
            .chain(elements[at + 1..].iter().cloned())
            .collect();
        out.extend(split_mixed(&body, at + 1, share));
    }
    out
}

/// Unwrap [`SyntaxShape::WithCompletion`] and follow [`SyntaxShape::TypeRef`] aliases to obtain
/// the underlying shape and outermost completion source.
pub fn shape_and_completion(
    catalog: &dyn Catalog,
    shape: &SyntaxShape,
) -> (SyntaxShape, Option<Completion>) {
    let mut current = shape.clone();
    let mut completion: Option<Completion> = None;
    let mut seen = BTreeSet::new();
    loop {
        match current {
            SyntaxShape::WithCompletion(inner, comp) => {
                if completion.is_none() {
                    completion = Some(comp.item);
                }
                current = *inner;
            }
            SyntaxShape::TypeRef(id) => {
                if !seen.insert(id) {
                    return (SyntaxShape::String, completion);
                }
                match catalog.resolve_type(id) {
                    Some((_, resolved)) => current = resolved,
                    None => return (SyntaxShape::String, completion),
                }
            }
            other => return (other, completion),
        }
    }
}

/// Whether `shape` names a `directory@cwd` / `path@cwd` directory rebasing slot.
pub fn names_cwd(catalog: &dyn Catalog, shape: &SyntaxShape) -> bool {
    matches!(
        shape_and_completion(catalog, shape).1,
        Some(Completion::Table(source)) if matches!(source.table, TableRef::Builtin(BuiltinTable::Cwd))
    )
}

/// Whether `shape` reads a structured sequence (sequence literal, non-any list, non-empty record,
/// `OneOf`, or a `TypeRef` resolving to one).
pub fn is_sequence_shape(catalog: &dyn Catalog, shape: &SyntaxShape) -> bool {
    let mut seen = BTreeSet::new();
    is_sequence_inner(catalog, shape, &mut seen)
}

fn is_sequence_inner(
    catalog: &dyn Catalog,
    shape: &SyntaxShape,
    seen: &mut BTreeSet<TypeAliasId>,
) -> bool {
    match shape.strip_completion() {
        SyntaxShape::TypeRef(id) => {
            if !seen.insert(*id) {
                return true;
            }
            catalog
                .resolve_type(*id)
                .is_some_and(|(_, resolved)| is_sequence_inner(catalog, &resolved, seen))
        }
        SyntaxShape::Sequence(_) => true,
        SyntaxShape::Record(fields) => !fields.is_empty(),
        SyntaxShape::List(inner) => {
            !matches!(inner.strip_completion(), SyntaxShape::ExternArgv(_))
                && !matches!(inner.as_ref(), SyntaxShape::Any)
        }
        SyntaxShape::OneOf(variants) => variants.len() > 1,
        _ => false,
    }
}

/// Whether a sequence shape is word-level (reads whole argv words rather than characters of a
/// single word).
///
/// True when the shape reaches a flag (`find-expr`, `ff-output`), a nested rest or command
/// delegation, any type-scoped section (`"ff-output -f mp4"`), or adjacent free elements with no
/// literal separator (`type adb-shell-command = [program: string (arg: string)*]`).
pub fn is_word_level_shape(catalog: &dyn Catalog, shape: &SyntaxShape) -> bool {
    let mut seen = BTreeSet::new();
    is_word_level_inner(catalog, shape, &mut seen)
}

fn is_word_level_inner(
    catalog: &dyn Catalog,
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
            if !catalog.type_sections(*id).is_empty() {
                return true;
            }
            if !seen.insert(*id) {
                return false;
            }
            catalog
                .resolve_type(*id)
                .is_some_and(|(_, resolved)| is_word_level_inner(catalog, &resolved, seen))
        }
        SyntaxShape::Sequence(seq) => seq
            .branches
            .iter()
            .any(|b| elements_are_word_level(catalog, &b.elements, seen)),
        _ => false,
    }
}

fn elements_are_word_level(
    catalog: &dyn Catalog,
    elements: &[Element],
    seen: &mut BTreeSet<TypeAliasId>,
) -> bool {
    let any_element = elements.iter().any(|el| match &el.kind {
        ElementKind::Flag(_) | ElementKind::Terminator => true,
        ElementKind::Hole(hole) => hole.rest || is_word_level_inner(catalog, &hole.shape, seen),
        ElementKind::Group(group) => {
            group
                .body
                .branches
                .iter()
                .any(|b| elements_are_word_level(catalog, &b.elements, seen))
                || (matches!(group.repeat, Repeat::ZeroOrMore | Repeat::OneOrMore)
                    && group.body.branches.iter().any(|b| {
                        !b.elements.is_empty()
                            && b.elements.iter().all(|e| is_free_element(catalog, e))
                    }))
        }
        _ => false,
    });
    // Also word-level when adjacent free elements have no literal separator (`[prog (arg)*]`).
    any_element
        || elements.windows(2).any(|pair| {
            edge_is_free(catalog, &pair[0], true) && edge_is_free(catalog, &pair[1], false)
        })
}

fn remap_rules(rules: &[RuleView], map: &[Option<usize>]) -> Vec<RuleView> {
    rules
        .iter()
        .filter_map(|rule| {
            let group: Option<Vec<usize>> = rule.group.iter().map(|&idx| map[idx]).collect();
            let needs: Option<Vec<usize>> = rule.needs.iter().map(|&idx| map[idx]).collect();
            Some(RuleView {
                kind: rule.kind,
                group: group?,
                needs: needs?,
                label: rule.label.clone(),
            })
        })
        .collect()
}

fn is_free_element(catalog: &dyn Catalog, el: &Element) -> bool {
    match &el.kind {
        ElementKind::Hole(hole) => is_free_hole_shape(catalog, &hole.shape),
        ElementKind::Group(group) => group
            .body
            .branches
            .iter()
            .any(|b| b.elements.len() == 1 && is_free_element(catalog, &b.elements[0])),
        _ => false,
    }
}

fn edge_is_free(catalog: &dyn Catalog, el: &Element, at_end: bool) -> bool {
    match &el.kind {
        ElementKind::Hole(hole) => is_free_hole_shape(catalog, &hole.shape),
        ElementKind::Group(group) => group.body.branches.iter().any(|b| {
            let edge = if at_end {
                b.elements.last()
            } else {
                b.elements.first()
            };
            edge.is_some_and(|e| edge_is_free(catalog, e, at_end))
        }),
        _ => false,
    }
}

fn is_free_hole_shape(catalog: &dyn Catalog, shape: &SyntaxShape) -> bool {
    if is_sequence_shape(catalog, shape) {
        return false;
    }
    let (base, completion) = shape_and_completion(catalog, shape);
    match (&completion, &base) {
        (Some(Completion::List(_)), _) => false,
        (Some(Completion::Table(source)), _) if matches!(source.table, TableRef::Const(_)) => false,
        (_, SyntaxShape::Int | SyntaxShape::Boolean) => false,
        (_, SyntaxShape::SequenceBuiltin(b)) => {
            matches!(b, nu_protocol::SequenceBuiltin::Text)
        }
        _ => true,
    }
}

/// Extract static list words from a [`NuCow`] list completion.
pub fn list_words(words: &NuCow<&'static [&'static str], Vec<String>>) -> Vec<String> {
    match words {
        NuCow::Borrowed(words) => words.iter().map(|w| (*w).to_owned()).collect(),
        NuCow::Owned(words) => words.clone(),
    }
}

/// Whether a named `type` alias is a pure union of unnamed source alternatives
/// (`type rex-focus-target = string@[...] | string@rex-windows.label | string@rex-blocks.label`)
/// with no named sub-holes of its own, so its source holes inherit the enclosing call's join keys.
pub fn is_union_source_alias(shape: &SyntaxShape) -> bool {
    let SyntaxShape::Sequence(seq) = shape.strip_completion() else {
        return false;
    };
    seq.branches.len() > 1
        && seq.branches.iter().all(|b| {
            matches!(
                b.elements.as_slice(),
                [Element {
                    kind: ElementKind::Hole(h),
                    ..
                }] if h.name.is_none()
            )
        })
}

/// Collect join keys for a `SyntaxShape` (used for named `type` aliases).
pub fn shape_join_keys(shape: &SyntaxShape) -> Vec<String> {
    let mut keys = Vec::new();
    nu_protocol::add_shape_keys(shape, &mut keys);
    keys
}

/// Human-readable short type label for a [`SyntaxShape`] (used by status-line signature help).
pub fn format_shape_label(catalog: &dyn Catalog, shape: &SyntaxShape) -> String {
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
            Completion::Table(source) => match &source.table {
                TableRef::Builtin(BuiltinTable::None) => format_shape_label(catalog, inner),
                TableRef::Builtin(b) => b.name().to_owned(),
                _ => format_shape_label(catalog, inner),
            },
            _ => format_shape_label(catalog, inner),
        },
        SyntaxShape::TypeRef(id) => catalog
            .resolve_type(*id)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "type".into()),
        SyntaxShape::List(inner) => format!("list<{}>", format_shape_label(catalog, inner)),
        SyntaxShape::Record(fields) if !fields.is_empty() => {
            let names: Vec<&str> = fields.iter().take(4).map(|(k, _)| k.as_str()).collect();
            if fields.len() > 4 {
                format!("record<{}, …>", names.join(", "))
            } else {
                format!("record<{}>", names.join(", "))
            }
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
