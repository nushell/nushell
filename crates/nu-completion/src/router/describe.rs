//! Syntax-only [`CallHelp`] signature inspection at the cursor and terminated command-body
//! (`-exec ... ;` / `--until` / `--placeholder`) expectations and completion helpers.

use super::{
    ActiveSlot, Atom, CallHelp, Inherited, Note, Part, ReadingHelp, Section, SlotSummary,
    SyntaxOnlyCatalog, TailDelegation, Verdict, argv_of_atoms, command_delegation, push_offer,
    route::{active_positionals, resolve_route, ruled_out},
    sub_range, tail_delegation, typed_prefix, unquoted_attached_range,
};
use crate::{
    call_view::{
        CallView, FormPart, PosKind, PosShape, PositionalView, effective_placeholder,
        format_shape_label, is_sequence_shape, parse_terminators, word_form,
    },
    earley::{Compiled, Cursor, Expect, Input},
    scan::{Kind, Scan, is_leader},
    values::Call,
};
use nu_protocol::{FlagValue, SyntaxShape};
use std::ops::Range;

pub(crate) fn last_terminated(
    words: &[Option<&str>],
    until: &[String],
    start: usize,
    hole: usize,
) -> Option<usize> {
    if until.is_empty() {
        return None;
    }
    let terms = parse_terminators(until);
    (start..hole)
        .rev()
        .find(|&i| words[i].is_some_and(|w| terms.iter().any(|t| t.ends(w, &words[start..i]))))
}

pub(crate) fn body_range(scan: &Scan, slot: usize, hole: usize, len: usize) -> Range<usize> {
    let is_body = |i: usize| scan.of_atom(i).any(|e| e.kind == Kind::Body { slot });
    let start = (0..hole)
        .rev()
        .take_while(|&i| is_body(i))
        .last()
        .unwrap_or(hole);
    start..(hole..len).find(|&i| !is_body(i)).unwrap_or(len)
}

fn body_expectations(
    until: &[String],
    placeholder: Option<&str>,
    body_words: &[Option<&str>],
) -> Vec<(String, bool)> {
    let ph = effective_placeholder(until, placeholder);
    let has_ph = ph.as_deref().is_some_and(|p| body_words.contains(&Some(p)));
    let terms: Vec<(String, bool)> = parse_terminators(until)
        .into_iter()
        .filter(|t| t.may_follow(body_words))
        .map(|t| (t.word, false))
        .collect();
    let ph_vec: Vec<(String, bool)> = ph.into_iter().map(|p| (p, true)).collect();
    let ordered = if has_ph {
        terms.into_iter().chain(ph_vec)
    } else {
        ph_vec.into_iter().chain(terms)
    };
    let mut out: Vec<(String, bool)> = Vec::new();
    for (w, is_ph) in ordered {
        if !out.iter().any(|(x, _)| x == &w) {
            out.push((w, is_ph));
        }
    }
    out
}

pub(crate) fn placeholder_due(
    until: &[String],
    placeholder: Option<&str>,
    body_words: &[Option<&str>],
) -> bool {
    effective_placeholder(until, placeholder).is_some_and(|ph| {
        body_words
            .iter()
            .skip(1)
            .all(|w| w.is_some_and(|w| w != ph))
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_body_terminators(
    key: Vec<String>,
    until: &[String],
    placeholder: Option<&str>,
    body_words: &[Option<&str>],
    atom: &Atom<'_>,
    range: Range<usize>,
    typed: &str,
    fits: &dyn Fn(&str, &str) -> bool,
    sections: &mut Vec<Section>,
) {
    let mut tsec = Section::new(
        key,
        Part::Terminator,
        Some(sub_range(atom, range.clone())),
        Verdict::Offered,
    );
    let ph_due = typed.is_empty() && placeholder_due(until, placeholder, body_words);
    for (word, is_ph) in body_expectations(until, placeholder, body_words) {
        if (!ph_due || is_ph) && fits(typed, &word) {
            let (desc, part) = if is_ph {
                (
                    (word == "{}").then(|| "matched path placeholder".to_owned()),
                    Part::Value,
                )
            } else {
                (None, Part::Terminator)
            };
            push_offer(&mut tsec, atom, &range, &word, desc, part);
        }
    }
    if !tsec.offers.is_empty() {
        sections.push(tsec);
    }
}

pub(super) fn describe_call(
    catalog: &SyntaxOnlyCatalog<'_>,
    atoms: &[Atom<'_>],
    base: usize,
    hole: usize,
    typed_in_hole: usize,
    depth: usize,
) -> Option<CallHelp> {
    resolve_route(
        catalog,
        atoms,
        base,
        hole,
        None,
        depth,
        false,
        &mut |atoms, words, route, hole, depth| {
            let fits_all = |_: &str, _: &str| true;
            let inherited = Inherited {
                cwd: route.root_cwd,
                values: &route.ancestors,
            };
            let check_alive = route.readings.len() > 1;
            let value = words[hole].unwrap_or("");
            let at = value.floor_char_boundary(typed_in_hole.min(value.len()));
            let (mut evaluated, mut strays) = (Vec::new(), Vec::new());
            for r in &route.readings {
                let call = Call {
                    view: &r.view,
                    atoms,
                    words,
                    scan: &r.scan,
                    hole,
                    fits: &fits_all,
                    inherited,
                    keyed: &[],
                    depth,
                };
                let alive = !check_alive || ruled_out(&call, catalog).is_none();
                if let Some(delegated) =
                    describe_delegated(catalog, &call, value, at, typed_in_hole)
                {
                    return delegated;
                }
                evaluated.push((
                    describe_reading(catalog, &r.view, words, &r.scan, hole, at, &route.selectors),
                    alive,
                ));
                strays.push(
                    r.scan
                        .events
                        .iter()
                        .filter(|ev| ev.atom != hole)
                        .find_map(|ev| {
                            let word = words[ev.atom]?.to_owned();
                            match ev.kind {
                                Kind::Unknown => {
                                    Some(ActiveSlot::Unexpected { word, option: true })
                                }
                                Kind::Positional { slot: None } => Some(ActiveSlot::Unexpected {
                                    word,
                                    option: false,
                                }),
                                _ => None,
                            }
                        }),
                );
            }

            if let Some(Some(stray)) = strays.first()
                && strays.iter().all(Option::is_some)
            {
                return CallHelp {
                    route: route.route_key,
                    readings: vec![ReadingHelp {
                        active: stray.clone(),
                        remaining: Vec::new(),
                        description: String::new(),
                    }],
                };
            }

            let any_alive = evaluated.iter().any(|(_, alive)| *alive);
            let mut readings: Vec<ReadingHelp> = evaluated
                .into_iter()
                .filter(|(_, alive)| *alive || !any_alive)
                .map(|(h, _)| h)
                .collect();
            readings.dedup();
            if readings
                .iter()
                .any(|r| !matches!(r.active, ActiveSlot::None))
            {
                readings.retain(|r| !matches!(r.active, ActiveSlot::None));
            }
            if readings.is_empty()
                && let Some(sub) = subcommand_slot(&route.selectors, "")
            {
                readings.push(ReadingHelp {
                    active: sub,
                    remaining: Vec::new(),
                    description: String::new(),
                });
            }
            CallHelp {
                route: route.route_key,
                readings,
            }
        },
    )
}

fn subcommand_slot(selectors: &[(String, Option<String>)], prefix: &str) -> Option<ActiveSlot> {
    let choices: Vec<String> = selectors
        .iter()
        .filter(|(s, _)| prefix.is_empty() || s.starts_with(prefix))
        .map(|(s, _)| s.clone())
        .collect();
    (!choices.is_empty()).then_some(ActiveSlot::Subcommand { choices })
}

fn describe_delegated(
    catalog: &SyntaxOnlyCatalog<'_>,
    cx: &Call<'_, '_>,
    value: &str,
    at: usize,
    typed_in_hole: usize,
) -> Option<CallHelp> {
    match cx.scan.at(cx.hole, at)?.kind {
        Kind::Tail { slot } if !(is_leader(cx.view, value) && cx.scan.options_allowed_at_hole) => {
            let start = cx.scan.tail_start()?;
            let pos = &cx.view.positionals[slot];
            match &pos.shape {
                PosShape::Single(shape) => match tail_delegation(catalog, shape)? {
                    TailDelegation::Command(_) if cx.hole > start => describe_call(
                        catalog,
                        cx.atoms,
                        start,
                        cx.hole,
                        typed_in_hole,
                        cx.depth + 1,
                    ),
                    TailDelegation::ArgvWords(cmd) => {
                        let (syn, prefix) = argv_of_atoms(&cmd, &cx.atoms[start..]);
                        let offset = cx.hole.checked_sub(start)?;
                        (prefix > 0)
                            .then(|| {
                                describe_call(
                                    catalog,
                                    &syn,
                                    0,
                                    prefix + offset,
                                    typed_in_hole,
                                    cx.depth + 1,
                                )
                            })
                            .flatten()
                    }
                    _ => None,
                },
                PosShape::Words(holes) if cx.hole > start => {
                    describe_words_body(catalog, cx, holes, start, at, typed_in_hole, &pos.name)
                }
                _ => None,
            }
        }
        Kind::Body { slot } => {
            let opt = &cx.view.options[slot];
            let range = body_range(cx.scan, slot, cx.hole, cx.atoms.len());
            let cmd = opt
                .value_shape()
                .and_then(|s| command_delegation(catalog, s));
            let until = cmd.as_ref().map_or(&[][..], |c| c.until.as_slice());
            let placeholder = cmd.as_ref().and_then(|c| c.placeholder.as_deref());
            Some(describe_body_help(
                catalog,
                cx.view,
                &cx.atoms[..range.end],
                &cx.words[..range.end],
                range.start,
                cx.hole,
                typed_in_hole,
                cx.depth,
                opt.name.clone(),
                until,
                placeholder,
                opt.description.clone(),
            ))
        }
        _ => None,
    }
}

fn describe_words_body(
    catalog: &SyntaxOnlyCatalog<'_>,
    cx: &Call<'_, '_>,
    holes: &[nu_protocol::Hole],
    start: usize,
    at: usize,
    typed_in_hole: usize,
    fallback_slot: &str,
) -> Option<CallHelp> {
    let (tail, rel_hole) = (cx.words.get(start..)?, cx.hole.checked_sub(start)?);
    let compiled = Compiled::for_words(catalog, holes, &cx.view.join_keys, true);
    let fits = |typed: &str, cand: &str| cand.starts_with(typed);
    let parse = compiled
        .parse(
            Input::Words(tail),
            Some(Cursor {
                at: rel_hole,
                offset: at,
                fits: &fits,
            }),
        )
        .ok()?;
    for cand in &parse.candidates {
        if let Expect::Hole(hid) = cand.expect
            && let Some(cmd) = command_delegation(catalog, &compiled.hole(hid).shape)
        {
            let raw_start = start + crate::values::command_start(cand, hid, rel_hole);
            let cmd_start = last_terminated(cx.words, &cmd.until, raw_start, cx.hole)
                .map_or(raw_start, |i| i + 1);
            let flag = cmd_start
                .checked_sub(1)
                .filter(|&i| i >= start)
                .and_then(|i| cx.words.get(i).copied().flatten())
                .filter(|w| w.starts_with('-'));
            let desc = flag
                .and_then(|f| compiled.flag_description(f))
                .map(str::to_owned);
            let slot_name = flag
                .map(str::to_owned)
                .or_else(|| compiled.hole(hid).name.clone())
                .unwrap_or_else(|| fallback_slot.to_owned());
            return Some(describe_body_help(
                catalog,
                cx.view,
                cx.atoms,
                cx.words,
                cmd_start,
                cx.hole,
                typed_in_hole,
                cx.depth,
                slot_name,
                &cmd.until,
                cmd.placeholder.as_deref(),
                desc,
            ));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn describe_body_help(
    catalog: &SyntaxOnlyCatalog<'_>,
    view: &CallView,
    atoms: &[Atom<'_>],
    words: &[Option<&str>],
    cmd_start: usize,
    hole: usize,
    typed_in_hole: usize,
    depth: usize,
    slot_name: String,
    until: &[String],
    placeholder: Option<&str>,
    description: Option<String>,
) -> CallHelp {
    let reading_of = |active| ReadingHelp {
        active,
        remaining: Vec::new(),
        description: view.description.clone(),
    };
    if hole <= cmd_start {
        let active = ActiveSlot::Sequence {
            slot_name,
            shape: String::new(),
            expected: vec!["<command>".into()],
            form: Vec::new(),
            active: Vec::new(),
            description,
        };
        return CallHelp {
            route: view.route.clone(),
            readings: vec![reading_of(active)],
        };
    }
    let expected: Vec<String> = body_expectations(until, placeholder, &words[cmd_start..hole])
        .into_iter()
        .map(|(w, _)| w)
        .collect();
    let body_reading = (!expected.is_empty()).then(|| {
        reading_of(ActiveSlot::Body {
            slot_name,
            expected,
            description,
        })
    });
    if let Some(mut inner) =
        describe_call(catalog, atoms, cmd_start, hole, typed_in_hole, depth + 1)
    {
        if let Some(b) = body_reading
            && !inner.readings.contains(&b)
        {
            inner.readings.push(b);
        }
        return inner;
    }
    CallHelp {
        route: view.route.clone(),
        readings: vec![body_reading.unwrap_or_else(|| reading_of(ActiveSlot::Delegated))],
    }
}

fn summarize_pos(catalog: &SyntaxOnlyCatalog<'_>, p: &PositionalView) -> SlotSummary {
    let shape = match &p.shape {
        PosShape::Single(s) => format_shape_label(catalog, s),
        PosShape::Literal(w) => format!("\"{w}\""),
        PosShape::Words(holes) => holes
            .iter()
            .map(|h| format_shape_label(catalog, &h.shape))
            .collect::<Vec<_>>()
            .join(" "),
    };
    SlotSummary {
        name: p.name.clone(),
        shape,
        optional: p.kind == PosKind::Optional,
        rest: p.kind == PosKind::Rest,
        description: p.description.clone(),
    }
}

fn describe_reading(
    catalog: &SyntaxOnlyCatalog<'_>,
    view: &CallView,
    words: &[Option<&str>],
    scan: &Scan,
    hole: usize,
    at: usize,
    selectors: &[(String, Option<String>)],
) -> ReadingHelp {
    let seq_slot = |name: &str,
                    shape: String,
                    expected: Expected,
                    form: Vec<FormPart>,
                    desc: &Option<String>| ActiveSlot::Sequence {
        slot_name: name.to_owned(),
        shape,
        expected: expected.labels,
        form,
        active: expected.parts,
        description: desc.clone(),
    };
    let seq_for_shape =
        |shape: &SyntaxShape, word: &str, cursor: usize| -> Option<(Expected, Vec<FormPart>)> {
            if word.is_empty() || !is_sequence_shape(catalog, shape) {
                return None;
            }
            let c = Compiled::chars(catalog, shape, None, &view.join_keys);
            let exp = expected_in_parse(
                catalog,
                &c,
                Input::Chars(word),
                typed_prefix(word, cursor).len(),
                0,
            );
            (!exp.labels.is_empty()).then(|| (exp, word_form(catalog, shape).unwrap_or_default()))
        };
    let describe_pos = |pos: &PositionalView, value: &str| match &pos.shape {
        PosShape::Single(shape) if let Some((exp, form)) = seq_for_shape(shape, value, at) => {
            let label = format_shape_label(catalog, shape);
            seq_slot(&pos.name, label, exp, form, &pos.description)
        }
        _ => ActiveSlot::Positional(summarize_pos(catalog, pos)),
    };

    let (side_pos, taken) = active_positionals(view, scan, hole);
    let remaining_from = |from_idx: Option<usize>| -> Vec<SlotSummary> {
        let start = match from_idx {
            Some(idx) => side_pos
                .iter()
                .position(|&p| p == idx)
                .map_or(side_pos.len(), |i| i + 1),
            None => taken.min(side_pos.len()),
        };
        side_pos[start..]
            .iter()
            .map(|&p| summarize_pos(catalog, &view.positionals[p]))
            .collect()
    };

    let value = words[hole].unwrap_or("");
    let (active, remaining) = match scan.at(hole, at).map(|e| (e.kind, e.sub.clone())) {
        Some((kind @ (Kind::Operand { slot } | Kind::Attached { slot }), sub)) => {
            let opt = &view.options[slot];
            let (val_text, val_at) = if matches!(kind, Kind::Attached { .. }) {
                let (inner, _) = unquoted_attached_range(value, sub);
                (
                    value.get(inner.clone()).unwrap_or(""),
                    at.clamp(inner.start, inner.end) - inner.start,
                )
            } else {
                (value, at)
            };
            let active = if opt.is_glued() {
                let c = Compiled::for_glued(catalog, &opt.flag, &view.join_keys, true);
                let exp = expected_in_parse(
                    catalog,
                    &c,
                    Input::Chars(value),
                    typed_prefix(value, at).len(),
                    0,
                );
                seq_slot(&opt.name, String::new(), exp, Vec::new(), &opt.description)
            } else if let Some(shape) = opt.value_shape()
                && let Some((exp, form)) = seq_for_shape(shape, val_text, val_at)
            {
                let label = format_shape_label(catalog, shape);
                seq_slot(&opt.name, label, exp, form, &opt.description)
            } else {
                let shape = match &opt.flag.value {
                    FlagValue::Value(ty) | FlagValue::Variadic(ty) => {
                        format_shape_label(catalog, &ty.item)
                    }
                    FlagValue::Words(holes) => holes
                        .iter()
                        .map(|h| {
                            format!(
                                "{}: {}",
                                h.name.as_ref().map_or("_", |x| x.item.as_str()),
                                format_shape_label(catalog, &h.shape)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                    _ => String::new(),
                };
                ActiveSlot::FlagValue {
                    spelling: opt.name.clone(),
                    shape,
                    description: opt.description.clone(),
                    optional: opt.flag.optional.map(|o| o.item),
                }
            };
            (active, remaining_from(None))
        }
        Some((Kind::Positional { slot: Some(slot) }, _)) => {
            if is_leader(view, value) && scan.options_allowed_at_hole {
                (ActiveSlot::OptionName, remaining_from(None))
            } else if taken == 0 && selectors.iter().any(|(sel, _)| sel.starts_with(value)) {
                (
                    subcommand_slot(selectors, "").unwrap_or(ActiveSlot::None),
                    Vec::new(),
                )
            } else {
                (
                    describe_pos(&view.positionals[slot], value),
                    remaining_from(Some(slot)),
                )
            }
        }
        Some((Kind::Tail { slot }, _)) => {
            let pos = &view.positionals[slot];
            let active = match &pos.shape {
                PosShape::Words(holes) => {
                    let start = scan.tail_start().unwrap_or(hole);
                    let c = Compiled::for_words(catalog, holes, &view.join_keys, true);
                    let exp = expected_in_parse(
                        catalog,
                        &c,
                        Input::Words(&words[start..]),
                        hole - start,
                        at,
                    );
                    // The hole of the tail the word is in: the one whose flags it begins, or the
                    // first that is still to come.
                    let typed = typed_prefix(value, at);
                    let in_hole = (!typed.is_empty())
                        .then(|| exp.worded.first())
                        .flatten()
                        .or(exp.parts.iter().min())
                        .and_then(|&part| holes.get(part as usize));
                    let (name, shape) = in_hole.map_or_else(
                        || (pos.name.clone(), String::new()),
                        |h| {
                            let name = h.name.as_ref().map_or(&pos.name, |n| &n.item);
                            (name.clone(), format_shape_label(catalog, &h.shape))
                        },
                    );
                    let description = (exp.labels.len() == 1)
                        .then(|| exp.value_of.clone())
                        .flatten()
                        .or_else(|| {
                            in_hole
                                .and_then(|h| holes.iter().position(|x| std::ptr::eq(x, h)))
                                .and_then(|at| pos.hole_descriptions.get(at))
                                .filter(|d| !d.is_empty())
                                .cloned()
                        })
                        .or_else(|| pos.description.clone());
                    seq_slot(&name, shape, exp, Vec::new(), &description)
                }
                PosShape::Single(shape)
                    if matches!(
                        tail_delegation(catalog, shape),
                        Some(TailDelegation::Command(_) | TailDelegation::Script { .. })
                    ) && scan.tail_start().is_some_and(|start| hole > start) =>
                {
                    ActiveSlot::Delegated
                }
                _ => describe_pos(pos, value),
            };
            (active, Vec::new())
        }
        Some((Kind::Option { .. } | Kind::Name, _)) => {
            (ActiveSlot::OptionName, remaining_from(None))
        }
        _ => match subcommand_slot(selectors, value) {
            Some(sub) => (sub, remaining_from(None)),
            None => (ActiveSlot::None, Vec::new()),
        },
    };
    ReadingHelp {
        active,
        remaining,
        description: view.description.clone(),
    }
}

/// What a parse expects at the cursor.
#[derive(Default)]
struct Expected {
    /// A label for each candidate: `"@"`, `--long`, `<host: string>`, `-name <glob>`.
    labels: Vec<String>,
    /// The parts of the form the candidates are in (see [`crate::earley::CompiledHole::part`]).
    parts: Vec<u32>,
    /// The parts of the flags among them, which a word that is typed begins.
    worded: Vec<u32>,
    /// The description of the flag whose value comes next, when that is what comes next.
    value_of: Option<String>,
}

fn expected_in_parse(
    catalog: &SyntaxOnlyCatalog<'_>,
    compiled: &Compiled,
    input: Input<'_>,
    at: usize,
    offset: usize,
) -> Expected {
    let fits = |typed: &str, cand: &str| cand.starts_with(typed);
    let Ok(parse) = compiled.parse(
        input,
        Some(Cursor {
            at,
            offset,
            fits: &fits,
        }),
    ) else {
        return Expected::default();
    };
    let mut out = Expected::default();
    for cand in &parse.candidates {
        let (label, part) = match &cand.expect {
            Expect::Literal(lit) => (format!("\"{lit}\""), None),
            Expect::Flag(fid) => {
                let flag = compiled.flag(*fid);
                if let Some(part) = flag.part.filter(|p| !out.worded.contains(p)) {
                    out.worded.push(part);
                }
                (flag.spelling.clone(), flag.part)
            }
            Expect::Hole(hid) => {
                let h = compiled.hole(*hid);
                let shape = format_shape_label(catalog, &h.shape);
                let flag = compiled.flag_of_value(*hid);
                if let Some(description) = flag.and_then(|f| f.description.clone()) {
                    out.value_of = Some(description);
                }
                let label = match (flag, h.name.as_deref()) {
                    (Some(flag), _) => format!("{} <{shape}>", flag.spelling),
                    (None, Some(name)) if name != shape && !shape.is_empty() => {
                        format!("<{name}: {shape}>")
                    }
                    (None, Some(name)) => format!("<{name}>"),
                    (None, None) => format!("<{shape}>"),
                };
                (label, h.part)
            }
        };
        if !out.labels.contains(&label) {
            out.labels.push(label);
        }
        if let Some(part) = part.filter(|p| !out.parts.contains(p)) {
            out.parts.push(part);
        }
    }
    out
}

pub(super) fn merge_readings(answers: Vec<(Vec<Section>, bool)>, sections: &mut Vec<Section>) {
    let (of, any_alive) = (answers.len(), answers.iter().any(|(_, alive)| *alive));
    let has_offers = |own: &[Section]| {
        own.iter()
            .any(|s| s.offers.iter().any(|o| o.blocked_by.is_none()))
    };
    let joined_away = |own: &[Section]| {
        !has_offers(own)
            && own
                .iter()
                .any(|s| s.verdict == Verdict::Empty("join-empty"))
    };
    let pool: Vec<(usize, Vec<Section>)> = answers
        .into_iter()
        .enumerate()
        .filter(|(_, (_, alive))| *alive || !any_alive)
        .map(|(i, (own, _))| (i, own))
        .collect();
    let some_offer = pool.iter().any(|(_, own)| has_offers(own));
    let pool: Vec<_> = pool
        .into_iter()
        .filter(|(_, own)| !(some_offer && joined_away(own)))
        .collect();
    let labelled = pool.len() > 1;
    for (index, own) in pool {
        for mut s in own {
            let same = |o: &Section| {
                (
                    &o.owner,
                    &o.replace,
                    &o.offers,
                    &o.verdict,
                    &o.group_title,
                    o.loading,
                    o.ordered,
                ) == (
                    &s.owner,
                    &s.replace,
                    &s.offers,
                    &s.verdict,
                    &s.group_title,
                    s.loading,
                    s.ordered,
                )
            };
            if !sections.iter().any(same) {
                if labelled {
                    s.notes.push(Note::Reading {
                        index: index + 1,
                        of,
                    });
                }
                sections.push(s);
            }
        }
    }
}
