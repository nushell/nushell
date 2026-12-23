//! The single-pass scanner of a call's words directly over a [`CallView`].
//!
//! Option spellings are inferred from the view's options: exact spelling, glued spellings
//! (`-I<dir>`, `+<toolchain>`, `"-c:<stream>"`), unique `--prefix` (`@prefix`), and one-letter
//! clusters (`-xvf`); `--long=value` attaches a value. Options and positionals intermix, `--` ends
//! options unless `@no-terminator`, a command tail stops them, and `@bundle` reads a first word of
//! option letters (`tar xvf`).

use crate::{
    call_view::{
        CallView, OptionArity, OptionView, PosKind, PosShape, is_sequence_shape, list_words,
        parse_terminators, shape_and_completion,
    },
    check::positional_mismatches,
    earley::{Compiled, Cursor, Input, Lexeme, MAX_ITEMS, Work, begins, leaf_lexeme},
    router::{Declarations, TailDelegation, command_delegation, tail_delegation},
};
use nu_protocol::{Completion, FlagValue, SyntaxShape};
use std::{collections::VecDeque, ops::Range};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Terminator,
    Option { slot: usize },
    Attached { slot: usize },
    Operand { slot: usize },
    Positional { slot: Option<usize> },
    Tail { slot: usize },
    Body { slot: usize },
    Ends { slot: usize },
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

/// One option a call writes, and the values it is given: the one attached to its name, and the
/// words after it that it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub slot: usize,
    /// The event of its name.
    pub option: usize,
    /// The events of its values, in order.
    pub values: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub from: usize,
    pub events: Vec<Event>,
    /// The options the events write, in order, each with the events of its values.
    pub occurrences: Vec<Occurrence>,
    pub pending: Option<usize>,
    pub options_allowed_at_hole: bool,
}

/// The parts a word is read as, and whether the last option among them owes the words after it.
type Spelled = (Vec<(Kind, Range<usize>)>, bool);

/// The events of a scan as they are made, with the option occurrences they make up.
#[derive(Default)]
struct Events {
    events: Vec<Event>,
    occurrences: Vec<Occurrence>,
}

impl Events {
    /// Add the event of `kind` at `sub` of word `atom`. The name of an option begins an
    /// occurrence of it, and a value attached to it is that occurrence's.
    fn push(&mut self, atom: usize, kind: Kind, sub: Range<usize>) {
        let at = self.events.len();
        match kind {
            Kind::Option { slot } => self.occurrences.push(Occurrence {
                slot,
                option: at,
                values: Vec::new(),
            }),
            Kind::Attached { .. } => {
                if let Some(last) = self.occurrences.last_mut() {
                    last.values.push(at);
                }
            }
            _ => {}
        }
        self.events.push(Event { atom, sub, kind });
    }

    /// Add the event of a word that occurrence `owed` takes as one of its values.
    fn give(&mut self, owed: usize, atom: usize, kind: Kind, sub: Range<usize>) {
        if let Some(occurrence) = self.occurrences.get_mut(owed) {
            occurrence.values.push(self.events.len());
        }
        self.events.push(Event { atom, sub, kind });
    }
}

impl Scan {
    /// Scan `words` starting at `from` with active cursor atom `hole`.
    pub fn of(
        view: &CallView,
        catalog: &dyn Declarations,
        words: &[Option<&str>],
        spreads: &[bool],
        from: usize,
        hole: usize,
    ) -> Self {
        let is_rest = |p: usize| view.positionals[p].kind == PosKind::Rest;
        let mut positionals = positionals_for(view, false);
        let after_term: Vec<usize> = (0..view.positionals.len())
            .filter(|&p| view.positionals[p].post_terminator)
            .collect();
        let rest_of = |positionals: &[usize]| positionals.iter().copied().find(|&p| is_rest(p));
        let mut rest_slot = rest_of(&positionals);

        let (mut options, mut pos, mut options_allowed_at_hole) = (true, 0usize, false);
        // The occurrence of an option that is owed words, and those owed them next.
        let (mut owed, mut queued) = (None::<usize>, VecDeque::new());
        let (mut unproved, mut tail, mut body, mut rest_started) = (false, None, None, None);
        let mut events = Events::default();

        for atom in from..words.len() {
            let (typing, said) = (atom == hole, words[atom]);
            let whole = 0..said.map_or(0, str::len);

            if let Some(slot) = tail {
                events.push(atom, Kind::Tail { slot }, whole);
                continue;
            }
            if unproved {
                events.push(atom, Kind::Unproved, whole);
                continue;
            }
            if spreads.get(atom).copied().unwrap_or(false) {
                // `...$list` may be all the words that the options still owed some take.
                for &at in owed.iter().chain(&queued) {
                    events.occurrences[at].values.push(events.events.len());
                }
                events.push(atom, Kind::Spread, whole);
                unproved = true;
                continue;
            }
            // The words of a command line an option takes are its values, up to the one that
            // ends it.
            if let Some((at, slot, start)) = body {
                if let Some(until) = option_until(view, catalog, slot) {
                    let terms = parse_terminators(&until);
                    let ended = !typing
                        && said
                            .is_some_and(|w| terms.iter().any(|t| t.ends(w, &words[start..atom])));
                    if ended {
                        body = None;
                        events.push(atom, Kind::Ends { slot }, whole);
                    } else {
                        events.give(at, atom, Kind::Body { slot }, whole);
                    }
                    continue;
                }
                body = None;
            }
            if let Some(at) = owed {
                let Occurrence {
                    slot, ref values, ..
                } = events.occurrences[at];
                let arity = view.options[slot].arity;
                if arity.ends_at_option(values.len())
                    && said.is_some_and(|w| starts_option(view, w) || is_leader(view, w))
                {
                    owed = None;
                } else {
                    owed = (arity.takes_more(values.len() + 1))
                        .then_some(at)
                        .or_else(|| queued.pop_front());
                    let kind = if option_until(view, catalog, slot).is_some() {
                        body = Some((at, slot, atom));
                        Kind::Body { slot }
                    } else {
                        Kind::Operand { slot }
                    };
                    events.give(at, atom, kind, whole);
                    continue;
                }
            }
            if typing {
                options_allowed_at_hole = options;
            }
            let positional = positionals.get(pos).or(rest_slot.as_ref());
            if said == Some("--") && !view.no_terminator && !typing && options {
                options = false;
                if !after_term.is_empty() {
                    positionals.clone_from(&after_term);
                    rest_slot = rest_of(&positionals);
                    pos = 0;
                }
                events.push(atom, Kind::Terminator, whole);
                continue;
            }
            if said.is_some_and(|w| options && typing && is_leader(view, w)) {
                events.push(atom, Kind::Name, whole);
                continue;
            }
            // A value a positional lists is that positional where it goes, unless a flag is
            // spelled so: `-extra` of `term: string@["-extra"]` is no `-e xtra`.
            if let Some(opt) = said.filter(|w| {
                options
                    && starts_option(view, w)
                    && (view.option(w).is_some()
                        || !positional.is_some_and(|&p| spells_positional(view, catalog, p, w)))
            }) {
                if let Some((parts, owes)) = spelled(view, catalog, opt) {
                    parts
                        .into_iter()
                        .for_each(|(k, sub)| events.push(atom, k, sub));
                    owed = owes.then(|| events.occurrences.len() - 1);
                    continue;
                }
                let matches_prefix = spellings(view).any(|sp| sp.starts_with(opt));
                if typing && (opt.starts_with('-') || matches_prefix) {
                    let tail_slot = (!matches_prefix)
                        .then_some(positional)
                        .flatten()
                        .copied()
                        .filter(|&p| {
                            matches!(rest_shape(view, p), Some(PosShape::Words(_)))
                                || argv_of_words_command(view, catalog, p).is_some()
                        });
                    match tail_slot {
                        Some(slot) => {
                            tail = Some(slot);
                            events.push(atom, Kind::Tail { slot }, whole);
                        }
                        None => events.push(atom, Kind::Name, whole),
                    }
                    continue;
                }
                if !typing && !is_signed_number(opt) {
                    if let Some(&slot) = positional.filter(|&&p| starts_argv_tail(view, catalog, p, opt)) {
                        tail = Some(slot);
                        events.push(atom, Kind::Tail { slot }, whole);
                    } else if let Some(&slot) = positional.filter(|&&p| {
                        rest_started == Some(p)
                            && matches!(
                                &view.positionals[p].shape,
                                PosShape::Single(s) if matches!(shape_and_completion(catalog, s).1, Some(Completion::Command(_)))
                            )
                    }) {
                        events.push(atom, Kind::Positional { slot: Some(slot) }, whole);
                    } else {
                        // An option the command does not declare is read as the parser reads
                        // it, as a switch: the words after it keep their places. A declaration
                        // that lacks an option is a common one, and must not cost the command
                        // all that it does declare.
                        events.push(atom, Kind::Unknown, whole);
                    }
                    continue;
                }
            }
            if let Some(word) = said.filter(|w| {
                view.bundle && atom == from && !typing && !w.is_empty() && !w.starts_with('-')
            }) && let Some(parts) = spelled_bundle(view, word)
            {
                let first = events.occurrences.len();
                parts
                    .into_iter()
                    .for_each(|(k, sub)| events.push(atom, k, sub));
                // Each letter that takes a value takes the next word that none before it took.
                queued = (first..events.occurrences.len())
                    .filter(|&at| view.options[events.occurrences[at].slot].arity.owes(0))
                    .collect();
                owed = queued.pop_front();
                continue;
            }
            match typed_positional(view, catalog, &positionals, pos, said, typing) {
                // A `--` where a command line begins is no part of it (`mosh host -- top`), as
                // it isn't where options still end at it.
                Some(&slot)
                    if said == Some("--")
                        && !typing
                        && !view.no_terminator
                        && reads_words(view, catalog, slot) =>
                {
                    events.push(atom, Kind::Terminator, whole);
                }
                Some(&slot) if reads_words(view, catalog, slot) => {
                    tail = Some(slot);
                    events.push(atom, Kind::Tail { slot }, whole);
                }
                Some(&slot) => {
                    pos = positionals.iter().position(|&p| p == slot).unwrap_or(pos);
                    if is_rest(slot) {
                        rest_started = Some(slot)
                    } else {
                        pos += 1
                    }
                    events.push(atom, Kind::Positional { slot: Some(slot) }, whole);
                }
                None => events.push(atom, Kind::Positional { slot: None }, whole),
            }
            // `@options-first`: the words after the first positional are its arguments.
            options &= !view.options_first;
        }
        let Events {
            mut events,
            occurrences,
        } = events;
        give_tails(view, &positionals, words, &mut events);
        Self {
            from,
            events,
            pending: owed.map(|at| occurrences[at].slot),
            occurrences,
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

/// Give the positionals declared after a rest (`...sources: path, destination: path`) the last of
/// the words it read, in order: the rest reads the words before them. An empty word, as past the
/// end of a call or where nothing is typed yet, is no last word.
fn give_tails(
    view: &CallView,
    positionals: &[usize],
    words: &[Option<&str>],
    events: &mut [Event],
) {
    let is_rest = |p: usize| view.positionals[p].kind == PosKind::Rest;
    let Some(at) = positionals.iter().position(|&p| is_rest(p)) else {
        return;
    };
    let (rest, tails) = (positionals[at], &positionals[at + 1..]);
    let read: Vec<usize> = (events.iter().enumerate())
        .filter(|(_, e)| e.kind == Kind::Positional { slot: Some(rest) })
        .filter(|(_, e)| words.get(e.atom).copied().flatten() != Some(""))
        .map(|(i, _)| i)
        .collect();
    let given = read.len().min(tails.len());
    for (&event, &tail) in read[read.len() - given..]
        .iter()
        .zip(&tails[tails.len() - given..])
    {
        events[event].kind = Kind::Positional { slot: Some(tail) };
    }
}

fn rest_shape(view: &CallView, slot: usize) -> Option<&PosShape> {
    view.positionals
        .get(slot)
        .filter(|p| p.kind == PosKind::Rest)
        .map(|p| &p.shape)
}

pub(crate) fn positionals_for(view: &CallView, after_term: bool) -> Vec<usize> {
    let (mut before, after): (Vec<usize>, Vec<usize>) =
        (0..view.positionals.len()).partition(|&p| !view.positionals[p].post_terminator);
    if after_term {
        return if after.is_empty() { before } else { after };
    }
    if !(before.iter()).any(|&p| view.positionals[p].kind == PosKind::Rest) {
        before.extend(&after);
    }
    before
}

pub fn spellings(view: &CallView) -> impl Iterator<Item = &str> + '_ {
    view.options.iter().flat_map(|opt| {
        [Some(opt.leading.as_str()), opt.short.as_deref()]
            .into_iter()
            .flatten()
            .chain(opt.flag.aliases.iter().map(|alias| alias.item.as_str()))
    })
}

fn leads_options(view: &CallView, c: char) -> bool {
    c == '-' || (!c.is_alphanumeric() && spellings(view).any(|sp| sp.starts_with(c)))
}

/// Whether `word` begins as a signed number does (`-10`, `+5`, `-1e5`, a slice `-3:-1`), which
/// is a value where the command spells no option so: no option's name begins with a digit.
fn is_signed_number(word: &str) -> bool {
    word.strip_prefix(['-', '+'])
        .is_some_and(|number| number.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether `word` is one of the values positional `slot` lists (`listen: string@["--listen=-"]`):
/// a value is itself where it goes, however much it looks like an option.
fn spells_positional(view: &CallView, catalog: &dyn Declarations, slot: usize, word: &str) -> bool {
    match &view.positionals[slot].shape {
        PosShape::Literal(literal) => literal == word,
        PosShape::Single(shape) => matches!(
            leaf_lexeme(catalog, shape, None),
            Lexeme::OneOf { words, folds } if words.iter().any(|w| w.len() == word.len() && begins(word, w, folds))
        ),
        PosShape::Words(_) => false,
    }
}

/// Whether `word` is made only of option leaders, as `--` is: a flag spelled as them and a name
/// (`"--<opt: T>"`) is typed as any option's name is.
pub(crate) fn is_leaders(view: &CallView, word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| leads_options(view, c))
}

pub fn starts_option(view: &CallView, word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| leads_options(view, c)) && chars.next().is_some()
}

pub fn is_leader(view: &CallView, word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| leads_options(view, c)) && chars.next().is_none()
}

pub fn spelling_of(s: &str) -> &str {
    if !s.starts_with(['-', '+', '/']) {
        return s;
    }
    let eq = s
        .bytes()
        .take_while(|b| !matches!(b, b'"' | b'\'' | b'`' | b'\\'))
        .position(|b| b == b'=');
    match eq {
        Some(idx) if idx >= 2 => &s[..idx],
        _ => s,
    }
}

fn short_option(view: &CallView, ch: char) -> Option<usize> {
    let mut buf = [b'-', 0, 0, 0, 0];
    let len = ch.encode_utf8(&mut buf[1..]).len() + 1;
    view.option(std::str::from_utf8(&buf[..len]).ok()?)
}

pub(crate) fn cluster_mentions_option(view: &CallView, word: &str, opt_idx: usize) -> bool {
    word.starts_with('-')
        && !word.starts_with("--")
        && word.len() > 2
        && !word.contains('=')
        && view.options.get(opt_idx).map(|o| o.arity) == Some(OptionArity::Switch)
        && word[1..]
            .chars()
            .filter_map(|ch| short_option(view, ch))
            .take_while(|&i| i == opt_idx || view.options[i].arity == OptionArity::Switch)
            .any(|i| i == opt_idx)
}

/// The words that end the command line an option takes as its value: those its source names
/// (`-exec: string@(command --until [";"])`), or none, for one that runs to the end of the call
/// as its `...` says (`--command: ...string@command`). An option of one command word,
/// `--pager: string@command`, takes no command line: it names the command.
fn option_until(view: &CallView, catalog: &dyn Declarations, slot: usize) -> Option<Vec<String>> {
    let option = view.options.get(slot)?;
    let command = command_delegation(catalog, option.value_shape()?)?;
    let rest = matches!(option.flag.value, FlagValue::Variadic(_));
    (rest || !command.until.is_empty()).then_some(command.until)
}

/// Whether `compiled` reads `s`, or may once more of it is typed.
/// How much of `s` is the leading text of the glued option `opt`, written as it is spelled or as
/// one of its other spellings with the same `=` (or `:`) after it: `--on_error=` of
/// `--on-error(--on_error)=: T`.
fn glued_lead(opt: &OptionView, s: &str) -> Option<usize> {
    if s.starts_with(&opt.leading) {
        return Some(opt.leading.len());
    }
    let joiner = &opt.leading[opt.leading.trim_end_matches(['=', ':']).len()..];
    (opt.flag.aliases.iter())
        .map(|alias| format!("{}{joiner}", alias.item))
        .find(|lead| !joiner.is_empty() && s.starts_with(lead.as_str()))
        .map(|lead| lead.len())
}

/// A glued option's word with the value after its `lead` unquoted, as the program gets it:
/// `--p=5=red` of `--p="5=red"`.
pub(crate) fn glued_unquoted(word: &str, lead: usize) -> std::borrow::Cow<'_, str> {
    match crate::script::unquoted_attached_range(word, lead..word.len()) {
        (value, Some(_)) => format!("{}{}", &word[..lead], &word[value]).into(),
        _ => word.into(),
    }
}

pub(crate) fn chars_viable(compiled: &Compiled, s: &str) -> bool {
    compiled
        .parse(Input::Chars(s), Some(Cursor::new(s.len(), 0)))
        .is_ok_and(|p| p.complete || p.viable || !p.candidates.is_empty())
}

fn typed_positional<'p>(
    view: &CallView,
    catalog: &dyn Declarations,
    positionals: &'p [usize],
    pos: usize,
    word: Option<&str>,
    typing: bool,
) -> Option<&'p usize> {
    let rest = (positionals.iter()).find(|&&p| view.positionals[p].kind == PosKind::Rest);
    let mut at = pos;
    while let (Some(&slot), Some(word)) = (positionals.get(at), word)
        && view.positionals[slot].kind == PosKind::Optional
        && positionals
            .get(at + 1)
            .is_some_and(|&next| reads_words(view, catalog, next))
        && !fits_type(view, catalog, slot, word, typing)
    {
        at += 1;
    }
    positionals.get(at).or(rest)
}

/// Whether `word` is a value of positional `slot`, or, where it is `typing`, may be once more of
/// it is typed.
fn fits_type(
    view: &CallView,
    catalog: &dyn Declarations,
    slot: usize,
    word: &str,
    typing: bool,
) -> bool {
    if !typing {
        let mut work = Work::of(MAX_ITEMS);
        let read = positional_mismatches(catalog, view, slot, word, &mut work);
        return read.is_ok_and(|unfit| unfit.is_empty());
    }
    match &view.positionals[slot].shape {
        PosShape::Literal(lit) => word == lit,
        PosShape::Words(_) => true,
        PosShape::Single(shape) if is_sequence_shape(catalog, shape) => {
            let name = Some(view.positionals[slot].name.as_str());
            chars_viable(
                &Compiled::chars(catalog, shape, name, &view.join_keys),
                word,
            )
        }
        PosShape::Single(shape) => match shape_and_completion(catalog, shape) {
            (_, Some(Completion::List(ws))) => list_words(ws).iter().any(|w| w.starts_with(word)),
            (SyntaxShape::Int, _) => {
                let s = word.strip_prefix('-').unwrap_or(word);
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
            }
            (SyntaxShape::Boolean, _) => ["true", "false"].iter().any(|w| w.starts_with(word)),
            _ => true,
        },
    }
}

/// The parts of a word that names option `slot` in its first `name_len` bytes, and gives it a value
/// after an `=` where it goes on.
fn finish_long(view: &CallView, slot: usize, name_len: usize, s_len: usize) -> Option<Spelled> {
    let arity = view.options[slot].arity;
    if name_len < s_len {
        return (arity != OptionArity::Switch).then(|| {
            (
                vec![
                    (Kind::Option { slot }, 0..name_len),
                    (Kind::Attached { slot }, name_len + 1..s_len),
                ],
                arity.owes(1),
            )
        });
    }
    Some((vec![(Kind::Option { slot }, 0..s_len)], arity.owes(0)))
}

pub(crate) fn spelled(view: &CallView, catalog: &dyn Declarations, s: &str) -> Option<Spelled> {
    let name = spelling_of(s);
    if let Some(slot) = view.option(name).filter(|&i| !view.options[i].is_glued()) {
        return finish_long(view, slot, name.len(), s.len());
    }
    if let Some((slot, lead)) = view
        .options
        .iter()
        .enumerate()
        .filter(|(_, opt)| opt.is_glued())
        .filter_map(|(i, opt)| Some((i, opt, glued_lead(opt, s)?)))
        .filter(|(_, opt, lead)| {
            chars_viable(
                &Compiled::for_glued(catalog, &opt.flag, &view.join_keys),
                &glued_unquoted(s, *lead),
            )
        })
        .map(|(i, _, lead)| (i, lead))
        .max_by_key(|(_, lead)| *lead)
    {
        return Some((
            vec![
                (Kind::Option { slot }, 0..lead),
                (Kind::Attached { slot }, lead..s.len()),
            ],
            view.options[slot].arity.owes(0),
        ));
    }
    if view.prefix && s.starts_with("--") && name.len() > 2 {
        let mut m = (0..view.options.len()).filter(|&i| {
            !view.options[i].is_glued()
                && view.options[i].leading.starts_with("--")
                && view.options[i].leading.starts_with(name)
        });
        if let (Some(only), None) = (m.next(), m.next()) {
            return finish_long(view, only, name.len(), s.len());
        }
    }
    // A one-letter `+` flag reads a value glued to it as a `-` one does: erl's `+A10`.
    if let Some(ch) = s.strip_prefix('+').and_then(|rest| rest.chars().next())
        && let end = 1 + ch.len_utf8()
        && end < s.len()
        && let Some(slot) = view.option(&s[..end])
        && view.options[slot].arity.takes_value()
    {
        return Some((
            vec![
                (Kind::Option { slot }, 0..end),
                (Kind::Attached { slot }, end..s.len()),
            ],
            view.options[slot].arity.owes(1),
        ));
    }
    // Where flags have names, `-stats` is one, unknown, and no `-s` with `tats` glued to it.
    if !s.starts_with('-') || s.starts_with("--") || view.names_flags() {
        return None;
    }
    let mut out = Vec::new();
    for (rel, ch) in s[1..].char_indices() {
        let (at, end, slot) = (1 + rel, 1 + rel + ch.len_utf8(), short_option(view, ch)?);
        out.push((Kind::Option { slot }, (if at == 1 { 0 } else { at })..end));
        let arity = view.options[slot].arity;
        if arity != OptionArity::Switch {
            if end < s.len() {
                let val_start = if s.as_bytes().get(end) == Some(&b'=') {
                    end + 1
                } else {
                    end
                };
                out.push((Kind::Attached { slot }, val_start..s.len()));
                return Some((out, arity.owes(1)));
            }
            return Some((out, arity.owes(0)));
        }
    }
    (!out.is_empty()).then_some((out, false))
}

/// The options a first word of option letters writes (`tar xvf`), one for each letter.
fn spelled_bundle(view: &CallView, word: &str) -> Option<Vec<(Kind, Range<usize>)>> {
    (word.char_indices())
        .map(|(at, ch)| {
            Some((
                Kind::Option {
                    slot: short_option(view, ch)?,
                },
                at..at + ch.len_utf8(),
            ))
        })
        .collect()
}

pub(crate) fn argv_of_words_command(
    view: &CallView,
    catalog: &dyn Declarations,
    slot: usize,
) -> Option<String> {
    let PosShape::Single(shape) = rest_shape(view, slot)? else {
        return None;
    };
    match tail_delegation(catalog, shape) {
        Some(TailDelegation::ArgvWords(cmd)) => Some(cmd),
        _ => None,
    }
}

fn reads_words(view: &CallView, catalog: &dyn Declarations, slot: usize) -> bool {
    match rest_shape(view, slot) {
        Some(PosShape::Words(_)) => true,
        Some(PosShape::Single(s)) => tail_delegation(catalog, s).is_some(),
        Some(PosShape::Literal(_)) | None => false,
    }
}

fn starts_argv_tail(view: &CallView, catalog: &dyn Declarations, slot: usize, word: &str) -> bool {
    if argv_of_words_command(view, catalog, slot).is_some() {
        return true;
    }
    let Some(PosShape::Words(holes)) = rest_shape(view, slot) else {
        return false;
    };
    let compiled = Compiled::for_words(catalog, holes, &view.join_keys);
    let as_cmd = |r: &crate::earley::Reading| {
        r.bindings.iter().any(|b| {
            b.atom == 0 && command_delegation(catalog, &compiled.hole(b.hole).shape).is_some()
        })
    };
    compiled
        .parse(Input::Words(&[Some(word)]), None)
        .is_ok_and(|p| p.viable && !(p.complete && p.readings.iter().all(as_cmd)))
}
