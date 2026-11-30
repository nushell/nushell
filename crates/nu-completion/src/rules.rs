//! Option presence constraints (`where { at-most-one [...] ... }`), evaluated cleanly.

use crate::spec::{RuleKind, Spec};
use std::collections::BTreeSet;

pub type Claim<'s> = (RuleKind, Vec<&'s str>);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Standing<'s> {
    pub broken: BTreeSet<Claim<'s>>,
    pub missing: BTreeSet<Claim<'s>>,
    pub selected: Vec<(Vec<&'s str>, &'s str)>,
}

impl Spec {
    /// Evaluate every presence rule against the option slots written in order.
    pub fn standing<'s>(&'s self, written: &[usize]) -> Standing<'s> {
        let present: BTreeSet<usize> = written.iter().copied().collect();
        let mut out = Standing::default();
        for rule in self.rules() {
            let group = self.names(&rule.group);
            let hits: Vec<usize> = rule
                .group
                .iter()
                .copied()
                .filter(|s| present.contains(s))
                .collect();
            let there = self.names(&hits);
            match rule.kind {
                RuleKind::AtMostOne | RuleKind::Excludes | RuleKind::ExactlyOne
                    if hits.len() > 1 =>
                {
                    out.broken.insert((rule.kind, there));
                }
                RuleKind::ExactlyOne if hits.is_empty() => {
                    out.missing.insert((rule.kind, group));
                }
                RuleKind::Requires if hits.as_slice() == &rule.group[..1] => {
                    out.missing.insert((rule.kind, group));
                }
                RuleKind::Overrides => {
                    if let Some(&winner) = written.iter().rev().find(|s| hits.contains(s)) {
                        out.selected
                            .push((group, self.slots()[winner].name.as_str()));
                    }
                }
                RuleKind::Terminal if !hits.is_empty() => {
                    let mut others: Vec<&str> = written
                        .iter()
                        .copied()
                        .filter(|s| !hits.contains(s))
                        .map(|s| self.slots()[s].name.as_str())
                        .collect();
                    others.sort_unstable();
                    others.dedup();
                    if hits.len() > 1 || !others.is_empty() {
                        out.broken
                            .insert((rule.kind, there.into_iter().chain(others).collect()));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Whether adding `candidate` option slot to `written` introduces a new hard rule violation,
    /// returning the blocking rule and conflicting written slot name if so.
    pub fn blocked_by<'s>(
        &'s self,
        written: &[usize],
        candidate: usize,
    ) -> Option<(RuleKind, &'s str)> {
        let before = self.standing(written);
        let mut next = written.to_vec();
        next.push(candidate);
        let after = self.standing(&next);
        after
            .broken
            .difference(&before.broken)
            .next()
            .map(|(k, g)| {
                let cand_name = self.slots()[candidate].name.as_str();
                let other = g
                    .iter()
                    .copied()
                    .find(|&n| n != cand_name)
                    .unwrap_or(cand_name);
                (*k, other)
            })
    }
}
