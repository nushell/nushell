//! Answering the shapes and sources of `extern`s: sequences read by the Earley chart, table
//! columns narrowed by fixed cells and joins, command lines inside a word (`argv-of`), and
//! natural version comparison.

use crate::{
    call_view::{
        CallView, OptionView, PosShape, PositionalView, shape_and_completion, words_are_inline,
    },
    earley::{
        Binding, Candidate, Compiled, Cursor, Expect, HoleId, Input, Lexeme, Overflow, Parse,
        Reader, begins,
    },
    router::{
        Answering, Asked, Atom, Catalog, CommandBody, Deferred, Files, Freshness, Inherited,
        LeafDomain, Note, Part, Section, TailDelegation, Verdict, Witness, World, base_domain,
        call_cwd, command_delegation, event_value_text, leaf_domain, provider_name,
        provider_narrows, push_grouped_offer, push_offer, range_within, split_argv_spec,
        split_subword_argv, sub_range, tail_delegation, typed_prefix, unescape_double_quoted,
    },
    scan::{Event, Kind, Scan},
    script::Quoting,
    table::Table,
};
use nu_protocol::{
    BuiltinTable, DeclId, ExternDecl, FixedColumn, Hole as ProtoHole, RuleKind, SyntaxShape,
    TableRef, Value,
};
use std::{cell::OnceCell, cmp::Ordering, collections::BTreeSet, ops::Range, sync::Arc};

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
    /// What [`Self::declared`] read.
    pub(crate) declared: OnceCell<Given>,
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

/// The events of the switches among those of the words `within` keeps that a later one of them
/// overrides (`--no-x` after `--x`, `-b` after `-a` of `(-a | -b)*`): of each group of switches
/// that override one another, the last written wins.
pub(crate) fn superseded_switches(
    view: &CallView,
    scan: &Scan,
    within: impl Fn(usize) -> bool,
) -> BTreeSet<usize> {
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
    let mut won = BTreeSet::new();
    (scan.events.iter().enumerate().rev())
        .filter(|(_, ev)| within(ev.atom))
        .filter_map(|(at, ev)| match ev.kind {
            Kind::Option { slot } if !opts[slot].takes_value() && !opts[slot].is_glued() => {
                Some((at, group(slot)?))
            }
            _ => None,
        })
        .filter(|&(_, group)| !won.insert(group))
        .map(|(at, _)| at)
        .collect()
}

/// What the word of event `at`, `ev`, gives an option, but what a grammar reads out of it. A
/// switch that a later one overrides gives nothing.
fn option_said(
    view: &CallView,
    atoms: &[Atom<'_>],
    superseded: &BTreeSet<usize>,
    (at, ev): (usize, &Event),
) -> Option<BoundVal> {
    match ev.kind {
        Kind::Option { slot } => {
            let opt = &view.options[slot];
            (!opt.takes_value() && !opt.is_glued() && !superseded.contains(&at))
                .then(|| switch_given(view, slot))
        }
        Kind::Attached { slot } if view.options[slot].is_glued() => None,
        Kind::Operand { slot } if view.options[slot].word_holes().is_some() => None,
        Kind::Operand { slot } | Kind::Attached { slot } => Some(option_given(
            &view.options[slot],
            &event_value_text(atoms, ev)?,
        )),
        _ => None,
    }
}

/// What the words before word `upto` give the options of `view`.
pub(crate) fn given_options_upto(
    view: &CallView,
    atoms: &[Atom<'_>],
    scan: &Scan,
    upto: usize,
) -> Given {
    let superseded = superseded_switches(view, scan, |atom| atom < upto);
    (scan.events.iter().enumerate())
        .filter(|(_, ev)| ev.atom < upto)
        .filter_map(|event| option_said(view, atoms, &superseded, event))
        .collect()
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
    folds: bool,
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
        .filter(|&k| Some(k) != own && k != column && k != "description")
        .filter(|&k| rows.column(k).is_some())
    {
        let values = values_for_join(reading, join_key);
        if !values.is_empty() {
            // A table whose values ignore case joins a value written in any case.
            kept.retain(|row| {
                rows.cell(row, join_key).is_some_and(|c| {
                    values
                        .iter()
                        .any(|v| *v == c || (folds && v.eq_ignore_ascii_case(c)))
                })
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

/// What `bindings` of `input` give the holes of `compiled`.
fn pairs<'b>(
    compiled: &Compiled,
    bindings: impl IntoIterator<Item = &'b Binding>,
    input: Input<'_>,
) -> Given {
    bindings
        .into_iter()
        .filter(|b| !b.range.is_empty())
        .filter_map(|b| {
            Some(BoundVal::value(
                compiled.hole(b.hole).key()?,
                input.read(b)?,
            ))
        })
        .collect()
}

/// What the first reading of the whole of `input` gives the holes of `compiled`.
fn given_in(reader: &Reader<'_>, compiled: &Compiled, input: Input<'_>) -> Given {
    let parse = compiled.parse(reader, input, None).ok();
    let reading = parse.as_ref().and_then(|parse| parse.readings.first());
    reading.map_or_else(Given::new, |r| pairs(compiled, &r.bindings, input))
}

/// The bindings that narrow what `cand` offers: not those of another item of a list, nor those of
/// another place of a `type` the asked hole is written in (`kv ("&" kv)*`).
fn in_cursor_instance<'b>(
    compiled: &Compiled,
    cand: &Candidate,
    bindings: &'b [Binding],
) -> impl Iterator<Item = &'b Binding> {
    let at = cand.replace.start;
    let within = match cand.expect {
        Expect::Hole(hole) => compiled.hole(hole).within.as_slice(),
        _ => &[],
    };
    let others: Vec<&Binding> = bindings
        .iter()
        .filter(|b| {
            let hole = compiled.hole(b.hole);
            (hole.instance || hole.of_type.is_some_and(|id| within.contains(&id)))
                && (b.atom != cand.atom || !(b.range.start..=b.range.end).contains(&at))
        })
        .collect();
    bindings.iter().filter(move |b| {
        !others.iter().any(|it| {
            it.atom == b.atom && it.range.start <= b.range.start && b.range.end <= it.range.end
        })
    })
}

/// The word at the cursor as a grammar reads it, alone or among the words of a call's tail.
#[derive(Clone, Copy)]
pub(crate) struct Parsed<'x> {
    owner_key: &'x [String],
    compiled: &'x Compiled,
    input: Input<'x>,
    /// The byte of the word at which the input begins, where it is of that word alone.
    base: usize,
    /// The first of the words, where the input is several.
    first_word: Option<usize>,
    /// The byte of the word at which the cursor is.
    at: usize,
}

impl<'x> Parsed<'x> {
    /// `range` of the word at the hole of `cx`.
    fn word(
        cx: &'x Call<'_, '_>,
        owner_key: &'x [String],
        compiled: &'x Compiled,
        range: &Range<usize>,
        at: usize,
    ) -> Self {
        let word = cx.word();
        let range = range_within(word, range);
        Self {
            owner_key,
            compiled,
            base: range.start,
            input: Input::Chars(&word[range]),
            first_word: None,
            at: typed_prefix(word, at).len(),
        }
    }

    /// The words of `cx` in `run`, if the hole is one of them.
    pub(crate) fn words(
        cx: &'x Call<'_, '_>,
        owner_key: &'x [String],
        compiled: &'x Compiled,
        run: Range<usize>,
        at: usize,
    ) -> Option<Self> {
        run.contains(&cx.hole).then(|| Self {
            owner_key,
            compiled,
            base: 0,
            first_word: Some(run.start),
            input: Input::Words(&cx.words[run]),
            at: typed_prefix(cx.word(), at).len(),
        })
    }

    pub(crate) fn parse(&self, reader: &Reader<'_>, cx: &Call<'_, '_>) -> Result<Parse, Overflow> {
        let (at, offset) = match self.first_word {
            Some(first) => (cx.hole - first, self.at),
            None => (self.at.saturating_sub(self.base).min(self.input.len()), 0),
        };
        let fits = cx.fits;
        let cursor = Cursor { at, offset, fits };
        self.compiled.parse(reader, self.input, Some(cursor))
    }

    /// What `cand` replaces in the word, and what is typed of it.
    fn typed<'w>(&self, word: &'w str, cand: &Candidate) -> (Range<usize>, &'w str) {
        let range = self.base + cand.replace.start..self.base + cand.replace.end;
        let start = range_within(word, &range).start;
        (range, &word[start..self.at.max(start)])
    }

    /// Offer the flags that may come next in `parse`, and the literals that `keeps` takes, which
    /// is told whether a literal comes after what is typed or completes it. Returns which of the
    /// offers are literals that come after.
    pub(crate) fn offer_flags_and_literals(
        &self,
        cx: &Call<'_, '_>,
        parse: &Parse,
        keeps: impl Fn(&str, bool) -> bool,
        section: &mut Section,
    ) -> Vec<usize> {
        let (word, atom) = (cx.word(), &cx.atoms[cx.hole]);
        let mut after = Vec::new();
        for cand in &parse.candidates {
            let (range, typed) = self.typed(word, cand);
            let (text, description, part, title) = match &cand.expect {
                Expect::Literal(text) if typed != text && keeps(text, range.is_empty()) => {
                    let description = self.compiled.literal_description(text);
                    (text, description, Part::Value, None)
                }
                Expect::Flag(flag) => {
                    let f = self.compiled.flag(*flag);
                    let title = f.group_title.clone();
                    (
                        &f.spelling,
                        f.description.as_deref(),
                        Part::OptionName,
                        title,
                    )
                }
                Expect::Literal(_) | Expect::Hole(_) => continue,
            };
            let replace = sub_range(atom, range.clone());
            if (section.offers.iter()).any(|o| &o.value == text && o.replace == replace) {
                continue;
            }
            if range.is_empty() && part == Part::Value {
                after.push(section.offers.len());
            }
            let description = description.map(str::to_owned);
            push_grouped_offer(section, atom, &range, text, description, part, title);
        }
        after
    }
}

impl Call<'_, '_> {
    pub(crate) fn word(&self) -> &str {
        self.words[self.hole].unwrap_or("")
    }
    /// The directory the call's words before the hole name, or the one it inherits.
    pub(crate) fn cwd(&self) -> Option<&str> {
        call_cwd(
            self.view,
            self.words,
            self.scan,
            self.hole,
            self.inherited.cwd,
        )
    }
    /// The run of words around `atom` that option `slot` takes.
    pub(crate) fn operand_run(&self, slot: usize, atom: usize) -> Range<usize> {
        let takes = |at: usize| {
            self.scan
                .of_atom(at)
                .any(|ev| ev.kind == Kind::Operand { slot })
        };
        let start = (0..atom).rev().take_while(|&at| takes(at)).last();
        let end = (atom + 1..).find(|&at| !takes(at));
        start.unwrap_or(atom)..end.unwrap_or(atom + 1)
    }

    /// What is typed of `range` of the word, where the cursor is at `at` in it.
    pub(crate) fn typed(&self, range: &Range<usize>, at: usize) -> &str {
        let word = self.word();
        let range = range_within(word, range);
        &word[range.start..word.floor_char_boundary(at.clamp(range.start, range.end))]
    }

    fn fits_typed(&self, typed: &str, candidate: &str) -> bool {
        let atom = &self.atoms[self.hole];
        if atom.quoting == Quoting::Double && atom.inner.is_some() && typed.contains('\\') {
            (self.fits)(&unescape_double_quoted(typed), candidate)
        } else {
            (self.fits)(typed, candidate)
        }
    }

    /// What the words other than the hole give the parameters of the call, and the holes of the
    /// grammars they are read by.
    pub(crate) fn declared(&self, reader: &Reader<'_>) -> &Given {
        self.declared.get_or_init(|| self.read_declared(reader))
    }

    fn read_declared(&self, reader: &Reader<'_>) -> Given {
        let view = self.view;
        let superseded = superseded_switches(view, self.scan, |atom| atom != self.hole);
        let read = |grammar: Option<&Compiled>, input: Input<'_>| {
            grammar.map_or_else(Given::new, |grammar| given_in(reader, grammar, input))
        };
        let in_words = |grammar: Option<&Compiled>, holes: &[ProtoHole], run: Range<usize>| {
            if !words_are_inline(holes) {
                return Given::new();
            }
            let mut words = self.words[run.clone()].to_vec();
            if run.contains(&self.hole) {
                words[self.hole - run.start] = None;
            }
            read(grammar, Input::Words(&words))
        };
        let in_value = |grammar: Option<&Compiled>, shape: &SyntaxShape, text: &str| {
            let own = !matches!(shape.strip_completion(), SyntaxShape::TypeRef(_));
            read(grammar.filter(|_| own), Input::Chars(text))
        };

        let mut given = Given::new();
        // Where the words that a grammar has read together end.
        let mut read_to = 0;
        for (at, ev) in (self.scan.events.iter().enumerate()).filter(|(_, ev)| ev.atom != self.hole)
        {
            given.extend(option_said(view, self.atoms, &superseded, (at, ev)));
            match ev.kind {
                Kind::Option { slot } if view.options[slot].is_glued() => {
                    if let Some(word) = self.words[ev.atom] {
                        let grammar = view.options[slot].spelling_grammar(reader);
                        given.extend(read(grammar, Input::Chars(word)));
                    }
                }
                Kind::Attached { slot } if view.options[slot].is_glued() => {}
                Kind::Operand { slot } if let Some(holes) = view.options[slot].word_holes() => {
                    if ev.atom >= read_to {
                        let run = self.operand_run(slot, ev.atom);
                        read_to = run.end;
                        let grammar = view.options[slot].value_grammar(reader);
                        given.extend(in_words(grammar, holes, run));
                    }
                }
                Kind::Operand { slot } | Kind::Attached { slot } => {
                    let option = &view.options[slot];
                    if let Some(shape) = option.value_shape()
                        && let Some(text) = event_value_text(self.atoms, ev)
                    {
                        given.extend(in_value(option.value_grammar(reader), shape, &text));
                    }
                }
                Kind::Positional { slot: Some(slot) } => {
                    if let Some(text) = self.words[ev.atom] {
                        let pos = &view.positionals[slot];
                        given.push(positional_given(pos, text));
                        if let PosShape::Single(shape) = &pos.shape {
                            given.extend(in_value(pos.grammar(reader), shape, text));
                        }
                    }
                }
                Kind::Tail { slot } if ev.atom >= read_to => {
                    let pos = &view.positionals[slot];
                    if let PosShape::Words(holes) = &pos.shape {
                        read_to = self.words.len();
                        given.extend(in_words(pos.grammar(reader), holes, ev.atom..read_to));
                    }
                }
                _ => {}
            }
        }
        given
    }
}

struct SlotQuery<'a> {
    owner_key: &'a [String],
    part: Part,
    shape: &'a SyntaxShape,
    bind_key: Option<&'a str>,
    scope_keys: &'a [String],
    given: &'a [Given],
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
            let folds = matches!(self.hole_lexeme, Some(Lexeme::OneOf { folds: true, .. }));
            begins(candidate, self.typed, folds)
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

impl Answering<'_> {
    /// Answer the word at the hole of `cx` as `parsed` reads it.
    fn answer_parsed(&self, cx: &Call<'_, '_>, parsed: &Parsed<'_>, sections: &mut Vec<Section>) {
        match parsed.parse(self.reader, cx) {
            Ok(parse) => self.answer_parse(cx, parsed, &parse, &[], sections),
            Err(_) => sections.push(Section::opaque(
                parsed.owner_key.to_vec(),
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
        if let Some(grammar) = cx.view.options[opt_idx].spelling_grammar(self.reader) {
            let (key, whole) = (cx.view.option_key(opt_idx), 0..cx.word().len());
            let parsed = Parsed::word(cx, &key, grammar, &whole, at);
            self.answer_parsed(cx, &parsed, sections);
        }
    }

    pub(crate) fn answer_words(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        grammar: Option<&Compiled>,
        run: Range<usize>,
        at: usize,
        sections: &mut Vec<Section>,
    ) {
        if let Some(parsed) =
            grammar.and_then(|grammar| Parsed::words(cx, owner_key, grammar, run, at))
        {
            self.answer_parsed(cx, &parsed, sections);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_shape(
        &self,
        cx: &Call<'_, '_>,
        owner_key: &[String],
        shape: &SyntaxShape,
        grammar: Option<&Compiled>,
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
        if let Some(grammar) = grammar {
            let parsed = Parsed::word(cx, owner_key, grammar, &range, at);
            return self.answer_parsed(cx, &parsed, sections);
        }
        self.answer_leaf_slot(
            cx,
            SlotQuery {
                owner_key,
                part,
                shape,
                bind_key,
                scope_keys: &cx.view.join_keys,
                given: std::slice::from_ref(cx.declared(self.reader)),
                typed: cx.typed(&range, at),
                range,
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
        let Some((cmd, split)) = split_argv_spec(self.reader.catalog, shape) else {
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
            self.route_call(
                &atoms,
                0,
                hole,
                typed,
                cx.fits,
                cx.cwd(),
                cx.depth + 1,
                sections,
            );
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
            && let Some(cmd) = command_delegation(self.reader.catalog, q.shape)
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
                    cwd: cx.cwd(),
                    depth: cx.depth,
                },
                sections,
            );
        }

        // A script in a word of its own (`bash -c 'git checkout `) is completed as the command
        // line it is, as the words of a rest are.
        let whole = q.hole_lexeme.is_none() && q.range.start == 0;
        match tail_delegation(self.reader.catalog, q.shape).filter(|_| whole) {
            Some(TailDelegation::Script { remote_dest: None }) => {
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
            Some(TailDelegation::Nushell) => {
                let atom = &cx.atoms[cx.hole];
                let said = 0..atom.text.map_or(0, str::len);
                let verdict = match (atom.as_script(), atom.lift(said)) {
                    (Some(script), Some(written)) if *self.world == World::Local => {
                        Verdict::Deferred(Deferred::CommandLine {
                            from_atom: cx.hole,
                            byte_start: written.start,
                            script: Some((script, written)),
                        })
                    }
                    _ => Verdict::Opaque("not-as-written".into()),
                };
                let key = q.owner_key.to_vec();
                return sections.push(Section::new(key, q.part.clone(), None, verdict));
            }
            _ => {}
        }

        let is_hole = q.hole_lexeme.is_some();
        let replace = sub_range(&cx.atoms[cx.hole], q.range.clone());
        let files = |dirs: bool| Files {
            dirs,
            replace: replace.clone(),
            cwd: cx.cwd().map(str::to_owned),
            script: (cx.atoms[cx.hole].script_part(&q.range))
                .map(|(script, part)| (script.clone(), part)),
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
        match leaf_domain(self.reader.catalog, q.shape) {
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
                    let (base, _) = shape_and_completion(self.reader.catalog, q.shape);
                    *otherwise = match base_domain(base) {
                        LeafDomain::Paths { dirs } => Some(files(dirs)),
                        LeafDomain::Any if !is_hole => Some(files(false)),
                        _ => None,
                    };
                }
                // What a script is given is written for its shell, whatever says it.
                if !is_hole && cx.atoms[cx.hole].script.is_none() {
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
                            (false, crate::table::folds_case(val)),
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
            LeafDomain::System { table, .. } => match self.reader.catalog.system(table, self.world)
            {
                Some(items) => {
                    section.ordered |= matches!(table, BuiltinTable::Users | BuiltinTable::Signals);
                    offer_words(cx, &mut section, &q, items, true);
                }
                None => section.verdict = Verdict::Opaque(format!("system-unavailable:{table}")),
            },
            LeafDomain::Delegation => {
                let reason = if is_hole {
                    "unsupported-hole-domain"
                } else {
                    "word-view-in-scalar-slot"
                };
                section.verdict = Verdict::Opaque(reason.into());
            }
            // An untyped value may be a path, unless the command has a completer of its own
            // (`@complete`), which is asked instead, as below.
            LeafDomain::Any if !is_hole && !cx.view.has_command_wide => {
                section.verdict = path_verdict(false)
            }
            _ if let Some(Lexeme::OneOf { words, .. }) = q.hole_lexeme => {
                offer_words(
                    cx,
                    &mut section,
                    &q,
                    words.iter().map(|w| (w.as_str(), None)),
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

    /// Answer the word at the hole of `cx` from the candidates of `parse`, which `parsed` gave,
    /// where the words outside of it give one of `outer`.
    fn answer_parse(
        &self,
        cx: &Call<'_, '_>,
        parsed: &Parsed<'_>,
        parse: &Parse,
        outer: &[Given],
        sections: &mut Vec<Section>,
    ) {
        let Parsed {
            owner_key,
            compiled,
            input,
            base,
            first_word,
            at,
        } = *parsed;
        let word = cx.word();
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
            if structured && command_delegation(self.reader.catalog, &def.shape).is_some() {
                continue;
            }
            let (range, typed) = parsed.typed(word, cand);
            let given = self.readings_given(
                compiled,
                cand,
                input,
                outer,
                def.inline.then(|| cx.declared(self.reader)),
            );
            // What the word already gave this hole, as the items of a list, isn't offered again.
            let given_here: BTreeSet<String> = (cand.readings.first().into_iter())
                .flat_map(|r| &r.bindings)
                .filter(|b| b.hole == hole && b.range.end <= cand.replace.start)
                .filter_map(|b| input.read(b).map(str::to_owned))
                .collect();
            let before_len = sections.len();
            match &cand.nested {
                Some(nested) => {
                    let within = Parsed {
                        input: Input::Chars(word),
                        base: 0,
                        first_word: None,
                        ..*parsed
                    };
                    self.answer_parse(cx, &within, nested, &given, sections);
                }
                None => {
                    let from =
                        first_word.map_or(cx.hole, |f| f + command_start(cand, hole, cx.hole - f));
                    self.answer_leaf_slot(
                        cx,
                        SlotQuery {
                            owner_key,
                            part: Part::Capture(def.key().unwrap_or("_").to_owned()),
                            shape: &def.shape,
                            bind_key: def.key(),
                            scope_keys: def.scope_keys.as_deref().unwrap_or(&cx.view.join_keys),
                            given: &given,
                            range,
                            typed,
                            skip: &given_here,
                            hole_lexeme: Some(&def.lexeme),
                            command_from: Some(from),
                            in_word: first_word.is_none(),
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
                let beside = typed.is_empty() && first_word.is_none();
                if exact_only {
                    exact_ranges.push((before_len + offset, typed.to_owned()));
                } else if answered && !beside {
                    still_in_hole = true;
                } else if !answered && !typed.is_empty() {
                    after_open_hole = true;
                }
            }
        }

        // A word that begins as an option goes on as one: free text that happens to read it is
        // not a reason to offer what follows free text.
        let dashed = base == 0 && word.starts_with('-');
        let after = parsed.offer_flags_and_literals(
            cx,
            parse,
            |text, after| !(after && still_in_hole) && (!dashed || text.starts_with('-')),
            &mut literals,
        );
        if after_open_hole && exact_ranges.is_empty() {
            for &literal in &after {
                literals.offers[literal].fallback_literal = true;
            }
        }
        if !after.is_empty() && !still_in_hole {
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

    /// What each reading up to `cand` gives, with each of `outer`, and what is `declared`.
    fn readings_given(
        &self,
        compiled: &Compiled,
        cand: &Candidate,
        input: Input<'_>,
        outer: &[Given],
        declared: Option<&Given>,
    ) -> Vec<Given> {
        let mut inner: Vec<Given> = (cand.readings.iter())
            .map(|r| {
                let bindings = in_cursor_instance(compiled, cand, &r.bindings);
                pairs(compiled, bindings, input)
            })
            .collect();
        if inner.is_empty() {
            inner.push(Given::new());
        }
        let alone = [Given::new()];
        let outer = if outer.is_empty() { &alone[..] } else { outer };
        let mut out = Vec::with_capacity(inner.len() * outer.len());
        for i in &inner {
            for o in outer {
                let mut given = i.clone();
                given.extend_from_slice(o);
                given.extend(declared.into_iter().flatten().cloned());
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
        let declared = cx.declared(self.reader);
        let reading = q.given.first().map_or(&[][..], Vec::as_slice);
        let params: Vec<(String, Vec<String>)> = provider_params(self.reader.catalog, decl_id)
            .iter()
            .filter_map(|p| {
                let vals = [reading, declared, cx.inherited.values]
                    .into_iter()
                    .map(|from| values_for_param(from, p))
                    .find(|v| !v.is_empty())?;
                Some((
                    p.name.clone(),
                    vals.into_iter().map(str::to_owned).collect(),
                ))
            })
            .collect();

        let name = provider_name(self.reader.catalog, decl_id);
        let mut asked = Asked::at(cx.atoms, cx.hole, q.range.clone(), q.typed);
        asked.cwd = cx.cwd();
        // A provider is asked for a value, which is the last that the scan reads of a word.
        asked.site = cx.site(cx.scan.of_atom(cx.hole).last());
        let Some(provided) = self.reader.catalog.provide_table(decl_id, &params, &asked) else {
            section.verdict = Verdict::Empty("unavailable");
            return;
        };
        section.witness = Some(Witness {
            relation: name.clone(),
            status: provided.freshness.to_string(),
        });
        // Where no column of it is read, an answer that says how it is offered is offered so. In
        // a script it is a table like any other, as what it lists is written for the shell.
        let in_script = cx.atoms[cx.hole].script.is_some();
        if column.is_none()
            && let Some(answer) =
                (provided.envelope.as_ref()).filter(|answer| !in_script || answer.is_nothing())
        {
            let answer = Arc::clone(answer);
            section.verdict = Verdict::Deferred(Deferred::Custom {
                provider: decl_id,
                answer,
                freshness: provided.freshness,
                otherwise: None,
            });
            return;
        }
        if provided.freshness == Freshness::Refreshing && provided.table.is_empty() {
            (section.loading, section.verdict) = (true, Verdict::Empty("refreshing"));
            return;
        }
        let narrows = provider_narrows(self.reader.catalog, decl_id);
        // An answer that says its rows are in order (`options: {sort: false}`) keeps it where a
        // column of it is read, as it does where the answer is offered as it is.
        section.ordered = provided.envelope.as_deref().is_some_and(keeps_order);
        let folds = (provided.envelope.as_deref()).is_some_and(crate::table::folds_case);
        self.narrow_and_offer_table(
            cx,
            section,
            &provided.table,
            &name,
            column,
            fixed,
            (narrows, folds),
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
        // Whether the provider narrows its rows itself, and whether its values ignore case.
        (narrows, folds): (bool, bool),
        q: &SlotQuery<'_>,
    ) {
        if rows.is_empty() {
            return section.verdict = Verdict::Empty("empty");
        }
        let Some(column) = rows.resolve_column(explicit_column, q.bind_key) else {
            return section.verdict = Verdict::Opaque(format!("no-column:{source}"));
        };
        let atom = &cx.atoms[cx.hole];
        let (mut offered, mut narrowed_away) = (BTreeSet::new(), false);
        for reading in q.given {
            let (kept, filters) = filter_table_rows(
                rows,
                fixed_cols,
                q.bind_key,
                q.scope_keys,
                reading,
                column,
                folds,
            );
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

    /// Each version comes before all that follow it, so the order is total: a comparison that is
    /// not would make `sort_by` panic on what a provider answers.
    #[test]
    fn versions_have_a_natural_order() {
        let ordered = [
            "0.10.0",
            "v0.10.0",
            "0.100.0",
            "1.0.0~rc1",
            "1.0.0-1",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.10",
            "1.0.0",
            "1.0.0+20130313",
            "2024-01-09",
            "2024-01-10",
            "main",
            "release-2",
            "release-10",
            "🦀-1.0",
        ];
        for (at, a) in ordered.iter().enumerate() {
            for (other, b) in ordered.iter().enumerate() {
                assert_eq!(natural_version_cmp(a, b), at.cmp(&other), "{a} {b}");
            }
        }
        assert!(["0.100.0", "v1.2.3-rc.1", "1.0.0+20130313"].map(is_version_like) == [true; 3]);
        assert!(["main", "42", "1.intro.md", "2024-01-09"].map(is_version_like) == [false; 4]);
    }
}
