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
            let other = (rule.group.iter())
                .filter(|_| exclusive && rule.group.contains(&candidate))
                .find(|&&idx| idx != candidate && present.contains(&idx))?;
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
    if branches.len() < 2 && repeat != Repeat::OneOrMore {
        // A group of one branch that every line takes asks for what the branch writes:
        // `(--reference: path)` is a flag the reading needs, and `(--[no-]delete)` one of its
        // two spellings.
        let all: Vec<usize> = branches.iter().copied().flatten().copied().collect();
        if demanded && !repeat.is_optional() && !all.is_empty() {
            out.push(RuleView::of(RuleKind::AtLeastOne, all));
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
            out.push(RuleView::of(kind, all));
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
                    out.push(RuleView::of(RuleKind::AtMostOne, pair));
                }
            }
        }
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
