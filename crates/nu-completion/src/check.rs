//! Checking a call against its declarations, as `extern --strict` asks.
//!
//! A call is routed as completion and highlighting route it, so the three read it alike: the
//! options written before a subcommand are read by the command they follow (`jj -R repo log`),
//! `@global` options and opened flag sections apply where they do on the prompt, and the
//! subcommand the call reaches is checked by whichever of its readings fits it best. A value is
//! checked by the grammar that completes it: a structured word must read as its sequence, and
//! each of its holes as the values that hole offers.

use crate::{
    call_view::{
        CallView, OptionArity, OptionView, PosKind, PosShape, PositionalView, Unread,
        format_shape_label,
    },
    earley::{Compiled, Input, Lexeme, Overflow, Read, Reader, SubId, Unfit, unfit_leaf},
    router::{
        Atom, Declarations, MAX_DEPTH, Route, RouteReading, Routed, SyntaxOnlyCatalog,
        TailDelegation, again_calls, event_value, route, sub_range, tail_delegation,
    },
    scan::{Event, Kind, Scan, glued_unquoted, spelled},
};
use nu_protocol::{ParseError, Span, SyntaxShape, did_you_mean};
use std::{borrow::Cow, ops::Range};

/// Whether a word is left for the program even by `extern --strict`: `--help` reaches every
/// command, a flag spelled at run time (`-$x`, `--(expr)`) can't be checked when parsing, and
/// `-10` (as in `git log -10`) is a count rather than a cluster of short flags.
pub fn forwarded(word: &[u8]) -> bool {
    match word {
        [b'-', b'-', b'$' | b'(', ..] | [b'-', b'$' | b'(', ..] => true,
        [b'-', b'-', flag @ ..] => flag
            .split(|byte| *byte == b'=')
            .next()
            .is_some_and(|name| name == b"help"),
        [b'-', count @ ..] => {
            !count.is_empty()
                && (count.iter().all(u8::is_ascii_digit)
                    || (count[0].is_ascii_digit()
                        && str::from_utf8(word).is_ok_and(|s| s.parse::<f64>().is_ok())))
        }
        _ => false,
    }
}

/// Why a value is no value of where a reading puts it.
pub(crate) enum Mismatch {
    /// It is not the word a literal positional is written as.
    Literal(String),
    /// It doesn't read as the sequence of its shape.
    Unread,
    /// It, or the part of it a hole reads, is no value of that hole.
    Leaf(Unfit),
}

/// The parts of a value that are none where a reading puts it, each with why: the whole of it
/// where it doesn't read as its sequence, and else each part of it that is no value of its hole.
/// An [`Overflow`] where it can't be read, which says nothing of the value.
pub(crate) type Mismatches = Result<Vec<(Range<usize>, Mismatch)>, Overflow>;

/// The [`Mismatches`] of `text`, a value of `shape`, which is no sequence.
fn leaf_mismatches(
    reader: &Reader<'_>,
    shape: &SyntaxShape,
    name: Option<&str>,
    text: &str,
) -> Mismatches {
    let unfit = unfit_leaf(reader.catalog, shape, name, text);
    Ok(unfit
        .map(|unfit| (0..text.len(), Mismatch::Leaf(unfit)))
        .into_iter()
        .collect())
}

/// The [`Mismatches`] of `text`, a word that table `sub` of `compiled` reads.
fn read_mismatches(reader: &Reader<'_>, compiled: &Compiled, sub: SubId, text: &str) -> Mismatches {
    let derivation = compiled.derive_whole(reader, sub, Input::Chars(text))?;
    if !derivation.complete {
        return Ok(vec![(0..text.len(), Mismatch::Unread)]);
    }
    let holes = derivation
        .pieces
        .into_iter()
        .filter_map(|piece| match piece.read {
            Read::Hole(id) => Some((compiled.hole(id), piece.range)),
            _ => None,
        });
    let leaves = holes.filter_map(|(hole, range)| {
        let unfit = unfit_leaf(
            reader.catalog,
            &hole.shape,
            hole.name.as_deref(),
            text.get(range.clone())?,
        )?;
        Some((range, Mismatch::Leaf(unfit)))
    });
    Ok(leaves.collect())
}

/// The [`Mismatches`] of `text`, a word given to `option` as its value.
pub(crate) fn option_mismatches(
    reader: &Reader<'_>,
    option: &OptionView,
    text: &str,
) -> Mismatches {
    match (option.value_grammar(reader), option.value_shape()) {
        (Some(grammar), _) => read_mismatches(reader, grammar, SubId::ROOT, text),
        (None, Some(shape)) => leaf_mismatches(reader, shape, None, text),
        (None, None) => Ok(Vec::new()),
    }
}

/// The [`Mismatches`] of `text`, given to `positional`: one written as a literal must be written
/// so. A positional of several words is read by its grammar, and has none here.
pub(crate) fn positional_mismatches(
    reader: &Reader<'_>,
    positional: &PositionalView,
    text: &str,
) -> Mismatches {
    match &positional.shape {
        PosShape::Literal(literal) if literal != text => {
            Ok(vec![(0..text.len(), Mismatch::Literal(literal.clone()))])
        }
        PosShape::Single(shape) if tail_delegation(reader.catalog, shape).is_none() => {
            match positional.grammar(reader) {
                Some(grammar) => read_mismatches(reader, grammar, SubId::ROOT, text),
                None => leaf_mismatches(reader, shape, Some(&positional.name), text),
            }
        }
        PosShape::Literal(_) | PosShape::Single(_) | PosShape::Words(_) => Ok(Vec::new()),
    }
}

/// The command the words of `shape` are a call of: one named before them, as `@(argv-of mix)`
/// does, or none where they name it first, a command line (`sudo git push`) that runs as
/// written. One whose words stand for others (`--placeholder`) is the program's to fill in.
fn handed_to(catalog: &dyn Declarations, shape: &SyntaxShape) -> Option<String> {
    match tail_delegation(catalog, shape)? {
        TailDelegation::ArgvWords(command) => Some(command),
        TailDelegation::Command(command) if command.placeholder.is_none() => Some(String::new()),
        _ => None,
    }
}

/// The errors of the call of `atoms` (its head first, spans of the working set), when the
/// command it reaches is declared `extern --strict`. A call that takes more to read than
/// highlighting allows is left for the program: what is made of a word that is only partly read
/// says nothing of the call.
pub fn check(catalog: &dyn Declarations, atoms: &[Atom<'_>]) -> Vec<ParseError> {
    let catalog = SyntaxOnlyCatalog(catalog);
    let reader = Reader::new(&catalog, Reader::REPAINT);
    let mut errors = Checker { reader: &reader }.line(atoms, 0);
    if reader.is_spent() {
        errors.clear();
    }
    errors
}

struct Checker<'c> {
    /// What reads the call, the calls its words hand on and the command lines it runs one after
    /// another.
    reader: &'c Reader<'c>,
}

/// A call as it is checked: its words, with the empty one past its end at `hole`.
struct Call<'c, 'a> {
    atoms: &'c [Atom<'a>],
    hole: usize,
    /// Which of the words are left for the program: see [`forwarded`].
    left: Vec<bool>,
    /// How many calls in this one is.
    depth: usize,
}

impl Call<'_, '_> {
    fn span(&self, atom: usize) -> Span {
        let range = &self.atoms[atom].span;
        Span::new(range.start, range.end)
    }

    /// Where in the line `range` of the text of word `atom` is written.
    fn source(&self, atom: usize, range: Range<usize>) -> Span {
        let range = sub_range(&self.atoms[atom], range);
        Span::new(range.start, range.end)
    }

    /// The value the word of `event` gives, as the program gets it.
    fn value(&self, event: &Event) -> Value<'_> {
        let (text, at) = event_value(self.atoms, event).unzip();
        // One attached to an option may be spelled at run time too (`--x=$y`).
        let attached = matches!(event.kind, Kind::Attached { .. });
        Value {
            text: text.filter(|text| !attached || !text.starts_with(['$', '('])),
            atom: event.atom,
            at: at.flatten(),
        }
    }
}

/// A value of a call: what it says, unless that is known only at run time, and the byte of its
/// word's text it is written at, where it is written there as it says.
struct Value<'a> {
    text: Option<Cow<'a, str>>,
    atom: usize,
    at: Option<usize>,
}

impl Value<'_> {
    /// Where in the line `range` of the value is written, or the whole word, where it isn't
    /// written as it says.
    fn span(&self, call: &Call<'_, '_>, range: Range<usize>) -> Span {
        match self.at {
            Some(at) => call.source(self.atom, at + range.start..at + range.end),
            None => call.span(self.atom),
        }
    }
}

impl Checker<'_> {
    /// The errors of the call of `atoms`, `depth` calls in. A call that runs command lines one
    /// after another (`find -exec … ;`) has each of them checked as a call of its own, where what
    /// is said of it is its own.
    fn line(&self, atoms: &[Atom<'_>], depth: usize) -> Vec<ParseError> {
        // Most families declare nothing strict, and a call of one isn't routed at all.
        let strict =
            |head: &str| (self.reader.catalog.family(head).iter()).any(|decl| decl.is_strict());
        if depth >= MAX_DEPTH || !atoms.first().and_then(|a| a.text).is_some_and(strict) {
            return Vec::new();
        }
        let (mut errors, mut calls) = (Vec::new(), vec![(atoms.to_vec(), 0)]);
        while let Some((atoms, own_from)) = calls.pop() {
            let end = atoms.last().map_or(0, |a| a.span.end);
            let mut line = atoms.clone();
            line.push(Atom::bare("", end..end));
            let hole = atoms.len();
            let words: Vec<Option<&str>> = line.iter().map(|a| a.text).collect();
            let spreads: Vec<bool> = line.iter().map(|a| a.spread).collect();
            match route(self.reader, &line, &words, &spreads, 0, hole) {
                Routed::Call(route)
                    if route.unexpanded.is_none()
                        && route.readings.iter().any(|r| r.view.strict) =>
                {
                    // The words left for the program are read as they are written, and aren't
                    // reported: a flag (`--help`, `-$x`) as any undeclared option, a switch
                    // that keeps the places of the words after it, and a number (`-10`) as the
                    // value it is, unless the command declares it a flag.
                    let left = (line.iter())
                        .map(|a| a.text.is_some_and(|word| forwarded(word.as_bytes())))
                        .collect();
                    let call = Call {
                        atoms: &line,
                        hole,
                        left,
                        depth,
                    };
                    let found = self.route(&route, &call);
                    errors.extend(found.into_iter().filter(|e| e.span().start >= own_from));
                }
                Routed::Again { head, ends } => {
                    let again: Vec<_> = again_calls(&atoms, head, &ends).collect();
                    let again = again.into_iter().rev();
                    calls.extend(again.map(|(call, from)| (call, from.max(own_from))));
                }
                _ => {}
            }
        }
        errors
    }

    fn route(&self, route: &Route<'_>, call: &Call<'_, '_>) -> Vec<ParseError> {
        let hole = call.hole;
        // `--help` asks for no more than itself, where it is read as an option: not where it is
        // the value of one, or after `--`.
        let leading_help = (route.leading.iter())
            .any(|(view, scan, range)| asks_help(call, view, scan, |atom| range.contains(&atom)));
        let help_in = |reading: &RouteReading| {
            leading_help || asks_help(call, &reading.view, &reading.scan, |atom| atom < hole)
        };
        let help = route.readings.iter().any(help_in);
        let mut errors = Vec::new();
        // An option written before a subcommand counts toward the rules of the one reached.
        let mut given = Vec::new();
        for (view, scan, range) in &route.leading {
            let within = |atom: usize| range.contains(&atom);
            let mut written = Vec::new();
            self.options(call, view, scan, within, help, &mut written, &mut errors);
            let events: Vec<&Event> = scan.events.iter().filter(|e| within(e.atom)).collect();
            self.positionals(call, view, &events, false, &mut errors);
            given.extend(written.into_iter().map(|slot| &view.options[slot].leading));
        }
        let head = call.atoms[0].span.start;
        let name_end = (route.route_words.last())
            .map_or(call.atoms[0].span.end, |&at| call.atoms[at].span.end);
        let name = Span::new(head, name_end.max(head));
        let mut best: Option<Vec<ParseError>> = None;
        for reading in route.readings.iter().filter(|r| r.view.strict) {
            let (view, scan, help) = (&reading.view, &reading.scan, help_in(reading));
            let within = |atom: usize| atom < hole;
            let mut written: Vec<usize> = given.iter().filter_map(|g| view.option(g)).collect();
            let mut found = Vec::new();
            self.options(call, view, scan, within, help, &mut written, &mut found);
            let events: Vec<&Event> = scan.events.iter().filter(|e| within(e.atom)).collect();
            self.positionals(
                call,
                view,
                &events,
                !route.subcommands.is_empty(),
                &mut found,
            );
            if !help {
                obligations(call, view, &events, &written, name, &mut found);
            }
            if found.is_empty() {
                return errors;
            }
            // The reading that knows the flags the call writes is the one it meant, and says
            // what else is wrong: a missing value rather than another reading's unknown flag.
            let fit = |found: &[ParseError]| {
                let unknown = (found.iter())
                    .filter(|error| matches!(error, ParseError::UnknownFlag(..)))
                    .count();
                (unknown, found.len())
            };
            if best.as_deref().is_none_or(|prev| fit(&found) < fit(prev)) {
                best = Some(found);
            }
        }
        // A call that fits none of the forms read may fit one that isn't, so it is the program's
        // to check, but for a flag that no form declares.
        let unread = (route.readings.iter())
            .any(|reading| reading.view.strict && !matches!(reading.view.unread, Unread::Nothing));
        let known = |error: &ParseError| !unread || matches!(error, ParseError::UnknownFlag(..));
        errors.extend(best.into_iter().flatten().filter(known));
        errors
    }

    /// The errors of the options of the words `within` keeps, as `view` reads them in `scan`,
    /// adding the options they write to `written`.
    #[allow(clippy::too_many_arguments)]
    fn options(
        &self,
        call: &Call<'_, '_>,
        view: &CallView,
        scan: &Scan,
        within: impl Fn(usize) -> bool,
        help: bool,
        written: &mut Vec<usize>,
        found: &mut Vec<ParseError>,
    ) {
        for occurrence in &scan.occurrences {
            let at = scan.events[occurrence.option].atom;
            if !within(at) {
                continue;
            }
            let (slot, span) = (occurrence.slot, call.span(at));
            // A flag declared without `*`, and repeated by no `( … )*`, is given once.
            let option = &view.options[slot];
            if !help && option.once && !option.overrides && written.contains(&slot) {
                found.push(ParseError::LabeledError(
                    "Repeated flag".into(),
                    format!("`{}` is given already", option.name),
                    span,
                ));
            } else if !help && let Some((_, other)) = view.blocked_by(written, slot) {
                found.push(ParseError::LabeledError(
                    "Incompatible flags".into(),
                    format!("`{}` cannot be used with `{other}`", option.name),
                    span,
                ));
            }
            written.push(slot);
            let values: Vec<&Event> = (occurrence.values.iter())
                .map(|&value| &scan.events[value])
                .filter(|value| within(value.atom))
                .collect();
            self.values(call, view, slot, span, &values, found);
        }
    }

    /// The errors of the `values` that option `slot`, written at `span`, is given.
    fn values(
        &self,
        call: &Call<'_, '_>,
        view: &CallView,
        slot: usize,
        span: Span,
        values: &[&Event],
        found: &mut Vec<ParseError>,
    ) {
        let option = &view.options[slot];
        // A word a glued flag reads (`-O2` of `-O<level>`) is read as its spelling; the words
        // after it that it takes are its values.
        let (spelled, values): (Vec<&Event>, Vec<&Event>) = (values.iter().copied())
            .partition(|event| option.is_glued() && matches!(event.kind, Kind::Attached { .. }));
        for event in spelled {
            let (Some(word), Some(grammar)) = (
                (call.atoms[event.atom].text).filter(|w| !w.starts_with(['$', '('])),
                option.spelling_grammar(self.reader),
            ) else {
                continue;
            };
            let word = glued_unquoted(word, event.sub.start);
            let label = format!("doesn't read as `{}`", option.flag.text());
            let read = read_mismatches(self.reader, grammar, SubId::ROOT, &word);
            let value = Value {
                at: matches!(word, Cow::Borrowed(_)).then_some(0),
                text: Some(word),
                atom: event.atom,
            };
            report(call, &value, read, &label, found);
        }
        let body: Vec<usize> = (values.iter())
            .filter(|event| matches!(event.kind, Kind::Body { .. }))
            .map(|event| event.atom)
            .collect();
        if !body.is_empty() {
            if let Some(command) = option
                .value_shape()
                .and_then(|s| handed_to(self.reader.catalog, s))
            {
                self.argv(call, &command, &body, found);
            }
            return;
        }
        // `...$list` may be any number of words, and so all that the option lacks.
        if values.iter().any(|event| event.kind == Kind::Spread) {
            return;
        }
        // What lacks a value is said to, rather than not to read as the words it lacks.
        if values.len() < option.arity.least() {
            return found.push(ParseError::MissingFlagParam(option.name.clone(), span));
        }
        let values: Vec<Value<'_>> = values.iter().map(|event| call.value(event)).collect();
        match (option.word_holes(), option.value_shape()) {
            (Some(_), _) if !values.is_empty() => {
                if let Some(grammar) = option.value_grammar(self.reader) {
                    self.words(call, grammar, &option.name, &values, found);
                }
            }
            (_, Some(shape)) => {
                let read = |text: &str| option_mismatches(self.reader, option, text);
                for value in &values {
                    self.value(call, shape, None, value, read, found);
                }
            }
            _ => {}
        }
    }

    /// The errors of the words of `events` of a call read by `view`, of a command that has
    /// `subcommands` or not, but those of its options.
    fn positionals(
        &self,
        call: &Call<'_, '_>,
        view: &CallView,
        events: &[&Event],
        subcommands: bool,
        found: &mut Vec<ParseError>,
    ) {
        // Where a command takes subcommands and no positionals, the first word that names none is
        // an unknown one; the words after it are its own.
        let mut unknown_subcommand = subcommands && view.positionals.is_empty();
        let mut subcommand_words = false;
        for (at, ev) in events.iter().enumerate() {
            let span = call.span(ev.atom);
            // The words a grammar of their own reads (`find`'s expression) are checked together,
            // from the first of them.
            let run = |kind: Kind| {
                (at == 0 || events[at - 1].kind != kind)
                    .then(|| events[at..].iter().take_while(move |e| e.kind == kind))
            };
            match ev.kind {
                Kind::Tail { slot }
                    if let positional = &view.positionals[slot]
                        && let PosShape::Words(_) = positional.shape
                        && let Some(grammar) = positional.grammar(self.reader) =>
                {
                    if let Some(run) = run(ev.kind) {
                        let values: Vec<Value<'_>> = run.map(|event| call.value(event)).collect();
                        self.words(call, grammar, &positional.name, &values, found);
                    }
                }
                Kind::Tail { slot }
                    if let PosShape::Single(shape) = &view.positionals[slot].shape
                        && let Some(command) = handed_to(self.reader.catalog, shape) =>
                {
                    if let Some(run) = run(ev.kind) {
                        let run: Vec<usize> = run.map(|event| event.atom).collect();
                        self.argv(call, &command, &run, found);
                    }
                }
                Kind::Unknown if !call.left[ev.atom] => {
                    if let Some(word) = call.atoms[ev.atom].text
                        && let Some(view) = view.all_options()
                        && spelled(view, self.reader, word).is_none()
                    {
                        found.push(unknown_flag(view, word, span));
                    }
                }
                Kind::Positional { slot: None } if unknown_subcommand => {
                    unknown_subcommand = false;
                    subcommand_words = true;
                    found.push(ParseError::LabeledError(
                        "Unknown subcommand".into(),
                        format!("`{}` has no subcommand of this name", view.route.join(" ")),
                        span,
                    ));
                }
                // A strict declaration is the whole signature, as a `def`'s is: it takes no
                // positionals but those it names.
                Kind::Positional { slot: None } if !subcommand_words => {
                    found.push(ParseError::ExtraPositional(view.route.join(" "), span));
                }
                Kind::Positional { slot: Some(slot) } => {
                    let value = call.value(ev);
                    if let Some(text) = &value.text {
                        let positional = &view.positionals[slot];
                        let read = positional_mismatches(self.reader, positional, text);
                        let label = sequence_label(self.reader.catalog, positional);
                        report(call, &value, read, &label, found);
                    }
                }
                _ => {}
            }
        }
    }

    /// The errors of `values`, the words that `compiled` reads for the slot of `name`: they must read as
    /// it, and each word a hole takes as a value of that hole. One known only at run time may be
    /// any word, and `...$list` any number of them, so words with one aren't checked.
    fn words(
        &self,
        call: &Call<'_, '_>,
        compiled: &Compiled,
        name: &str,
        values: &[Value<'_>],
        found: &mut Vec<ParseError>,
    ) {
        let (Some(first), Some(last)) = (values.first(), values.last()) else {
            return;
        };
        if values.iter().any(|value| call.atoms[value.atom].spread) {
            return;
        }
        let span = Span::new(call.span(first.atom).start, call.span(last.atom).end);
        let words: Vec<Option<&str>> = values.iter().map(|value| value.text.as_deref()).collect();
        // Words too long to be read are left for the program.
        let Ok(derivation) = compiled.derive_whole(self.reader, SubId::ROOT, Input::Words(&words))
        else {
            return;
        };
        if !derivation.complete {
            return found.push(ParseError::LabeledError(
                "Invalid arguments".into(),
                format!("these words don't read as `{name}`"),
                span,
            ));
        }
        for piece in &derivation.pieces {
            if let Read::Hole(id) = piece.read
                && piece.range.len() == 1
                && let Some(value) = values.get(piece.range.start)
            {
                let hole = compiled.hole(id);
                let (shape, name) = (&hole.shape, hole.name.as_deref());
                let read = |text: &str| match hole.lexeme {
                    Lexeme::Seq(sub) => read_mismatches(self.reader, compiled, sub, text),
                    _ => leaf_mismatches(self.reader, shape, name, text),
                };
                self.value(call, shape, name, value, read, found);
            }
        }
    }

    /// The errors of the words of `run`, the call a rest hands to the extern `command`
    /// (`@(argv-of cargo)`), or to the command they name first where `command` is empty: they
    /// are checked as its call is, when it is declared strict.
    fn argv(&self, call: &Call<'_, '_>, command: &str, run: &[usize], found: &mut Vec<ParseError>) {
        let Some(&first) = run.first() else {
            return;
        };
        let at = call.atoms[first].span.start;
        let atoms: Vec<Atom<'_>> = (command.split_whitespace())
            .map(|word| Atom::bare(word, at..at))
            .chain(run.iter().map(|&atom| call.atoms[atom].clone()))
            .collect();
        found.extend(self.line(&atoms, call.depth + 1));
    }

    /// The errors of `value`, which `read` reads as one of `shape`.
    fn value(
        &self,
        call: &Call<'_, '_>,
        shape: &SyntaxShape,
        name: Option<&str>,
        value: &Value<'_>,
        read: impl Fn(&str) -> Mismatches,
        found: &mut Vec<ParseError>,
    ) {
        let Some(text) = &value.text else {
            return;
        };
        let form = format_shape_label(self.reader.catalog, shape);
        let label = match name {
            Some(name) => format!("doesn't read as `{name}`: {form}"),
            None => format!("doesn't read as {form}"),
        };
        report(call, value, read(text), &label, found);
    }
}

/// Report what `read` says of `value`: a word that doesn't read as its sequence as `label` says.
/// One too long to be read is left for the program.
fn report(
    call: &Call<'_, '_>,
    value: &Value<'_>,
    read: Mismatches,
    label: &str,
    found: &mut Vec<ParseError>,
) {
    for (range, mismatch) in read.into_iter().flatten() {
        let span = value.span(call, range);
        found.push(match mismatch {
            Mismatch::Literal(literal) => ParseError::LabeledError(
                "Invalid argument value".into(),
                format!("expected `{literal}`"),
                span,
            ),
            Mismatch::Unread => {
                ParseError::LabeledError("Invalid argument value".into(), label.into(), span)
            }
            Mismatch::Leaf(Unfit::Value(words)) => ParseError::LabeledError(
                "Invalid argument value".into(),
                format!("expected one of: {}", words.join(", ")),
                span,
            ),
            Mismatch::Leaf(Unfit::Int) => ParseError::Expected("int", span),
            Mismatch::Leaf(Unfit::Number) => ParseError::Expected("number", span),
        });
    }
}

/// Whether the words `within` keeps ask for `--help`, as `view` reads them in `scan`: written
/// where an option is read, as one the command doesn't declare or as its own `--help`.
fn asks_help(
    call: &Call<'_, '_>,
    view: &CallView,
    scan: &Scan,
    within: impl Fn(usize) -> bool,
) -> bool {
    let asks = |event: &Event| match event.kind {
        Kind::Unknown => call.atoms[event.atom]
            .text
            .is_some_and(|word| word == "--help" || word.starts_with("--help=")),
        Kind::Option { slot } => view.options[slot].leading == "--help",
        _ => false,
    };
    scan.events
        .iter()
        .any(|event| within(event.atom) && asks(event))
}

/// What a value of `positional` that doesn't read as its sequence is said not to read as.
fn sequence_label(catalog: &dyn Declarations, positional: &PositionalView) -> String {
    match &positional.shape {
        PosShape::Single(shape) => {
            let form = format_shape_label(catalog, shape);
            format!("doesn't read as `{}`: {form}", positional.name)
        }
        PosShape::Literal(_) | PosShape::Words(_) => String::new(),
    }
}

/// The positionals and flags `view` needs that the call doesn't give.
fn obligations(
    call: &Call<'_, '_>,
    view: &CallView,
    events: &[&Event],
    written: &[usize],
    name: Span,
    found: &mut Vec<ParseError>,
) {
    let given: Vec<usize> = (events.iter())
        .filter_map(|e| match e.kind {
            Kind::Positional { slot: Some(slot) } | Kind::Tail { slot } => Some(slot),
            _ => None,
        })
        .collect();
    // A spread may give any of them.
    if !call.atoms.iter().any(|a| a.spread) {
        for (slot, pos) in view.positionals.iter().enumerate() {
            if (pos.kind == PosKind::Required || pos.least > 0) && !given.contains(&slot) {
                found.push(ParseError::MissingPositional(
                    pos.name.clone(),
                    name,
                    format!("missing required positional `{}`", pos.name),
                ));
            }
        }
    }
    let standing = view.standing(written, &given);
    for (kind, group) in standing.missing {
        let label = match group.as_slice() {
            [flag] => format!("needs `{flag}`"),
            _ => format!("needs one of {} ({kind})", group.join(" | ")),
        };
        found.push(ParseError::LabeledError(
            "Missing required flag".into(),
            label,
            name,
        ));
    }
    for (when, needs) in standing.unmet {
        let title = match needs.iter().all(|need| need.starts_with('<')) {
            true => "Missing required positional",
            false => "Missing required flag",
        };
        found.push(ParseError::LabeledError(
            title.into(),
            format!("`{when}` needs {}", needs.join(" or ")),
            name,
        ));
    }
}

fn unknown_flag(view: &CallView, word: &str, span: Span) -> ParseError {
    let command = view.route.join(" ");
    let default_help = || "Use `--help` to see available flags".to_owned();
    if let Some(rest) = word.strip_prefix("--") {
        let flag = rest.split_once('=').map_or(rest, |(name, _)| name);
        let longs = (view.options.iter()).filter_map(|o| o.leading.strip_prefix("--"));
        let suggestion = did_you_mean(longs, flag)
            .map_or_else(default_help, |name| format!("Did you mean: `--{name}`?"));
        return ParseError::UnknownFlag(command, flag.to_owned(), span, suggestion);
    }
    // The letter of a cluster that is no option, as `main` reports it; where the command spells
    // flags with one dash and a name (`-name`), a word whose first letter is none is a name.
    let names = view.names_flags();
    let mut bad = word.to_owned();
    if let Some(rest) = word.strip_prefix('-') {
        for (at, ch) in rest.chars().enumerate() {
            let letter = format!("-{ch}");
            match view.option(&letter) {
                Some(idx) if view.options[idx].arity != OptionArity::Switch => break,
                Some(_) => continue,
                None => {
                    if at > 0 || !names {
                        bad = letter;
                    }
                    break;
                }
            }
        }
    }
    ParseError::UnknownFlag(command, bad, span, default_help())
}
