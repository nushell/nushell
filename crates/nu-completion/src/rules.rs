//! Option presence constraints of a [`CallView`]: group cardinality (`(--a | --b)`, `( … )?`,
//! `( … )+`) and `--[no-]x` negation read from the shape of its body, `@at-most-one`, and
//! `@requires`, and how a call stands against them.

use crate::call_view::{CallView, RuleView, SplicedElement, SplicedKind, push_uniq};
use nu_protocol::{Repeat, RuleKind};
use std::collections::BTreeSet;

pub type Claim<'s> = (RuleKind, Vec<&'s str>);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Standing<'s> {
    pub broken: BTreeSet<Claim<'s>>,
    pub missing: BTreeSet<Claim<'s>>,
    pub selected: Vec<(Vec<&'s str>, &'s str)>,
}

impl CallView {
    /// Evaluate every presence rule against the option indices written in order.
    pub fn standing<'s>(&'s self, written: &[usize]) -> Standing<'s> {
        let present: BTreeSet<usize> = written.iter().copied().collect();
        let mut out = Standing::default();
        for rule in &self.rules {
            let group = self.option_names(&rule.group);
            let hits: Vec<usize> = (rule.group.iter().copied())
                .filter(|s| present.contains(s))
                .collect();
            match rule.kind {
                RuleKind::AtMostOne | RuleKind::ExactlyOne if hits.len() > 1 => {
                    out.broken.insert((rule.kind, self.option_names(&hits)));
                }
                RuleKind::ExactlyOne | RuleKind::AtLeastOne if hits.is_empty() => {
                    out.missing.insert((rule.kind, group));
                }
                // What a positional need asks is told where the positionals given are known.
                RuleKind::Requires
                    if !hits.is_empty()
                        && rule.needs_positionals.is_empty()
                        && !rule.needs.iter().any(|n| present.contains(n)) =>
                {
                    out.missing
                        .insert((RuleKind::Requires, self.option_names(&rule.needs)));
                }
                RuleKind::Overrides => {
                    if let Some(&winner) = written.iter().rev().find(|s| hits.contains(s)) {
                        out.selected
                            .push((group, self.options[winner].name.as_str()));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Whether adding `candidate` option index to `written` violates an exclusivity rule,
    /// returning the exact blocking rule and the conflicting written option name if so.
    pub fn blocked_by<'s>(
        &'s self,
        written: &[usize],
        candidate: usize,
    ) -> Option<(&'s RuleView, &'s str)> {
        let present: BTreeSet<usize> = written.iter().copied().collect();
        self.rules.iter().find_map(|rule| {
            let exclusive = matches!(rule.kind, RuleKind::AtMostOne | RuleKind::ExactlyOne);
            let other = (exclusive && rule.group.contains(&candidate))
                .then(|| {
                    rule.group
                        .iter()
                        .find(|&&idx| idx != candidate && present.contains(&idx))
                })
                .flatten()?;
            Some((rule, self.options[*other].name.as_str()))
        })
    }

    /// Whether `candidate` triggers a `@requires` rule whose required flags (`needs`) have not
    /// yet been written, returning the rule and the required option names.
    pub fn unmet_requires<'s>(
        &'s self,
        written: &[usize],
        candidate: usize,
    ) -> Option<(&'s RuleView, Vec<&'s str>)> {
        let present: BTreeSet<usize> = written.iter().copied().collect();
        let rule = self.rules.iter().find(|r| {
            r.kind == RuleKind::Requires
                && r.group.contains(&candidate)
                && !r.needs.iter().any(|n| present.contains(n))
        })?;
        Some((rule, self.option_names(&rule.needs)))
    }
}

/// What the groups around a branch say of it.
#[derive(Clone, Copy)]
struct Around {
    /// No group around the branch repeats, so a line takes it at most once.
    once: bool,
    /// Every line takes the branch: each group around it has one branch and can't be left out.
    sure: bool,
}

impl CallView {
    /// The rules the shape of `body` implies: each `--[no-]x` lets the last of `--x` and `--no-x`
    /// win, and each group asks what [`push_group_rules`] says of the options in it.
    pub(crate) fn body_rules(&self, body: &[SplicedElement]) -> Vec<RuleView> {
        let mut out = Vec::new();
        let around = Around {
            once: true,
            sure: true,
        };
        self.branch_rules(body, around, &mut Vec::new(), &mut out);
        out
    }

    /// Push the rules of `branch` to `out`, and the options it writes to `written`, both of
    /// `--[no-]x` for one. Returns whether a line that takes the branch writes an option.
    fn branch_rules(
        &self,
        branch: &[SplicedElement],
        around: Around,
        written: &mut Vec<usize>,
        out: &mut Vec<RuleView>,
    ) -> bool {
        let mut writes = false;
        for element in branch {
            match &element.kind {
                SplicedKind::Flag(flag) => {
                    writes = true;
                    let spelling = if flag.is_glued() {
                        flag.text()
                    } else {
                        flag.leading_text()
                    };
                    let Some(at) = self.option_any(&spelling) else {
                        continue;
                    };
                    written.push(at);
                    if let Some(prefix) = &flag.negation
                        && let Some(negation) = self.negated_idx(at)
                    {
                        written.push(negation);
                        out.push(RuleView {
                            kind: RuleKind::Overrides,
                            group: vec![at, negation],
                            needs: Vec::new(),
                            needs_positionals: Vec::new(),
                            label: Some(format!("--[{}]{}", prefix.item, flag.name())),
                        });
                    }
                }
                SplicedKind::Group { repeat, body } => {
                    writes |= self.group_rules(*repeat, &body.branches, around, written, out);
                }
                _ => {}
            }
        }
        writes
    }

    /// Push the rules of a group of `branches` that a line takes as `repeat` says to `out`, and
    /// the options it writes to `written`. Returns whether a line that takes the branch around
    /// the group writes one of them.
    fn group_rules(
        &self,
        repeat: Repeat,
        branches: &[Vec<SplicedElement>],
        around: Around,
        written: &mut Vec<usize>,
        out: &mut Vec<RuleView>,
    ) -> bool {
        let inside = Around {
            once: around.once && !repeat.repeats(),
            sure: around.sure && branches.len() == 1 && !repeat.is_optional(),
        };
        let (mut runs, mut bare) = (Vec::with_capacity(branches.len()), branches.is_empty());
        for branch in branches {
            let start = written.len();
            bare |= !self.branch_rules(branch, inside, written, out);
            if written.len() > start {
                runs.push(start..written.len());
            }
        }
        // A group a line can take without writing an option may as well be left out.
        let repeat = Repeat::of(bare || repeat.is_optional(), repeat.repeats());
        let writing: Vec<&[usize]> = runs.into_iter().map(|run| &written[run]).collect();
        push_group_rules(
            &writing,
            repeat,
            around.once && !repeat.repeats(),
            around.sure && !repeat.is_optional(),
            out,
        );
        !repeat.is_optional()
    }
}

/// Push to `out` the rules of a group that a line takes as `repeat` says, whose branches that
/// write options write `branches`. `exclusive` says a line takes at most one of the branches, and
/// `demanded` that every line takes one.
///
/// A group with alternatives that a line takes once asks for exactly one of them, one it may
/// leave out (`?`) for at most one, one it may repeat (`+`) for at least one, and one it may
/// leave out and repeat (`*`) for any, the last written winning. Options that go together in a
/// branch (`(--a --b | --c)`) exclude the other branches' options pair by pair.
///
/// A group inside another asks for nothing when a line may leave the outer group out or take
/// another of its branches, and excludes nothing when the outer group repeats:
/// `((--a | --b) --x | --c)` asks for at most one of `--a` and `--b`.
fn push_group_rules(
    branches: &[&[usize]],
    repeat: Repeat,
    exclusive: bool,
    demanded: bool,
    out: &mut Vec<RuleView>,
) {
    let rule = |kind, group| RuleView {
        kind,
        group,
        needs: Vec::new(),
        needs_positionals: Vec::new(),
        label: None,
    };
    if branches.len() < 2 && repeat != Repeat::OneOrMore {
        // A group of one branch that every line takes asks for what the branch writes:
        // `(--reference: path)` is a flag the reading needs, and `(--[no-]delete)` one of its
        // two spellings.
        let all: Vec<usize> = branches.iter().copied().flatten().copied().collect();
        if demanded && !repeat.is_optional() && !all.is_empty() {
            out.push(rule(RuleKind::AtLeastOne, all));
        }
        return;
    }
    let mut all = Vec::new();
    for &at in branches.iter().copied().flatten() {
        push_uniq(&mut all, at);
    }
    if exclusive && branches.iter().all(|branch| branch.len() == 1) {
        let kind = if demanded {
            RuleKind::ExactlyOne
        } else {
            RuleKind::AtMostOne
        };
        if all.len() > 1 {
            out.push(rule(kind, all));
        }
        return;
    }
    if exclusive {
        for (at, branch) in branches.iter().enumerate() {
            let later = branches[at + 1..].iter().copied().flatten();
            for (&a, &b) in branch
                .iter()
                .flat_map(|a| later.clone().map(move |b| (a, b)))
            {
                let together = branches.iter().any(|br| br.contains(&a) && br.contains(&b));
                let pair = vec![a.min(b), a.max(b)];
                if !together
                    && !out
                        .iter()
                        .any(|r| r.kind == RuleKind::AtMostOne && r.group == pair)
                {
                    out.push(rule(RuleKind::AtMostOne, pair));
                }
            }
        }
    }
    if demanded {
        out.push(rule(RuleKind::AtLeastOne, all));
    }
    if repeat == Repeat::ZeroOrMore {
        let mut firsts = Vec::new();
        for &first in branches.iter().filter_map(|branch| branch.first()) {
            push_uniq(&mut firsts, first);
        }
        if firsts.len() > 1 {
            out.push(rule(RuleKind::Overrides, firsts));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        CallView,
        test_support::{TestCatalog, extern_decl, grp_el, hole_el, switch_el},
    };
    use nu_protocol::{Element, ElementKind, Repeat, RuleKind, Span, SyntaxShape};

    /// The rules of a body, each with the names of its options.
    fn rules(body: Vec<Element>) -> Vec<(RuleKind, Vec<String>)> {
        let decl = extern_decl("t", &["t"], body);
        let catalog = TestCatalog::default();
        let views =
            CallView::variants_of(&catalog, &["t".into()], &decl, &decl.readings[0], &[], &[]);
        let view = &views[0];
        let names = |group| {
            view.option_names(group)
                .into_iter()
                .map(str::to_owned)
                .collect()
        };
        view.rules
            .iter()
            .map(|rule| (rule.kind, names(&rule.group)))
            .collect()
    }

    fn rule(kind: RuleKind, names: &[&str]) -> (RuleKind, Vec<String>) {
        (kind, names.iter().map(|name| (*name).to_owned()).collect())
    }

    fn flag(long: &str) -> Element {
        switch_el(long, None)
    }

    fn negatable(long: &str) -> Element {
        let mut element = flag(long);
        if let ElementKind::Flag(flag) = &mut element.kind {
            flag.negation = Some(nu_protocol::Spanned {
                item: "no-".into(),
                span: Span::unknown(),
            });
        }
        element
    }

    fn group(repeat: Repeat, branches: Vec<Vec<Element>>) -> Element {
        grp_el(repeat, branches)
    }

    #[test]
    fn a_group_of_alternatives_asks_as_its_cardinality_says() {
        let alternatives = || vec![vec![flag("--a")], vec![flag("--b")]];
        for (repeat, kind) in [
            (Repeat::Once, RuleKind::ExactlyOne),
            (Repeat::Optional, RuleKind::AtMostOne),
            (Repeat::OneOrMore, RuleKind::AtLeastOne),
            (Repeat::ZeroOrMore, RuleKind::Overrides),
        ] {
            let body = vec![group(repeat, alternatives())];
            assert_eq!(rules(body), [rule(kind, &["--a", "--b"])], "{repeat:?}");
        }
    }

    #[test]
    fn a_branch_without_a_flag_asks_for_none() {
        let file = hole_el(Some("file"), SyntaxShape::String);
        let body = vec![group(
            Repeat::OneOrMore,
            vec![vec![flag("--exclude")], vec![file]],
        )];
        assert_eq!(rules(body), []);

        let skippable = group(Repeat::Optional, vec![vec![flag("--c")]]);
        let body = vec![group(
            Repeat::Once,
            vec![vec![flag("--a")], vec![flag("--b")], vec![skippable]],
        )];
        assert_eq!(
            rules(body),
            [rule(RuleKind::AtMostOne, &["--a", "--b", "--c"])]
        );
    }

    #[test]
    fn a_group_inside_another_asks_for_nothing_the_outer_group_may_skip() {
        let inner = || group(Repeat::Once, vec![vec![flag("--a")], vec![flag("--b")]]);
        let body = vec![group(
            Repeat::Once,
            vec![vec![inner(), flag("--x")], vec![flag("--c")]],
        )];
        assert_eq!(
            rules(body),
            [
                rule(RuleKind::AtMostOne, &["--a", "--b"]),
                rule(RuleKind::AtMostOne, &["--a", "--c"]),
                rule(RuleKind::AtMostOne, &["--b", "--c"]),
                rule(RuleKind::AtMostOne, &["--x", "--c"]),
                rule(RuleKind::AtLeastOne, &["--a", "--b", "--x", "--c"]),
            ]
        );

        let body = vec![
            group(Repeat::Optional, vec![vec![inner(), flag("--x")]]),
            hole_el(Some("file"), SyntaxShape::String),
        ];
        assert_eq!(rules(body), [rule(RuleKind::AtMostOne, &["--a", "--b"])]);

        let body = vec![group(Repeat::OneOrMore, vec![vec![inner()]])];
        assert_eq!(rules(body), [rule(RuleKind::AtLeastOne, &["--a", "--b"])]);
    }

    #[test]
    fn a_negation_is_one_of_the_choices_of_its_group() {
        let body = vec![group(
            Repeat::Once,
            vec![vec![negatable("--color")], vec![flag("--plain")]],
        )];
        assert_eq!(
            rules(body),
            [
                rule(RuleKind::Overrides, &["--color", "--no-color"]),
                rule(RuleKind::AtMostOne, &["--color", "--plain"]),
                rule(RuleKind::AtMostOne, &["--no-color", "--plain"]),
                rule(RuleKind::AtLeastOne, &["--color", "--no-color", "--plain"]),
            ]
        );
    }
}
