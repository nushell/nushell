//! Answering the shapes and sources of `extern`s: sequences read by the Earley chart, table
//! columns narrowed by fixed cells and joins, command lines inside a word (`argv-of`), and
//! ledgers.
//!
//! Rows narrow themselves: a column named like another hole or slot of the same declaration keeps
//! the rows holding that hole's values, wherever it is on the line.

use crate::{
    call_view::{
        CallView, OptionView, PosShape, PositionalView, is_sequence_shape, list_words,
        shape_and_completion,
    },
    earley::{
        Binding, Candidate, Compiled, Cursor, Expect, Granularity, HoleId, Input, Lexeme, Parse,
        Reading,
    },
    router::{
        Asked, Atom, Catalog, Deferred, Freshness, Inherited, Note, Part, Router, Section, Verdict,
        Witness, World, call_cwd, provider_name, provider_narrows, push_offer, sub_range,
    },
    scan::{Kind, Scan},
    table::Table,
};
use nu_protocol::{
    BuiltinCompletion, BuiltinTable, Completion, DeclId, Delegation, FixedColumn,
    Hole as ProtoHole, LedgerOp, SyntaxShape, TableRef, TableSource,
};
use std::{collections::BTreeSet, ops::Range};

/// A value bound by a slot or hole on the line, retaining whether it came from a switch and its
/// flag's short letter so provider parameters bind only from compatible flags (Gap L).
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

/// Values bound by one reading of a declaration.
pub(crate) type Given = Vec<BoundVal>;

/// The parameters a provider is handed by the host rather than bound from the line.
const ASKED: [&str; 3] = ["token", "place", "buffer"];

/// One bindable parameter of a provider signature.
#[derive(Debug, Clone)]
pub(crate) struct ProviderParam {
    pub(crate) name: String,
    pub(crate) short: Option<String>,
    pub(crate) accepts_switch: bool,
}

/// Inspect `decl_id`'s signature for the parameters the line may bind by name.
pub(crate) fn provider_params(catalog: &dyn Catalog, decl_id: DeclId) -> Vec<ProviderParam> {
    let Some(sig) = catalog.provider_signature(decl_id) else {
        return Vec::new();
    };
    let shape_accepts_switch = |shape: &SyntaxShape| {
        matches!(
            shape.strip_completion(),
            SyntaxShape::Boolean | SyntaxShape::Any
        )
    };
    let positionals = (sig.required_positional.iter())
        .chain(&sig.optional_positional)
        .chain(&sig.rest_positional)
        .map(|p| ProviderParam {
            name: p.name.clone(),
            short: None,
            accepts_switch: shape_accepts_switch(&p.shape),
        });
    let flags = (sig.named.iter()).filter(|f| f.long != "help").map(|f| {
        let accepts_switch = f.arg.as_ref().is_none_or(shape_accepts_switch);
        match (f.long.is_empty(), f.short) {
            (true, Some(short)) => ProviderParam {
                name: short.to_string(),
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
        .filter(|param| !ASKED.contains(&param.name.as_str()))
        .collect()
}

/// The call a cursor is in, as one reading scans it.
pub(crate) struct Call<'c, 'a> {
    pub(crate) view: &'c CallView,
    pub(crate) atoms: &'c [Atom<'a>],
    pub(crate) words: &'c [Option<&'a str>],
    pub(crate) scan: &'c Scan,
    pub(crate) hole: usize,
    pub(crate) fits: &'c dyn Fn(&str, &str) -> bool,
    pub(crate) inherited: Inherited<'c>,
    pub(crate) depth: usize,
}

/// Whether two keys name the same thing: `-` and `_` are alike (`cluster-id`, `cluster_id`).
pub(crate) fn same_key(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && (a.bytes().zip(b.bytes()))
            .all(|(a, b)| a == b || (a == b'-' || a == b'_') && (b == b'-' || b == b'_'))
}

/// Binding produced by an option value.
pub(crate) fn option_given(opt: &OptionView, value: &str) -> BoundVal {
    BoundVal {
        key: opt.bind_key(),
        short: opt.short_letter().map(str::to_owned),
        value: value.to_owned(),
        is_switch: false,
    }
}

/// Binding produced by a switch option (or its `--no-x` negation).
pub(crate) fn switch_given(view: &CallView, opt_idx: usize) -> BoundVal {
    let opt = &view.options[opt_idx];
    let (target, value) = match opt.negated_of.and_then(|of| view.options.get(of)) {
        Some(negated) => (negated, "false"),
        None => (opt, "true"),
    };
    BoundVal {
        key: target.bind_key(),
        short: target.short_letter().map(str::to_owned),
        value: value.to_owned(),
        is_switch: true,
    }
}

/// Binding produced by a positional value.
pub(crate) fn positional_given(pos: &PositionalView, value: &str) -> BoundVal {
    BoundVal::value(pos.bind_key(), value)
}

/// Atoms of switches overridden by a later switch in the same negation or `Overrides` group.
pub(crate) fn superseded_switches(view: &CallView, scan: &Scan) -> BTreeSet<usize> {
    let opts = &view.options;
    let group = |slot: usize| -> Option<usize> {
        if let Some(of) = opts[slot].negated_of {
            return Some(of);
        }
        if opts.iter().any(|s| s.negated_of == Some(slot)) {
            return Some(slot);
        }
        (view.rules.iter())
            .position(|r| {
                r.kind == crate::call_view::RuleKind::Overrides && r.group.contains(&slot)
            })
            .map(|rule| opts.len() + rule)
    };
    let switches: Vec<(usize, usize)> = (scan.events.iter())
        .filter_map(|ev| match ev.kind {
            Kind::Option { slot } if !opts[slot].takes_value() && !opts[slot].is_glued() => {
                Some((ev.atom, group(slot)?))
            }
            _ => None,
        })
        .collect();
    (switches.iter().enumerate())
        .filter(|(i, (_, g))| switches[i + 1..].iter().any(|(_, later)| later == g))
        .map(|(_, (atom, _))| *atom)
        .collect()
}

/// Values in `given` matching table join column `key`.
pub(crate) fn values_for_join<'g>(given: &'g [BoundVal], key: &str) -> Vec<&'g str> {
    (given.iter())
        .filter(|b| same_key(&b.key, key) || b.short.as_deref().is_some_and(|s| same_key(s, key)))
        .map(|b| b.value.as_str())
        .collect()
}

/// Values in `given` matching a provider parameter `param`, enforcing type compatibility (a
/// switch never binds a non-boolean parameter) and preventing cross-flag short-letter collisions
/// (Gap L: `--human(-H)` never binds `--host(-H): string`).
pub(crate) fn values_for_param<'g>(given: &'g [BoundVal], param: &ProviderParam) -> Vec<&'g str> {
    (given.iter())
        .filter(|b| {
            if b.is_switch && !param.accepts_switch {
                return false;
            }
            if same_key(&b.key, &param.name) {
                return true;
            }
            // Match a short-only extern option (`tmux [-L: string]`) against a provider flag
            // declaring that short letter (`--socket(-L): string`), without letting two distinct
            // long flags (`--human(-H)` vs `--host(-H)`) collide on their short letter.
            if let Some(ps) = param.short.as_deref()
                && b.short.is_none()
                && same_key(&b.key, ps)
            {
                return true;
            }
            // Match a short-only provider flag (`-L`) against an extern flag with short `-L`.
            if param.name.len() == 1
                && param.short.is_none()
                && b.short.as_deref().is_some_and(|s| same_key(s, &param.name))
            {
                return true;
            }
            false
        })
        .map(|b| b.value.as_str())
        .collect()
}

/// What the readings a nested parse sits in give.
#[derive(Debug, Clone, Default)]
struct Outer {
    given: Vec<Given>,
    labels: Vec<Label>,
    first_word: Option<usize>,
}

struct Placed<'t> {
    range: Range<usize>,
    typed: &'t str,
    command_from: usize,
}

pub(crate) fn command_start(cand: &Candidate, hole: HoleId, cursor: usize) -> usize {
    let start_in = |reading: &Reading| {
        let bound = |at: usize| (reading.bindings.iter()).any(|b| b.hole == hole && b.atom == at);
        let mut start = cursor;
        while start > 0 && bound(start - 1) {
            start -= 1;
        }
        start
    };
    (cand.readings.iter()).map(start_in).max().unwrap_or(cursor)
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
    (bindings.iter())
        .filter_map(|b| {
            let hole = compiled.hole(b.hole);
            if !hole.is_ledger {
                return None;
            }
            match shape_and_completion(catalog, &hole.shape).1 {
                Some(Completion::Ledger(ledger)) => Some(Label {
                    ledger: ledger.name.item,
                    op: ledger.op,
                    value: text(b)?.to_owned(),
                }),
                _ => None,
            }
        })
        .collect()
}

fn pairs<'t>(
    compiled: &Compiled,
    bindings: &[Binding],
    text: impl Fn(&Binding) -> Option<&'t str>,
) -> Given {
    (bindings.iter())
        .filter(|b| !b.range.is_empty())
        .filter_map(|b| Some(BoundVal::value(compiled.hole(b.hole).key()?, text(b)?)))
        .collect()
}

fn in_cursor_instance(compiled: &Compiled, cand: &Candidate, bindings: &[Binding]) -> Vec<Binding> {
    let at = cand.replace.start;
    let others: Vec<&Binding> = (bindings.iter())
        .filter(|b| compiled.hole(b.hole).instance)
        .filter(|b| b.atom != cand.atom || !(b.range.start..=b.range.end).contains(&at))
        .collect();
    (bindings.iter())
        .filter(|b| {
            !others.iter().any(|item| {
                item.atom == b.atom
                    && item.range.start <= b.range.start
                    && b.range.end <= item.range.end
            })
        })
        .cloned()
        .collect()
}

impl Call<'_, '_> {
    pub(crate) fn word(&self) -> &str {
        self.words[self.hole].unwrap_or("")
    }

    fn typed(&self, range: &Range<usize>, at: usize) -> &str {
        let word = self.word();
        let end = word.floor_char_boundary(at.clamp(range.start, range.end));
        word.get(range.start..end).unwrap_or("")
    }

    /// Walk every non-cursor scanned value (switches, scalars, glued flags, inline/word
    /// sequences), populating either `given` ([`Self::declared`]) or `labels` ([`Self::labels`]).
    fn collect_events(
        &self,
        catalog: &dyn Catalog,
        mut given: Option<&mut Given>,
        mut labels: Option<&mut Vec<Label>>,
    ) {
        let include_type_refs = labels.is_some();
        let (view, words) = (self.view, self.words);
        let (mut tails, mut runs) = (BTreeSet::new(), BTreeSet::new());
        let superseded = given
            .is_some()
            .then(|| superseded_switches(view, self.scan));
        let emit_chars = |given: &mut Option<&mut Given>,
                          labels: &mut Option<&mut Vec<Label>>,
                          compiled: Compiled,
                          text: &str| {
            if let Ok(parse) = compiled.parse(Input::Chars(text), None)
                && let Some(reading) = parse.readings.first()
            {
                let read = |b: &Binding| text.get(b.range.clone());
                if let Some(out) = given.as_deref_mut() {
                    out.extend(pairs(&compiled, &reading.bindings, read));
                }
                if let Some(out) = labels.as_deref_mut() {
                    out.extend(labels_of(catalog, &compiled, &reading.bindings, read));
                }
            }
        };
        let emit_words = |given: &mut Option<&mut Given>,
                          labels: &mut Option<&mut Vec<Label>>,
                          holes: &[ProtoHole],
                          run: Range<usize>| {
            if !include_type_refs
                && holes.len() == 1
                && matches!(holes[0].shape.strip_completion(), SyntaxShape::TypeRef(_))
            {
                return;
            }
            let compiled = Compiled::for_words(catalog, holes, &view.join_keys, true);
            let mut tail: Vec<Option<&str>> = words[run.clone()].to_vec();
            if let Some(at) = self
                .hole
                .checked_sub(run.start)
                .filter(|&at| at < tail.len())
            {
                tail[at] = None;
            }
            if let Ok(parse) = compiled.parse(Input::Words(&tail), None)
                && let Some(reading) = parse.readings.first()
            {
                let read = |b: &Binding| tail.get(b.atom).copied().flatten()?.get(b.range.clone());
                if let Some(out) = given.as_deref_mut() {
                    out.extend(pairs(&compiled, &reading.bindings, read));
                }
                if let Some(out) = labels.as_deref_mut() {
                    out.extend(labels_of(catalog, &compiled, &reading.bindings, read));
                }
            }
        };
        let emit_shape = |given: &mut Option<&mut Given>,
                          labels: &mut Option<&mut Vec<Label>>,
                          shape: &SyntaxShape,
                          name: Option<&str>,
                          text: &str| {
            if let Some(out) = labels.as_deref_mut()
                && let Some(Completion::Ledger(ledger)) = shape_and_completion(catalog, shape).1
            {
                out.push(Label {
                    ledger: ledger.name.item,
                    op: ledger.op,
                    value: text.to_owned(),
                });
                return;
            }
            if is_sequence_shape(catalog, shape)
                && (include_type_refs
                    || !matches!(shape.strip_completion(), SyntaxShape::TypeRef(_)))
            {
                emit_chars(
                    given,
                    labels,
                    Compiled::for_shape(
                        catalog,
                        shape,
                        name,
                        &view.join_keys,
                        true,
                        Granularity::Chars,
                    ),
                    text,
                );
            }
        };

        for ev in self.scan.events.iter().filter(|ev| ev.atom != self.hole) {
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
                    if opt.is_glued()
                        && let Some(word) = words[ev.atom]
                    {
                        emit_chars(
                            &mut given,
                            &mut labels,
                            Compiled::for_glued(catalog, &opt.flag, &view.join_keys, true),
                            word,
                        );
                    }
                }
                Kind::Attached { slot } if view.options[slot].is_glued() => {}
                Kind::Operand { slot } if let Some(holes) = view.options[slot].word_holes() => {
                    let run = self.operand_run(slot, ev.atom);
                    if runs.insert(run.start) {
                        emit_words(&mut given, &mut labels, holes, run);
                    }
                }
                Kind::Operand { slot } | Kind::Attached { slot } => {
                    let text = match ev.kind {
                        Kind::Attached { .. } => words[ev.atom].and_then(|w| w.get(ev.sub.clone())),
                        _ => words[ev.atom],
                    };
                    let Some(text) = text else { continue };
                    let opt = &view.options[slot];
                    if let Some(out) = given.as_deref_mut() {
                        out.push(option_given(opt, text));
                    }
                    if let Some(shape) = opt.value_shape() {
                        emit_shape(&mut given, &mut labels, shape, None, text);
                    }
                }
                Kind::Positional { slot: Some(slot) } => {
                    let Some(text) = words[ev.atom] else { continue };
                    let pos = &view.positionals[slot];
                    if let Some(out) = given.as_deref_mut() {
                        out.push(positional_given(pos, text));
                    }
                    if let PosShape::Single(shape) = &pos.shape {
                        emit_shape(&mut given, &mut labels, shape, Some(&pos.name), text);
                    }
                }
                Kind::Tail { slot } if tails.insert(slot) => {
                    if let PosShape::Words(holes) = &view.positionals[slot].shape {
                        emit_words(&mut given, &mut labels, holes, ev.atom..words.len());
                    }
                }
                _ => {}
            }
        }
    }

    /// Values bound across the call (the word at the cursor aside).
    pub(crate) fn declared(&self, catalog: &dyn Catalog) -> Given {
        let mut out = Given::new();
        self.collect_events(catalog, Some(&mut out), None);
        out
    }

    pub(crate) fn operand_run(&self, slot: usize, atom: usize) -> Range<usize> {
        let takes = |at: usize| {
            (self.scan.events.iter()).any(|ev| ev.atom == at && ev.kind == Kind::Operand { slot })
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

    /// Every ledger label written across the call (the word at the cursor aside), including inside
    /// named types.
    fn labels(&self, catalog: &dyn Catalog) -> Vec<Label> {
        let mut out = Vec::new();
        self.collect_events(catalog, None, Some(&mut out));
        out
    }

    fn available(&self, catalog: &dyn Catalog, ledger: &str, also: &[Label]) -> Vec<String> {
        let labels: Vec<Label> = self
            .labels(catalog)
            .into_iter()
            .chain(also.iter().cloned())
            .collect();
        let of = |op| (labels.iter()).filter(move |l| l.ledger == ledger && l.op == op);
        let consumed: BTreeSet<&str> = of(LedgerOp::Consume).map(|l| l.value.as_str()).collect();
        let mut out: Vec<String> = Vec::new();
        for label in of(LedgerOp::Declare) {
            if !consumed.contains(label.value.as_str()) && !out.contains(&label.value) {
                out.push(label.value.clone());
            }
        }
        out
    }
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
        let Ok(parse) = compiled.parse(input, Some(cursor)) else {
            sections.push(Section::opaque(
                owner_key.to_vec(),
                Part::Value,
                "sequence-overflow",
            ));
            return;
        };
        self.answer_parse(
            cx, owner_key, compiled, &parse, base, at, outer, read, inline, sections,
        );
    }

    /// Answer a glued option spelling (`-c:v`, `-I<dir>`, `+<toolchain>`) at the cursor.
    pub(crate) fn answer_glued(
        &self,
        cx: &Call<'_, '_>,
        opt_idx: usize,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let opt = &cx.view.options[opt_idx];
        let compiled = Compiled::for_glued(self.catalog, &opt.flag, &cx.view.join_keys, true);
        let word = cx.word();
        let cursor = Cursor {
            at: word.floor_char_boundary(at.min(word.len())),
            offset: 0,
            fits: cx.fits,
        };
        let read = |b: &Binding| word.get(b.range.clone());
        self.parse_and_answer(
            cx,
            &cx.view.option_key(opt_idx),
            &compiled,
            Input::Chars(word),
            cursor,
            0,
            at,
            &Outer::default(),
            &read,
            true,
            sections,
        );
    }

    /// Answer a words-level sequence (`FlagValue::Words` or `PosShape::Words`).
    pub(crate) fn answer_words(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        holes: &[ProtoHole],
        run: Range<usize>,
        typed_in_hole: usize,
        sections: &mut Vec<Section>,
    ) {
        let inline = !(holes.len() == 1
            && matches!(holes[0].shape.strip_completion(), SyntaxShape::TypeRef(_)));
        let compiled = Compiled::for_words(self.catalog, holes, &cx.view.join_keys, inline);
        let start = run.start;
        let Some(rel_hole) = cx.hole.checked_sub(start) else {
            return;
        };
        let tail = &cx.words[run];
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

    /// Answer any [`SyntaxShape`] at a scalar option/positional slot.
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
        if let Some(command) = extern_argv_command(shape) {
            self.answer_argv_of(cx, command, ",", range, at, sections);
            return;
        }

        if is_sequence_shape(self.catalog, shape) {
            let inline = match shape.strip_completion() {
                SyntaxShape::TypeRef(id) => self
                    .catalog
                    .resolve_type(*id)
                    .is_some_and(|(_, s)| crate::call_view::is_union_source_alias(&s)),
                _ => true,
            };
            let compiled = Compiled::for_shape(
                self.catalog,
                shape,
                slot_name,
                &cx.view.join_keys,
                inline,
                Granularity::Chars,
            );
            let text = &cx.word()[range.clone()];
            let cursor = Cursor {
                at: text.floor_char_boundary(at.clamp(range.start, range.end) - range.start),
                offset: 0,
                fits: cx.fits,
            };
            let read = |b: &Binding| text.get(b.range.clone());
            self.parse_and_answer(
                cx,
                owner_key,
                &compiled,
                Input::Chars(text),
                cursor,
                range.start,
                at,
                &Outer::default(),
                &read,
                inline,
                sections,
            );
            return;
        }

        let atom = &cx.atoms[cx.hole];
        let typed = cx.typed(&range, at);
        let mut section = Section::new(
            owner_key.to_vec(),
            part.clone(),
            Some(sub_range(atom, range.clone())),
            Verdict::Offered,
        );
        let (base_shape, completion) = shape_and_completion(self.catalog, shape);
        if let Some(comp) = completion {
            if let Completion::Delegation(Delegation::ArgvOf { command, split }) = comp {
                self.answer_argv_of(
                    cx,
                    &command.item,
                    split.as_deref().unwrap_or(","),
                    range,
                    at,
                    sections,
                );
                return;
            }
            let given = [cx.declared(self.catalog)];
            self.answer_completion_source(
                cx,
                &mut section,
                &comp,
                bind_key,
                &cx.view.join_keys,
                &given,
                &[],
                range,
                typed,
                skip,
                true,
                "word-view-in-scalar-slot",
            );
            sections.push(section);
            return;
        }

        match base_shape {
            SyntaxShape::Filepath | SyntaxShape::GlobPattern | SyntaxShape::Any => {
                self.defer_paths(cx, &mut section, false, range);
            }
            SyntaxShape::Directory => {
                self.defer_paths(cx, &mut section, true, range);
            }
            SyntaxShape::Boolean => {
                for b in ["true", "false"] {
                    if !skip.contains(b) && (cx.fits)(typed, b) {
                        push_offer(&mut section, atom, &range, b, None, part.clone());
                    }
                }
                section.finish_offers();
            }
            SyntaxShape::ExternalArgument => {
                section.verdict = Verdict::Deferred(Deferred::Fallback);
            }
            _ if cx.view.has_command_wide => {
                section.verdict = Verdict::Deferred(Deferred::Fallback);
            }
            _ => {
                section.verdict = Verdict::Text;
            }
        }
        sections.push(section);
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_completion_source(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        comp: &Completion,
        bind_key: Option<&str>,
        scope_keys: &[String],
        given: &[Given],
        labels: &[Label],
        range: Range<usize>,
        typed: &str,
        skip: &BTreeSet<String>,
        mark_raw_custom: bool,
        delegation_reason: &str,
    ) {
        let atom = &cx.atoms[cx.hole];
        let part = section.owner.part.clone();
        match comp {
            Completion::List(words) => {
                for w in list_words(words) {
                    if !skip.contains(w.as_str()) && (cx.fits)(typed, &w) {
                        push_offer(section, atom, &range, &w, None, part.clone());
                    }
                }
                section.finish_offers();
            }
            Completion::Command(decl_id) => {
                self.answer_provider_table(
                    cx,
                    section,
                    *decl_id,
                    None,
                    &[],
                    bind_key,
                    scope_keys,
                    given,
                    range,
                    typed,
                    skip,
                );
                if mark_raw_custom {
                    for offer in &mut section.offers {
                        offer.raw_custom = true;
                    }
                }
            }
            Completion::Table(source) => {
                self.answer_table_source(
                    cx, section, source, bind_key, scope_keys, given, range, typed, skip,
                );
            }
            Completion::Builtin(builtin) => match *builtin {
                BuiltinCompletion::Path { dirs, .. } => {
                    self.defer_paths(cx, section, dirs, range);
                }
                BuiltinCompletion::EnvVar => {
                    self.answer_system(cx, section, BuiltinTable::Env, range, typed, skip);
                }
                BuiltinCompletion::Process => {
                    self.answer_system(cx, section, BuiltinTable::Processes, range, typed, skip);
                }
                _ => section.verdict = Verdict::Deferred(Deferred::Fallback),
            },
            Completion::Ledger(ledger) => match ledger.op {
                LedgerOp::Declare => section.verdict = Verdict::Text,
                LedgerOp::Available | LedgerOp::Consume => {
                    for label in cx.available(self.catalog, &ledger.name.item, labels) {
                        if (cx.fits)(typed, &label) {
                            push_offer(section, atom, &range, &label, None, part.clone());
                        }
                    }
                    section.finish_offers();
                }
            },
            Completion::Delegation(_) => {
                section.verdict = Verdict::Opaque(delegation_reason.into());
            }
        }
    }

    fn defer_paths(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        dirs: bool,
        range: Range<usize>,
    ) {
        let replace = sub_range(&cx.atoms[cx.hole], range);
        let cwd =
            call_cwd(cx.view, cx.words, cx.scan, cx.hole, cx.inherited.cwd).map(str::to_owned);
        section.verdict = match self.world {
            World::Local => Verdict::Deferred(Deferred::Paths { dirs, replace, cwd }),
            World::Named(_) => Verdict::Opaque("remote-path".into()),
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_system(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        table: BuiltinTable,
        range: Range<usize>,
        typed: &str,
        skip: &BTreeSet<String>,
    ) {
        let Some(items) = self.catalog.system(table, self.world) else {
            section.verdict = Verdict::Opaque(format!("system-unavailable:{table}"));
            return;
        };
        let part = section.owner.part.clone();
        let atom = &cx.atoms[cx.hole];
        for (cand, desc) in items {
            if !skip.contains(cand.as_str()) && (cx.fits)(typed, &cand) {
                push_offer(section, atom, &range, &cand, desc, part.clone());
            }
        }
        section.finish_offers();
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
        let mut literals = Section::new(owner_key.to_vec(), Part::Value, None, Verdict::Offered);
        let first = sections.len();
        let typed_at = |cand: &Candidate| {
            let start = base + cand.replace.start;
            word.get(start..at.max(start)).unwrap_or("")
        };
        let structured = (parse.candidates.iter()).any(|c| {
            (c.nested.as_deref()).is_some_and(|nested| {
                let readings = (nested.candidates.iter())
                    .flat_map(|inner| &inner.readings)
                    .chain(&nested.readings);
                (readings.flat_map(|reading| &reading.bindings))
                    .any(|b| (1..at).contains(&b.range.end))
            })
        });
        let commands = |hole: HoleId| {
            matches!(
                shape_and_completion(self.catalog, &compiled.hole(hole).shape).1,
                Some(Completion::Delegation(Delegation::Command { .. }))
            )
        };

        // Process hole candidates FIRST so we know whether the cursor is still inside an open or
        // extending hole. An empty-range follow-on literal (like `=` after free-text `name`, or
        // `:` while `host` has values to offer) is suppressed while still inside a hole, whereas
        // a closing literal (like `}` after an already-complete closed value `#{pane_id⌶`, Lead
        // Req #4) is offered directly and drops the redundant exact-match echo.
        let mut still_in_hole = false;
        let mut after_open_hole = false;
        let mut hole_typed_ranges: Vec<(usize, String)> = Vec::new();
        for cand in &parse.candidates {
            let Expect::Hole(hole) = cand.expect else {
                continue;
            };
            if structured && commands(hole) {
                continue;
            }
            let range = base + cand.replace.start..base + cand.replace.end;
            let typed = typed_at(cand);
            let hole_inline = inline && compiled.hole(hole).inline;
            let declared = hole_inline.then(|| cx.declared(self.catalog));
            let given = self.readings_given(compiled, cand, read, &outer.given, declared);
            let mut labels = outer.labels.clone();
            if let Some(reading) = cand.readings.first() {
                labels.extend(labels_of(self.catalog, compiled, &reading.bindings, read));
            }
            let before_len = sections.len();
            match &cand.nested {
                Some(nested) => {
                    let inner = |b: &Binding| word.get(b.range.clone());
                    let inner_inline = hole_inline
                        && matches!(
                            compiled.hole(hole).lexeme,
                            Lexeme::Seq(sub) if compiled.sub_is_inline(sub)
                        );
                    let outer = Outer {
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
                        &outer,
                        &inner,
                        inner_inline,
                        sections,
                    );
                }
                None => {
                    let from = (outer.first_word)
                        .map(|first| first + command_start(cand, hole, cx.hole - first));
                    let placed = Placed {
                        range,
                        typed,
                        command_from: from.unwrap_or(cx.hole),
                    };
                    self.answer_hole(
                        cx, owner_key, compiled, hole, &given, &labels, placed, sections,
                    );
                }
            }
            let produced = &sections[before_len..];
            for (offset, sec) in produced.iter().enumerate() {
                let is_exact_only = !typed.is_empty()
                    && !sec.offers.is_empty()
                    && sec.offers.iter().all(|o| o.value == typed)
                    && matches!(sec.verdict, Verdict::Offered);
                if is_exact_only {
                    hole_typed_ranges.push((before_len + offset, typed.to_owned()));
                } else if !sec.offers.is_empty()
                    || sec.delegated
                    || matches!(
                        sec.verdict,
                        Verdict::Deferred(
                            Deferred::Paths { .. }
                                | Deferred::CommandLine { .. }
                                | Deferred::Custom(_)
                        )
                    )
                {
                    still_in_hole = true;
                } else if !typed.is_empty() {
                    after_open_hole = true;
                }
            }
        }

        // Now process literal & flag candidates.
        let mark_fallback = after_open_hole && hole_typed_ranges.is_empty();
        let mut offered_empty_range_literal = false;
        for cand in &parse.candidates {
            let range = base + cand.replace.start..base + cand.replace.end;
            let typed = typed_at(cand);
            match &cand.expect {
                Expect::Literal(text) if typed == text => {}
                Expect::Literal(_) if still_in_hole && range.is_empty() => {}
                Expect::Literal(text) => {
                    if range.is_empty() {
                        offered_empty_range_literal = true;
                    }
                    push_offer(&mut literals, atom, &range, text, None, Part::Value);
                    if range.is_empty()
                        && mark_fallback
                        && let Some(offer) = literals.offers.last_mut()
                    {
                        offer.fallback_literal = true;
                    }
                }
                Expect::Flag(flag) => {
                    let flag = compiled.flag(*flag);
                    push_offer(
                        &mut literals,
                        atom,
                        &range,
                        &flag.spelling,
                        flag.description.clone(),
                        Part::OptionName,
                    );
                }
                Expect::Hole(_) => {}
            }
        }

        // Lead Req #4: when a follow-on closing literal (like `}`) is offered after an already
        // complete hole value (`#{pane_id⌶`), drop redundant no-op exact-match hole offers so
        // the closing literal is the single candidate and inserts directly.
        if offered_empty_range_literal && !still_in_hole {
            for (sec_idx, exact) in hole_typed_ranges {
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
        let inner: Vec<Given> = match cand.readings.is_empty() {
            true => vec![Given::new()],
            false => (cand.readings.iter())
                .map(|r| {
                    pairs(
                        compiled,
                        &in_cursor_instance(compiled, cand, &r.bindings),
                        read,
                    )
                })
                .collect(),
        };
        let alone = [Given::new()];
        let outer = match outer.is_empty() {
            true => &alone[..],
            false => outer,
        };
        let mut out = Vec::with_capacity(inner.len() * outer.len());
        for inner in &inner {
            for outer in outer {
                let mut given = inner.clone();
                given.extend_from_slice(outer);
                given.extend(declared.iter().flatten().cloned());
                if !out.contains(&given) {
                    out.push(given);
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_hole(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        compiled: &Compiled,
        hole: HoleId,
        given: &[Given],
        labels: &[Label],
        at: Placed<'_>,
        sections: &mut Vec<Section>,
    ) {
        let Placed {
            range,
            typed,
            command_from,
        } = at;
        let def = compiled.hole(hole);
        let name = def.key().unwrap_or("_");
        let atom = &cx.atoms[cx.hole];
        let part = Part::Capture(name.to_owned());
        let mut section = Section::new(
            owner_key.to_vec(),
            part.clone(),
            Some(sub_range(atom, range.clone())),
            Verdict::Offered,
        );

        // `list<ld>` / `ExternArgv` inside a sequence hole.
        if let Some(command) = extern_argv_command(&def.shape) {
            let whole = range.start..cx.word().len();
            let cur = range.start + typed.len();
            self.answer_argv_of(cx, command, ",", whole, cur, sections);
            return;
        }

        let (base_shape, completion) = shape_and_completion(self.catalog, &def.shape);
        let empty_skip = BTreeSet::new();

        if let Some(comp) = completion {
            match comp {
                Completion::Delegation(Delegation::ArgvOf { command, split }) => {
                    let whole = range.start..cx.word().len();
                    let cur = range.start + typed.len();
                    self.answer_argv_of(
                        cx,
                        &command.item,
                        split.as_deref().unwrap_or(","),
                        whole,
                        cur,
                        sections,
                    );
                    return;
                }
                Completion::Delegation(Delegation::Command {
                    until, placeholder, ..
                }) => {
                    // Inside a command body (`find . -exec rm ⌶`), route the nested command (or
                    // defer to CommandLine) AND offer its placeholder/terminators once the command
                    // word is present.
                    if cx.hole > command_from {
                        let before = sections.len();
                        self.route_call(
                            cx.atoms,
                            command_from,
                            cx.hole,
                            typed.len(),
                            cx.fits,
                            cx.depth + 1,
                            sections,
                        );
                        if sections.len() == before {
                            section.verdict = Verdict::Deferred(Deferred::CommandLine {
                                from_atom: command_from,
                                byte_start: cx.atoms[command_from].span.start,
                            });
                            sections.push(section);
                        }
                        crate::router::push_body_terminators(
                            owner_key.to_vec(),
                            &until,
                            placeholder.as_deref(),
                            &cx.words[command_from..cx.hole],
                            atom,
                            range,
                            typed,
                            cx.fits,
                            sections,
                        );
                        return;
                    }
                    if !self.offer_command_head(&mut section, atom, range.clone(), typed, cx.fits) {
                        let byte_start = if command_from == cx.hole {
                            sub_range(atom, range).start
                        } else {
                            cx.atoms[command_from].span.start
                        };
                        section.verdict = Verdict::Deferred(Deferred::CommandLine {
                            from_atom: command_from,
                            byte_start,
                        });
                    }
                    sections.push(section);
                    return;
                }
                comp => {
                    self.answer_completion_source(
                        cx,
                        &mut section,
                        &comp,
                        def.key(),
                        &def.scope_keys,
                        given,
                        labels,
                        range,
                        typed,
                        &empty_skip,
                        false,
                        "unsupported-hole-domain",
                    );
                }
            }
            sections.push(section);
            return;
        }

        match (&base_shape, &def.lexeme) {
            (SyntaxShape::Filepath | SyntaxShape::GlobPattern, _) => {
                self.defer_paths(cx, &mut section, false, range);
            }
            (SyntaxShape::Directory, _) => {
                self.defer_paths(cx, &mut section, true, range);
            }
            (_, Lexeme::OneOf(words)) => {
                for w in words {
                    if (cx.fits)(typed, w) {
                        push_offer(&mut section, atom, &range, w, None, part.clone());
                    }
                }
                section.finish_offers();
            }
            _ => {
                section.verdict = Verdict::Text;
            }
        }
        sections.push(section);
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_table_source(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        source: &TableSource,
        key: Option<&str>,
        scope_keys: &[String],
        given: &[Given],
        range: Range<usize>,
        typed: &str,
        skip: &BTreeSet<String>,
    ) {
        let column = source.column.as_ref().map(|c| c.item.as_str());
        match &source.table {
            TableRef::Builtin(BuiltinTable::Cwd) => self.defer_paths(cx, section, true, range),
            TableRef::Builtin(BuiltinTable::None) => section.verdict = Verdict::Text,
            TableRef::Builtin(table) => {
                self.answer_system(cx, section, *table, range, typed, skip);
            }
            TableRef::Const(val) => {
                let Some(rows) = Table::from_value(val) else {
                    section.verdict = Verdict::Opaque("invalid-const-table".into());
                    return;
                };
                self.narrow_and_offer_table(
                    cx,
                    section,
                    &rows,
                    "const",
                    column,
                    &source.fixed,
                    key,
                    scope_keys,
                    given,
                    range,
                    typed,
                    false,
                    skip,
                );
            }
            TableRef::Provider(decl_id) => {
                self.answer_provider_table(
                    cx,
                    section,
                    *decl_id,
                    column,
                    &source.fixed,
                    key,
                    scope_keys,
                    given,
                    range,
                    typed,
                    skip,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_provider_table(
        &self,
        cx: &Call<'_, '_>,
        section: &mut Section,
        decl_id: DeclId,
        column: Option<&str>,
        fixed: &[FixedColumn],
        key: Option<&str>,
        scope_keys: &[String],
        given: &[Given],
        range: Range<usize>,
        typed: &str,
        skip: &BTreeSet<String>,
    ) {
        let declared = cx.declared(self.catalog);
        let reading = given.first().map_or(&[][..], Vec::as_slice);
        let provider_param_defs = provider_params(self.catalog, decl_id);
        let params: Vec<(String, Vec<String>)> = provider_param_defs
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
        let mut asked = Asked::at(cx.atoms, cx.hole, range.clone(), typed);
        asked.cwd = call_cwd(cx.view, cx.words, cx.scan, cx.hole, cx.inherited.cwd);
        let Some(provided) = self.catalog.provide_table(decl_id, &params, &asked) else {
            if column.is_none() && self.catalog.is_custom_envelope(decl_id, &params, &asked) {
                section.verdict = Verdict::Deferred(Deferred::Custom(decl_id));
            } else {
                section.verdict = Verdict::Empty("unavailable");
            }
            return;
        };
        section.witness = Some(Witness {
            relation: name.clone(),
            status: provided.freshness.to_string(),
        });
        if provided.freshness == Freshness::Refreshing && provided.table.rows().is_empty() {
            section.verdict = Verdict::Empty("refreshing");
            return;
        }
        let narrows = provider_narrows(self.catalog, decl_id);
        self.narrow_and_offer_table(
            cx,
            section,
            &provided.table,
            &name,
            column,
            fixed,
            key,
            scope_keys,
            given,
            range,
            typed,
            narrows,
            skip,
        );
        if narrows {
            for offer in &mut section.offers {
                offer.pre_filtered = true;
            }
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
        key: Option<&str>,
        scope_keys: &[String],
        given: &[Given],
        range: Range<usize>,
        typed: &str,
        narrows: bool,
        skip: &BTreeSet<String>,
    ) {
        if rows.rows().is_empty() {
            section.verdict = Verdict::Empty("empty");
            return;
        }
        let Some(column) = rows.resolve_column(explicit_column, key) else {
            section.verdict = Verdict::Opaque(format!("no-column:{source}"));
            return;
        };
        let fixed: Vec<&[String]> = (rows.rows().iter())
            .map(Vec::as_slice)
            .filter(|row| {
                fixed_cols
                    .iter()
                    .all(|f| rows.cell(row, &f.column.item) == Some(f.value.item.as_str()))
            })
            .collect();
        let own = key.map(|k| k.trim_start_matches(['-', '+', '/']));
        let joins: Vec<&str> = (scope_keys.iter())
            .map(String::as_str)
            .filter(|&k| Some(k) != own && k != column && rows.column(k).is_some())
            .collect();
        let part = section.owner.part.clone();
        let atom = &cx.atoms[cx.hole];
        let mut offered = BTreeSet::new();
        let mut narrowed_away = false;
        for reading in given {
            let mut filters = Vec::new();
            let mut kept = fixed.clone();
            for &join_key in &joins {
                let values = values_for_join(reading, join_key);
                if values.is_empty() {
                    continue;
                }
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
                if skip.contains(value)
                    || !(narrows || (cx.fits)(typed, value))
                    || !offered.insert(value.to_owned())
                {
                    continue;
                }
                let description = (column != "description")
                    .then(|| rows.cell(row, "description"))
                    .flatten()
                    .map(str::to_owned);
                push_offer(section, atom, &range, value, description, part.clone());
            }
        }
        if section.offers.is_empty() {
            section.verdict = Verdict::Empty(if narrowed_away {
                "join-empty"
            } else {
                "no-match"
            });
        }
    }

    fn answer_argv_of(
        &self,
        cx: &Call<'_, '_>,
        command: &str,
        split: &str,
        range: Range<usize>,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        let atom = &cx.atoms[cx.hole];
        let word = &cx.word()[range.clone()];
        let cursor = at.clamp(range.start, range.end) - range.start;
        let mut atoms: Vec<Atom<'_>> = command
            .split_whitespace()
            .map(|word| Atom {
                text: Some(word),
                spread: false,
                span: atom.span.start..atom.span.start,
                inner: None,
                quoting: atom.quoting,
            })
            .collect();
        if atoms.is_empty() {
            return;
        }
        let (mut start, mut hole, mut typed) = (0, None, 0);
        for piece in word.split(split) {
            let piece_range = range.start + start..range.start + start + piece.len();
            if hole.is_none() && start <= cursor && cursor <= start + piece.len() {
                hole = Some(atoms.len());
                typed = cursor - start;
            }
            atoms.push(Atom {
                text: Some(piece),
                spread: false,
                span: sub_range(atom, piece_range.clone()),
                inner: atom.inner.as_ref().map(|_| sub_range(atom, piece_range)),
                quoting: atom.quoting,
            });
            start += piece.len() + split.len();
        }
        if let Some(hole) = hole {
            self.route_call(&atoms, 0, hole, typed, cx.fits, cx.depth + 1, sections);
        }
    }
}

pub(crate) fn extern_argv_command(shape: &SyntaxShape) -> Option<&str> {
    match shape.strip_completion() {
        SyntaxShape::List(inner) => match inner.strip_completion() {
            SyntaxShape::ExternArgv(cmd) => Some(cmd.as_str()),
            _ => None,
        },
        SyntaxShape::ExternArgv(cmd) => Some(cmd.as_str()),
        _ => None,
    }
}
