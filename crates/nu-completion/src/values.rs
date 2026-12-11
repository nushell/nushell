//! Answering the shapes and sources of `extern`s: sequences read by the Earley chart, table
//! columns narrowed by fixed cells and joins, command lines inside a word (`argv-of`), ledgers,
//! and natural version comparison.

use crate::{
    call_view::{
        CallView, OptionView, PosShape, PositionalView, is_sequence_shape, shape_and_completion,
        shape_is_inline, words_are_inline,
    },
    earley::{
        Binding, Candidate, Compiled, Cursor, Expect, Granularity, HoleId, Input, Lexeme, Parse,
    },
    router::{
        Asked, Atom, Catalog, CommandBody, Deferred, Files, Freshness, Inherited, LeafDomain, Note,
        Part, Router, Section, TailDelegation, Verdict, Witness, World, base_domain, call_cwd,
        command_delegation, event_value_text, leaf_domain, provider_name, provider_narrows,
        push_grouped_offer, push_offer, split_argv_spec, split_subword_argv, sub_range,
        tail_delegation, unescape_double_quoted,
    },
    scan::{Kind, Scan},
    script::Quoting,
    table::Table,
};
use nu_protocol::{
    BuiltinTable, Completion, DeclId, ExternDecl, FixedColumn, Hole as ProtoHole, LedgerOp,
    RuleKind, SyntaxShape, TableRef, Value,
};
use std::{cmp::Ordering, collections::BTreeSet, ops::Range, sync::Arc};

/// Whether `s` looks like a version tag or release number (`0.10.0`, `v1.2.3-rc.1`, `2026.04`).
pub fn is_version_like(s: &str) -> bool {
    let rest = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let Some((major, after_dot)) = rest.split_once('.') else {
        return false;
    };
    !major.is_empty()
        && major.bytes().all(|b| b.is_ascii_digit())
        && after_dot.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_' | b'~'))
}

fn next_ver_chunk<'a>(s: &mut &'a str) -> Option<(u8, &'a str)> {
    let first = *s.as_bytes().first()?;
    let (tag, len) = if first.is_ascii_digit() {
        (1, s.bytes().take_while(u8::is_ascii_digit).count())
    } else if first.is_ascii_alphabetic() || !first.is_ascii() {
        let len = s
            .char_indices()
            .find(|&(_, c)| c.is_ascii() && !c.is_ascii_alphabetic())
            .map_or(s.len(), |(i, _)| i);
        (2, len)
    } else {
        (0, 1)
    };
    let (head, rest) = s.split_at(len);
    *s = rest;
    Some((tag, head))
}

fn cmp_chunk_stream(mut a: &str, mut b: &str) -> Ordering {
    loop {
        match (next_ver_chunk(&mut a), next_ver_chunk(&mut b)) {
            (Some((ta, xa)), Some((tb, xb))) => {
                let ord = if ta != tb {
                    ta.cmp(&tb)
                } else if ta == 0 {
                    xa.cmp(xb)
                } else if ta == 1 {
                    let (nx, ny) = (xa.trim_start_matches('0'), xb.trim_start_matches('0'));
                    nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny))
                } else {
                    xa.bytes()
                        .map(|c| c.to_ascii_lowercase())
                        .cmp(xb.bytes().map(|c| c.to_ascii_lowercase()))
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

fn split_version_key(s: &str) -> (&str, (u8, &str), Option<&str>) {
    let rest = match s.strip_prefix(['v', 'V']) {
        Some(tail) if tail.bytes().next().is_some_and(|c| c.is_ascii_digit()) => tail,
        _ => s,
    };
    if !rest.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        return (rest, (2, ""), None);
    }
    let (ver_part, build) = rest
        .split_once('+')
        .map_or((rest, None), |(v, m)| (v, Some(m)));
    let (vb, mut has_dot) = (ver_part.as_bytes(), false);
    for (i, &byte) in vb.iter().enumerate() {
        if i > 0 {
            if byte == b'~' {
                return (&ver_part[..i], (0, &ver_part[i + 1..]), build);
            }
            if byte == b'-'
                && vb
                    .get(i + 1)
                    .is_some_and(|&n| n.is_ascii_alphabetic() || (n.is_ascii_digit() && has_dot))
            {
                return (&ver_part[..i], (1, &ver_part[i + 1..]), build);
            }
        }
        has_dot |= byte == b'.';
    }
    (ver_part, (2, ""), build)
}

/// Compare version-like / revision strings under a strict total order (`0.10.0 < 0.100.0`,
/// `1.0.0~rc1 < 1.0.0-alpha < 1.0.0 < 1.0.0+build`), breaking exact ties byte-wise on raw text.
pub fn natural_version_cmp(a: &str, b: &str) -> Ordering {
    let ((core_a, (stage_a, pre_a), build_a), (core_b, (stage_b, pre_b), build_b)) =
        (split_version_key(a), split_version_key(b));
    cmp_chunk_stream(core_a, core_b)
        .then_with(|| stage_a.cmp(&stage_b))
        .then_with(|| {
            if stage_a < 2 {
                cmp_chunk_stream(pre_a, pre_b)
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| match (build_a, build_b) {
            (Some(x), Some(y)) => cmp_chunk_stream(x, y),
            (x, y) => x.is_some().cmp(&y.is_some()),
        })
        .then_with(|| a.cmp(b))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoundVal {
    pub(crate) key: String,
    pub(crate) short: Option<String>,
    pub(crate) value: String,
    pub(crate) is_switch: bool,
}

impl BoundVal {
    pub(crate) fn value(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            short: None,
            value: value.into(),
            is_switch: false,
        }
    }
}

pub(crate) type Given = Vec<BoundVal>;
const ASKED: [&str; 3] = ["token", "place", "buffer"];

#[derive(Debug, Clone)]
pub(crate) struct ProviderParam {
    pub(crate) name: String,
    pub(crate) short: Option<String>,
    pub(crate) accepts_switch: bool,
}

pub(crate) fn provider_params(catalog: &dyn Catalog, decl_id: DeclId) -> Vec<ProviderParam> {
    let Some(sig) = catalog.provider_signature(decl_id) else {
        return Vec::new();
    };
    let accepts_bool = |s: &SyntaxShape| {
        matches!(
            s.strip_completion(),
            SyntaxShape::Boolean | SyntaxShape::Any
        )
    };
    let positionals = sig
        .required_positional
        .iter()
        .chain(&sig.optional_positional)
        .chain(&sig.rest_positional)
        .map(|p| ProviderParam {
            name: p.name.clone(),
            short: None,
            accepts_switch: accepts_bool(&p.shape),
        });
    let flags = sig.named.iter().filter(|f| f.long != "help").map(|f| {
        let accepts_switch = f.arg.as_ref().is_none_or(accepts_bool);
        match (f.long.is_empty(), f.short) {
            (true, Some(s)) => ProviderParam {
                name: s.to_string(),
                short: None,
                accepts_switch,
            },
            _ => ProviderParam {
                name: f.long.clone(),
                short: f.short.map(String::from),
                accepts_switch,
            },
        }
    });
    positionals
        .chain(flags)
        .filter(|p| !ASKED.contains(&p.name.as_str()))
        .collect()
}

pub(crate) struct Call<'c, 'a> {
    pub(crate) view: &'c CallView,
    pub(crate) atoms: &'c [Atom<'a>],
    pub(crate) words: &'c [Option<&'a str>],
    pub(crate) scan: &'c Scan,
    pub(crate) hole: usize,
    pub(crate) fits: &'c dyn Fn(&str, &str) -> bool,
    pub(crate) inherited: Inherited<'c>,
    pub(crate) keyed: &'c [Arc<ExternDecl>],
    pub(crate) depth: usize,
}

fn same_key(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(a, b)| a == b || (a == b'-' || a == b'_') && (b == b'-' || b == b'_'))
}

fn option_given(opt: &OptionView, value: &str) -> BoundVal {
    BoundVal {
        key: opt.bind_key(),
        short: opt.short_letter().map(str::to_owned),
        value: value.to_owned(),
        is_switch: false,
    }
}

/// The option a switch sets and what it sets it to: itself and `true`, or the option that it
/// negates and `false`.
pub(crate) fn switch_target(view: &CallView, slot: usize) -> (&OptionView, bool) {
    let option = &view.options[slot];
    match option.negated_of.and_then(|of| view.options.get(of)) {
        Some(negated) => (negated, false),
        None => (option, true),
    }
}

fn switch_given(view: &CallView, opt_idx: usize) -> BoundVal {
    let (target, on) = switch_target(view, opt_idx);
    BoundVal {
        key: target.bind_key(),
        short: target.short_letter().map(str::to_owned),
        value: on.to_string(),
        is_switch: true,
    }
}

fn positional_given(pos: &PositionalView, value: &str) -> BoundVal {
    BoundVal::value(pos.bind_key(), value)
}

pub(crate) fn superseded_switches(view: &CallView, scan: &Scan) -> BTreeSet<usize> {
    let opts = &view.options;
    let group = |slot: usize| -> Option<usize> {
        opts[slot]
            .negated_of
            .or_else(|| {
                opts.iter()
                    .any(|s| s.negated_of == Some(slot))
                    .then_some(slot)
            })
            .or_else(|| {
                view.rules
                    .iter()
                    .position(|r| r.kind == RuleKind::Overrides && r.group.contains(&slot))
                    .map(|rule| opts.len() + rule)
            })
    };
    let switches: Vec<(usize, usize)> = scan
        .events
        .iter()
        .filter_map(|ev| match ev.kind {
            Kind::Option { slot } if !opts[slot].takes_value() && !opts[slot].is_glued() => {
                Some((ev.atom, group(slot)?))
            }
            _ => None,
        })
        .collect();
    switches
        .iter()
        .enumerate()
        .filter(|(i, (_, g))| switches[i + 1..].iter().any(|(_, later)| later == g))
        .map(|(_, (atom, _))| *atom)
        .collect()
}

/// Extract ancestor option bindings (`switch_given` and `option_given`) from `scan` up to `upto`.
pub(crate) fn given_options_upto(
    view: &CallView,
    atoms: &[Atom<'_>],
    words: &[Option<&str>],
    scan: &Scan,
    upto: usize,
) -> Given {
    let mut out = Given::new();
    collect_scan_bindings(
        view,
        atoms,
        words,
        scan,
        None,
        upto,
        None,
        Some(&mut out),
        None,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_scan_bindings(
    view: &CallView,
    atoms: &[Atom<'_>],
    words: &[Option<&str>],
    scan: &Scan,
    skip_atom: Option<usize>,
    upto: usize,
    catalog: Option<&dyn Catalog>,
    mut given: Option<&mut Given>,
    mut labels: Option<&mut Vec<Label>>,
) {
    let include_type_refs = labels.is_some();
    let (mut tails, mut runs) = (BTreeSet::new(), BTreeSet::new());
    let superseded = given.is_some().then(|| superseded_switches(view, scan));
    let emit_words = |cat: &dyn Catalog,
                      holes: &[ProtoHole],
                      run: Range<usize>,
                      given: &mut Option<&mut Given>,
                      labels: &mut Option<&mut Vec<Label>>| {
        if !include_type_refs && !words_are_inline(holes) {
            return;
        }
        let compiled = Compiled::for_words(cat, holes, &view.join_keys, true);
        let mut tail: Vec<Option<&str>> = words[run.clone()].to_vec();
        if let Some(at) = skip_atom
            .and_then(|h| h.checked_sub(run.start))
            .filter(|&at| at < tail.len())
        {
            tail[at] = None;
        }
        let read = |b: &Binding| tail.get(b.atom).copied().flatten()?.get(b.range.clone());
        emit_parsed(cat, &compiled, Input::Words(&tail), &read, given, labels);
    };
    let emit_shape = |cat: &dyn Catalog,
                      shape: &SyntaxShape,
                      name: Option<&str>,
                      text: &str,
                      given: &mut Option<&mut Given>,
                      labels: &mut Option<&mut Vec<Label>>| {
        if let Some(out) = labels.as_deref_mut()
            && let Some(Completion::Ledger(l)) = shape_and_completion(cat, shape).1
        {
            return out.push(Label {
                ledger: l.name.item.clone(),
                op: l.op,
                value: text.to_owned(),
            });
        }
        if is_sequence_shape(cat, shape)
            && (include_type_refs || !matches!(shape.strip_completion(), SyntaxShape::TypeRef(_)))
        {
            let c = Compiled::chars(cat, shape, name, &view.join_keys);
            emit_parsed(
                cat,
                &c,
                Input::Chars(text),
                &|b| text.get(b.range.clone()),
                given,
                labels,
            );
        }
    };

    for ev in scan
        .events
        .iter()
        .filter(|ev| ev.atom < upto && Some(ev.atom) != skip_atom)
    {
        match ev.kind {
            Kind::Option { slot } => {
                let opt = &view.options[slot];
                if let Some(out) = given.as_deref_mut()
                    && !opt.takes_value()
                    && !opt.is_glued()
                    && superseded.as_ref().is_some_and(|s| !s.contains(&ev.atom))
                {
                    out.push(switch_given(view, slot));
                }
                if let (Some(cat), Some(word)) =
                    (catalog.filter(|_| opt.is_glued()), words[ev.atom])
                {
                    let c = Compiled::for_glued(cat, &opt.flag, &view.join_keys, true);
                    emit_parsed(
                        cat,
                        &c,
                        Input::Chars(word),
                        &|b| word.get(b.range.clone()),
                        &mut given,
                        &mut labels,
                    );
                }
            }
            Kind::Attached { slot } if view.options[slot].is_glued() => {}
            Kind::Operand { slot } if let Some(holes) = view.options[slot].word_holes() => {
                if let Some(cat) = catalog {
                    let run = operand_run_of(scan, slot, ev.atom);
                    if runs.insert(run.start) {
                        emit_words(cat, holes, run, &mut given, &mut labels);
                    }
                }
            }
            Kind::Operand { slot } | Kind::Attached { slot } => {
                let Some(text) = event_value_text(atoms, words, ev) else {
                    continue;
                };
                let opt = &view.options[slot];
                if let Some(out) = given.as_deref_mut() {
                    out.push(option_given(opt, &text));
                }
                if let (Some(cat), Some(shape)) = (catalog, opt.value_shape()) {
                    emit_shape(cat, shape, None, &text, &mut given, &mut labels);
                }
            }
            Kind::Positional { slot: Some(slot) } if catalog.is_some() => {
                let (Some(cat), Some(text)) = (catalog, words[ev.atom]) else {
                    continue;
                };
                let pos = &view.positionals[slot];
                if let Some(out) = given.as_deref_mut() {
                    out.push(positional_given(pos, text));
                }
                if let PosShape::Single(shape) = &pos.shape {
                    emit_shape(cat, shape, Some(&pos.name), text, &mut given, &mut labels);
                }
            }
            Kind::Tail { slot } if catalog.is_some() && tails.insert(slot) => {
                if let (Some(cat), PosShape::Words(holes)) =
                    (catalog, &view.positionals[slot].shape)
                {
                    emit_words(cat, holes, ev.atom..words.len(), &mut given, &mut labels);
                }
            }
            _ => {}
        }
    }
}

fn operand_run_of(scan: &Scan, slot: usize, atom: usize) -> Range<usize> {
    let takes = |at: usize| {
        scan.events
            .iter()
            .any(|ev| ev.atom == at && ev.kind == Kind::Operand { slot })
    };
    let mut run = atom..atom + 1;
    while run.start > 0 && takes(run.start - 1) {
        run.start -= 1;
    }
    while takes(run.end) {
        run.end += 1;
    }
    run
}

fn values_for_join<'g>(given: &'g [BoundVal], key: &str) -> Vec<&'g str> {
    given
        .iter()
        .filter(|b| same_key(&b.key, key) || b.short.as_deref().is_some_and(|s| same_key(s, key)))
        .map(|b| b.value.as_str())
        .collect()
}

fn values_for_param<'g>(given: &'g [BoundVal], param: &ProviderParam) -> Vec<&'g str> {
    given
        .iter()
        .filter(|b| {
            (!b.is_switch || param.accepts_switch)
                && (same_key(&b.key, &param.name)
                    || (b.short.is_none()
                        && param
                            .short
                            .as_deref()
                            .is_some_and(|ps| same_key(&b.key, ps)))
                    || (param.name.len() == 1
                        && param.short.is_none()
                        && b.short.as_deref().is_some_and(|s| same_key(s, &param.name))))
        })
        .map(|b| b.value.as_str())
        .collect()
}

/// Filter `rows` by `fixed` cells and active implicit joins against `reading`, returning kept rows
/// and applied `(column, value)` join filters. Shared by completion offering and `ruled_out`.
pub(crate) fn filter_table_rows<'t>(
    rows: &'t Table,
    fixed_cols: &[FixedColumn],
    own_key: Option<&str>,
    scope_keys: &[String],
    reading: &[BoundVal],
    column: &str,
) -> (Vec<&'t [String]>, Vec<(String, String)>) {
    let mut kept: Vec<&[String]> = rows
        .rows()
        .filter(|row| {
            fixed_cols
                .iter()
                .all(|f| rows.cell(row, &f.column.item) == Some(f.value.item.as_str()))
        })
        .collect();
    let own = own_key.map(|k| k.trim_start_matches(['-', '+', '/']));
    let mut filters = Vec::new();
    for join_key in scope_keys
        .iter()
        .map(String::as_str)
        .filter(|&k| Some(k) != own && k != column && rows.column(k).is_some())
    {
        let values = values_for_join(reading, join_key);
        if !values.is_empty() {
            kept.retain(|row| {
                rows.cell(row, join_key)
                    .is_some_and(|c| values.contains(&c))
            });
            filters.extend(
                values
                    .iter()
                    .map(|v| (join_key.to_owned(), (*v).to_owned())),
            );
        }
    }
    (kept, filters)
}

#[derive(Debug, Clone, Default)]
struct Outer {
    given: Vec<Given>,
    labels: Vec<Label>,
    first_word: Option<usize>,
}

pub(crate) fn command_start(cand: &Candidate, hole: HoleId, cursor: usize) -> usize {
    cand.readings
        .iter()
        .map(|reading| {
            let mut start = cursor;
            while start > 0
                && reading
                    .bindings
                    .iter()
                    .any(|b| b.hole == hole && b.atom == start - 1)
            {
                start -= 1;
            }
            start
        })
        .max()
        .unwrap_or(cursor)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Label {
    ledger: String,
    op: LedgerOp,
    value: String,
}

fn labels_of<'t>(
    catalog: &dyn Catalog,
    compiled: &Compiled,
    bindings: &[Binding],
    text: impl Fn(&Binding) -> Option<&'t str>,
) -> Vec<Label> {
    bindings
        .iter()
        .filter(|b| compiled.hole(b.hole).is_ledger)
        .filter_map(
            |b| match shape_and_completion(catalog, &compiled.hole(b.hole).shape).1 {
                Some(Completion::Ledger(l)) => Some(Label {
                    ledger: l.name.item.clone(),
                    op: l.op,
                    value: text(b)?.to_owned(),
                }),
                _ => None,
            },
        )
        .collect()
}

fn pairs<'t>(
    compiled: &Compiled,
    bindings: &[Binding],
    text: impl Fn(&Binding) -> Option<&'t str>,
) -> Given {
    bindings
        .iter()
        .filter(|b| !b.range.is_empty())
        .filter_map(|b| Some(BoundVal::value(compiled.hole(b.hole).key()?, text(b)?)))
        .collect()
}

fn emit_parsed<'t>(
    catalog: &dyn Catalog,
    compiled: &Compiled,
    input: Input<'t>,
    read: &dyn Fn(&Binding) -> Option<&'t str>,
    given: &mut Option<&mut Given>,
    labels: &mut Option<&mut Vec<Label>>,
) {
    if let Ok(parse) = compiled.parse(input, None)
        && let Some(reading) = parse.readings.first()
    {
        if let Some(out) = given.as_deref_mut() {
            out.extend(pairs(compiled, &reading.bindings, read));
        }
        if let Some(out) = labels.as_deref_mut() {
            out.extend(labels_of(catalog, compiled, &reading.bindings, read));
        }
    }
}

fn in_cursor_instance(compiled: &Compiled, cand: &Candidate, bindings: &[Binding]) -> Vec<Binding> {
    let at = cand.replace.start;
    let others: Vec<&Binding> = bindings
        .iter()
        .filter(|b| {
            compiled.hole(b.hole).instance
                && (b.atom != cand.atom || !(b.range.start..=b.range.end).contains(&at))
        })
        .collect();
    bindings
        .iter()
        .filter(|b| {
            !others.iter().any(|it| {
                it.atom == b.atom && it.range.start <= b.range.start && b.range.end <= it.range.end
            })
        })
        .cloned()
        .collect()
}

/// Shared emission of `Expect::Flag` and `Expect::Literal` candidates from an Earley [`Parse`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn offer_parse_flags_and_literals(
    compiled: &Compiled,
    parse: &Parse,
    atom: &Atom<'_>,
    word: &str,
    base: usize,
    at: usize,
    still_in_hole: bool,
    mark_fallback: bool,
    dash_only: bool,
    section: &mut Section,
) -> bool {
    let at = word.floor_char_boundary(at.min(word.len()));
    let mut empty_lit = false;
    for cand in &parse.candidates {
        let range = base + cand.replace.start..base + cand.replace.end;
        let start = word.floor_char_boundary(range.start.min(word.len()));
        let typed = word.get(start..at.max(start)).unwrap_or("");
        let rep = sub_range(atom, range.clone());
        match &cand.expect {
            Expect::Literal(text)
                if typed == text
                    || (still_in_hole && range.is_empty())
                    || (dash_only && !text.starts_with('-')) => {}
            Expect::Literal(text) => {
                if !section
                    .offers
                    .iter()
                    .any(|o| &o.value == text && o.replace == rep)
                {
                    empty_lit |= range.is_empty();
                    push_offer(section, atom, &range, text, None, Part::Value);
                    if range.is_empty()
                        && mark_fallback
                        && let Some(o) = section.offers.last_mut()
                    {
                        o.fallback_literal = true;
                    }
                }
            }
            Expect::Flag(flag) => {
                let f = compiled.flag(*flag);
                if !section
                    .offers
                    .iter()
                    .any(|o| o.value == f.spelling && o.replace == rep)
                {
                    push_grouped_offer(
                        section,
                        atom,
                        &range,
                        &f.spelling,
                        f.description.clone(),
                        Part::OptionName,
                        f.group_title.clone(),
                    );
                }
            }
            Expect::Hole(_) => {}
        }
    }
    empty_lit
}

impl Call<'_, '_> {
    pub(crate) fn word(&self) -> &str {
        self.words[self.hole].unwrap_or("")
    }
    pub(crate) fn operand_run(&self, slot: usize, atom: usize) -> Range<usize> {
        operand_run_of(self.scan, slot, atom)
    }

    fn typed(&self, range: &Range<usize>, at: usize) -> &str {
        let word = self.word();
        let start = word.floor_char_boundary(range.start.min(word.len()));
        word.get(start..word.floor_char_boundary(at.clamp(start, range.end.min(word.len()))))
            .unwrap_or("")
    }

    fn fits_typed(&self, typed: &str, candidate: &str) -> bool {
        let atom = &self.atoms[self.hole];
        if atom.quoting == Quoting::Double && atom.inner.is_some() && typed.contains('\\') {
            (self.fits)(&unescape_double_quoted(typed), candidate)
        } else {
            (self.fits)(typed, candidate)
        }
    }

    pub(crate) fn declared(&self, catalog: &dyn Catalog) -> Given {
        let mut out = Given::new();
        collect_scan_bindings(
            self.view,
            self.atoms,
            self.words,
            self.scan,
            Some(self.hole),
            usize::MAX,
            Some(catalog),
            Some(&mut out),
            None,
        );
        out
    }

    fn available(&self, catalog: &dyn Catalog, ledger: &str, also: &[Label]) -> Vec<String> {
        let mut labels = Vec::new();
        collect_scan_bindings(
            self.view,
            self.atoms,
            self.words,
            self.scan,
            Some(self.hole),
            usize::MAX,
            Some(catalog),
            None,
            Some(&mut labels),
        );
        labels.extend_from_slice(also);
        let of = |op| {
            labels
                .iter()
                .filter(move |l| l.ledger == ledger && l.op == op)
        };
        let consumed: BTreeSet<&str> = of(LedgerOp::Consume).map(|l| l.value.as_str()).collect();
        let mut out = Vec::new();
        for label in of(LedgerOp::Declare) {
            if !consumed.contains(label.value.as_str()) && !out.contains(&label.value) {
                out.push(label.value.clone());
            }
        }
        out
    }
}

struct SlotQuery<'a> {
    owner_key: &'a [String],
    part: Part,
    shape: &'a SyntaxShape,
    bind_key: Option<&'a str>,
    scope_keys: &'a [String],
    given: &'a [Given],
    labels: &'a [Label],
    range: Range<usize>,
    typed: &'a str,
    skip: &'a BTreeSet<String>,
    hole_lexeme: Option<&'a Lexeme>,
    command_from: Option<usize>,
    /// Whether the hole is a part of a word, whose values are matched from the start of what is
    /// typed of it: a looser match could only run past the part (`backend:` is no `backend`).
    in_word: bool,
}

impl SlotQuery<'_> {
    fn fits(&self, cx: &Call<'_, '_>, candidate: &str) -> bool {
        if self.in_word {
            candidate.starts_with(self.typed)
        } else {
            cx.fits_typed(self.typed, candidate)
        }
    }
}

fn offer_words(
    cx: &Call<'_, '_>,
    section: &mut Section,
    q: &SlotQuery<'_>,
    items: impl IntoIterator<Item = (impl AsRef<str>, Option<String>)>,
    check_skip: bool,
) {
    let atom = &cx.atoms[cx.hole];
    for (cand, desc) in items {
        let s = cand.as_ref();
        if (!check_skip || !q.skip.contains(s)) && q.fits(cx, s) {
            push_offer(section, atom, &q.range, s, desc, q.part.clone());
        }
    }
    section.finish_offers();
}

impl Router<'_> {
    #[allow(clippy::too_many_arguments)]
    fn parse_and_answer<'t>(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        compiled: &Compiled,
        input: Input<'t>,
        cursor: Cursor<'_>,
        base: usize,
        at: usize,
        outer: &Outer,
        read: &dyn Fn(&Binding) -> Option<&'t str>,
        inline: bool,
        sections: &mut Vec<Section>,
    ) {
        match compiled.parse(input, Some(cursor)) {
            Ok(parse) => self.answer_parse(
                cx, owner_key, compiled, &parse, base, at, outer, read, inline, sections,
            ),
            Err(_) => sections.push(Section::opaque(
                owner_key.to_vec(),
                Part::Value,
                "sequence-overflow",
            )),
        }
    }

    pub(crate) fn answer_glued(
        &self,
        cx: &Call<'_, '_>,
        opt_idx: usize,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let (opt, word) = (&cx.view.options[opt_idx], cx.word());
        let compiled = Compiled::for_glued(self.catalog, &opt.flag, &cx.view.join_keys, true);
        let cursor = Cursor {
            at: word.floor_char_boundary(at.min(word.len())),
            offset: 0,
            fits: cx.fits,
        };
        self.parse_and_answer(
            cx,
            &cx.view.option_key(opt_idx),
            &compiled,
            Input::Chars(word),
            cursor,
            0,
            at,
            &Outer::default(),
            &|b| word.get(b.range.clone()),
            true,
            sections,
        );
    }

    pub(crate) fn answer_words(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        holes: &[ProtoHole],
        run: Range<usize>,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let (inline, start) = (words_are_inline(holes), run.start);
        let Some(rel_hole) = cx.hole.checked_sub(start) else {
            return;
        };
        let (compiled, tail) = (
            Compiled::for_words(self.catalog, holes, &cx.view.join_keys, inline),
            &cx.words[run],
        );
        let cursor = Cursor {
            at: rel_hole,
            offset: typed_in_hole,
            fits: cx.fits,
        };
        let read = |b: &Binding| tail.get(b.atom).copied().flatten()?.get(b.range.clone());
        let outer = Outer {
            first_word: Some(start),
            ..Outer::default()
        };
        self.parse_and_answer(
            cx,
            owner_key,
            &compiled,
            Input::Words(tail),
            cursor,
            0,
            typed_in_hole,
            &outer,
            &read,
            inline,
            sections,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_shape(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        shape: &SyntaxShape,
        slot_name: Option<&str>,
        bind_key: Option<&str>,
        range: Range<usize>,
        at: usize,
        part: Part,
        skip: &BTreeSet<String>,
        sections: &mut Vec<Section>,
    ) {
        if self.try_answer_argv_of(cx, shape, range.clone(), at, sections) {
            return;
        }
        if is_sequence_shape(self.catalog, shape) {
            let (inline, word) = (shape_is_inline(self.catalog, shape), cx.word());
            let c = Compiled::for_shape(
                self.catalog,
                shape,
                slot_name,
                &cx.view.join_keys,
                inline,
                Granularity::Chars,
            );
            let r_start = word.floor_char_boundary(range.start.min(word.len()));
            let r_end = word
                .floor_char_boundary(range.end.min(word.len()))
                .max(r_start);
            let text = &word[r_start..r_end];
            let cursor = Cursor {
                at: text.floor_char_boundary(at.clamp(r_start, r_end) - r_start),
                offset: 0,
                fits: cx.fits,
            };
            return self.parse_and_answer(
                cx,
                owner_key,
                &c,
                Input::Chars(text),
                cursor,
                r_start,
                at,
                &Outer::default(),
                &|b| text.get(b.range.clone()),
                inline,
                sections,
            );
        }
        let given = [cx.declared(self.catalog)];
        self.answer_leaf_slot(
            cx,
            SlotQuery {
                owner_key,
                part,
                shape,
                bind_key,
                scope_keys: &cx.view.join_keys,
                given: &given,
                labels: &[],
                range: range.clone(),
                typed: cx.typed(&range, at),
                skip,
                hole_lexeme: None,
                // A value that names a command in a word of its own or attached to its flag
                // (`--command=bash`) is that command's name; the words after it are the call's.
                command_from: Some(cx.hole),
                in_word: false,
            },
            sections,
        );
    }

    fn try_answer_argv_of(
        &self,
        cx: &Call<'_, '_>,
        shape: &SyntaxShape,
        range: Range<usize>,
        at: usize,
        sections: &mut Vec<Section>,
    ) -> bool {
        let Some((cmd, split)) = split_argv_spec(self.catalog, shape) else {
            return false;
        };
        if let Some((atoms, _, Some((hole, typed)))) = split_subword_argv(
            &cmd,
            &cx.atoms[cx.hole],
            range,
            split.as_deref().unwrap_or(","),
            Some(at),
            true,
        ) {
            self.route_call(&atoms, 0, hole, typed, cx.fits, cx.depth + 1, sections);
        }
        true
    }

    fn answer_leaf_slot(&self, cx: &Call<'_, '_>, q: SlotQuery<'_>, sections: &mut Vec<Section>) {
        if self.try_answer_argv_of(
            cx,
            q.shape,
            q.range.start..cx.word().len(),
            q.range.start + q.typed.len(),
            sections,
        ) {
            return;
        }
        if let Some(from) = q.command_from
            && let Some(cmd) = command_delegation(self.catalog, q.shape)
        {
            return self.answer_command_body(
                CommandBody {
                    key: q.owner_key.to_vec(),
                    part: q.part,
                    atoms: cx.atoms,
                    words: cx.words,
                    start: from,
                    hole: cx.hole,
                    hole_range: q.range,
                    typed_in_hole: q.typed.len(),
                    until: &cmd.until,
                    placeholder: cmd.placeholder.as_deref(),
                    subword_head: true,
                    fits: cx.fits,
                    depth: cx.depth,
                },
                sections,
            );
        }

        // A script in a word of its own (`bash -c 'git checkout `) is completed as the command
        // line it is, as the words of a rest are.
        if q.hole_lexeme.is_none()
            && q.range.start == 0
            && let Some(TailDelegation::Script { remote_dest: None }) =
                tail_delegation(self.catalog, q.shape)
        {
            return self.answer_script(
                q.owner_key.to_vec(),
                self.world,
                cx.atoms,
                cx.hole,
                cx.hole,
                q.typed.len(),
                cx.fits,
                cx.depth,
                sections,
            );
        }

        let is_hole = q.hole_lexeme.is_some();
        let replace = sub_range(&cx.atoms[cx.hole], q.range.clone());
        let files = |dirs: bool| Files {
            dirs,
            replace: replace.clone(),
            cwd: call_cwd(cx.view, cx.words, cx.scan, cx.hole, cx.inherited.cwd).map(str::to_owned),
        };
        let path_verdict = |dirs: bool| match self.world {
            World::Local => Verdict::Deferred(Deferred::Paths(files(dirs))),
            World::Named(_) => Verdict::Opaque("remote-path".into()),
        };
        let mut section = Section::new(
            q.owner_key.to_vec(),
            q.part.clone(),
            Some(replace.clone()),
            Verdict::Offered,
        );
        match leaf_domain(self.catalog, q.shape) {
            LeafDomain::Words(ws) => offer_words(
                cx,
                &mut section,
                &q,
                ws.into_iter().map(|w| (w, None)),
                true,
            ),
            LeafDomain::Command(decl_id) => {
                self.answer_provider_table(cx, &mut section, decl_id, None, &[], &q);
                // A provider that declines leaves the word to the shape it is declared with.
                if let Verdict::Deferred(Deferred::Custom { otherwise, .. }) = &mut section.verdict
                    && *self.world == World::Local
                {
                    let (base, _) = shape_and_completion(self.catalog, q.shape);
                    *otherwise = match base_domain(base) {
                        LeafDomain::Paths { dirs } => Some(files(dirs)),
                        LeafDomain::Any if !is_hole => Some(files(false)),
                        _ => None,
                    };
                }
                if !is_hole {
                    section.offers.iter_mut().for_each(|o| o.raw_custom = true);
                }
            }
            LeafDomain::Table(source) => {
                let col = source.column.as_ref().map(|c| c.item.as_str());
                match &source.table {
                    TableRef::Const(val) => match Table::from_value(val) {
                        Some(rows) => self.narrow_and_offer_table(
                            cx,
                            &mut section,
                            &rows,
                            "const",
                            col,
                            &source.fixed,
                            false,
                            &q,
                        ),
                        None => section.verdict = Verdict::Opaque("invalid-const-table".into()),
                    },
                    TableRef::Provider(id) => {
                        self.answer_provider_table(cx, &mut section, *id, col, &source.fixed, &q)
                    }
                    TableRef::Builtin(_) => {}
                }
            }
            LeafDomain::Paths { dirs } => section.verdict = path_verdict(dirs),
            LeafDomain::System { table, .. } => match self.catalog.system(table, self.world) {
                Some(items) => {
                    section.ordered |= matches!(table, BuiltinTable::Users | BuiltinTable::Signals);
                    offer_words(cx, &mut section, &q, items, true);
                }
                None => section.verdict = Verdict::Opaque(format!("system-unavailable:{table}")),
            },
            LeafDomain::Ledger(ledger) => match ledger.op {
                LedgerOp::Declare => section.verdict = Verdict::Text,
                LedgerOp::Available | LedgerOp::Consume => {
                    let avail = cx.available(self.catalog, &ledger.name.item, q.labels);
                    offer_words(
                        cx,
                        &mut section,
                        &q,
                        avail.into_iter().map(|w| (w, None)),
                        false,
                    );
                }
            },
            LeafDomain::Delegation => {
                let reason = if is_hole {
                    "unsupported-hole-domain"
                } else {
                    "word-view-in-scalar-slot"
                };
                section.verdict = Verdict::Opaque(reason.into());
            }
            LeafDomain::Any if !is_hole => section.verdict = path_verdict(false),
            _ if let Some(Lexeme::OneOf(ws)) = q.hole_lexeme => {
                offer_words(
                    cx,
                    &mut section,
                    &q,
                    ws.iter().map(|w| (w.as_str(), None)),
                    false,
                );
            }
            LeafDomain::Bool if !is_hole => offer_words(
                cx,
                &mut section,
                &q,
                [("true", None), ("false", None)],
                true,
            ),
            LeafDomain::Fallback { in_hole } if in_hole || !is_hole => {
                section.verdict = Verdict::Deferred(Deferred::Fallback);
            }
            // A value of a type that names no source is the user's to write, unless the command has
            // a completer of its own (`@complete`), which is asked instead.
            _ if !is_hole && cx.view.has_command_wide => {
                section.verdict = Verdict::Deferred(Deferred::Fallback)
            }
            _ => section.verdict = Verdict::Text,
        }
        sections.push(section);
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_parse<'t>(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        compiled: &Compiled,
        parse: &Parse,
        base: usize,
        at: usize,
        outer: &Outer,
        read: &dyn Fn(&Binding) -> Option<&'t str>,
        inline: bool,
        sections: &mut Vec<Section>,
    ) {
        let (word, atom) = (cx.word(), &cx.atoms[cx.hole]);
        let at = word.floor_char_boundary(at.min(word.len()));
        let mut literals = Section::new(owner_key.to_vec(), Part::Value, None, Verdict::Offered);
        let first = sections.len();
        let structured = parse.candidates.iter().any(|c| {
            c.nested.as_deref().is_some_and(|n| {
                n.candidates
                    .iter()
                    .flat_map(|i| &i.readings)
                    .chain(&n.readings)
                    .flat_map(|r| &r.bindings)
                    .any(|b| (1..at).contains(&b.range.end))
            })
        });

        let (mut still_in_hole, mut after_open_hole, mut exact_ranges) = (false, false, Vec::new());
        for cand in &parse.candidates {
            let Expect::Hole(hole) = cand.expect else {
                continue;
            };
            let def = compiled.hole(hole);
            if structured && command_delegation(self.catalog, &def.shape).is_some() {
                continue;
            }
            let range = base + cand.replace.start..base + cand.replace.end;
            let start = word.floor_char_boundary(range.start.min(word.len()));
            let typed = word.get(start..at.max(start)).unwrap_or("");
            let hole_inline = inline && def.inline;
            let given = self.readings_given(
                compiled,
                cand,
                read,
                &outer.given,
                hole_inline.then(|| cx.declared(self.catalog)),
            );
            let mut labels = outer.labels.clone();
            if let Some(reading) = cand.readings.first() {
                labels.extend(labels_of(self.catalog, compiled, &reading.bindings, read));
            }
            // What the word already gave this hole, as the items of a list, isn't offered again.
            let given_here: BTreeSet<String> = (cand.readings.first().into_iter())
                .flat_map(|r| &r.bindings)
                .filter(|b| b.hole == hole && b.range.end <= cand.replace.start)
                .filter_map(|b| read(b).map(str::to_owned))
                .collect();
            let before_len = sections.len();
            match &cand.nested {
                Some(nested) => {
                    let inner_inline = hole_inline
                        && matches!(def.lexeme, Lexeme::Seq(sub) if compiled.sub_is_inline(sub));
                    let next_outer = Outer {
                        given,
                        labels,
                        first_word: None,
                    };
                    self.answer_parse(
                        cx,
                        owner_key,
                        compiled,
                        nested,
                        0,
                        at,
                        &next_outer,
                        &|b| word.get(b.range.clone()),
                        inner_inline,
                        sections,
                    );
                }
                None => {
                    let from = outer
                        .first_word
                        .map_or(cx.hole, |f| f + command_start(cand, hole, cx.hole - f));
                    self.answer_leaf_slot(
                        cx,
                        SlotQuery {
                            owner_key,
                            part: Part::Capture(def.key().unwrap_or("_").to_owned()),
                            shape: &def.shape,
                            bind_key: def.key(),
                            scope_keys: &def.scope_keys,
                            given: &given,
                            labels: &labels,
                            range,
                            typed,
                            skip: &given_here,
                            hole_lexeme: Some(&def.lexeme),
                            command_from: Some(from),
                            in_word: outer.first_word.is_none(),
                        },
                        sections,
                    );
                }
            }
            for (offset, sec) in sections[before_len..].iter().enumerate() {
                let exact_only = !typed.is_empty()
                    && !sec.offers.is_empty()
                    && sec.offers.iter().all(|o| o.value == typed)
                    && matches!(sec.verdict, Verdict::Offered);
                let answered = !sec.offers.is_empty()
                    || sec.delegated
                    || matches!(
                        sec.verdict,
                        Verdict::Deferred(
                            Deferred::Paths(_)
                                | Deferred::CommandLine { .. }
                                | Deferred::Custom { .. }
                        )
                    );
                // In a word, a hole nothing is typed of yet stands beside a literal that may
                // begin the word instead (`string@[a b] | ["x=" text]`): both are offered. Where
                // the hole is typed, or is a word of its own, what it offers comes first.
                let beside = typed.is_empty() && outer.first_word.is_none();
                if exact_only {
                    exact_ranges.push((before_len + offset, typed.to_owned()));
                } else if answered && !beside {
                    still_in_hole = true;
                } else if !answered && !typed.is_empty() {
                    after_open_hole = true;
                }
            }
        }

        let empty_lit = offer_parse_flags_and_literals(
            compiled,
            parse,
            atom,
            word,
            base,
            at,
            still_in_hole,
            after_open_hole && exact_ranges.is_empty(),
            // A word that begins as an option goes on as one: free text that happens to read
            // it is not a reason to offer what follows free text.
            base == 0 && word.starts_with('-'),
            &mut literals,
        );
        if empty_lit && !still_in_hole {
            for (sec_idx, exact) in exact_ranges {
                if let Some(sec) = sections.get_mut(sec_idx) {
                    sec.offers.retain(|o| o.value != exact);
                }
            }
        }
        if !literals.offers.is_empty() {
            literals.replace = literals.offers.first().map(|o| o.replace.clone());
            sections.insert(first, literals);
        } else if sections.len() == first {
            literals.verdict = Verdict::Empty("no-match");
            sections.push(literals);
        }
    }

    fn readings_given<'t>(
        &self,
        compiled: &Compiled,
        cand: &Candidate,
        read: &dyn Fn(&Binding) -> Option<&'t str>,
        outer: &[Given],
        declared: Option<Given>,
    ) -> Vec<Given> {
        let inner: Vec<Given> = if cand.readings.is_empty() {
            vec![Given::new()]
        } else {
            cand.readings
                .iter()
                .map(|r| {
                    pairs(
                        compiled,
                        &in_cursor_instance(compiled, cand, &r.bindings),
                        read,
                    )
                })
                .collect()
        };
        let alone = [Given::new()];
        let outer = if outer.is_empty() { &alone[..] } else { outer };
        let mut out = Vec::with_capacity(inner.len() * outer.len());
        for i in &inner {
            for o in outer {
                let mut given = i.clone();
                given.extend_from_slice(o);
                given.extend(declared.iter().flatten().cloned());
                if !out.contains(&given) {
                    out.push(given);
                }
            }
        }
        out
    }

    fn answer_provider_table(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        decl_id: DeclId,
        column: Option<&str>,
        fixed: &[FixedColumn],
        q: &SlotQuery<'_>,
    ) {
        let declared = cx.declared(self.catalog);
        let reading = q.given.first().map_or(&[][..], Vec::as_slice);
        let params: Vec<(String, Vec<String>)> = provider_params(self.catalog, decl_id)
            .iter()
            .filter_map(|p| {
                let vals = [reading, &declared, cx.inherited.values]
                    .into_iter()
                    .map(|from| values_for_param(from, p))
                    .find(|v| !v.is_empty())?;
                Some((
                    p.name.clone(),
                    vals.into_iter().map(str::to_owned).collect(),
                ))
            })
            .collect();

        let name = provider_name(self.catalog, decl_id);
        let mut asked = Asked::at(cx.atoms, cx.hole, q.range.clone(), q.typed);
        asked.cwd = call_cwd(cx.view, cx.words, cx.scan, cx.hole, cx.inherited.cwd);
        // A provider is asked for a value, which is the last that the scan reads of a word.
        asked.site = cx.site(cx.scan.of_atom(cx.hole).last());
        let Some(provided) = self.catalog.provide_table(decl_id, &params, &asked) else {
            section.verdict = Verdict::Empty("unavailable");
            return;
        };
        section.witness = Some(Witness {
            relation: name.clone(),
            status: provided.freshness.to_string(),
        });
        // Where no column of it is read, an answer that says how it is offered is offered so.
        if column.is_none()
            && let Some(answer) = provided.envelope
        {
            section.verdict = Verdict::Deferred(Deferred::Custom {
                provider: decl_id,
                answer,
                freshness: provided.freshness,
                otherwise: None,
            });
            return;
        }
        if provided.freshness == Freshness::Refreshing && provided.table.rows().is_empty() {
            (section.loading, section.verdict) = (true, Verdict::Empty("refreshing"));
            return;
        }
        let narrows = provider_narrows(self.catalog, decl_id);
        // An answer that says its rows are in order (`options: {sort: false}`) keeps it where a
        // column of it is read, as it does where the answer is offered as it is.
        section.ordered = provided.envelope.as_deref().is_some_and(keeps_order);
        self.narrow_and_offer_table(
            cx,
            section,
            &provided.table,
            &name,
            column,
            fixed,
            narrows,
            q,
        );
        section.loading |= provided.freshness == Freshness::Refreshing && section.offers.is_empty();
        if narrows {
            section
                .offers
                .iter_mut()
                .for_each(|o| o.pre_filtered = true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn narrow_and_offer_table(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        rows: &Table,
        source: &str,
        explicit_column: Option<&str>,
        fixed_cols: &[FixedColumn],
        narrows: bool,
        q: &SlotQuery<'_>,
    ) {
        if rows.rows().is_empty() {
            return section.verdict = Verdict::Empty("empty");
        }
        let Some(column) = rows.resolve_column(explicit_column, q.bind_key) else {
            return section.verdict = Verdict::Opaque(format!("no-column:{source}"));
        };
        let atom = &cx.atoms[cx.hole];
        let (mut offered, mut narrowed_away) = (BTreeSet::new(), false);
        for reading in q.given {
            let (kept, filters) =
                filter_table_rows(rows, fixed_cols, q.bind_key, q.scope_keys, reading, column);
            if !filters.is_empty() {
                let note = Note::Joined {
                    source: source.to_owned(),
                    column: column.to_owned(),
                    filters,
                    rows: kept.len(),
                };
                if !section.notes.contains(&note) {
                    section.notes.push(note);
                }
                narrowed_away |= kept.is_empty();
            }
            for row in kept {
                let Some(value) = rows.cell(row, column) else {
                    continue;
                };
                if !q.skip.contains(value)
                    && (narrows || q.fits(cx, value))
                    && offered.insert(value.to_owned())
                {
                    let desc = (column != "description")
                        .then(|| rows.cell(row, "description"))
                        .flatten()
                        .map(str::to_owned);
                    push_offer(section, atom, &q.range, value, desc, q.part.clone());
                }
            }
        }
        if !narrows
            && !section.ordered
            && section.offers.len() > 1
            && (section.offers.iter())
                .all(|o| is_version_like(&o.value) || o.value.parse::<u64>().is_ok())
        {
            section
                .offers
                .sort_by(|a, b| natural_version_cmp(&a.value, &b.value));
            section.ordered = true;
        }
        if section.offers.is_empty() {
            section.verdict = Verdict::Empty(if narrowed_away {
                "join-empty"
            } else {
                "no-match"
            });
        }
    }
}

/// Whether a completer's answer says to offer its rows in its own order: `options: {sort: false}`.
fn keeps_order(answer: &Value) -> bool {
    let Value::Record { val, .. } = answer else {
        return false;
    };
    matches!(
        val.get("options"),
        Some(Value::Record { val: options, .. })
            if matches!(options.get("sort"), Some(Value::Bool { val: false, .. }))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Provided,
        test_support::{
            TestCatalog, bare_atoms, extern_decl, hole_el, list_shape, lit_el, opt_el, prefix_fits,
            seq_shape, sp, spread_el, star_grp, switch_el, table_shape,
        },
    };
    use nu_protocol::{ExternRule, GlobalFlags, RoutePart, RuleKind, Signature, Span};

    #[test]
    fn natural_version_cmp_orders_numeric_runs_and_satisfies_strict_total_order_axioms() {
        let mut versions = vec![
            "0.101.0",
            "0.10.0",
            "1.0.0",
            "0.100.0",
            "1.0.0-rc.2",
            "1.0.0-alpha",
            "1.0.0-rc.10",
            "1.0.0-beta",
            "1.0.0-alpha.1",
        ];
        versions.sort_by(|a, b| natural_version_cmp(a, b));
        assert_eq!(
            versions,
            [
                "0.10.0",
                "0.100.0",
                "0.101.0",
                "1.0.0-alpha",
                "1.0.0-alpha.1",
                "1.0.0-beta",
                "1.0.0-rc.2",
                "1.0.0-rc.10",
                "1.0.0",
            ]
        );
        assert!(
            is_version_like("0.100.0")
                && is_version_like("v1.2.3-rc.1")
                && is_version_like("1.0.0+20130313")
        );
        assert!(
            !is_version_like("main")
                && !is_version_like("42")
                && !is_version_like("1.intro.md")
                && !is_version_like("2024-01-09")
        );

        let corpus = [
            "",
            "0",
            "00",
            "0.0.0",
            "0.10.0",
            "0.010.0",
            "v0.10.0",
            "V0.10.0",
            "0.100.0",
            "0.101.0",
            "1.0.0~alpha",
            "1.0.0~rc1",
            "1.0.0-0",
            "1.0.0-1",
            "1.0.0-01",
            "1.0.0-alpha",
            "1.0.0-ALPHA",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0-rc.2",
            "1.0.0-rc.10",
            "v1.0.0-rc1",
            "1.0.0",
            "v1.0.0",
            "01.0.0",
            "1.0.0+20130313",
            "1.0.0+20130313144700",
            "1.0.0+exp.sha.5114f85",
            "1.0.0-beta+exp.sha.5114f85",
            "1.0--",
            "1.0+a",
            "1-1-a",
            "1-1",
            "1~1-a",
            "2024-01-09",
            "2024-01-10",
            "2024.04",
            "main",
            "master",
            "develop",
            "HEAD",
            "release-2",
            "release-10",
            "🦀-1.0",
            "🦀-2.0",
            "héllo-1",
            "héllo-02",
            "v2.0.0+001",
        ];
        assert_eq!(corpus.len(), 52);
        for &a in &corpus {
            assert_eq!(natural_version_cmp(a, a), Ordering::Equal);
            for &b in &corpus {
                let (forward, backward) = (natural_version_cmp(a, b), natural_version_cmp(b, a));
                assert_eq!(
                    (forward, forward == Ordering::Equal),
                    (backward.reverse(), a == b)
                );
                for &c in &corpus {
                    if forward == Ordering::Less && natural_version_cmp(b, c) == Ordering::Less {
                        assert_eq!(natural_version_cmp(a, c), Ordering::Less);
                    }
                }
            }
        }
    }

    #[test]
    fn refreshing_ordered_utf8_quoted_subtokens_and_global_spread_rules() {
        let mut catalog = TestCatalog::default();
        let pid = DeclId::new(1);
        let refreshing = Provided {
            table: Arc::new(Table::default()),
            freshness: Freshness::Refreshing,
            envelope: None,
        };
        catalog
            .providers
            .insert(pid, (Arc::new(Signature::new("revs")), Some(refreshing)));
        let tool_el = hole_el(Some("rev"), table_shape(TableRef::Provider(pid)));
        catalog.push_decl("tool", extern_decl("tool", &["tool"], vec![tool_el]));
        catalog.set_system(BuiltinTable::Users, &["me", "root", "alice"]);
        catalog.set_system(BuiltinTable::Signals, &["TERM", "KILL", "ABRT"]);
        catalog.set_system(BuiltinTable::Groups, &["wheel", "staff"]);
        let ver_val = nu_protocol::Value::list(
            ["1.0.0", "0.10.0", "1.0.0-rc.2", "1.0.0-rc.10"]
                .into_iter()
                .map(nu_protocol::Value::test_string)
                .collect(),
            Span::unknown(),
        );
        catalog.push_decl(
            "pkg",
            extern_decl(
                "pkg",
                &["pkg"],
                vec![
                    opt_el(
                        "--ver",
                        None,
                        table_shape(TableRef::Const(Box::new(ver_val))),
                    ),
                    opt_el(
                        "--user",
                        None,
                        table_shape(TableRef::Builtin(BuiltinTable::Users)),
                    ),
                    opt_el(
                        "--sig",
                        None,
                        table_shape(TableRef::Builtin(BuiltinTable::Signals)),
                    ),
                    opt_el(
                        "--grp",
                        None,
                        table_shape(TableRef::Builtin(BuiltinTable::Groups)),
                    ),
                ],
            ),
        );

        let target_seq = seq_shape(vec![
            hole_el(Some("user"), list_shape(&["user", "admin"])),
            lit_el("@"),
            hole_el(Some("host"), list_shape(&["héllo", "héllo-prod"])),
            lit_el(":"),
            hole_el(Some("port"), list_shape(&["8080", "8443"])),
        ]);
        catalog.push_decl(
            "conn",
            extern_decl(
                "conn",
                &["conn"],
                vec![
                    opt_el(
                        "--opt",
                        None,
                        list_shape(&["val with 🦀", "val with 🦀 extra", "a\"b_ok"]),
                    ),
                    opt_el("--target", None, target_seq.clone()),
                    hole_el(Some("dest"), target_seq),
                ],
            ),
        );
        let fmt = catalog.add_type(
            1,
            "fmt-flags",
            seq_shape(vec![
                switch_el("--json", Some('j')),
                switch_el("--yaml", Some('y')),
            ]),
        );
        let mut parent = extern_decl("app", &["app"], vec![switch_el("--verbose", Some('v'))]);
        parent.readings[0].global = GlobalFlags::All;
        let mut sub = extern_decl(
            "app run",
            &["app", "run"],
            vec![
                spread_el(fmt),
                switch_el("--version", Some('v')),
                switch_el("--pretty", Some('p')),
                star_grp(vec![vec![switch_el("--tag", Some('t'))]]),
            ],
        );
        sub.readings[0].rules = vec![
            ExternRule {
                kind: RuleKind::AtMostOne,
                group: vec!["--json".into(), "--yaml".into(), "--tag".into()],
                needs: Vec::new(),
                label: "@at-most-one".into(),
                span: Span::unknown(),
            },
            ExternRule {
                kind: RuleKind::Requires,
                group: vec!["--pretty".into()],
                needs: vec!["-j".into()],
                label: "@requires".into(),
                span: Span::unknown(),
            },
        ];
        catalog.push_decl("app", parent);
        catalog.push_decl("app", sub);

        let router = Router {
            catalog: &catalog,
            world: &World::Local,
        };
        let ans = router.answer(&bare_atoms(&["tool", ""]), 1, 0, &prefix_fits);
        assert!(ans.sections[0].loading && ans.sections[0].verdict == Verdict::Empty("refreshing"));

        let ask = |f: &str| router.answer(&bare_atoms(&["pkg", f, ""]), 2, 0, &prefix_fits);
        let ver_sec = &ask("--ver").sections[0];
        let ver_vals: Vec<&str> = ver_sec.offers.iter().map(|o| o.value.as_str()).collect();
        assert!(ver_sec.ordered && ver_vals == ["0.10.0", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0"]);
        assert!(
            ask("--user").sections[0].ordered && ask("--user").sections[0].offers[0].value == "me"
        );
        assert!(
            ask("--sig").sections[0].ordered && ask("--sig").sections[0].offers[0].value == "TERM"
        );
        assert!(!ask("--grp").sections[0].ordered);

        for (line, cursor_from_end, pick, expected) in [
            ("conn user@héllo:80", 0usize, None, "conn user@héllo:8080"),
            (
                r#"conn --opt="val with 🦀""#,
                1,
                Some("val with 🦀 extra"),
                r#"conn --opt="val with 🦀 extra""#,
            ),
            (
                r#"conn --target="user@héllo:80""#,
                1,
                None,
                r#"conn --target="user@héllo:8080""#,
            ),
        ] {
            let word = &line[5..];
            let atoms = [Atom::bare("conn", 0..4), Atom::bare(word, 5..line.len())];
            let ans = router.answer(&atoms, 1, word.len() - cursor_from_end, &prefix_fits);
            let offer = pick.map_or(&ans.sections[0].offers[0], |v| {
                ans.sections[0]
                    .offers
                    .iter()
                    .find(|o| o.value == v)
                    .expect("picked")
            });
            assert_eq!(offer.splice_into(line), expected);
        }
        let line4 = r#"conn --opt "a\"b""#;
        let escaped = Atom {
            text: Some("a\"b"),
            spread: false,
            span: 11..17,
            inner: Some(12..16),
            quoting: Quoting::Double,
        };
        let ans4 = router.answer(
            &[
                Atom::bare("conn", 0..4),
                Atom::bare("--opt", 5..10),
                escaped,
            ],
            2,
            4,
            &prefix_fits,
        );
        assert_eq!(
            ans4.sections[0].offers[0].splice_into(line4),
            r#"conn --opt "a\"b_ok""#
        );
        let emoji = r#"conn --opt="val with 🦀""#;
        let emoji_atoms = [
            Atom::bare("conn", 0..4),
            Atom::bare(&emoji[5..], 5..emoji.len()),
        ];
        // A cursor inside the crab reads as one before it: what goes on from `val with ` is
        // offered, and spliced over the whole word.
        let mid_crab = router.answer(&emoji_atoms, 1, emoji[5..].len() - 3, &prefix_fits);
        let offered: Vec<_> = mid_crab.offers().map(|(_, o)| o.value.as_str()).collect();
        assert!(offered.contains(&"val with 🦀 extra"), "{offered:?}");

        let run_after =
            |f: &str| router.answer(&bare_atoms(&["app", "run", f, "--"]), 3, 2, &prefix_fits);
        let sec_j = &run_after("-j").sections[0];
        assert!(!sec_j.offers.iter().any(|o| o.value == "--json"));
        let yaml_blk = sec_j
            .offers
            .iter()
            .find(|o| o.value == "--yaml")
            .expect("yaml")
            .blocked_by
            .as_deref();
        assert_eq!(yaml_blk, Some("conflicts with --json"));
        assert_eq!(
            sec_j
                .offers
                .iter()
                .find(|o| o.value == "--pretty")
                .expect("pretty")
                .blocked_by,
            None
        );
        assert_eq!(
            run_after("-t").sections[0]
                .offers
                .iter()
                .find(|o| o.value == "--tag")
                .expect("tag")
                .blocked_by,
            None
        );
        let ans_v = run_after("-v");
        let opts_v: Vec<&str> = ans_v.sections[0]
            .offers
            .iter()
            .filter(|o| o.blocked_by.is_none())
            .map(|o| o.value.as_str())
            .collect();
        assert!(!opts_v.contains(&"--version") && opts_v.contains(&"--verbose"));

        // Short `-f=val` / `-xvp=val` scanning and flag-gated subcommand routing.
        catalog.push_decl(
            "srv",
            extern_decl(
                "srv",
                &["srv"],
                vec![
                    switch_el("--verbose", Some('v')),
                    opt_el("--port", Some('p'), list_shape(&["8080", "9090"])),
                ],
            ),
        );
        let router = Router {
            catalog: &catalog,
            world: &World::Local,
        };
        for (srv_word, cur_off) in [("-p=80", 5usize), ("-vp=80", 6), ("-p=", 3)] {
            let atoms = bare_atoms(&["srv", srv_word]);
            let ans = router.answer(&atoms, 1, cur_off, &prefix_fits);
            let vals: Vec<&str> = ans.offers().map(|(_, o)| o.value.as_str()).collect();
            assert!(vals.contains(&"8080"), "{srv_word}: {vals:?}");
        }

        catalog.push_decl(
            "gitx",
            extern_decl("gitx", &["gitx"], vec![switch_el("--bare", None)]),
        );
        let bare_init = ExternDecl::new(
            "gitx --bare init".into(),
            vec![
                RoutePart::Word(sp("gitx".into())),
                RoutePart::Flag {
                    flag: sp("--bare".into()),
                    value: None,
                },
                RoutePart::Word(sp("init".into())),
            ],
            vec![switch_el("--shared", None)],
        );
        catalog.push_decl("gitx", bare_init);
        let router = Router {
            catalog: &catalog,
            world: &World::Local,
        };

        let no_bare = router.answer(&bare_atoms(&["gitx", ""]), 1, 0, &prefix_fits);
        assert!(!no_bare.offers().any(|(_, o)| o.value == "init"));
        let with_bare = router.answer(&bare_atoms(&["gitx", "--bare", ""]), 2, 0, &prefix_fits);
        assert!(with_bare.offers().any(|(_, o)| o.value == "init"));
        let init_flags = router.answer(
            &bare_atoms(&["gitx", "--bare", "init", "--"]),
            3,
            2,
            &prefix_fits,
        );
        assert!(init_flags.offers().any(|(_, o)| o.value == "--shared"));
    }
}
