//! Checking a call against its declarations, as `extern --strict` asks.
//!
//! A call is routed as completion and highlighting route it, so the three read it alike: the
//! options written before a subcommand are read by the command they follow (`jj -R repo log`),
//! `@global` options and opened flag sections apply where they do on the prompt, and the
//! subcommand the call reaches is checked by whichever of its readings fits it best. A value is
//! checked by the grammar that completes it: a structured word must read as its sequence, and
//! each of its holes as the values that hole offers.

use crate::{
    call_view::{CallView, OptionArity, PosKind, PosShape, is_sequence_shape, words_are_inline},
    earley::{Compiled, Input, Read, Unfit, Work, unfit_leaf},
    router::{
        Atom, Declarations, MAX_DEPTH, Route, Routed, SyntaxOnlyCatalog, TailDelegation,
        event_value_text, route, tail_delegation, unquoted_attached_range,
    },
    scan::{Event, Kind},
    script::Quoting,
};
use nu_protocol::{ParseError, Span, SyntaxShape, did_you_mean};

/// The most a call's structured values may take to read, as highlighting allows.
const BUDGET: Work = crate::highlight::BUDGET;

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
/// command it reaches is declared `extern --strict`.
pub fn check(catalog: &dyn Declarations, atoms: &[Atom<'_>]) -> Vec<ParseError> {
    check_at(catalog, atoms, 0)
}

/// [`check`], of a call `depth` calls in: the arguments one hands to another command are checked
/// as that command's call, no deeper than routing goes.
fn check_at(catalog: &dyn Declarations, atoms: &[Atom<'_>], depth: usize) -> Vec<ParseError> {
    if depth >= MAX_DEPTH {
        return Vec::new();
    }
    // Most families declare nothing strict, and a call of one isn't routed at all.
    let strict = |head: &str| {
        (catalog.family(head).iter()).any(|decl| decl.readings.iter().any(|r| r.strict))
    };
    if !atoms.first().and_then(|a| a.text).is_some_and(strict) {
        return Vec::new();
    }
    let help = (atoms.iter().filter_map(|a| a.text))
        .any(|word| word == "--help" || word.starts_with("--help="));
    // The words left for the program are read as they are written, and aren't reported: a flag
    // (`--help`, `-$x`) as any undeclared option, a switch that keeps the places of the words
    // after it, and a number (`-10`) as the value it is, unless the command declares it a flag.
    let left: Vec<bool> = (atoms.iter())
        .map(|a| a.text.is_some_and(|word| forwarded(word.as_bytes())))
        .chain([false])
        .collect();
    let mut line = atoms.to_vec();
    let end = line.last().map_or(0, |a| a.span.end);
    line.push(Atom::bare("", end..end));
    let hole = atoms.len();
    let words: Vec<Option<&str>> = line.iter().map(|a| a.text).collect();
    let spreads: Vec<bool> = line.iter().map(|a| a.spread).collect();
    let syntax = SyntaxOnlyCatalog(catalog);
    match route(&syntax, &line, &words, &spreads, 0, hole, false) {
        Routed::Call(route)
            if !route.unexpanded && route.readings.iter().any(|r| r.view.strict) =>
        {
            let mut checker = Checker {
                catalog: &syntax,
                atoms: &line,
                left: &left,
                help,
                work: BUDGET,
                depth,
            };
            checker.route(&route, hole)
        }
        // A command line the call runs again and again (`find -exec … ;`) is that command's to
        // check; the call is checked up to where it ends, and again after it.
        Routed::Again { sub_start, end } => {
            let mut errors = check_at(catalog, &atoms[..end], depth);
            let again: Vec<Atom<'_>> = (atoms[..sub_start].iter())
                .chain(&atoms[end + 1..])
                .cloned()
                .collect();
            let after = atoms[end].span.end;
            errors.extend(
                check_at(catalog, &again, depth)
                    .into_iter()
                    .filter(|error| error.span().start >= after),
            );
            errors
        }
        _ => Vec::new(),
    }
}

struct Checker<'c, 'a> {
    catalog: &'c SyntaxOnlyCatalog<'c>,
    atoms: &'c [Atom<'a>],
    /// Which of the words are left for the program: see [`forwarded`].
    left: &'c [bool],
    /// Whether `--help` is given, which asks for no more than itself.
    help: bool,
    work: Work,
    /// How many calls in this one is.
    depth: usize,
}

impl Checker<'_, '_> {
    fn route(&mut self, route: &Route<'_>, hole: usize) -> Vec<ParseError> {
        let mut errors = Vec::new();
        // An option written before a subcommand counts toward the rules of the one reached.
        let mut given = Vec::new();
        for (view, scan, range) in &route.leading {
            let events: Vec<&Event> = (scan.events.iter())
                .filter(|e| range.contains(&e.atom))
                .collect();
            let mut written = Vec::new();
            self.events(view, &events, false, &mut written, &mut errors);
            given.extend(written.into_iter().map(|slot| &view.options[slot].leading));
        }
        let head = self.atoms[0].span.start;
        let name_end = (route.route_words.last())
            .map_or(self.atoms[0].span.end, |&at| self.atoms[at].span.end);
        let name = Span::new(head, name_end.max(head));
        let mut best: Option<Vec<ParseError>> = None;
        for reading in route.readings.iter().filter(|r| r.view.strict) {
            let view = &reading.view;
            let events: Vec<&Event> = (reading.scan.events.iter())
                .filter(|e| e.atom < hole)
                .collect();
            let mut written: Vec<usize> = given.iter().filter_map(|g| view.option(g)).collect();
            let mut found = Vec::new();
            self.events(view, &events, route.subcommands, &mut written, &mut found);
            // The value the call ends owing is what the empty word past its end is read as.
            let owed = (reading.scan.of_atom(hole))
                .find_map(|e| match e.kind {
                    Kind::Operand { slot } | Kind::Body { slot } => Some(slot),
                    _ => None,
                })
                .or(reading.scan.pending);
            if let Some(slot) = owed
                && !given_values(view, &events, slot)
            {
                let at = (events.iter().rev())
                    .find(|e| e.kind == Kind::Option { slot })
                    .map_or(name, |e| self.span(e.atom));
                found.push(ParseError::MissingFlagParam(
                    view.options[slot].name.clone(),
                    at,
                ));
            }
            if !self.help {
                self.obligations(view, &events, &written, name, &mut found);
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
        errors.extend(best.unwrap_or_default());
        errors
    }

    /// The errors of `events` of a call read by `view`, of a command that has `subcommands` or
    /// not, adding the options they write.
    fn events(
        &mut self,
        view: &CallView,
        events: &[&Event],
        subcommands: bool,
        written: &mut Vec<usize>,
        errors: &mut Vec<ParseError>,
    ) {
        // Where a command takes subcommands and no positionals, the first word that names none is
        // an unknown one; the words after it are its own.
        let mut unknown_subcommand = subcommands && view.positionals.is_empty();
        let mut subcommand_words = false;
        for (at, ev) in events.iter().enumerate() {
            let atom = &self.atoms[ev.atom];
            let span = self.span(ev.atom);
            // The words a grammar of their own reads (`find`'s expression, `--arg name value`)
            // are checked together, from the first of them.
            let run = |kind: Kind| -> Option<Vec<usize>> {
                (at == 0 || events[at - 1].kind != kind).then(|| {
                    (events[at..].iter())
                        .take_while(|e| e.kind == kind)
                        .map(|e| e.atom)
                        .collect()
                })
            };
            match ev.kind {
                Kind::Tail { slot }
                    if let PosShape::Words(holes) = &view.positionals[slot].shape =>
                {
                    if let Some(run) = run(ev.kind) {
                        let name = view.positionals[slot].name.clone();
                        self.words(view, holes, &name, &run, errors);
                    }
                }
                Kind::Tail { slot }
                    if let PosShape::Single(shape) = &view.positionals[slot].shape
                        && let Some(command) = handed_to(self.catalog, shape) =>
                {
                    if let Some(run) = run(ev.kind) {
                        self.argv(&command, &run, errors);
                    }
                }
                Kind::Body { slot }
                    if let Some(shape) = view.options[slot].value_shape()
                        && let Some(command) = handed_to(self.catalog, shape) =>
                {
                    if let Some(run) = run(ev.kind) {
                        self.argv(&command, &run, errors);
                    }
                }
                Kind::Operand { slot } if let Some(holes) = view.options[slot].word_holes() => {
                    if let Some(run) = run(ev.kind) {
                        let name = view.options[slot].name.clone();
                        self.words(view, holes, &name, &run, errors);
                    }
                }
                Kind::Unknown if !self.left[ev.atom] => {
                    if let Some(word) = atom.text {
                        errors.push(unknown_flag(view, word, span));
                    }
                }
                Kind::Option { slot } => {
                    // A flag declared without `*`, and repeated by no `( … )*`, is given once.
                    let option = &view.options[slot];
                    if !self.help && option.once && !option.overrides && written.contains(&slot) {
                        errors.push(ParseError::LabeledError(
                            "Repeated flag".into(),
                            format!("`{}` is given already", option.name),
                            span,
                        ));
                    } else if !self.help
                        && let Some((_, other)) = view.blocked_by(written, slot)
                    {
                        errors.push(ParseError::LabeledError(
                            "Incompatible flags".into(),
                            format!(
                                "`{}` cannot be used with `{other}`",
                                view.options[slot].name
                            ),
                            span,
                        ));
                    }
                    written.push(slot);
                }
                // A word a glued flag reads (`-O2` of `-O<level>`) is read as its spelling.
                Kind::Attached { slot } if view.options[slot].is_glued() => {
                    if let Some(word) = atom.text
                        && !word.starts_with(['$', '('])
                    {
                        let flag = &view.options[slot].flag;
                        let compiled =
                            Compiled::for_glued(self.catalog, flag, &view.join_keys, true);
                        let label = format!("doesn't read as `{}`", flag.text());
                        let word = crate::scan::glued_unquoted(word, ev.sub.start);
                        self.read(&compiled, label, &word, span, errors);
                    }
                }
                // The program gets a quoted value unquoted: `--var="env=prod"` gives `env=prod`.
                Kind::Attached { slot } => {
                    if let Some(shape) = view.options[slot].value_shape()
                        && let Some(value) = event_value_text(self.atoms, ev)
                        && !value.starts_with(['$', '('])
                    {
                        let sub = match atom.text {
                            Some(word) if atom.quoting == Quoting::Bare => {
                                unquoted_attached_range(word, ev.sub.clone()).0
                            }
                            _ => ev.sub.clone(),
                        };
                        let at = Span::new(
                            (span.start + sub.start).min(span.end),
                            (span.start + sub.end).min(span.end),
                        );
                        self.value(view, shape, None, &value, at, errors);
                    }
                }
                Kind::Operand { slot } => {
                    if let Some(shape) = view.options[slot].value_shape()
                        && let Some(value) = atom.text
                    {
                        self.value(view, shape, None, value, span, errors);
                    }
                }
                Kind::Positional { slot: None } if unknown_subcommand => {
                    unknown_subcommand = false;
                    subcommand_words = true;
                    errors.push(ParseError::LabeledError(
                        "Unknown subcommand".into(),
                        format!("`{}` has no subcommand of this name", view.route.join(" ")),
                        span,
                    ));
                }
                // A strict declaration is the whole signature, as a `def`'s is: it takes no
                // positionals but those it names.
                Kind::Positional { slot: None } if !subcommand_words => {
                    errors.push(ParseError::ExtraPositional(view.route.join(" "), span));
                }
                Kind::Positional { slot: Some(slot) } | Kind::Tail { slot } => {
                    let pos = &view.positionals[slot];
                    if let PosShape::Single(shape) = &pos.shape
                        && tail_delegation(self.catalog, shape).is_none()
                        && let Some(value) = atom.text
                    {
                        self.value(view, shape, Some(&pos.name), value, span, errors);
                    }
                }
                _ => {}
            }
        }
    }

    /// The errors of the words of `run`, which `holes` read as a grammar of their own: they must
    /// read as it, and each word a hole takes as a value of that hole.
    fn words(
        &mut self,
        view: &CallView,
        holes: &[nu_protocol::Hole],
        name: &str,
        run: &[usize],
        errors: &mut Vec<ParseError>,
    ) {
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else {
            return;
        };
        let words: Vec<Option<&str>> = run.iter().map(|&a| self.atoms[a].text).collect();
        let compiled = Compiled::for_words(
            self.catalog,
            holes,
            &view.join_keys,
            words_are_inline(holes),
        );
        // Words too many to read here are the program's to judge.
        let Ok(derivation) = compiled.derive_whole(Input::Words(&words), &mut self.work) else {
            return;
        };
        if !derivation.complete {
            errors.push(ParseError::LabeledError(
                "Invalid arguments".into(),
                format!("these words don't read as `{name}`"),
                Span::new(self.atoms[first].span.start, self.atoms[last].span.end),
            ));
            return;
        }
        for piece in &derivation.pieces {
            if let Read::Hole(id) = piece.read
                && piece.range.len() == 1
                && let Some(&atom) = run.get(piece.range.start)
                && let Some(text) = self.atoms[atom].text
            {
                let hole = compiled.hole(id);
                let span = self.span(atom);
                self.value(view, &hole.shape, hole.name.as_deref(), text, span, errors);
            }
        }
    }

    /// The errors of the words of `run`, the call a rest hands to the extern `command`
    /// (`@(argv-of cargo)`), or to the command they name first where `command` is empty: they
    /// are checked as its call is, when it is declared strict.
    fn argv(&mut self, command: &str, run: &[usize], errors: &mut Vec<ParseError>) {
        let Some(&first) = run.first() else {
            return;
        };
        let at = self.atoms[first].span.start;
        let atoms: Vec<Atom<'_>> = (command.split_whitespace())
            .map(|word| Atom::bare(word, at..at))
            .chain(run.iter().map(|&atom| self.atoms[atom].clone()))
            .collect();
        errors.extend(check_at(self.catalog.0, &atoms, self.depth + 1));
    }

    /// The positionals and flags `view` needs that the call doesn't give.
    fn obligations(
        &self,
        view: &CallView,
        events: &[&Event],
        written: &[usize],
        name: Span,
        errors: &mut Vec<ParseError>,
    ) {
        // A spread may give any of them.
        if !self.atoms.iter().any(|a| a.spread) {
            for (slot, pos) in view.positionals.iter().enumerate() {
                let needed = pos.kind == PosKind::Required || pos.least > 0;
                if needed
                    && !(events.iter()).any(|e| {
                        matches!(e.kind, Kind::Positional { slot: Some(s) } | Kind::Tail { slot: s } if s == slot)
                    })
                {
                    errors.push(ParseError::MissingPositional(
                        pos.name.clone(),
                        name,
                        format!("missing required positional `{}`", pos.name),
                    ));
                }
            }
        }
        for rule in (view.rules.iter()).filter(|r| !r.needs_positionals.is_empty()) {
            let given = |slot: usize| {
                events
                    .iter()
                    .any(|e| e.kind == Kind::Positional { slot: Some(slot) })
            };
            if let Some(&when) = rule.group.iter().find(|slot| written.contains(slot))
                && !rule.needs.iter().any(|slot| written.contains(slot))
                && !rule.needs_positionals.iter().any(|&slot| given(slot))
            {
                let wanted: Vec<String> = (rule.needs_positionals.iter())
                    .map(|&slot| format!("<{}>", view.positionals[slot].name))
                    .collect();
                errors.push(ParseError::LabeledError(
                    "Missing required positional".into(),
                    format!(
                        "`{}` needs {}",
                        view.options[when].name,
                        wanted.join(" or ")
                    ),
                    name,
                ));
            }
        }
        for (kind, group) in view.standing(written).missing {
            let label = match group.as_slice() {
                [flag] => format!("needs `{flag}`"),
                _ => format!("needs one of {} ({kind})", group.join(" | ")),
            };
            errors.push(ParseError::LabeledError(
                "Missing required flag".into(),
                label,
                name,
            ));
        }
    }

    /// The errors of `value`, given where `shape` is read: a structured word must read as its
    /// sequence, and each hole of it, as a value of that hole.
    fn value(
        &mut self,
        view: &CallView,
        shape: &SyntaxShape,
        name: Option<&str>,
        value: &str,
        span: Span,
        errors: &mut Vec<ParseError>,
    ) {
        if !is_sequence_shape(self.catalog, shape) {
            return leaf(self.catalog, shape, name, value, span, errors);
        }
        let compiled = Compiled::chars(self.catalog, shape, name, &view.join_keys);
        let form = crate::call_view::format_shape_label(self.catalog, shape);
        let label = match name {
            Some(name) => format!("doesn't read as `{name}`: {form}"),
            None => format!("doesn't read as {form}"),
        };
        self.read(&compiled, label, value, span, errors);
    }

    /// The errors of `value`, a word at `span` that `compiled` reads: it must read as it, said by
    /// `label` where it doesn't, and each of its holes as the values that hole offers.
    fn read(
        &mut self,
        compiled: &Compiled,
        label: String,
        value: &str,
        span: Span,
        errors: &mut Vec<ParseError>,
    ) {
        // A word too long to read here is the program's to judge.
        let Ok(derivation) = compiled.derive_whole(Input::Chars(value), &mut self.work) else {
            return;
        };
        if !derivation.complete {
            errors.push(ParseError::LabeledError(
                "Invalid argument value".into(),
                label,
                span,
            ));
            return;
        }
        for piece in &derivation.pieces {
            if let Read::Hole(id) = piece.read
                && let Some(text) = value.get(piece.range.clone())
            {
                let hole = compiled.hole(id);
                let at = Span::new(
                    (span.start + piece.range.start).min(span.end),
                    (span.start + piece.range.end).min(span.end),
                );
                leaf(
                    self.catalog,
                    &hole.shape,
                    hole.name.as_deref(),
                    text,
                    at,
                    errors,
                );
            }
        }
    }

    fn span(&self, atom: usize) -> Span {
        let range = &self.atoms[atom].span;
        Span::new(range.start, range.end)
    }
}

/// Whether the option the call ends on has the value it needs: a command line it was given, or as
/// many of its words as it must have.
fn given_values(view: &CallView, events: &[&Event], slot: usize) -> bool {
    let given: Vec<Kind> = (events.iter().rev())
        .take_while(|e| e.kind != Kind::Option { slot })
        .map(|e| e.kind)
        .collect();
    given.contains(&Kind::Body { slot })
        || given
            .iter()
            .filter(|&&k| k == Kind::Operand { slot })
            .count()
            >= view.options[slot].arity.least()
}

/// The errors of a value whose `shape` is no sequence: one of the words it offers, when they are
/// all it can be, or a number as it's typed.
fn leaf(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
    name: Option<&str>,
    value: &str,
    span: Span,
    errors: &mut Vec<ParseError>,
) {
    errors.extend(
        unfit_leaf(catalog, shape, name, value).map(|unfit| match unfit {
            Unfit::Value(words) => ParseError::LabeledError(
                "Invalid argument value".into(),
                format!("expected one of: {}", words.join(", ")),
                span,
            ),
            Unfit::Int => ParseError::Expected("int", span),
            Unfit::Number => ParseError::Expected("number", span),
        }),
    );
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
    let names = (view.options.iter())
        .any(|o| !o.leading.starts_with("--") && o.leading.chars().count() > 2);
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
