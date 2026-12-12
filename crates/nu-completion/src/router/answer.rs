//! Completion answering across routed readings: subcommands, options (including dimmed blocked
//! flags and spread group titles), positionals, tail delegation, and multi-reading merging.

use super::{
    Atom, Catalog, CommandBody, Deferred, Inherited, LeafDomain, MAX_JOINED_OPTIONS, Note, Offer,
    Part, Router, Section, TailDelegation, Verdict, argv_of_atoms, body_range, command_delegation,
    describe::{last_terminated, merge_readings},
    leaf_domain, provider_narrows,
    route::{
        active_positionals, bound_positional_value, is_written, resolve_route, route_label,
        ruled_out, written_options,
    },
    sub_range, tail_delegation, typed_prefix, unescape_double_quoted, unquoted_attached_range,
};
use crate::{
    call_view::{
        CallView, OptionArity, PosKind, PosShape, RuleView, is_sequence_shape, words_are_inline,
    },
    earley::{Compiled, Cursor, Input},
    scan::{
        Kind, Scan, argv_of_words_command, chars_viable, is_leader, is_leaders, spelling_of,
        starts_option,
    },
    script::{Quoting, encode_for_quoting, quote_word},
    values::{Call, offer_parse_flags_and_literals},
};
use nu_protocol::{RoutePart, TableRef};
use std::{borrow::Cow, collections::BTreeSet, ops::Range};

impl Router<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn route_call(
        &self,
        atoms: &[Atom<'_>],
        base: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        cwd: Option<&str>,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        resolve_route(
            self.catalog,
            atoms,
            base,
            hole,
            cwd,
            depth,
            true,
            &mut |atoms, words, route, hole, depth| {
                let typed = typed_prefix(words[hole].unwrap_or(""), typed_in_hole);
                let option_like = typed == "-"
                    || route
                        .readings
                        .iter()
                        .any(|r| starts_option(&r.view, typed) || is_leader(&r.view, typed));
                let selector_names: BTreeSet<String> =
                    route.selectors.iter().map(|(s, _)| s.clone()).collect();
                if !route.node_claims_hole && !route.selectors.is_empty() && !option_like {
                    let replace = atoms[hole].span.clone();
                    let mut section = Section::new(
                        route.route_key.clone(),
                        Part::Dispatch,
                        Some(replace.clone()),
                        Verdict::Offered,
                    );
                    for (sel, desc) in &route.selectors {
                        let aliases = route
                            .selector_aliases
                            .get(sel)
                            .map_or(&[][..], Vec::as_slice);
                        if fits(typed, sel) || aliases.iter().any(|a| fits(typed, a)) {
                            let shown = if aliases.is_empty() {
                                sel.clone()
                            } else {
                                format!("{sel} ({})", aliases.join(", "))
                            };
                            section.offers.push(Offer::new(
                                shown,
                                sel.clone(),
                                replace.clone(),
                                desc.clone(),
                                Part::Dispatch,
                            ));
                        }
                    }
                    if !section.offers.is_empty() {
                        sections.push(section);
                    }
                }

                let inherited = Inherited {
                    cwd: route.root_cwd,
                    values: &route.ancestors,
                };
                let check_alive = route.readings.len() > 1;
                let mut written = None;
                let answers = route
                    .readings
                    .iter()
                    .map(|r| {
                        let call = Call {
                            view: &r.view,
                            atoms,
                            words,
                            scan: &r.scan,
                            hole,
                            fits,
                            inherited,
                            keyed: &route.keyed,
                            depth,
                        };
                        let alive = !check_alive || ruled_out(&call, self.catalog).is_none();
                        let mut own = Vec::new();
                        self.answer_site(&call, typed_in_hole, &selector_names, &mut own);
                        for sec in &mut own {
                            sec.notes
                                .extend(r.opened.iter().map(|s| Note::Opened(route_label(s))));
                        }
                        if alive
                            && own.is_empty()
                            && written.is_none()
                            && is_written(&call, typed_in_hole)
                        {
                            written = Some(call);
                        }
                        (own, alive)
                    })
                    .collect();
                merge_readings(answers, sections);
                if sections.is_empty()
                    && let Some(call) = written
                {
                    let value = words[hole].unwrap_or("");
                    self.answer_options(
                        &call,
                        value.floor_char_boundary(typed_in_hole.min(value.len())),
                        sections,
                    );
                }
            },
        );
    }

    fn answer_options_and_value(&self, cx: &Call<'_, '_>, at: usize, sections: &mut Vec<Section>) {
        self.answer_options(cx, at, sections);
        self.answer_option_word_as_value(cx, at, sections);
    }

    fn answer_positional_slot(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        typed_in_hole: usize,
        selectors: &BTreeSet<String>,
        emit_empty: bool,
        sections: &mut Vec<Section>,
    ) {
        let value = cx.word();
        let at = value.floor_char_boundary(typed_in_hole.min(value.len()));
        let whole = 0..value.len();
        let pos = &cx.view.positionals[slot];
        let key = cx.view.positional_key(slot);
        match &pos.shape {
            PosShape::Literal(w) => {
                let matched = !selectors.contains(w) && (cx.fits)(typed_prefix(value, at), w);
                if matched || emit_empty {
                    let atom = &cx.atoms[cx.hole];
                    let mut sec = Section::new(
                        key,
                        Part::Positional,
                        Some(sub_range(atom, whole.clone())),
                        Verdict::Offered,
                    );
                    if matched {
                        push_offer(
                            &mut sec,
                            atom,
                            &whole,
                            w,
                            pos.description.clone(),
                            Part::Positional,
                        );
                    }
                    sec.finish_offers();
                    sections.push(sec);
                }
            }
            PosShape::Single(shape) => self.answer_shape(
                cx,
                &key,
                shape,
                Some(&pos.name),
                Some(pos.bind_key()),
                whole,
                at,
                Part::Positional,
                selectors,
                sections,
            ),
            PosShape::Words(holes) if emit_empty => {
                self.answer_words(
                    cx,
                    &key,
                    holes,
                    cx.hole..cx.words.len(),
                    typed_in_hole,
                    sections,
                );
            }
            PosShape::Words(_) => {}
        }
    }

    fn answer_site(
        &self,
        cx: &Call<'_, '_>,
        typed_in_hole: usize,
        selectors: &BTreeSet<String>,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole) = (cx.view, cx.atoms, cx.words, cx.scan, cx.hole);
        let value = words[hole].unwrap_or("");
        let at = value.floor_char_boundary(typed_in_hole.min(value.len()));
        let whole = 0..value.len();
        match scan.at(hole, at).map(|e| (e.kind, e.sub.clone())) {
            Some((Kind::Tail { slot }, _)) => {
                if is_leader(view, value) && scan.options_allowed_at_hole {
                    self.answer_options_and_value(cx, at, sections);
                } else {
                    self.answer_tail(cx, slot, typed_in_hole, sections);
                }
            }
            Some((Kind::Body { slot }, _)) => {
                let Some(cmd) = view
                    .options
                    .get(slot)
                    .and_then(|o| o.value_shape())
                    .and_then(|s| command_delegation(self.catalog, s))
                else {
                    return;
                };
                let range = body_range(scan, slot, hole, atoms.len());
                self.answer_command_body(
                    CommandBody {
                        key: view.option_key(slot),
                        part: Part::Value,
                        atoms: &atoms[..range.end],
                        words: &words[..range.end],
                        start: range.start,
                        hole,
                        hole_range: whole,
                        typed_in_hole,
                        until: &cmd.until,
                        placeholder: cmd.placeholder.as_deref(),
                        subword_head: false,
                        fits: cx.fits,
                        cwd: cx.cwd(),
                        depth: cx.depth,
                    },
                    sections,
                );
            }
            Some((Kind::Operand { slot }, _))
                if let Some(holes) = view.options[slot].word_holes() =>
            {
                self.answer_words(
                    cx,
                    &view.option_key(slot),
                    holes,
                    cx.operand_run(slot, hole),
                    typed_in_hole,
                    sections,
                );
                harvest_flag_values(cx, slot, whole, at, sections);
            }
            // A word that a flag spelled as a leader and a name (`"--<opt: T>"`) reads is as much
            // the start of any other option's name.
            Some((Kind::Attached { slot }, _))
                if view.options[slot].is_glued()
                    && is_leaders(view, &view.options[slot].leading) =>
            {
                self.answer_options(cx, at, sections)
            }
            // Each glued flag that may yet read the word answers: `+M<a>as` and `+M<b>mmc`
            // both read `+ME`, and `+MB<b>` may read `+M`.
            Some((Kind::Attached { slot }, sub)) if view.options[slot].is_glued() => {
                let typed = &value[..at];
                for (other, opt) in view.options.iter().enumerate() {
                    if other == slot
                        || (opt.is_glued()
                            && chars_viable(
                                &Compiled::for_glued(
                                    self.catalog,
                                    &opt.flag,
                                    &view.join_keys,
                                    true,
                                ),
                                typed,
                            ))
                    {
                        self.answer_glued(cx, other, at, sections);
                    }
                }
                harvest_flag_values(cx, slot, sub, at, sections);
            }
            Some((kind @ (Kind::Operand { slot } | Kind::Attached { slot }), sub)) => {
                if matches!(kind, Kind::Attached { .. })
                    && atoms[hole].quoting == Quoting::Bare
                    && let (inner_range, Some(qmeta)) = unquoted_attached_range(value, sub.clone())
                {
                    self.answer_quoted_attached(cx, slot, sub, inner_range, qmeta, at, sections);
                } else {
                    let range = if matches!(kind, Kind::Attached { .. }) {
                        sub
                    } else {
                        whole
                    };
                    self.offer_option_value(cx, slot, range, at, sections);
                }
            }
            Some((Kind::Positional { slot: Some(slot) }, _)) => {
                if is_leader(view, value) && scan.options_allowed_at_hole {
                    self.answer_options_and_value(cx, at, sections);
                } else {
                    let (active, _) = active_positionals(view, scan, hole);
                    let mut slots = vec![slot];
                    if let Some(mut idx) = active.iter().position(|&p| p == slot) {
                        while view.positionals[active[idx]].kind == PosKind::Optional
                            && active[idx + 1..]
                                .iter()
                                .any(|&p| view.positionals[p].kind == PosKind::Required)
                            && let Some(&next) = active
                                .get(idx + 1)
                                .filter(|&&n| view.positionals[n].kind != PosKind::Rest)
                        {
                            slots.push(next);
                            idx += 1;
                        }
                    }
                    for s in slots {
                        self.answer_positional_slot(
                            cx,
                            s,
                            typed_in_hole,
                            selectors,
                            true,
                            sections,
                        );
                    }
                }
            }
            Some((Kind::Positional { slot: None }, _))
                if (view.is_bare_empty() && selectors.is_empty()) || view.has_command_wide =>
            {
                sections.push(Section::new(
                    view.route.clone(),
                    Part::Positional,
                    Some(sub_range(&atoms[hole], whole)),
                    Verdict::Deferred(Deferred::Fallback),
                ));
            }
            // A word past the positionals the reading declares, where no subcommand goes, is one
            // of the options left, or nothing where options are over (`@options-first`, `--`).
            Some((Kind::Positional { slot: None }, _)) if selectors.is_empty() => {
                if scan.options_allowed_at_hole {
                    self.answer_options(cx, at, sections)
                } else {
                    sections.push(Section::new(
                        view.route.clone(),
                        Part::Positional,
                        None,
                        Verdict::Empty("no-positional-here"),
                    ))
                }
            }
            Some((Kind::Option { .. } | Kind::Name, _)) => {
                self.answer_options_and_value(cx, at, sections)
            }
            Some((Kind::Unproved, _)) if starts_option(view, value) => {
                self.answer_options_and_value(cx, at, sections)
            }
            Some((Kind::Unproved, _)) => {
                sections.push(Section::opaque(
                    view.route.clone(),
                    Part::Call,
                    "unproved-preceding-word",
                ));
            }
            _ => {}
        }
    }

    fn offer_option_value(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        range: Range<usize>,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let (key, opt) = (cx.view.option_key(slot), &cx.view.options[slot]);
        match opt.value_shape() {
            Some(shape) => self.answer_shape(
                cx,
                &key,
                shape,
                None,
                Some(&opt.bind_key()),
                range.clone(),
                at,
                Part::Value,
                &BTreeSet::new(),
                sections,
            ),
            None => sections.push(Section::new(
                key,
                Part::Value,
                Some(sub_range(&cx.atoms[cx.hole], range.clone())),
                Verdict::Deferred(Deferred::Fallback),
            )),
        }
        harvest_flag_values(cx, slot, range, at, sections);
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_quoted_attached(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        outer_sub: Range<usize>,
        inner_range: Range<usize>,
        quote_meta: (Quoting, char, bool),
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let (q, quote_char, closed) = quote_meta;
        let atom = &cx.atoms[cx.hole];
        let raw_inner = &cx.word()[inner_range.clone()];
        let raw_rel = at.clamp(inner_range.start, inner_range.end) - inner_range.start;
        let (outer_span, inner_span) = (sub_range(atom, outer_sub), sub_range(atom, inner_range));
        let escaped = q == Quoting::Double && raw_inner.contains('\\');
        let (local_text, local_at, local_inner) = if escaped {
            (
                unescape_double_quoted(raw_inner),
                unescape_double_quoted(&raw_inner[..raw_rel]).len(),
                None,
            )
        } else {
            (
                Cow::Borrowed(raw_inner),
                raw_rel,
                atom.inner.as_ref().map(|_| inner_span.clone()),
            )
        };

        let (mut local_atoms, mut local_words) = (cx.atoms.to_vec(), cx.words.to_vec());
        local_atoms[cx.hole] = Atom {
            text: Some(local_text.as_ref()),
            spread: atom.spread,
            span: outer_span,
            inner: local_inner,
            quoting: q,
        };
        local_words[cx.hole] = Some(local_text.as_ref());
        let local_cx = Call {
            atoms: &local_atoms,
            words: &local_words,
            ..*cx
        };
        let before_sec = sections.len();
        self.offer_option_value(&local_cx, slot, 0..local_text.len(), local_at, sections);
        if !escaped && !closed {
            for offer in sections[before_sec..]
                .iter_mut()
                .flat_map(|sec| &mut sec.offers)
            {
                if !matches!(offer.kind, Part::Capture(_)) && offer.replace == inner_span {
                    offer.insert.push(quote_char);
                }
            }
        }
    }

    fn answer_options(&self, cx: &Call<'_, '_>, at: usize, sections: &mut Vec<Section>) {
        let (view, atoms, scan, hole, fits) = (cx.view, cx.atoms, cx.scan, cx.hole, cx.fits);
        let value = atoms[hole].text.unwrap_or("");
        let name_end = spelling_of(value).len();
        let typed = typed_prefix(value, at.min(name_end));
        let replace = sub_range(&atoms[hole], 0..name_end);

        let mut written = written_options(scan, hole);
        // An option given before the subcommand, which the subcommand inherits, is given here too.
        for (idx, opt) in view.options.iter().enumerate() {
            if !written.contains(&idx)
                && cx.inherited.values.iter().any(|v| v.key == opt.bind_key())
            {
                written.push(idx);
            }
        }
        let standing = view.standing(&written);
        let mut section = Section::new(
            view.route.clone(),
            Part::OptionName,
            Some(replace.clone()),
            Verdict::Offered,
        );
        section.notes = standing
            .missing
            .iter()
            .map(|(r, g)| Note::MissingObligation(*r, g.iter().map(|s| (*s).to_owned()).collect()))
            .collect();

        let (mut valued, mut glued_at_leader) = (Vec::new(), Vec::new());
        for (idx, opt) in view.options.iter().enumerate() {
            if opt.once && written.contains(&idx) {
                section.notes.push(Note::AlreadyGiven(opt.name.clone()));
                continue;
            }
            let blocked_reason = opt_block_info(view, &written, idx).map(|(rule, other, msg)| {
                section.notes.push(Note::Blocked {
                    candidate: opt.name.clone(),
                    rule: rule.kind,
                    other,
                    label: rule.label.clone(),
                });
                msg
            });
            if blocked_reason.is_none()
                && opt.is_glued()
                && !typed.is_empty()
                && (typed == opt.leading
                    || (is_leaders(view, &opt.leading) && typed.starts_with(opt.leading.as_str())))
            {
                glued_at_leader.push(idx);
                continue;
            }
            let prefer_short = typed.len() > 1
                && typed.starts_with('-')
                && !typed.starts_with("--")
                && opt.short.as_deref().is_some_and(|s| s.starts_with(typed));
            let spellings = if prefer_short {
                [opt.short.as_deref(), Some(opt.leading.as_str())]
            } else {
                [Some(opt.leading.as_str()), opt.short.as_deref()]
            };
            // An alias (`--hf` of `--hotkey-file(--hf)`) is offered where only it fits.
            let aliases = (opt.flag.aliases.iter())
                .map(|alias| alias.item.as_str())
                .filter(|_| typed.len() > 1);
            let fitting = spellings.into_iter().flatten().chain(aliases).filter(|s| {
                if typed.starts_with("--") {
                    s.starts_with("--") && fits(typed, s)
                } else {
                    (typed == "-" && s.starts_with('-')) || fits(typed, s)
                }
            });
            for spelling in fitting.take(if typed == "-" { usize::MAX } else { 1 }) {
                if blocked_reason.is_none() && opt.takes_value() {
                    valued.push((idx, spelling));
                }
                let mut offer = Offer::new(
                    spelling.to_owned(),
                    spelling.to_owned(),
                    replace.clone(),
                    opt.description.clone(),
                    Part::OptionName,
                );
                offer.short_of_long =
                    opt.leading.starts_with("--") && opt.short.as_deref() == Some(spelling);
                offer.blocked_by.clone_from(&blocked_reason);
                offer.group_title.clone_from(&opt.group_title);
                section.offers.push(offer);
            }
        }

        let joined: Vec<(usize, &str, &str)> = valued
            .into_iter()
            .filter_map(|(idx, sp)| {
                if sp.starts_with("--") {
                    (typed.len() > 2).then_some((idx, sp, "="))
                } else {
                    (sp == typed).then_some((idx, sp, ""))
                }
            })
            .collect();
        if joined.len() <= MAX_JOINED_OPTIONS {
            for (idx, spelling, joiner) in joined {
                let opt = &view.options[idx];
                let items = match opt.value_shape().map(|s| leaf_domain(self.catalog, s)) {
                    Some(LeafDomain::Words(ws)) => ws.into_iter().map(|w| (w, None)).collect(),
                    Some(LeafDomain::System {
                        table,
                        from_table: true,
                    }) => self.catalog.system(table, self.world).unwrap_or_default(),
                    Some(LeafDomain::Bool) => vec![("true".into(), None), ("false".into(), None)],
                    // A constant's values too: `-W1` of `-W[=]: string@$LEVELS`.
                    Some(LeafDomain::Table(source)) if let TableRef::Const(val) = &source.table => {
                        let column = source.column.as_ref().map(|c| c.item.as_str());
                        crate::earley::const_table_rows(val, column, None, &source.fixed)
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                for (val, desc) in items {
                    let form = format!("{spelling}{joiner}{val}");
                    if fits(typed, &form) {
                        push_grouped_offer(
                            &mut section,
                            &atoms[hole],
                            &(0..name_end),
                            &form,
                            desc.or_else(|| opt.description.clone()),
                            Part::OptionName,
                            opt.group_title.clone(),
                        );
                    }
                }
            }
        }
        for idx in glued_at_leader {
            self.answer_glued(cx, idx, at, sections);
        }
        extend_short_cluster(
            view,
            scan,
            &atoms[hole],
            hole,
            name_end,
            typed,
            &written,
            &mut section,
        );
        if !section.offers.is_empty() || !section.notes.is_empty() || sections.is_empty() {
            if section.notes.is_empty() {
                section.finish_offers();
            }
            sections.push(section);
        }
    }

    fn answer_option_word_as_value(
        &self,
        cx: &Call<'_, '_>,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let (view, atoms, words, scan, hole, fits) =
            (cx.view, cx.atoms, cx.words, cx.scan, cx.hole, cx.fits);
        let (positionals, taken) = active_positionals(view, scan, hole);
        let rest = positionals
            .last()
            .copied()
            .filter(|&p| view.positionals[p].kind == PosKind::Rest);
        let Some(slot) = positionals.get(taken).copied().or(rest) else {
            return;
        };

        let pos = &view.positionals[slot];
        let hole_word = words[hole].unwrap_or("");
        let at = hole_word.floor_char_boundary(at.min(hole_word.len()));

        if let PosShape::Words(holes) = &pos.shape {
            let run_start = scan.tail_start().unwrap_or(hole);
            let Some(rel_hole) = hole.checked_sub(run_start) else {
                return;
            };
            let compiled = Compiled::for_words(
                self.catalog,
                holes,
                &cx.view.join_keys,
                words_are_inline(holes),
            );
            let Ok(parse) = compiled.parse(
                Input::Words(&words[run_start..]),
                Some(Cursor {
                    at: rel_hole,
                    offset: at,
                    fits,
                }),
            ) else {
                return;
            };
            let mut sec = Section::new(
                view.positional_key(slot),
                Part::OptionName,
                None,
                Verdict::Offered,
            );
            offer_parse_flags_and_literals(
                &compiled,
                &parse,
                &atoms[hole],
                hole_word,
                0,
                at,
                false,
                false,
                true,
                &mut sec,
            );
            if !sec.offers.is_empty() {
                sec.replace = sec.offers.first().map(|o| o.replace.clone());
                sections.push(sec);
            }
            return;
        }
        if let Some(command) = argv_of_words_command(view, self.catalog, slot) {
            return self.answer_argv_of_words(
                cx,
                &command,
                scan.tail_start().unwrap_or(hole),
                at,
                sections,
            );
        }
        let rest_started = pos.kind == PosKind::Rest
            && scan
                .events
                .iter()
                .any(|ev| ev.atom < hole && ev.kind == Kind::Positional { slot: Some(slot) });
        let takes_dashes = match &pos.shape {
            PosShape::Literal(w) => w.starts_with('-'),
            PosShape::Single(shape) => match leaf_domain(self.catalog, shape) {
                LeafDomain::Command(id) => rest_started || provider_narrows(self.catalog, id),
                LeafDomain::Table(src) => {
                    matches!(src.table, TableRef::Provider(id) if provider_narrows(self.catalog, id))
                }
                LeafDomain::Words(ws) => ws.iter().any(|w| w.starts_with('-')),
                _ => false,
            },
            PosShape::Words(_) => true,
        };
        if takes_dashes || !hole_word.starts_with('-') {
            self.answer_positional_slot(cx, slot, at, &BTreeSet::new(), false, sections);
        }
    }

    fn answer_tail(
        &self,
        cx: &Call<'_, '_>,
        slot: usize,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let Some(start) = cx.scan.tail_start() else {
            return;
        };
        let pos = &cx.view.positionals[slot];
        let key = cx.view.positional_key(slot);
        match &pos.shape {
            PosShape::Words(holes) => self.answer_words(
                cx,
                &key,
                holes,
                start..cx.words.len(),
                typed_in_hole,
                sections,
            ),
            PosShape::Single(shape) => match tail_delegation(self.catalog, shape) {
                Some(TailDelegation::Command(cmd)) => {
                    let start = last_terminated(cx.words, &cmd.until, start, cx.hole)
                        .map_or(start, |i| i + 1);
                    self.answer_command_body(
                        CommandBody {
                            cwd: cx.cwd(),
                            ..CommandBody::simple(
                                key,
                                Part::Positional,
                                cx.atoms,
                                cx.words,
                                start,
                                cx.hole,
                                typed_in_hole,
                                cx.fits,
                                cx.depth,
                            )
                        },
                        sections,
                    );
                }
                Some(TailDelegation::Script { remote_dest }) => {
                    let remote_world = match remote_dest {
                        Some(dest) => match self.resolve_remote_world(cx, &dest, &key, sections) {
                            Some(w) => Some(w),
                            None => return,
                        },
                        None => None,
                    };
                    self.answer_script(
                        key,
                        remote_world.as_ref().unwrap_or(self.world),
                        cx.atoms,
                        start,
                        cx.hole,
                        typed_in_hole,
                        cx.fits,
                        cx.depth,
                        sections,
                    );
                }
                Some(TailDelegation::ArgvWords(cmd)) => {
                    self.answer_argv_of_words(cx, &cmd, start, typed_in_hole, sections)
                }
                None => {}
            },
            PosShape::Literal(_) => {}
        }
    }

    /// What a script run on a destination, the positional `dest_name`, is completed in. The
    /// spec of the command says: its command-wide completer, when it has one, completes the
    /// line, as `ssh`'s asks the host. Otherwise the line is completed from what is declared, in
    /// the world of the host the destination names, where no local path or table is offered.
    /// A spec with no such positional runs the script here.
    fn resolve_remote_world(
        &self,
        cx: &Call<'_, '_>,
        dest_name: &str,
        key: &[String],
        sections: &mut Vec<Section>,
    ) -> Option<super::World> {
        let Some(wslot) = cx.view.positional_by_name(dest_name) else {
            return Some(self.world.clone());
        };
        if cx.view.has_command_wide {
            sections.push(Section::new(
                key.to_vec(),
                Part::Positional,
                Some(cx.atoms[cx.hole].span.clone()),
                Verdict::Deferred(Deferred::Fallback),
            ));
            return None;
        }
        match bound_positional_value(cx.words, cx.scan, wslot, cx.hole) {
            Some(destination) => Some(super::World::Named(
                world_key(self.catalog, cx.view, wslot, destination).to_owned(),
            )),
            None => {
                sections.push(Section::opaque(key.to_vec(), Part::Positional, "remote"));
                None
            }
        }
    }

    fn answer_argv_of_words(
        &self,
        cx: &Call<'_, '_>,
        command: &str,
        start: usize,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        if let Some(offset) = cx.hole.checked_sub(start)
            && let (syn, prefix) = argv_of_atoms(command, &cx.atoms[start..])
            && prefix > 0
        {
            self.route_call(
                &syn,
                0,
                prefix + offset,
                typed_in_hole,
                cx.fits,
                cx.cwd(),
                cx.depth + 1,
                sections,
            );
        }
    }
}

fn opt_block_info<'v>(
    view: &'v CallView,
    written: &[usize],
    idx: usize,
) -> Option<(&'v RuleView, String, String)> {
    view.blocked_by(written, idx)
        .map(|(r, o)| (r, o.to_owned(), format!("conflicts with {o}")))
        .or_else(|| {
            view.unmet_requires(written, idx).map(|(r, ns)| {
                let other = ns.join(" | ");
                (r, other.clone(), format!("requires {other}"))
            })
        })
}

fn harvest_flag_values(
    cx: &Call<'_, '_>,
    slot: usize,
    range: Range<usize>,
    at: usize,
    sections: &mut Vec<Section>,
) {
    if cx.keyed.is_empty() {
        return;
    }
    let (flag, word) = (&cx.view.options[slot], cx.word());
    let typed = word
        .get(range.start..word.floor_char_boundary(at.clamp(range.start, range.end)))
        .unwrap_or("");
    let mut values: Vec<&str> = Vec::new();
    for part in cx.keyed.iter().flat_map(|s| &s.route) {
        if let RoutePart::Flag {
            flag: fname,
            value: Some(val),
        } = part
            && (fname.item == flag.leading
                || fname.item == flag.name
                || flag.short.as_deref() == Some(fname.item.as_str()))
            && (cx.fits)(typed, &val.item)
            && !values.contains(&val.item.as_str())
        {
            values.push(&val.item);
        }
    }
    if values.is_empty() {
        return;
    }
    let (key, atom) = (cx.view.option_key(slot), &cx.atoms[cx.hole]);
    let idx = sections
        .iter()
        .position(|s| s.owner.key == key && s.owner.part == Part::Value)
        .unwrap_or_else(|| {
            sections.push(Section::new(
                key,
                Part::Value,
                Some(sub_range(atom, range.clone())),
                Verdict::Offered,
            ));
            sections.len() - 1
        });
    let section = &mut sections[idx];
    for value in values {
        if !section.offers.iter().any(|o| o.value == value) {
            push_offer(section, atom, &range, value, None, Part::Value);
        }
    }
    section.verdict = Verdict::Offered;
}

/// Extend a valid multi-letter short switch cluster (`pm -Sy⌶` -> `-Syu`, `-Syy`).
#[allow(clippy::too_many_arguments)]
fn extend_short_cluster(
    view: &CallView,
    scan: &Scan,
    atom: &Atom<'_>,
    hole: usize,
    name_end: usize,
    typed: &str,
    written: &[usize],
    section: &mut Section,
) {
    if section.offers.iter().any(|o| o.blocked_by.is_none())
        || typed.len() <= 2
        || !typed.starts_with('-')
        || typed.starts_with("--")
        || typed.contains('=')
    {
        return;
    }
    let hole_slots: Option<Vec<usize>> = scan
        .of_atom(hole)
        .map(|ev| match ev.kind {
            Kind::Option { slot } if view.options[slot].arity == OptionArity::Switch => Some(slot),
            _ => None,
        })
        .collect();
    let Some(hole_slots) = hole_slots.filter(|s| !s.is_empty()) else {
        return;
    };
    let cluster_written: Vec<usize> = written.iter().copied().chain(hole_slots).collect();
    for (idx, opt) in view.options.iter().enumerate() {
        let Some(letter) = (opt.arity == OptionArity::Switch)
            .then(|| opt.short_letter().or_else(|| opt.leading.strip_prefix('-')))
            .flatten()
            .filter(|s| s.chars().count() == 1)
        else {
            continue;
        };
        if !(opt.once && cluster_written.contains(&idx))
            && opt_block_info(view, &cluster_written, idx).is_none()
        {
            push_grouped_offer(
                section,
                atom,
                &(0..name_end),
                &format!("{typed}{letter}"),
                opt.description.clone(),
                Part::OptionName,
                opt.group_title.clone(),
            );
        }
    }
}

/// The host `dest` names, where its positional is a sequence with a `host` hole
/// (`alice@prod:22` is `prod`), and `dest` itself otherwise.
fn world_key<'d>(catalog: &dyn Catalog, view: &CallView, pos_idx: usize, dest: &'d str) -> &'d str {
    let PosShape::Single(shape) = &view.positionals[pos_idx].shape else {
        return dest;
    };
    if !is_sequence_shape(catalog, shape) {
        return dest;
    }
    let c = Compiled::chars(
        catalog,
        shape,
        Some(&view.positionals[pos_idx].name),
        &view.join_keys,
    );
    let Ok(parse) = c.parse(Input::Chars(dest), None) else {
        return dest;
    };
    parse
        .readings
        .iter()
        .find_map(|r| r.keyed(&c, "host").next())
        .and_then(|b| dest.get(b.range.clone()))
        .unwrap_or(dest)
}

pub(crate) fn push_offer(
    section: &mut Section,
    atom: &Atom<'_>,
    decoded: &Range<usize>,
    candidate: &str,
    description: Option<String>,
    kind: Part,
) {
    push_grouped_offer(section, atom, decoded, candidate, description, kind, None);
}

pub(crate) fn push_grouped_offer(
    section: &mut Section,
    atom: &Atom<'_>,
    decoded: &Range<usize>,
    candidate: &str,
    description: Option<String>,
    kind: Part,
    group_title: Option<String>,
) {
    let prefer_double = atom.quoting == Quoting::Double;
    let whole_word = atom
        .text
        .is_some_and(|t| decoded.start == 0 && decoded.end == t.len());
    let aligned = atom
        .inner
        .as_ref()
        .is_some_and(|inner| atom.text.is_some_and(|t| inner.len() == t.len()));
    let (replace, insert) = match encode_for_quoting(candidate, atom.quoting) {
        Some(encoded) if aligned => (sub_range(atom, decoded.clone()), encoded),
        Some(encoded) if whole_word && atom.quoting == Quoting::Bare => {
            (atom.span.clone(), encoded)
        }
        _ if whole_word => (atom.span.clone(), quote_word(candidate, prefer_double)),
        _ => {
            let Some(text) = atom.text else { return };
            let (Some(before), Some(after)) = (text.get(..decoded.start), text.get(decoded.end..))
            else {
                return;
            };
            (
                atom.span.clone(),
                quote_word(&format!("{before}{candidate}{after}"), prefer_double),
            )
        }
    };
    let mut offer = Offer::new(candidate.to_owned(), insert, replace, description, kind);
    offer.group_title = group_title;
    section.offers.push(offer);
}
