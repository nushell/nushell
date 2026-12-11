//! Route-tree construction, command dispatch, `@global` option inheritance, flag-keyed section
//! opening, and reading elimination (`ruled_out`).

use super::{
    Atom, Catalog, Declarations, MAX_DEPTH, attached_slice, command_delegation, event_value_text,
    last_terminated,
};
use crate::{
    call_view::{
        CallView, OptionArity, OptionView, PosKind, PosShape, RuleView, SplicedKind,
        is_sequence_shape, shape_and_completion, splice_elements, visit_spliced,
    },
    earley::{Compiled, Input, unfit_leaf},
    scan::{Event, Kind, Scan, cluster_mentions_option, positionals_for},
    table::Table,
    values::{Call, Given, filter_table_rows, given_options_upto, provider_params},
};
use nu_protocol::{Completion, ExternDecl, RoutePart, SyntaxShape, TableRef, TableSource};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

#[derive(Default)]
struct RouteNode {
    word: String,
    decls: Vec<Arc<ExternDecl>>,
    sections: Vec<Arc<ExternDecl>>,
    children: BTreeMap<String, RouteNode>,
    aliases: Vec<String>,
    prefix: bool,
    expand: Option<nu_protocol::DeclId>,
}

impl RouteNode {
    /// The routes of `family`, under `head`, with the `aliases` that name them.
    fn build(
        head: &str,
        family: &[Arc<ExternDecl>],
        aliases: &[(Vec<String>, Vec<String>)],
    ) -> Self {
        let mut root = Self {
            word: head.to_owned(),
            ..Self::default()
        };
        for decl in family {
            if matches!(decl.route.first(), Some(RoutePart::Type(_))) {
                continue;
            }
            let mut node = &mut root;
            for part in decl.route.iter().skip(1) {
                if let RoutePart::Word(w) = part {
                    node = node.children.entry(w.item.clone()).or_insert_with(|| Self {
                        word: w.item.clone(),
                        ..Self::default()
                    });
                }
            }
            if decl.is_section() {
                node.sections.push(Arc::clone(decl));
                continue;
            }
            node.prefix |= decl.prefix();
            node.expand = decl.expand.as_ref().map(|e| e.item).or(node.expand);
            for alias in &decl.aliases {
                if !node.aliases.contains(&alias.item) {
                    node.aliases.push(alias.item.clone());
                }
            }
            node.decls.push(Arc::clone(decl));
        }
        // An alias that names a subcommand by another last word (`alias "git co" = git
        // checkout`) is a name of that subcommand, as `@alias` gives one.
        for (name, target) in aliases {
            let (Some((word, parents)), Some((_, target_parents))) =
                (name.split_last(), target.split_last())
            else {
                continue;
            };
            if parents != target_parents || parents.first().is_none_or(|h| h != head) {
                continue;
            }
            let Some(node) = target[1..]
                .iter()
                .try_fold(&mut root, |node, w| node.children.get_mut(w))
                .filter(|node| !node.decls.is_empty())
            else {
                continue;
            };
            if !node.aliases.contains(word) {
                node.aliases.push(word.clone());
            }
        }
        root
    }

    fn description(&self) -> Option<String> {
        self.decls
            .iter()
            .find_map(|d| (!d.description().is_empty()).then(|| d.description().to_owned()))
    }

    fn match_child(&self, word: &str) -> Option<&RouteNode> {
        self.children
            .get(word)
            .or_else(|| {
                self.children
                    .values()
                    .find(|c| c.aliases.iter().any(|a| a == word))
            })
            .or_else(|| {
                if !self.prefix || word.is_empty() {
                    return None;
                }
                let mut m = self.children.values().filter(|c| {
                    c.word.starts_with(word) || c.aliases.iter().any(|a| a.starts_with(word))
                });
                match (m.next(), m.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            })
    }

    fn collect_keyed_sections(&self, route_key: &[String], out: &mut Vec<Arc<ExternDecl>>) {
        for sec in &self.sections {
            let mut word_idx = 0usize;
            let mut keyed_here = false;
            for part in &sec.route {
                match part {
                    RoutePart::Word(w) => {
                        if word_idx < route_key.len() && route_key[word_idx] != w.item {
                            break;
                        }
                        word_idx += 1;
                    }
                    RoutePart::Flag { .. } if word_idx == route_key.len() => {
                        keyed_here = true;
                        break;
                    }
                    _ => {}
                }
            }
            if keyed_here && !out.iter().any(|existing| Arc::ptr_eq(existing, sec)) {
                out.push(Arc::clone(sec));
            }
        }
        for child in self.children.values() {
            child.collect_keyed_sections(route_key, out);
        }
    }
}

pub(crate) enum Routed<'w> {
    Unknown,
    Again { sub_start: usize, end: usize },
    Expanded { at: usize, expansion: Vec<String> },
    Call(Route<'w>),
}

pub(crate) struct Route<'w> {
    pub(crate) route_key: Vec<String>,
    pub(crate) node_claims_hole: bool,
    pub(crate) selectors: Vec<(String, Option<String>)>,
    pub(crate) selector_aliases: BTreeMap<String, Vec<String>>,
    pub(crate) readings: Vec<RouteReading>,
    pub(crate) keyed: Vec<Arc<ExternDecl>>,
    pub(crate) root_cwd: Option<&'w str>,
    pub(crate) ancestors: Given,
    pub(crate) route_words: Vec<usize>,
    pub(crate) leading: Vec<(CallView, Scan, Range<usize>)>,
    /// Whether a word stands where a subcommand goes that names none, which may be an alias
    /// `@expand` would read: only a run of its provider can tell what the call is.
    pub(crate) unexpanded: bool,
    /// Whether the command reached has subcommands.
    pub(crate) subcommands: bool,
}

pub(crate) struct RouteReading {
    pub(crate) view: CallView,
    pub(crate) opened: Vec<Arc<ExternDecl>>,
    pub(crate) scan: Scan,
}

fn family_repeat_until(catalog: &dyn Catalog, family: &[Arc<ExternDecl>]) -> Option<Vec<String>> {
    let mut found = None;
    for r in family.iter().flat_map(|d| &d.readings) {
        visit_spliced(&splice_elements(catalog, &r.elements), &mut |e| {
            if found.is_none()
                && let SplicedKind::Hole(h) = &e.kind
                && h.rest
                && let Some(c) = command_delegation(catalog, &h.shape)
                    .filter(|c| c.repeat && !c.until.is_empty())
            {
                found = Some(c.until);
            }
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

fn append_globals(
    dst_opts: &mut Vec<OptionView>,
    dst_rules: &mut Vec<RuleView>,
    more_opts: Vec<OptionView>,
    more_rules: Vec<RuleView>,
) {
    let offset = dst_opts.len();
    dst_opts.extend(more_opts.into_iter().map(|mut o| {
        o.negated_of = o.negated_of.map(|i| i + offset);
        o
    }));
    dst_rules.extend(more_rules.into_iter().map(|mut r| {
        r.group.iter_mut().for_each(|i| *i += offset);
        r.needs.iter_mut().for_each(|i| *i += offset);
        r
    }));
}

/// Route the call of `words` whose head is word `base`, up to word `hole`.
pub(crate) fn route<'w>(
    catalog: &dyn Catalog,
    atoms: &[Atom<'w>],
    words: &[Option<&'w str>],
    spreads: &[bool],
    base: usize,
    hole: usize,
    expand: bool,
) -> Routed<'w> {
    let Some(head) = words[base] else {
        return Routed::Unknown;
    };
    let family = catalog.family(head);
    if family.is_empty() {
        return Routed::Unknown;
    }

    let root = RouteNode::build(head, &family, &catalog.aliases(head));
    let (mut node, mut route_key, mut scan_from) = (&root, vec![head.to_owned()], base + 1);
    let (mut globals, mut global_rules) = (Vec::new(), Vec::new());
    let (mut ancestors, mut root_cwd, mut at_root) = (Vec::new(), None, true);
    let (mut leading, mut route_words) = (Vec::new(), Vec::new());

    loop {
        // A route hole's body (`extern "docker run <image: T>"`) applies once a word is read in
        // its place, after whatever the extern without the hole takes there: its readings take
        // that extern's options too, beside the inherited globals.
        let has_hole =
            |d: &ExternDecl| (d.route.iter()).any(|p| matches!(p, RoutePart::Hole { .. }));
        let (mut hole_opts, mut hole_rules) = (Vec::new(), Vec::new());
        if node.decls.iter().any(|d| has_hole(d)) {
            for (d, r) in (node.decls.iter())
                .filter(|d| !has_hole(d))
                .flat_map(|d| d.readings.iter().map(move |r| (d, r)))
            {
                if let Some(view) = CallView::variants_of(catalog, &route_key, d, r, &[], &[])
                    .into_iter()
                    .next()
                {
                    append_globals(&mut hole_opts, &mut hole_rules, view.options, view.rules);
                }
            }
            append_globals(
                &mut hole_opts,
                &mut hole_rules,
                globals.clone(),
                global_rules.clone(),
            );
        }
        let mut node_views: Vec<CallView> = node
            .decls
            .iter()
            .flat_map(|d| d.readings.iter().map(move |r| (d, r)))
            .flat_map(|(d, r)| {
                let (opts, rules) = if has_hole(d) {
                    (&hole_opts, &hole_rules)
                } else {
                    (&globals, &global_rules)
                };
                CallView::variants_of(catalog, &route_key, d, r, opts, rules)
            })
            .collect();
        if node_views.is_empty() && (!node.sections.is_empty() || !node.children.is_empty()) {
            node_views.push(CallView::bare(&route_key, &globals, &global_rules));
        }

        let (mut node_claims_hole, mut best_parent, mut max_reach) = (false, None, scan_from);
        for view in &node_views {
            let (opened_view, _) = open_sections_with_leading(
                view,
                &node.sections,
                catalog,
                words,
                spreads,
                scan_from,
                hole,
                &leading,
            );
            let scan = Scan::of(&opened_view, catalog, words, spreads, scan_from, hole);
            let reach = scan
                .events
                .iter()
                .take_while(|ev| {
                    ev.atom < hole
                        && matches!(
                            ev.kind,
                            Kind::Option { .. } | Kind::Attached { .. } | Kind::Operand { .. }
                        )
                })
                .fold(scan_from, |r, ev| r.max(ev.atom + 1));
            if reach >= hole
                && (scan.pending.is_some()
                    || scan
                        .of_atom(hole)
                        .any(|ev| matches!(ev.kind, Kind::Operand { .. } | Kind::Attached { .. })))
            {
                node_claims_hole = true;
            }
            if best_parent.is_none() || reach > max_reach {
                max_reach = reach;
                best_parent = Some((opened_view, scan, reach));
            }
        }

        if at_root
            && let Some(until) = family_repeat_until(catalog, &family)
            && let Some(end) = last_terminated(words, &until, max_reach, hole)
        {
            return Routed::Again {
                sub_start: max_reach,
                end,
            };
        }

        let mut ancestor_scans: Vec<(&CallView, &Scan)> =
            leading.iter().map(|(lv, ls, _)| (lv, ls)).collect();
        if let Some((ref pv, ref ps, _)) = best_parent {
            ancestor_scans.push((pv, ps));
        }
        let parent_depth = route_key.len();

        if expand
            && !node_claims_hole
            && let Some(provider) = node.expand
            && max_reach < hole
            && let Some(word) = words[max_reach].filter(|w| node.match_child(w).is_none())
            && let Some(expansion) = catalog.expand(provider, word).filter(|e| !e.is_empty())
        {
            return Routed::Expanded {
                at: max_reach,
                expansion,
            };
        }
        if !node_claims_hole
            && max_reach < hole
            && let Some(child) = words[max_reach]
                .and_then(|w| node.match_child(w))
                .filter(|c| child_available(c, parent_depth, words, hole, &ancestor_scans))
        {
            if let Some((pview, pscan, reach)) = best_parent {
                root_cwd = root_cwd.or_else(|| call_cwd(&pview, words, &pscan, hole, None));
                ancestors.extend(given_options_upto(&pview, atoms, words, &pscan, reach));
                if scan_from < reach {
                    leading.push((pview, pscan, scan_from..reach));
                }
            }
            // Place nearer ancestor globals ahead of farther ones so closer subcommands win short flags.
            let (mut next_opts, mut next_rules) = (Vec::new(), Vec::new());
            for (d, r) in node
                .decls
                .iter()
                .flat_map(|d| d.readings.iter().map(move |r| (d, r)))
                .filter(|(_, r)| r.global.is_any())
            {
                let (go, gr) = CallView::global_options_of(catalog, d, r);
                append_globals(&mut next_opts, &mut next_rules, go, gr);
            }
            if !next_opts.is_empty() {
                append_globals(&mut next_opts, &mut next_rules, globals, global_rules);
                (globals, global_rules) = (next_opts, next_rules);
            }
            route_words.push(max_reach);
            route_key.push(child.word.clone());
            (scan_from, node, at_root) = (max_reach + 1, child, false);
            continue;
        }

        let (mut selectors, mut selector_aliases) = (Vec::new(), BTreeMap::new());
        if !node_claims_hole && max_reach == hole {
            let mut seen_sel = BTreeSet::new();
            for child in node.children.values() {
                if !child_available(child, parent_depth, words, hole, &ancestor_scans) {
                    continue;
                }
                if seen_sel.insert(child.word.clone()) {
                    selectors.push((child.word.clone(), child.description()));
                    if !child.aliases.is_empty() {
                        selector_aliases.insert(child.word.clone(), child.aliases.clone());
                    }
                }
            }
            if expand && let Some(provider) = node.expand {
                for (name, desc) in catalog.expand_names(provider) {
                    if seen_sel.insert(name.clone()) {
                        selectors.push((name, desc));
                    }
                }
            }
        }

        let readings = node_views
            .into_iter()
            .map(|view| {
                let (view, opened) = open_sections_with_leading(
                    &view,
                    &node.sections,
                    catalog,
                    words,
                    spreads,
                    scan_from,
                    hole,
                    &leading,
                );
                let scan = Scan::of(&view, catalog, words, spreads, scan_from, hole);
                RouteReading { view, opened, scan }
            })
            .collect();
        let mut keyed = Vec::new();
        node.collect_keyed_sections(&route_key, &mut keyed);
        let unexpanded = node.expand.is_some()
            && !node_claims_hole
            && max_reach < hole
            && words[max_reach].is_some_and(|w| node.match_child(w).is_none());
        return Routed::Call(Route {
            route_key,
            node_claims_hole,
            selectors,
            selector_aliases,
            readings,
            keyed,
            root_cwd,
            ancestors,
            route_words,
            leading,
            unexpanded,
            subcommands: !node.children.is_empty(),
        });
    }
}

fn flag_satisfied_on(
    view: &CallView,
    reading: &CallView,
    scan: &Scan,
    words: &[Option<&str>],
    hole: usize,
    flag_name: &str,
    expected_val: Option<&str>,
) -> bool {
    let given = given_to(view, words, scan, flag_name, hole);
    match expected_val {
        None => {
            !given.is_empty()
                || view.option_any(flag_name).is_some_and(|slot| {
                    words.get(hole).copied().flatten().is_some_and(|w| {
                        scan.of_atom(hole)
                            .any(|ev| matches!(ev.kind, Kind::Name | Kind::Option { .. }))
                            && cluster_mentions_option(view, w, slot)
                    })
                })
        }
        // A flag given once at most is overridden by a later value: only the last one counts.
        // Each value of a flag that may come again (`-m*`) does.
        Some(val)
            if reading
                .option_any(flag_name)
                .is_some_and(|slot| reading.options[slot].once) =>
        {
            given.last() == Some(&val)
        }
        Some(val) => given.contains(&val),
    }
}

fn child_available(
    child: &RouteNode,
    parent_depth: usize,
    words: &[Option<&str>],
    hole: usize,
    ancestors: &[(&CallView, &Scan)],
) -> bool {
    if !child.decls.is_empty() {
        return true;
    }
    let own_ok = child.sections.iter().any(|sec| {
        let mut word_depth = 0usize;
        sec.route.iter().all(|part| match part {
            RoutePart::Word(_) => {
                word_depth += 1;
                true
            }
            RoutePart::Flag { flag, value } if word_depth <= parent_depth => ancestors
                .iter()
                .filter(|(v, _)| v.route.len() >= word_depth)
                .any(|(v, s)| {
                    let want = value.as_ref().map(|x| x.item.as_str());
                    flag_satisfied_on(v, v, s, words, hole, &flag.item, want)
                }),
            _ => true,
        })
    });
    own_ok
        || child
            .children
            .values()
            .any(|grand| child_available(grand, parent_depth, words, hole, ancestors))
}

/// Whether `name` is the same flag in `view` as in `other`: one `view` inherits from it.
fn same_flag(view: &CallView, other: &CallView, name: &str) -> bool {
    fn flag<'v>(v: &'v CallView, name: &str) -> Option<&'v nu_protocol::FlagSpec> {
        v.option_any(name).map(|slot| &v.options[slot].flag)
    }
    flag(view, name).is_some_and(|spec| flag(other, name) == Some(spec))
}

#[allow(clippy::too_many_arguments)]
fn open_sections_with_leading(
    reading: &CallView,
    keyed: &[Arc<ExternDecl>],
    catalog: &dyn Declarations,
    words: &[Option<&str>],
    spreads: &[bool],
    from: usize,
    hole: usize,
    leading: &[(CallView, Scan, Range<usize>)],
) -> (CallView, Vec<Arc<ExternDecl>>) {
    if keyed.is_empty() {
        return (reading.clone(), Vec::new());
    }
    let (mut opened, mut view) = (Vec::<Arc<ExternDecl>>::new(), reading.clone());
    for _ in 0..=keyed.len() {
        let scan = Scan::of(&view, catalog, words, spreads, from, hole);
        let now: Vec<Arc<ExternDecl>> = keyed
            .iter()
            .filter(|section| {
                let mut word_depth = 0usize;
                section.route.iter().all(|part| match part {
                    RoutePart::Word(_) => {
                        word_depth += 1;
                        true
                    }
                    RoutePart::Flag { flag, value } => {
                        let want = value.as_ref().map(|x| x.item.as_str());
                        let on_current = view.route.len() >= word_depth
                            && flag_satisfied_on(
                                &view, reading, &scan, words, hole, &flag.item, want,
                            );
                        // A flag written before the subcommand counts where the subcommand
                        // reads it as the same flag: an `@global` one it inherits.
                        on_current
                            || leading
                                .iter()
                                .filter(|(lv, _, _)| {
                                    lv.route.len() >= word_depth || same_flag(&view, lv, &flag.item)
                                })
                                .any(|(lv, ls, _)| {
                                    flag_satisfied_on(lv, lv, ls, words, hole, &flag.item, want)
                                })
                    }
                    _ => true,
                })
            })
            .cloned()
            .collect();
        if now.len() == opened.len() && now.iter().zip(&opened).all(|(a, b)| Arc::ptr_eq(a, b)) {
            break;
        }
        opened = now;
        view = reading.with_sections(catalog, &opened);
    }
    (view, opened)
}

pub(crate) fn resolve_route<R>(
    catalog: &dyn Catalog,
    atoms: &[Atom<'_>],
    base: usize,
    hole: usize,
    depth: usize,
    expand: bool,
    f: &mut impl for<'w> FnMut(&[Atom<'w>], &[Option<&'w str>], Route<'w>, usize, usize) -> R,
) -> Option<R> {
    if depth >= MAX_DEPTH || hole <= base || hole >= atoms.len() {
        return None;
    }
    let words: Vec<Option<&str>> = atoms.iter().map(|a| a.text).collect();
    let spreads: Vec<bool> = atoms.iter().map(|a| a.spread).collect();
    match route(catalog, atoms, &words, &spreads, base, hole, expand) {
        Routed::Unknown => None,
        Routed::Again { sub_start, end } => {
            let again: Vec<Atom<'_>> = atoms[base..sub_start]
                .iter()
                .chain(&atoms[end + 1..])
                .cloned()
                .collect();
            resolve_route(
                catalog,
                &again,
                0,
                hole - (end + 1) + (sub_start - base),
                depth + 1,
                expand,
                f,
            )
        }
        Routed::Expanded { at, expansion } => {
            let alias = &atoms[at];
            let mid = expansion.iter().map(|w| Atom {
                text: Some(w),
                spread: false,
                span: alias.span.clone(),
                inner: None,
                quoting: alias.quoting,
            });
            let expanded: Vec<Atom<'_>> = atoms[..at]
                .iter()
                .cloned()
                .chain(mid)
                .chain(atoms[at + 1..].iter().cloned())
                .collect();
            resolve_route(
                catalog,
                &expanded,
                base,
                hole + expansion.len() - 1,
                depth + 1,
                expand,
                f,
            )
        }
        Routed::Call(route) => Some(f(atoms, &words, route, hole, depth)),
    }
}

fn raw_option_val<'w>(words: &[Option<&'w str>], ev: &Event, target: usize) -> Option<&'w str> {
    match ev.kind {
        Kind::Operand { slot } if slot == target => words[ev.atom],
        Kind::Attached { slot } if slot == target => {
            words[ev.atom].and_then(|w| attached_slice(w, ev.sub.clone()))
        }
        _ => None,
    }
}

pub(crate) fn call_cwd<'a>(
    view: &CallView,
    words: &[Option<&'a str>],
    scan: &Scan,
    hole: usize,
    inherited: Option<&'a str>,
) -> Option<&'a str> {
    view.options
        .iter()
        .enumerate()
        .rev()
        .find(|(_, opt)| opt.cwd)
        .and_then(|(idx, _)| {
            scan.events
                .iter()
                .rev()
                .filter(|ev| ev.atom != hole)
                .find_map(|ev| raw_option_val(words, ev, idx))
        })
        .or_else(|| {
            view.positionals
                .iter()
                .enumerate()
                .rev()
                .find(|(_, pos)| pos.cwd)
                .and_then(|(idx, _)| bound_positional_value(words, scan, idx, hole))
        })
        .or(inherited)
}

pub(crate) fn bound_positional_value<'a>(
    words: &[Option<&'a str>],
    scan: &Scan,
    pos_idx: usize,
    hole: usize,
) -> Option<&'a str> {
    scan.events
        .iter()
        .rev()
        .filter(|ev| ev.atom != hole)
        .find_map(|ev| match ev.kind {
            Kind::Positional { slot: Some(s) } if s == pos_idx => words[ev.atom],
            _ => None,
        })
}

pub(crate) fn route_label(decl: &ExternDecl) -> String {
    decl.route
        .iter()
        .map(|part| match part {
            RoutePart::Word(w) => w.item.clone(),
            RoutePart::Type(_) => "<type>".to_owned(),
            RoutePart::Flag {
                flag,
                value: Some(v),
            } => format!("{} {}", flag.item, v.item),
            RoutePart::Flag { flag, value: None } => flag.item.clone(),
            RoutePart::Hole { hole: h, .. } => {
                format!("<{}>", h.name.as_ref().map_or("_", |n| n.item.as_str()))
            }
            RoutePart::Terminator(_) => "--".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn given_to<'w>(
    view: &CallView,
    words: &[Option<&'w str>],
    scan: &Scan,
    name: &str,
    hole: usize,
) -> Vec<&'w str> {
    let Some(slot) = view.option_any(name) else {
        return Vec::new();
    };
    let (arity, takes_val, mut out) = (
        view.options[slot].arity,
        view.options[slot].takes_value(),
        Vec::new(),
    );
    for ev in scan.events.iter().filter(|ev| ev.atom != hole) {
        if let Some(val) = raw_option_val(words, ev, slot) {
            out.push(val);
        } else if (!takes_val
            && ((ev.kind == Kind::Option { slot })
                || (ev.kind == Kind::Unknown
                    && words[ev.atom].is_some_and(|w| cluster_mentions_option(view, w, slot)))))
            || (matches!(
                arity,
                OptionArity::OptionalAttached | OptionArity::OptionalNext
            ) && (ev.kind == Kind::Option { slot })
                && !scan.events.iter().any(|other| {
                    (other.kind == Kind::Attached { slot } && other.atom == ev.atom)
                        || (other.kind == Kind::Operand { slot } && other.atom == ev.atom + 1)
                }))
        {
            out.push("");
        }
    }
    out
}

pub(crate) fn written_options(scan: &Scan, hole: usize) -> Vec<usize> {
    scan.events
        .iter()
        .filter(|e| e.atom != hole)
        .filter_map(|e| match e.kind {
            Kind::Option { slot } => Some(slot),
            _ => None,
        })
        .collect()
}

pub(crate) fn active_positionals(view: &CallView, scan: &Scan, hole: usize) -> (Vec<usize>, usize) {
    let after_term = scan
        .events
        .iter()
        .any(|e| e.atom < hole && e.kind == Kind::Terminator);
    let positionals = positionals_for(view, after_term);
    let taken = scan.events.iter().filter(|e| {
        e.atom < hole && matches!(
            e.kind,
            Kind::Positional { slot: Some(s) } if view.positionals[s].kind != PosKind::Rest && positionals.contains(&s)
        )
    }).count();
    (positionals, taken)
}

pub(crate) fn is_written(call: &Call<'_, '_>, typed_in_hole: usize) -> bool {
    let word = call.words[call.hole].unwrap_or("");
    let at = word.floor_char_boundary(typed_in_hole.min(word.len()));
    call.scan.options_allowed_at_hole
        && !call.view.is_bare_empty()
        && !call.view.has_command_wide
        && matches!(
            call.scan.at(call.hole, at).map(|ev| ev.kind),
            Some(Kind::Positional { slot: None })
        )
}

pub(crate) fn ruled_out(call: &Call<'_, '_>, catalog: &dyn Catalog) -> Option<&'static str> {
    let (view, words, scan, hole) = (call.view, call.words, call.scan, call.hole);
    let given = std::cell::OnceCell::new();
    let cwd = call_cwd(view, words, scan, hole, call.inherited.cwd);
    let check_shape = |shape: &SyntaxShape, slot_name: Option<&str>, bind_key: &str, text: &str| {
        if is_sequence_shape(catalog, shape) {
            let c = Compiled::chars(catalog, shape, slot_name, &view.join_keys);
            return (!c.parse(Input::Chars(text), None).is_ok_and(|p| p.complete))
                .then_some("unreadable-value");
        }
        // A word no value of a list or constant is, or no number where one goes.
        if unfit_leaf(catalog, shape, slot_name, text).is_some() {
            return Some("unknown-value");
        }
        if let Some(Completion::Table(src)) = shape_and_completion(catalog, shape).1
            && !fits_table_source(
                src,
                Some(bind_key),
                &view.join_keys,
                text,
                catalog,
                cwd,
                given.get_or_init(|| call.declared(catalog)),
            )
        {
            return Some("unknown-value");
        }
        None
    };
    for ev in scan.events.iter().filter(|ev| ev.atom != hole) {
        match ev.kind {
            Kind::Unknown => return Some("unknown-option"),
            Kind::Positional { slot: None } => return Some("extra-word"),
            Kind::Operand { slot } | Kind::Attached { slot }
                if !(view.options[slot].is_glued() && matches!(ev.kind, Kind::Attached { .. })) =>
            {
                if let (Some(shape), Some(text)) = (
                    view.options[slot].value_shape(),
                    event_value_text(call.atoms, words, ev),
                ) && let Some(r) =
                    check_shape(shape, None, &view.options[slot].bind_key(), &text)
                {
                    return Some(r);
                }
            }
            Kind::Positional { slot: Some(slot) } => {
                let Some(text) = words[ev.atom] else { continue };
                let pos = &view.positionals[slot];
                match &pos.shape {
                    PosShape::Literal(expected) if text != expected => {
                        return Some("unreadable-value");
                    }
                    PosShape::Single(shape) => {
                        if let Some(r) = check_shape(shape, Some(&pos.name), pos.bind_key(), text) {
                            return Some(r);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (!view
        .standing(&written_options(scan, hole))
        .broken
        .is_empty())
    .then_some("broken-rule")
}

fn fits_table_source(
    source: &TableSource,
    own_key: Option<&str>,
    scope_keys: &[String],
    text: &str,
    catalog: &dyn Catalog,
    cwd: Option<&str>,
    given: &Given,
) -> bool {
    let Some(column) = source.column.as_ref().map(|c| c.item.as_str()) else {
        return true;
    };
    let rows = match &source.table {
        TableRef::Const(val) => Table::from_value(val).map(Arc::new),
        TableRef::Provider(id) if provider_params(catalog, *id).is_empty() => {
            catalog.kept_table(*id, cwd)
        }
        TableRef::Provider(_) | TableRef::Builtin(_) => None,
    };
    let Some(rows) = rows else { return true };
    let folds = matches!(&source.table, TableRef::Const(table) if crate::table::folds_case(table));
    rows.column(column).is_none()
        || filter_table_rows(&rows, &source.fixed, own_key, scope_keys, given, column)
            .0
            .into_iter()
            .filter_map(|row| rows.cell(row, column))
            .any(|cell| cell == text || (folds && cell.eq_ignore_ascii_case(text)))
}
