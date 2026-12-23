//! Option presence constraints of a [`CallView`]: group cardinality (`(--a | --b)`, `( … )?`,
//! `( … )+`) and `--[no-]x` negation read from the shape of its body, `@at-most-one`, and
//! `@requires`, and how a call stands against them.

use crate::call_view::{CallView, Need, RuleView, SplicedElement, SplicedKind, push_uniq};
use nu_protocol::{Repeat, RuleKind};
use std::collections::BTreeSet;

pub type Claim<'s> = (RuleKind, Vec<&'s str>);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Standing<'s> {
    pub broken: BTreeSet<Claim<'s>>,
    pub missing: BTreeSet<Claim<'s>>,
    /// The `@requires` a call doesn't keep: the option it writes, and what that needs, one of
    /// which it doesn't give (an option, or a positional, `<name>`).
    pub unmet: BTreeSet<(&'s str, Vec<String>)>,
    pub selected: Vec<(Vec<&'s str>, &'s str)>,
}

impl RuleView {
    /// Whether the options `hits` of the group may all be written: where the rule asks for one
    /// at most, one of its alternatives holds them all.
    fn together(&self, hits: &[usize]) -> bool {
        match self.branches.as_slice() {
            [] => hits.len() <= 1,
            branches => (branches.iter()).any(|branch| hits.iter().all(|hit| branch.contains(hit))),
        }
    }

    fn excludes(&self) -> bool {
        matches!(self.kind, RuleKind::AtMostOne | RuleKind::ExactlyOne)
    }
}

impl CallView {
    /// Evaluate every presence rule against the option indices written in order, and the
    /// positionals `given`.
    pub fn standing<'s>(&'s self, written: &[usize], given: &[usize]) -> Standing<'s> {
        let present: BTreeSet<usize> = written.iter().copied().collect();
        let mut out = Standing::default();
        for rule in &self.rules {
            let group = self.option_names(&rule.group);
            let hits: Vec<usize> = (rule.group.iter().copied())
                .filter(|s| present.contains(s))
                .collect();
            match rule.kind {
                _ if rule.excludes() && !rule.together(&hits) => {
                    out.broken.insert((rule.kind, self.option_names(&hits)));
                }
                RuleKind::ExactlyOne | RuleKind::AtLeastOne if hits.is_empty() => {
                    out.missing.insert((rule.kind, group));
                }
                RuleKind::Requires
                    if let Some(&when) = hits.first()
                        && !rule.needs.iter().any(|need| match *need {
                            Need::Option(slot) => present.contains(&slot),
                            Need::Positional(slot) => given.contains(&slot),
                        }) =>
                {
                    let needs = rule.needs.iter().map(|need| match *need {
                        Need::Option(slot) => self.options[slot].name.clone(),
                        Need::Positional(slot) => format!("<{}>", self.positionals[slot].name),
                    });
                    out.unmet
                        .insert((self.options[when].name.as_str(), needs.collect()));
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
            if !rule.excludes() || !rule.group.contains(&candidate) {
                return None;
            }
            let hits: Vec<usize> = (rule.group.iter().copied())
                .filter(|&idx| idx != candidate && present.contains(&idx))
                .collect();
            if rule.together(&[hits.as_slice(), &[candidate]].concat()) {
                return None;
            }
            // The one written it can't go with, or any, where it goes with each but not all.
            let other = (hits.iter())
                .find(|&&hit| !rule.together(&[hit, candidate]))
                .or(hits.first())?;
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
        let options = |rule: &'s RuleView| {
            (rule.needs.iter()).filter_map(|need| match *need {
                Need::Option(slot) => Some(slot),
                Need::Positional(_) => None,
            })
        };
        let rule = self.rules.iter().find(|r| {
            r.kind == RuleKind::Requires
                && r.group.contains(&candidate)
                && options(r).next().is_some()
                && !options(r).any(|n| present.contains(&n))
        })?;
        Some((
            rule,
            options(rule)
                .map(|n| self.options[n].name.as_str())
                .collect(),
        ))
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
                    let Some(at) = self.option_any(&flag.text()) else {
                        continue;
                    };
                    written.push(at);
                    if let Some(prefix) = &flag.negation
                        && let Some(negation) = self.negated_idx(at)
                    {
                        written.push(negation);
                        out.push(RuleView {
                            label: Some(format!("--[{}]{}", prefix.item, flag.name())),
                            ..RuleView::of(RuleKind::Overrides, vec![at, negation])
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
/// branch (`(--a --b | --c)`) are one alternative: a line writes those of one branch.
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
    let mut all = Vec::new();
    for &at in branches.iter().copied().flatten() {
        push_uniq(&mut all, at);
    }
    if branches.len() < 2 && repeat != Repeat::OneOrMore {
        // A group of one branch that every line takes asks for what the branch writes:
        // `(--reference: path)` is a flag the reading needs, and `(--[no-]delete)` one of its
        // two spellings.
        if demanded && !repeat.is_optional() && !all.is_empty() {
            out.push(RuleView::of(RuleKind::AtLeastOne, all));
        }
        return;
    }
    if exclusive {
        let kind = if demanded {
            RuleKind::ExactlyOne
        } else {
            RuleKind::AtMostOne
        };
        let alone = branches.iter().all(|branch| branch.len() == 1);
        if all.len() > 1 {
            out.push(RuleView {
                branches: match alone {
                    true => Vec::new(),
                    false => branches.iter().map(|branch| branch.to_vec()).collect(),
                },
                ..RuleView::of(kind, all)
            });
        }
        return;
    }
    if demanded {
        out.push(RuleView::of(RuleKind::AtLeastOne, all));
    }
    if repeat == Repeat::ZeroOrMore {
        let mut firsts = Vec::new();
        for &first in branches.iter().filter_map(|branch| branch.first()) {
            push_uniq(&mut firsts, first);
        }
        if firsts.len() > 1 {
            out.push(RuleView::of(RuleKind::Overrides, firsts));
        }
    }
}
