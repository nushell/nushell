//! Option presence constraints evaluated against a [`CallView`]: group cardinality
//! (`(--a | --b)`, `( … )?`, `( … )+`), `--[no-]x` negation, `@at-most-one`, and `@requires`.

use crate::call_view::{CallView, RuleKind, RuleView};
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
            let hits: Vec<usize> = rule
                .group
                .iter()
                .copied()
                .filter(|s| present.contains(s))
                .collect();
            let there = self.option_names(&hits);
            match rule.kind {
                RuleKind::AtMostOne | RuleKind::Excludes | RuleKind::ExactlyOne
                    if hits.len() > 1 =>
                {
                    out.broken.insert((rule.kind, there));
                }
                RuleKind::ExactlyOne | RuleKind::AtLeastOne if hits.is_empty() => {
                    out.missing.insert((rule.kind, group));
                }
                RuleKind::Requires => {
                    let triggered = !hits.is_empty();
                    let satisfied = rule.needs.iter().any(|n| present.contains(n));
                    if triggered && !satisfied {
                        out.missing
                            .insert((RuleKind::Requires, self.option_names(&rule.needs)));
                    }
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

    /// Whether adding `candidate` option index to `written` introduces a new hard rule violation,
    /// returning the blocking rule and the conflicting written option name if so.
    pub fn blocked_by<'s>(
        &'s self,
        written: &[usize],
        candidate: usize,
    ) -> Option<(&'s RuleView, &'s str)> {
        let before = self.standing(written);
        let mut next = written.to_vec();
        next.push(candidate);
        let after = self.standing(&next);
        let (kind, group) = after.broken.difference(&before.broken).next()?;
        let cand_name = self.options[candidate].name.as_str();
        let rule = (self.rules.iter())
            .find(|r| r.kind == *kind && r.group.contains(&candidate))
            .or_else(|| self.rules.iter().find(|r| r.kind == *kind))?;
        let other = (group.iter().copied())
            .find(|&n| n != cand_name)
            .unwrap_or(cand_name);
        Some((rule, other))
    }
}
