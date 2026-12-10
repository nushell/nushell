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
            let hits: Vec<usize> = (rule.group.iter().copied())
                .filter(|s| present.contains(s))
                .collect();
            match rule.kind {
                RuleKind::AtMostOne | RuleKind::Excludes | RuleKind::ExactlyOne
                    if hits.len() > 1 =>
                {
                    out.broken.insert((rule.kind, self.option_names(&hits)));
                }
                RuleKind::ExactlyOne | RuleKind::AtLeastOne if hits.is_empty() => {
                    out.missing.insert((rule.kind, group));
                }
                RuleKind::Requires
                    if !hits.is_empty() && !rule.needs.iter().any(|n| present.contains(n)) =>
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
            let exclusive = matches!(
                rule.kind,
                RuleKind::AtMostOne | RuleKind::Excludes | RuleKind::ExactlyOne
            );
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
