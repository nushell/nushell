//! Data-driven argv parsing profiles and single-pass argv scanner.
//!
//! Each CLI convention (`portable-v1`, `posix-v1`, `openssh-v1`, `ffmpeg-v1`, `single-dash-v1`,
//! `nushell-v1`) is a small const state table — never per-command branches.

use crate::{
    grammar::Alphabet,
    spec::{Arity, Domain, SlotKind, Spec},
};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lexing {
    pub long_equals: bool,
    pub clusters: bool,
    pub terminator: bool,
    /// Negative numbers (`-5`) are values, not options (e.g. `nushell-v1`).
    pub numbers: bool,
    /// Negative numbers (`-10`) in option position are numeric options (e.g. `nice -10 git`).
    pub numbers_as_options: bool,
    /// `NAME=value` words before the first command/operand are assignments (`env`, `sudo`).
    pub assignments: bool,
    /// First non-dashed word is scanned as a bundled short-option cluster when all chars are known short options (`tar xvf`, `ps aux`).
    pub bundled_first: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Then {
    Positional(usize),
    Tail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub name: &'static str,
    pub options: bool,
    pub terminator: Option<usize>,
    pub word: Then,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    pub lexing: Lexing,
    pub states: &'static [State],
}

const BASE_LEXING: Lexing = Lexing {
    long_equals: true,
    clusters: true,
    terminator: true,
    numbers: false,
    numbers_as_options: false,
    assignments: false,
    bundled_first: false,
};

/// GNU / portable default: `--opt=val`, short clusters `-abc`, `--`, intermixed options & args.
pub const PORTABLE: Profile = Profile {
    name: "portable-v1",
    lexing: BASE_LEXING,
    states: &[
        State {
            name: "options",
            options: true,
            terminator: Some(1),
            word: Then::Positional(0),
        },
        State {
            name: "operands",
            options: false,
            terminator: None,
            word: Then::Positional(1),
        },
    ],
};

/// POSIX strict: options stop at the first non-option word (`doas`, `timeout`, `watch`, `xargs`, `exec`).
pub const POSIX: Profile = Profile {
    name: "posix-v1",
    lexing: BASE_LEXING,
    states: &[
        State {
            name: "options",
            options: true,
            terminator: Some(1),
            word: Then::Positional(1),
        },
        State {
            name: "operands",
            options: false,
            terminator: None,
            word: Then::Positional(1),
        },
    ],
};

/// POSIX strict with `NAME=value` assignments before the command (`sudo`, `env`).
pub const POSIX_ASSIGN: Profile = Profile {
    name: "posix-assign-v1",
    lexing: Lexing {
        assignments: true,
        ..BASE_LEXING
    },
    states: POSIX.states,
};

/// POSIX strict where `-10` counts as a numeric option (`nice -10 git`).
pub const POSIX_NUMBERS: Profile = Profile {
    name: "posix-numbers-v1",
    lexing: Lexing {
        numbers_as_options: true,
        ..BASE_LEXING
    },
    states: POSIX.states,
};

/// Bundled-first-word options (`tar czf`, `ps aux`, `ar rcs`).
pub const BUNDLED: Profile = Profile {
    name: "bundled-v1",
    lexing: Lexing {
        bundled_first: true,
        ..BASE_LEXING
    },
    states: PORTABLE.states,
};

/// OpenSSH: options before and after destination; `--` or first plain word after destination starts
/// the remote script tail.
pub const OPENSSH: Profile = Profile {
    name: "openssh-v1",
    lexing: Lexing {
        long_equals: false,
        ..BASE_LEXING
    },
    states: &[
        State {
            name: "before-dest",
            options: true,
            terminator: Some(1),
            word: Then::Positional(2),
        },
        State {
            name: "literal-dest",
            options: false,
            terminator: None,
            word: Then::Positional(3),
        },
        State {
            name: "after-dest",
            options: true,
            terminator: Some(3),
            word: Then::Tail,
        },
        State {
            name: "tail",
            options: false,
            terminator: None,
            word: Then::Tail,
        },
    ],
};

/// FFmpeg / `find`-style single-dash long options (`-filter_complex`, `-exec`), no clusters, no `--`.
pub const FFMPEG: Profile = Profile {
    name: "ffmpeg-v1",
    lexing: Lexing {
        long_equals: false,
        clusters: false,
        terminator: false,
        ..BASE_LEXING
    },
    states: &[State {
        name: "options",
        options: true,
        terminator: None,
        word: Then::Positional(0),
    }],
};

pub const SINGLE_DASH: Profile = Profile {
    name: "single-dash-v1",
    ..FFMPEG
};

/// Nushell native calls: `--opt=val`, short clusters, negative numbers are values.
pub const NUSHELL: Profile = Profile {
    name: "nushell-v1",
    lexing: Lexing {
        numbers: true,
        ..BASE_LEXING
    },
    states: PORTABLE.states,
};

impl Profile {
    pub fn is_number(&self, s: &str) -> bool {
        self.lexing.numbers
            && s.strip_prefix('-')
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    }

    pub fn is_number_option(&self, s: &str) -> bool {
        self.lexing.numbers_as_options
            && s.strip_prefix('-')
                .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
    }
}

pub fn profile(name: &str) -> Option<&'static Profile> {
    [
        &PORTABLE,
        &POSIX,
        &POSIX_ASSIGN,
        &POSIX_NUMBERS,
        &BUNDLED,
        &OPENSSH,
        &FFMPEG,
        &SINGLE_DASH,
        &NUSHELL,
    ]
    .into_iter()
    .find(|p| p.name == name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Terminator,
    Option { slot: usize },
    Attached { slot: usize },
    Operand { slot: usize },
    Positional { slot: Option<usize> },
    Assignment,
    NumberOption,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub from: usize,
    pub events: Vec<Event>,
    pub pending: Option<usize>,
    pub options_allowed_at_hole: bool,
}

impl Scan {
    /// Scan `words` starting at `from` with active cursor atom `hole`.
    /// Each word is `Some(text)` if statically known, `None` if dynamic, or `spread` flagged via `spreads`.
    pub fn of(
        spec: &Spec,
        words: &[Option<&str>],
        spreads: &[bool],
        from: usize,
        hole: usize,
    ) -> Self {
        let prof = spec.profile();
        let positionals: Vec<usize> = spec.positionals().collect();
        let is_rest = |s: usize| spec.slots()[s].kind == SlotKind::Rest;
        let rest_slot = positionals.last().copied().filter(|&s| is_rest(s));

        let (mut state, mut pos, mut waiting) = (0usize, 0usize, None::<usize>);
        let (mut unproved, mut tail, mut body) = (false, None::<usize>, None::<(usize, usize)>);
        let mut events = Vec::new();
        let mut options_allowed_at_hole = false;

        for atom in from..words.len() {
            let typing = atom == hole;
            let said = words[atom];
            let whole = 0..said.map_or(0, str::len);
            let mut push = |kind, sub: Range<usize>| events.push(Event { atom, sub, kind });

            if let Some(slot) = tail {
                push(Kind::Tail { slot }, whole);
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
                if let Some(Domain::Command { until }) = spec.domain(slot) {
                    let body_words = &words[start..atom];
                    if !typing && said.is_some_and(|w| until.iter().any(|t| t.ends(w, body_words)))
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
            if let Some(slot) = waiting.take() {
                if matches!(spec.domain(slot), Some(Domain::Command { until }) if !until.is_empty())
                {
                    body = Some((slot, atom));
                    push(Kind::Body { slot }, whole);
                } else {
                    push(Kind::Operand { slot }, whole);
                }
                continue;
            }
            let st = prof.states[state];
            if typing {
                options_allowed_at_hole = st.options;
            }
            let positional = positionals.get(pos).or(rest_slot.as_ref());
            match said {
                Some("--") if prof.lexing.terminator && !typing && st.terminator.is_some() => {
                    state = st.terminator.unwrap_or(state);
                    push(Kind::Terminator, whole);
                }
                // `env -i - A=1 cmd`: lone `-` resets environment without ending option/assignment phase.
                Some("-") if prof.lexing.assignments && st.options && !typing => {
                    push(Kind::Terminator, whole);
                }
                // Typing `-` at option position is starting an option name, not a command/operand.
                Some("-") if st.options && typing => {
                    push(Kind::Name, whole);
                }
                Some(opt) if st.options && prof.is_number_option(opt) => {
                    push(Kind::NumberOption, whole);
                }
                Some(opt) if st.options && is_dashed(opt) && !prof.is_number(opt) => {
                    match spelled(spec, prof, opt) {
                        Some((parts, pend)) => {
                            waiting = pend;
                            for (k, sub) in parts {
                                push(k, sub);
                            }
                        }
                        None if typing => push(Kind::Name, whole),
                        None => match positional.filter(|&&s| starts_argv_tail(spec, s, opt)) {
                            Some(&slot) => {
                                tail = Some(slot);
                                push(Kind::Tail { slot }, whole);
                            }
                            None => {
                                unproved = true;
                                push(Kind::Unknown, whole);
                            }
                        },
                    }
                }
                Some(word) if prof.lexing.assignments && is_assignment(word) => {
                    // `NAME=value` ends options (so `-foo` after it belongs to the command)
                    // without consuming a positional slot.
                    if let Some(next) = st.terminator {
                        state = next;
                    }
                    push(Kind::Assignment, whole);
                }
                Some(word)
                    if prof.lexing.bundled_first
                        && atom == from
                        && !typing
                        && !word.is_empty()
                        && !word.starts_with('-')
                        && let Some((parts, pend)) = spelled_cluster(spec, word, 0) =>
                {
                    waiting = pend;
                    for (k, sub) in parts {
                        push(k, sub);
                    }
                }
                _ => match (st.word, positional) {
                    (Then::Tail, _) => match rest_slot {
                        Some(slot) => {
                            tail = Some(slot);
                            push(Kind::Tail { slot }, whole);
                        }
                        None => push(Kind::Positional { slot: None }, whole),
                    },
                    (Then::Positional(_), Some(&slot)) if reads_words(spec, slot) => {
                        tail = Some(slot);
                        push(Kind::Tail { slot }, whole);
                    }
                    (Then::Positional(next), Some(&slot)) => {
                        pos += usize::from(!is_rest(slot));
                        state = next;
                        push(Kind::Positional { slot: Some(slot) }, whole);
                    }
                    (Then::Positional(next), None) => {
                        state = next;
                        push(Kind::Positional { slot: None }, whole);
                    }
                },
            }
        }
        Self {
            from,
            events,
            pending: waiting,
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

pub fn is_dashed(s: &str) -> bool {
    s.len() > 1 && s.starts_with('-')
}

pub fn spelling_of(s: &str) -> &str {
    match s.split_once('=') {
        Some((name, _)) if s.starts_with("--") => name,
        _ => s,
    }
}

type Spelled = (Vec<(Kind, Range<usize>)>, Option<usize>);

fn spelled(spec: &Spec, prof: &Profile, s: &str) -> Option<Spelled> {
    let takes = |slot: usize| spec.slots()[slot].arity;
    if prof.lexing.long_equals
        && s.starts_with("--")
        && let Some((name, _)) = s.split_once('=')
    {
        let slot = spec.option(name)?;
        return (takes(slot) != Arity::Switch).then(|| {
            (
                vec![
                    (Kind::Option { slot }, 0..name.len()),
                    (Kind::Attached { slot }, name.len() + 1..s.len()),
                ],
                None,
            )
        });
    }
    if let Some(slot) = spec.option(s) {
        let waits = (takes(slot) == Arity::Value).then_some(slot);
        return Some((vec![(Kind::Option { slot }, 0..s.len())], waits));
    }
    if !prof.lexing.clusters || s.starts_with("--") {
        return None;
    }
    spelled_cluster(spec, s, 1)
}

fn spelled_cluster(spec: &Spec, s: &str, skip_bytes: usize) -> Option<Spelled> {
    let takes = |slot: usize| spec.slots()[slot].arity;
    let mut out = Vec::new();
    for (rel, ch) in s[skip_bytes..].char_indices() {
        let at = skip_bytes + rel;
        let end = at + ch.len_utf8();
        let mut buf = [0u8; 5];
        buf[0] = b'-';
        let len = ch.encode_utf8(&mut buf[1..]).len() + 1;
        let short = std::str::from_utf8(&buf[..len]).ok()?;
        let slot = spec.option(short)?;
        let start = if at == skip_bytes { 0 } else { at };
        out.push((Kind::Option { slot }, start..end));
        if takes(slot) == Arity::Switch {
            continue;
        }
        if end < s.len() {
            out.push((Kind::Attached { slot }, end..s.len()));
            return Some((out, None));
        }
        let waits = (takes(slot) == Arity::Value).then_some(slot);
        return Some((out, waits));
    }
    (!out.is_empty()).then_some((out, None))
}

pub fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn reads_words(spec: &Spec, slot: usize) -> bool {
    if spec.slots()[slot].kind != SlotKind::Rest {
        return false;
    }
    match spec.domain(slot) {
        Some(Domain::Command { .. } | Domain::Script { .. }) => true,
        Some(Domain::Grammar { grammar, .. }) => grammar.alphabet() == Alphabet::Argv,
        _ => false,
    }
}

fn starts_argv_tail(spec: &Spec, slot: usize, word: &str) -> bool {
    spec.slots()[slot].kind == SlotKind::Rest
        && matches!(
            spec.domain(slot),
            Some(Domain::Grammar { grammar, .. })
                if grammar.alphabet() == Alphabet::Argv && grammar.can_start(word)
        )
}
