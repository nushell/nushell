//! Lower a native Nushell [`Signature`] (plus optional `@complete spec` attachment) into a
//! [`nu_completion::Spec`] so native commands share the same constraint rules, grammars,
//! profiles, and diagnostic machinery as `export complete` declarations.

use nu_completion::{Domain, Grammars, Slot, SlotKind, Spec, WordItem, scan};
use nu_protocol::{BuiltinCompletion, Completion, Signature, SyntaxShape};
use nu_utils::NuCow;

/// Build a [`Spec`] from a native command [`Signature`].
///
/// If `sig.completion` is set (`@complete spec "..."`), the attached rules and domain overrides
/// are compiled and merged onto the signature's slots; invalid attachments fall back to the
/// base signature spec.
pub fn spec_of(sig: &Signature, grammars: Grammars<'_>) -> Spec {
    let route: Vec<String> = sig.name.split_whitespace().map(str::to_owned).collect();
    let mut slots = Vec::new();
    let mut domains: Vec<(usize, Domain)> = Vec::new();

    for flag in &sig.named {
        let long = if flag.long.is_empty() {
            flag.short.map(|c| format!("-{c}")).unwrap_or_default()
        } else {
            format!("--{}", flag.long)
        };
        let short = flag.short.map(|c| format!("-{c}"));
        let mut slot = Slot::option(long, short, flag.arg.is_some());
        if !flag.desc.is_empty() {
            slot.description = Some(flag.desc.clone());
        }
        let idx = slots.len();
        slots.push(slot);
        if let Some(dom) = domain_of(flag.completion.as_ref(), flag.arg.as_ref()) {
            domains.push((idx, dom));
        }
    }

    for pos in &sig.required_positional {
        let mut slot = Slot::valued(&pos.name, SlotKind::Required);
        if !pos.desc.is_empty() {
            slot.description = Some(pos.desc.clone());
        }
        let idx = slots.len();
        slots.push(slot);
        if let Some(dom) = domain_of(pos.completion.as_ref(), Some(&pos.shape)) {
            domains.push((idx, dom));
        }
    }

    for pos in &sig.optional_positional {
        let mut slot = Slot::valued(&pos.name, SlotKind::Optional);
        if !pos.desc.is_empty() {
            slot.description = Some(pos.desc.clone());
        }
        let idx = slots.len();
        slots.push(slot);
        if let Some(dom) = domain_of(pos.completion.as_ref(), Some(&pos.shape)) {
            domains.push((idx, dom));
        }
    }

    if let Some(rest) = &sig.rest_positional {
        let mut slot = Slot::valued(&rest.name, SlotKind::Rest);
        if !rest.desc.is_empty() {
            slot.description = Some(rest.desc.clone());
        }
        let idx = slots.len();
        slots.push(slot);
        if let Some(dom) = domain_of(rest.completion.as_ref(), Some(&rest.shape)) {
            domains.push((idx, dom));
        }
    }

    let mut spec = Spec::of_signature(route, slots);
    spec.set_profile(&scan::NUSHELL);
    for (idx, dom) in domains {
        spec.bind(idx, dom);
    }

    if let Some(attached) = &sig.completion
        && let Ok(merged) = spec.attach(&attached.item, grammars)
    {
        return merged;
    }
    spec
}

fn domain_of(completion: Option<&Completion>, shape: Option<&SyntaxShape>) -> Option<Domain> {
    if let Some(comp) = completion {
        match comp {
            Completion::List(list) => {
                let items = match list {
                    NuCow::Borrowed(s) => s.iter().map(|w| WordItem::plain(*w)).collect(),
                    NuCow::Owned(v) => v.iter().map(|w| WordItem::plain(w.as_str())).collect(),
                };
                return Some(Domain::Words(items));
            }
            Completion::Builtin(BuiltinCompletion::Path { dirs: true, .. }) => {
                return Some(Domain::Dir);
            }
            Completion::Builtin(BuiltinCompletion::Path { dirs: false, .. }) => {
                return Some(Domain::Path);
            }
            _ => {}
        }
    }
    match shape {
        Some(SyntaxShape::Filepath | SyntaxShape::GlobPattern) => Some(Domain::Path),
        Some(SyntaxShape::Directory) => Some(Domain::Dir),
        Some(SyntaxShape::Boolean) => Some(Domain::Words(vec![
            WordItem::plain("true"),
            WordItem::plain("false"),
        ])),
        _ => None,
    }
}
