//! The single-pass scanner of a call's words directly over a [`CallView`].
//!
//! Option spellings are inferred from the view's options: exact spelling, glued spellings
//! (`-I<dir>`, `+<toolchain>`, `"-c:<stream>"`), unique `--prefix` (`@prefix`), and one-letter
//! clusters (`-xvf`); `--long=value` attaches a value. Options and positionals intermix, `--` ends
//! options unless `@no-terminator`, a command tail stops them unless `--lazy`, and `@bundle` reads
//! a first word of option letters (`tar xvf`).

use crate::{
    call_view::{
        CallView, OptionArity, PosKind, PosShape, is_sequence_shape, list_words, parse_terminators,
        shape_and_completion,
    },
    earley::{Compiled, Cursor, Granularity, Input},
    router::Catalog,
};
use nu_protocol::{Completion, Delegation, SyntaxShape};
use std::{collections::VecDeque, ops::Range};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Terminator,
    /// Option index into [`CallView::options`].
    Option {
        slot: usize,
    },
    /// Value attached to option index into [`CallView::options`].
    Attached {
        slot: usize,
    },
    /// Following word consumed by option index into [`CallView::options`].
    Operand {
        slot: usize,
    },
    /// Positional index into [`CallView::positionals`] (`None` if past all positionals).
    Positional {
        slot: Option<usize>,
    },
    /// Word-level rest or command/script tail; index into [`CallView::positionals`].
    Tail {
        slot: usize,
    },
    /// Command body owned by option index into [`CallView::options`] (`-exec ... ;`).
    Body {
        slot: usize,
    },
    /// Terminator ending a command body of option index into [`CallView::options`].
    Ends {
        slot: usize,
    },
    Name,
    Unknown,
    Spread,
    Unproved,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Event {
    pub atom: usize,
    pub sub: Range<usize>,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub from: usize,
    pub events: Vec<Event>,
    /// Option index into [`CallView::options`] still awaiting a following operand word.
    pub pending: Option<usize>,
    pub options_allowed_at_hole: bool,
}

impl Scan {
    /// Scan `words` starting at `from` with active cursor atom `hole`.
    pub fn of(
        view: &CallView,
        catalog: &dyn Catalog,
        words: &[Option<&str>],
        spreads: &[bool],
        from: usize,
        hole: usize,
    ) -> Self {
        let terminator = !view.no_terminator;
        let is_rest = |p: usize| view.positionals[p].kind == PosKind::Rest;
        let mut positionals = positionals_for(view, false);
        let after_terminator: Vec<usize> = (0..view.positionals.len())
            .filter(|&p| view.positionals[p].post_terminator)
            .collect();
        let mut rest_slot = positionals.last().copied().filter(|&p| is_rest(p));

        let (mut options, mut pos) = (true, 0usize);
        let mut owed: Option<(usize, Option<usize>)> = None;
        let mut queued: VecDeque<usize> = VecDeque::new();
        let owe = |opt: usize| match view.options[opt].arity {
            OptionArity::Words(n) => (opt, Some(n.max(1))),
            OptionArity::UntilOption => (opt, None),
            _ => (opt, Some(1)),
        };
        let (mut unproved, mut tail, mut body) = (false, None::<usize>, None::<(usize, usize)>);
        let mut rest_started: Option<usize> = None;
        let mut events = Vec::new();
        let mut options_allowed_at_hole = false;

        for atom in from..words.len() {
            let typing = atom == hole;
            let said = words[atom];
            let whole = 0..said.map_or(0, str::len);
            let mut push = |kind, sub: Range<usize>| events.push(Event { atom, sub, kind });

            if let Some(slot) = tail {
                let lazy = is_lazy_command_positional(view, catalog, slot);
                if lazy && let Some((opt, left)) = owed {
                    owed = left.filter(|&n| n > 1).map(|n| (opt, Some(n - 1)));
                    push(Kind::Operand { slot: opt }, whole);
                    continue;
                }
                let known = (said.filter(|w| lazy && !typing && starts_option(view, w)))
                    .and_then(|w| spelled(view, catalog, w));
                if let Some((parts, pend)) = known {
                    owed = pend.map(owe);
                    for (k, sub) in parts {
                        push(k, sub);
                    }
                } else {
                    push(Kind::Tail { slot }, whole);
                }
                continue;
            }
            if unproved {
                push(Kind::Unproved, whole);
                continue;
            }
            if spreads.get(atom).copied().unwrap_or(false) {
                unproved = true;
                push(Kind::Spread, whole);
                continue;
            }
            if let Some((slot, start)) = body {
                if let Some(until) = option_command_until(view, catalog, slot) {
                    let terms = parse_terminators(&until);
                    let body_words = &words[start..atom];
                    if !typing && said.is_some_and(|w| terms.iter().any(|t| t.ends(w, body_words)))
                    {
                        body = None;
                        push(Kind::Ends { slot }, whole);
                    } else {
                        push(Kind::Body { slot }, whole);
                    }
                    continue;
                }
                body = None;
            }
            match owed {
                Some((_, None))
                    if said.is_some_and(|w| starts_option(view, w) || is_leader(view, w)) =>
                {
                    owed = None;
                }
                Some((slot, None)) => {
                    push(Kind::Operand { slot }, whole);
                    continue;
                }
                Some((slot, Some(left))) => {
                    owed = (left > 1)
                        .then_some((slot, Some(left - 1)))
                        .or_else(|| queued.pop_front().map(owe));
                    if option_command_until(view, catalog, slot).is_some() {
                        body = Some((slot, atom));
                        push(Kind::Body { slot }, whole);
                    } else {
                        push(Kind::Operand { slot }, whole);
                    }
                    continue;
                }
                None => {}
            }
            if typing {
                options_allowed_at_hole = options;
            }
            let positional = positionals.get(pos).or(rest_slot.as_ref());
            match said {
                Some("--") if terminator && !typing && options => {
                    options = false;
                    if !after_terminator.is_empty() {
                        positionals = after_terminator.clone();
                        rest_slot = positionals.last().copied().filter(|&p| is_rest(p));
                        pos = 0;
                    }
                    push(Kind::Terminator, whole);
                }
                Some(lead) if options && typing && is_leader(view, lead) => {
                    push(Kind::Name, whole);
                }
                Some(opt)
                    if options
                        && starts_option(view, opt)
                        && (opt.starts_with('-')
                            || spelled(view, catalog, opt).is_some()
                            || (typing && spellings(view).any(|sp| sp.starts_with(opt)))) =>
                {
                    match spelled(view, catalog, opt) {
                        Some((parts, pend)) => {
                            owed = pend.map(owe);
                            for (k, sub) in parts {
                                push(k, sub);
                            }
                        }
                        None if typing
                            && (spellings(view).any(|sp| sp.starts_with(opt))
                                || !positional.is_some_and(|&p| {
                                    reads_sequence(view, p)
                                        || argv_of_words_command(view, catalog, p).is_some()
                                })) =>
                        {
                            push(Kind::Name, whole);
                        }
                        None if typing => {
                            if let Some(&slot) = positional {
                                tail = Some(slot);
                                push(Kind::Tail { slot }, whole);
                            } else {
                                push(Kind::Name, whole);
                            }
                        }
                        None => {
                            if let Some(&slot) =
                                positional.filter(|&&p| starts_argv_tail(view, catalog, p, opt))
                            {
                                tail = Some(slot);
                                push(Kind::Tail { slot }, whole);
                            } else if let Some(&slot) = positional.filter(|&&p| {
                                rest_started == Some(p)
                                    && matches!(
                                        &view.positionals[p].shape,
                                        PosShape::Single(shape)
                                            if matches!(
                                                shape_and_completion(catalog, shape).1,
                                                Some(Completion::Command(_))
                                            )
                                    )
                            }) {
                                push(Kind::Positional { slot: Some(slot) }, whole);
                            } else {
                                unproved = true;
                                push(Kind::Unknown, whole);
                            }
                        }
                    }
                }
                Some(word)
                    if view.bundle
                        && atom == from
                        && !typing
                        && !word.is_empty()
                        && !word.starts_with('-')
                        && let Some((parts, waiting)) = spelled_bundle(view, word) =>
                {
                    queued = waiting.into();
                    owed = queued.pop_front().map(owe);
                    for (k, sub) in parts {
                        push(k, sub);
                    }
                }
                _ => match typed_positional(view, catalog, &positionals, pos, said, typing) {
                    Some(&slot) if reads_words(view, catalog, slot) => {
                        tail = Some(slot);
                        push(Kind::Tail { slot }, whole);
                    }
                    Some(&slot) => {
                        pos = positionals.iter().position(|&p| p == slot).unwrap_or(pos);
                        if is_rest(slot) {
                            rest_started = Some(slot);
                        } else {
                            pos += 1;
                        }
                        push(Kind::Positional { slot: Some(slot) }, whole);
                    }
                    None => push(Kind::Positional { slot: None }, whole),
                },
            }
        }
        Self {
            from,
            events,
            pending: owed.map(|(slot, _)| slot),
            options_allowed_at_hole,
        }
    }

    pub fn of_atom(&self, atom: usize) -> impl Iterator<Item = &Event> + '_ {
        self.events.iter().filter(move |e| e.atom == atom)
    }

    pub fn at(&self, atom: usize, byte_in_atom: usize) -> Option<&Event> {
        self.of_atom(atom)
            .filter(|e| e.sub.start <= byte_in_atom && byte_in_atom <= e.sub.end)
            .last()
    }

    pub fn tail_start(&self) -> Option<usize> {
        self.events
            .iter()
            .find(|e| matches!(e.kind, Kind::Tail { .. }))
            .map(|e| e.atom)
    }
}

/// Positional indices reachable on `view` before or after a literal `--` terminator.
///
/// `--` only ends the options: what follows it may be written without it (`git blame main file`),
/// unless a rest positional before `--` takes every word.
pub(crate) fn positionals_for(view: &CallView, after_term: bool) -> Vec<usize> {
    let is_rest = |p: usize| view.positionals[p].kind == PosKind::Rest;
    let (mut before, after): (Vec<usize>, Vec<usize>) =
        (0..view.positionals.len()).partition(|&p| !view.positionals[p].post_terminator);
    if after_term {
        return if !after.is_empty() { after } else { before };
    }
    if !before.last().is_some_and(|&p| is_rest(p)) {
        before.extend(&after);
    }
    before
}

/// Every spelling an option of `view` may begin with: its long/leading spelling and short option.
pub fn spellings(view: &CallView) -> impl Iterator<Item = &str> + '_ {
    view.options
        .iter()
        .flat_map(|opt| [Some(opt.leading.as_str()), opt.short.as_deref()])
        .flatten()
}

fn leads_options(view: &CallView, c: char) -> bool {
    c == '-' || (!c.is_alphanumeric() && spellings(view).any(|sp| sp.starts_with(c)))
}

/// Whether `word` is spelled like an option of `view`.
pub fn starts_option(view: &CallView, word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| leads_options(view, c)) && chars.next().is_some()
}

/// Whether `word` is a single punctuation character that begins an option of `view` (`-`, `+`, `/`).
pub fn is_leader(view: &CallView, word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| leads_options(view, c)) && chars.next().is_none()
}

pub fn spelling_of(s: &str) -> &str {
    match s.split_once('=') {
        Some((name, _)) if s.starts_with("--") => name,
        _ => s,
    }
}

fn short_option(view: &CallView, ch: char) -> Option<usize> {
    let mut buf = [0u8; 5];
    buf[0] = b'-';
    let len = ch.encode_utf8(&mut buf[1..]).len() + 1;
    view.option(std::str::from_utf8(&buf[..len]).ok()?)
}

/// Whether `word` is a single-dash short-option cluster (`-Syu`, `-yuS`) mentioning short switch
/// `opt_idx` before any option that consumes the rest of the word as an attached value (Gap 4).
pub(crate) fn cluster_mentions_option(view: &CallView, word: &str, opt_idx: usize) -> bool {
    if !word.starts_with('-')
        || word.starts_with("--")
        || word.len() <= 2
        || word.contains('=')
        || view.options.get(opt_idx).map(|o| o.arity) != Some(OptionArity::Switch)
    {
        return false;
    }
    for ch in word[1..].chars() {
        if let Some(found) = short_option(view, ch) {
            if found == opt_idx {
                return true;
            }
            if view.options[found].arity != OptionArity::Switch {
                // Remaining letters belong to this option's attached value (e.g. `-fSomefile`).
                return false;
            }
        }
    }
    false
}

type Spelled = (Vec<(Kind, Range<usize>)>, Option<usize>);
type Bundled = (Vec<(Kind, Range<usize>)>, Vec<usize>);

fn option_command_until(
    view: &CallView,
    catalog: &dyn Catalog,
    slot: usize,
) -> Option<Vec<String>> {
    let shape = view.options.get(slot)?.value_shape()?;
    match shape_and_completion(catalog, shape).1 {
        Some(Completion::Delegation(Delegation::Command { until, .. })) if !until.is_empty() => {
            Some(until)
        }
        _ => None,
    }
}

fn is_lazy_command_positional(view: &CallView, catalog: &dyn Catalog, slot: usize) -> bool {
    let Some(PosShape::Single(shape)) = view.positionals.get(slot).map(|p| &p.shape) else {
        return false;
    };
    matches!(
        shape_and_completion(catalog, shape).1,
        Some(Completion::Delegation(Delegation::Command {
            lazy: true,
            ..
        }))
    )
}

fn chars_viable(compiled: &Compiled, s: &str) -> bool {
    let fits = |typed: &str, candidate: &str| candidate.starts_with(typed);
    let cursor = Cursor {
        at: s.len(),
        offset: 0,
        fits: &fits,
    };
    compiled
        .parse(Input::Chars(s), Some(cursor))
        .is_ok_and(|p| p.complete || p.viable || !p.candidates.is_empty())
}

fn typed_positional<'p>(
    view: &CallView,
    catalog: &dyn Catalog,
    positionals: &'p [usize],
    pos: usize,
    word: Option<&str>,
    typing: bool,
) -> Option<&'p usize> {
    let rest = positionals
        .last()
        .filter(|&&p| view.positionals[p].kind == PosKind::Rest);
    let mut at = pos;
    while let (Some(&slot), Some(word)) = (positionals.get(at), word)
        && view.positionals[slot].kind == PosKind::Optional
        && (positionals.get(at + 1)).is_some_and(|&next| reads_words(view, catalog, next))
        && !fits_type(view, catalog, slot, word, typing)
    {
        at += 1;
    }
    positionals.get(at).or(rest)
}

fn fits_type(
    view: &CallView,
    catalog: &dyn Catalog,
    slot: usize,
    word: &str,
    typing: bool,
) -> bool {
    match &view.positionals[slot].shape {
        PosShape::Literal(lit) => word == lit,
        PosShape::Words(_) => true,
        PosShape::Single(shape) => {
            if is_sequence_shape(catalog, shape) {
                let compiled = Compiled::for_shape(
                    catalog,
                    shape,
                    Some(&view.positionals[slot].name),
                    &view.join_keys,
                    true,
                    Granularity::Chars,
                );
                return if typing {
                    chars_viable(&compiled, word)
                } else {
                    compiled
                        .parse(Input::Chars(word), None)
                        .is_ok_and(|p| p.complete)
                };
            }
            let (base, completion) = shape_and_completion(catalog, shape);
            match (&completion, &base) {
                (Some(Completion::List(words)), _) => list_words(words).iter().any(|w| w == word),
                (_, SyntaxShape::Int) => {
                    let s = word.strip_prefix('-').unwrap_or(word);
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
                }
                (_, SyntaxShape::Boolean) => matches!(word, "true" | "false"),
                _ => true,
            }
        }
    }
}

fn spelled_glued(view: &CallView, catalog: &dyn Catalog, s: &str) -> Option<Spelled> {
    let (slot, lead) = (view.options.iter().enumerate())
        .filter(|(_, opt)| opt.is_glued() && s.starts_with(&opt.leading))
        .filter(|(_, opt)| {
            chars_viable(
                &Compiled::for_glued(catalog, &opt.flag, &view.join_keys, true),
                s,
            )
        })
        .map(|(i, opt)| (i, opt.leading.as_str()))
        .max_by_key(|(_, lead)| lead.len())?;
    let parts = vec![
        (Kind::Option { slot }, 0..lead.len()),
        (Kind::Attached { slot }, lead.len()..s.len()),
    ];
    let waits = view.options[slot].arity.expects_operand().then_some(slot);
    Some((parts, waits))
}

fn finish_long_option(
    view: &CallView,
    slot: usize,
    name_len: usize,
    s_len: usize,
) -> Option<Spelled> {
    let arity = view.options[slot].arity;
    if name_len < s_len {
        return (arity != OptionArity::Switch).then(|| {
            (
                vec![
                    (Kind::Option { slot }, 0..name_len),
                    (Kind::Attached { slot }, name_len + 1..s_len),
                ],
                None,
            )
        });
    }
    Some((
        vec![(Kind::Option { slot }, 0..s_len)],
        arity.expects_operand().then_some(slot),
    ))
}

fn spelled_prefix(view: &CallView, s: &str) -> Option<Spelled> {
    let name = spelling_of(s);
    let mut matching = (0..view.options.len()).filter(|&i| {
        let opt = &view.options[i];
        !opt.is_glued() && opt.leading.starts_with("--") && opt.leading.starts_with(name)
    });
    let slot = match (matching.next(), matching.next()) {
        (Some(only), None) if name.len() > 2 => only,
        _ => return None,
    };
    finish_long_option(view, slot, name.len(), s.len())
}

fn spelled(view: &CallView, catalog: &dyn Catalog, s: &str) -> Option<Spelled> {
    let name = spelling_of(s);
    if let Some(slot) = view.option(name).filter(|&i| !view.options[i].is_glued()) {
        return finish_long_option(view, slot, name.len(), s.len());
    }
    if let Some(found) = spelled_glued(view, catalog, s) {
        return Some(found);
    }
    if view.prefix
        && s.starts_with("--")
        && let Some(found) = spelled_prefix(view, s)
    {
        return Some(found);
    }
    if !s.starts_with('-') || s.starts_with("--") {
        return None;
    }
    spelled_cluster(view, s, 1)
}

fn spelled_cluster(view: &CallView, s: &str, skip_bytes: usize) -> Option<Spelled> {
    let mut out = Vec::new();
    for (rel, ch) in s[skip_bytes..].char_indices() {
        let at = skip_bytes + rel;
        let end = at + ch.len_utf8();
        let slot = short_option(view, ch)?;
        let start = if at == skip_bytes { 0 } else { at };
        out.push((Kind::Option { slot }, start..end));
        let arity = view.options[slot].arity;
        if arity == OptionArity::Switch {
            continue;
        }
        if end < s.len() {
            out.push((Kind::Attached { slot }, end..s.len()));
            return Some((out, None));
        }
        return Some((out, arity.expects_operand().then_some(slot)));
    }
    (!out.is_empty()).then_some((out, None))
}

fn spelled_bundle(view: &CallView, word: &str) -> Option<Bundled> {
    let mut parts = Vec::new();
    let mut waiting = Vec::new();
    for (at, ch) in word.char_indices() {
        let slot = short_option(view, ch)?;
        parts.push((Kind::Option { slot }, at..at + ch.len_utf8()));
        if view.options[slot].arity.expects_operand() {
            waiting.push(slot);
        }
    }
    Some((parts, waiting))
}

/// Command targeted by a word-level `...rest: string@(argv-of CMD)` (without `--split`).
pub(crate) fn argv_of_words_command(
    view: &CallView,
    catalog: &dyn Catalog,
    slot: usize,
) -> Option<String> {
    let pos = view.positionals.get(slot)?;
    if pos.kind != PosKind::Rest {
        return None;
    }
    let PosShape::Single(shape) = &pos.shape else {
        return None;
    };
    match shape_and_completion(catalog, shape).1 {
        Some(Completion::Delegation(Delegation::ArgvOf {
            command,
            split: None,
        })) => Some(command.item),
        _ => None,
    }
}

pub(crate) fn reads_words(view: &CallView, catalog: &dyn Catalog, slot: usize) -> bool {
    let Some(pos) = view.positionals.get(slot) else {
        return false;
    };
    if pos.kind != PosKind::Rest {
        return false;
    }
    match &pos.shape {
        PosShape::Words(_) => true,
        PosShape::Single(shape) => matches!(
            shape_and_completion(catalog, shape).1,
            Some(Completion::Delegation(
                Delegation::Command { .. }
                    | Delegation::Script { .. }
                    | Delegation::Remote { .. }
                    | Delegation::ArgvOf { split: None, .. }
            ))
        ),
        PosShape::Literal(_) => false,
    }
}

pub(crate) fn reads_sequence(view: &CallView, slot: usize) -> bool {
    view.positionals
        .get(slot)
        .is_some_and(|pos| pos.kind == PosKind::Rest && matches!(pos.shape, PosShape::Words(_)))
}

fn starts_argv_tail(view: &CallView, catalog: &dyn Catalog, slot: usize, word: &str) -> bool {
    if argv_of_words_command(view, catalog, slot).is_some() {
        return true;
    }
    let Some(pos) = view.positionals.get(slot) else {
        return false;
    };
    if pos.kind != PosKind::Rest {
        return false;
    }
    let PosShape::Words(holes) = &pos.shape else {
        return false;
    };
    let compiled = Compiled::for_words(catalog, holes, &view.join_keys, true);
    let as_command = |reading: &crate::earley::Reading| {
        (reading.bindings.iter()).any(|b| {
            b.atom == 0
                && matches!(
                    shape_and_completion(catalog, &compiled.hole(b.hole).shape).1,
                    Some(Completion::Delegation(Delegation::Command { .. }))
                )
        })
    };
    compiled
        .parse(Input::Words(&[Some(word)]), None)
        .is_ok_and(|p| p.viable && !(p.complete && p.readings.iter().all(as_command)))
}
