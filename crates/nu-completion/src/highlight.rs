//! Highlighting the words of a command line directly through the `nu-protocol` externs that
//! declare them.
//!
//! The pass is syntax only: it asks the catalog only for families and type aliases, so no
//! provider runs, and it gives up once the work it is given is done.

use crate::{
    call_view::{CallView, PosShape},
    earley::{
        Compiled, CompiledHole, Derivation, Input, Lexeme, Read, Reader, SubId, closing_bracket,
        opening_bracket,
    },
    router::{
        Atom, Declarations, LeafDomain, MAX_DEPTH, Route, Routed, Script, SyntaxOnlyCatalog,
        TailDelegation, again_calls, argv_of_atoms, command_delegation, leaf_domain, route,
        split_argv_spec, split_subword_argv, sub_range, tail_delegation, unquoted_attached_range,
    },
    scan::{Event, Kind},
    script::{Quoting, Token, is_shell_builtin},
};
use nu_protocol::SyntaxShape;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Command,
    /// A program that is run where what is known of those here says nothing: on another machine,
    /// or by a shell that has it built in.
    CommandElsewhere,
    Subcommand,
    Flag,
    Keyword,
    Operator,
    Value(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Value {
    String,
    Int,
    Bool,
    Path,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Highlight {
    pub span: Range<usize>,
    pub role: Role,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Highlights {
    pub spans: Vec<Highlight>,
    pub brackets: Vec<(usize, usize)>,
}

/// Highlight `atoms` (head first) by the families `catalog` declares: `None` for a call that no
/// family reads, and for one that takes more than [`Reader::REPAINT`] to read, which is not
/// painted at all: half of one would say that the rest of its words are read as nothing.
pub fn highlight(catalog: &dyn Declarations, atoms: &[Atom<'_>]) -> Option<Highlights> {
    let catalog = SyntaxOnlyCatalog(catalog);
    let reader = Reader::new(&catalog, Reader::REPAINT);
    let mut painter = Painter {
        reader: &reader,
        spans: Vec::new(),
        brackets: Vec::new(),
    };
    let known = painter.call(atoms, Place::default());
    (known && !reader.is_spent()).then(|| painter.finish())
}

/// Where a call is made.
#[derive(Debug, Clone, Copy, Default)]
struct Place {
    /// How many calls it is within.
    depth: usize,
    /// Whether another machine makes it.
    elsewhere: bool,
}

impl Place {
    fn within(self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self
        }
    }
}

struct Painter<'c> {
    reader: &'c Reader<'c>,
    spans: Vec<Highlight>,
    brackets: Vec<(usize, usize)>,
}

impl Painter<'_> {
    fn paint(&mut self, span: Range<usize>, role: Role) {
        if span.start < span.end {
            self.spans.push(Highlight { span, role });
        }
    }

    fn finish(mut self) -> Highlights {
        self.spans.sort_by_key(|h| h.span.start);
        let mut end = 0;
        self.spans
            .retain(|h| (end <= h.span.start).then(|| end = h.span.end).is_some());
        self.brackets.sort_unstable();
        self.brackets.dedup();
        Highlights {
            spans: self.spans,
            brackets: self.brackets,
        }
    }

    /// Paint the call of `atoms` that is made at `place`, and each command line it runs one after
    /// another (`tmux a ; b`). Returns whether a family reads it.
    fn call(&mut self, atoms: &[Atom<'_>], place: Place) -> bool {
        let Some(head) = atoms.first() else {
            return false;
        };
        if place.depth > 0 {
            let role = match place.elsewhere {
                true => Role::CommandElsewhere,
                false => Role::Command,
            };
            self.paint(word_span(head), role);
        }
        if place.depth >= MAX_DEPTH || self.reader.is_spent() {
            return false;
        }
        let (mut calls, mut known) = (vec![atoms.to_vec()], false);
        while let Some(atoms) = calls.pop() {
            let end = atoms.last().map_or(0, |a| a.span.end);
            let mut line = atoms.clone();
            line.push(Atom::bare("", end..end));
            let hole = atoms.len();
            let words: Vec<Option<&str>> = line.iter().map(|a| a.text).collect();
            let spreads: Vec<bool> = line.iter().map(|a| a.spread).collect();
            match route(self.reader, &line, &words, &spreads, 0, hole) {
                Routed::Unknown => continue,
                Routed::Again { head, ends } => {
                    ends.iter()
                        .for_each(|&end| self.paint(word_span(&atoms[end]), Role::Operator));
                    let again: Vec<_> = again_calls(&atoms, head, &ends).collect();
                    calls.extend(again.into_iter().rev().map(|(call, _)| call));
                }
                Routed::Expanded { .. } => {}
                Routed::Call(route) => self.route(&route, &line, &words, hole, place),
            }
            known = true;
        }
        known
    }

    fn route(
        &mut self,
        route: &Route<'_>,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        hole: usize,
        place: Place,
    ) {
        route
            .route_words
            .iter()
            .for_each(|&at| self.paint(word_span(&atoms[at]), Role::Subcommand));
        for (view, scan, range) in &route.leading {
            let s = scan.events.partition_point(|e| e.atom < range.start);
            let e = scan.events.partition_point(|e| e.atom < range.end);
            self.events(view, &scan.events[s..e], atoms, hole, place);
        }
        // What follows a word that may be an alias is read by its form alone.
        let read = route.unexpanded.unwrap_or(hole);
        if let Some(unread) = atoms
            .get(read..hole)
            .and_then(|unread| unread.split_first())
        {
            self.paint(word_span(unread.0), Role::Subcommand);
            self.by_form(unread.1);
        }
        if let Some(call) = route.likely_call(self.reader, atoms, words, hole, place.depth) {
            self.events(call.view, &call.scan.events, atoms, read, place);
        }
    }

    /// Paint the words of a command that nothing is known of: an option looks like one.
    fn by_form(&mut self, atoms: &[Atom<'_>]) {
        let bare = |atom: &&Atom<'_>| atom.quoting == Quoting::Bare;
        let words = atoms
            .iter()
            .filter(bare)
            .filter_map(|atom| Some((atom, atom.text?)));
        for (atom, word) in words.take_while(|(_, word)| *word != "--") {
            if word.len() > 1 && word.starts_with('-') {
                let name = word.find('=').unwrap_or(word.len());
                self.paint(sub_range(atom, 0..name), Role::Flag);
            }
        }
    }

    /// Paint the commands of the script that `atoms` say, which are made at `place`.
    fn script(&mut self, atoms: &[Atom<'_>], place: Place) {
        let script = Script::of(atoms);
        for token in script.tokens() {
            if let Token::Control(at) | Token::Redirect(at) = token
                && let Some(span) = script.lift(at)
            {
                self.paint(span, Role::Operator);
            }
        }
        for simple in script.commands() {
            for atom in script.call(&simple.keywords) {
                self.paint(word_span(&atom), Role::Keyword);
            }
            for atom in script.call(&simple.files) {
                self.paint(word_span(&atom), Role::Value(Value::Path));
            }
            let call = script.call(&simple.argv);
            let built_in = |atom: &Atom<'_>| atom.text.is_some_and(is_shell_builtin);
            let place = Place {
                elsewhere: place.elsewhere || call.first().is_some_and(built_in),
                ..place
            };
            if !self.call(&call, place) {
                self.by_form(call.get(1..).unwrap_or_default());
            }
        }
    }

    fn events(
        &mut self,
        view: &CallView,
        events: &[Event],
        atoms: &[Atom<'_>],
        hole: usize,
        place: Place,
    ) {
        let events = &events[..events.partition_point(|ev| ev.atom < hole)];
        let reader = self.reader;
        let slice_atoms = |run: &[usize]| run.iter().map(|&a| atoms[a].clone()).collect::<Vec<_>>();
        let mut i = 0;
        while i < events.len() {
            let ev = &events[i];
            let atom = &atoms[ev.atom];
            let whole = 0..atom.text.map_or(0, str::len);
            match ev.kind {
                Kind::Option { .. } => self.paint(sub_range(atom, ev.sub.clone()), Role::Flag),
                Kind::Attached { slot } => {
                    if let Some(text) = atom.text
                        && ev.sub.start > 0
                        && text.get(ev.sub.start - 1..ev.sub.start) == Some("=")
                    {
                        self.paint(
                            sub_range(atom, ev.sub.start - 1..ev.sub.start),
                            Role::Operator,
                        );
                    }
                    let opt = &view.options[slot];
                    if let Some(grammar) = opt.spelling_grammar(reader) {
                        self.chars(grammar, SubId::ROOT, atom, whole, place, true);
                    } else if let Some(shape) = opt.value_shape() {
                        let sub = match atom.text {
                            Some(t) if atom.quoting == Quoting::Bare => {
                                unquoted_attached_range(t, ev.sub.clone()).0
                            }
                            _ => ev.sub.clone(),
                        };
                        self.value(opt.value_grammar(reader), shape, atom, sub, place);
                    }
                }
                Kind::Operand { slot }
                    if let option = &view.options[slot]
                        && option.word_holes().is_some()
                        && let Some(grammar) = option.value_grammar(reader) =>
                {
                    let run = run_of(&events[i..], Kind::Operand { slot });
                    self.words(grammar, atoms, &run, place);
                    i += run.len();
                    continue;
                }
                Kind::Operand { slot } => {
                    let option = &view.options[slot];
                    if let Some(shape) = option.value_shape() {
                        self.value(option.value_grammar(reader), shape, atom, whole, place);
                    }
                }
                Kind::Positional { slot: Some(slot) } => {
                    let pos = &view.positionals[slot];
                    match (&pos.shape, pos.grammar(reader)) {
                        (PosShape::Literal(w), _) => {
                            self.paint(sub_range(atom, whole), literal_role(w))
                        }
                        (PosShape::Single(shape), grammar) => {
                            self.value(grammar, shape, atom, whole, place)
                        }
                        (PosShape::Words(_), Some(grammar)) => {
                            self.words(grammar, atoms, &[ev.atom], place)
                        }
                        (PosShape::Words(_), None) => {}
                    }
                }
                Kind::Tail { slot } => {
                    let run = run_of(&events[i..], Kind::Tail { slot });
                    let pos = &view.positionals[slot];
                    match &pos.shape {
                        PosShape::Words(_) => {
                            if let Some(grammar) = pos.grammar(reader) {
                                self.words(grammar, atoms, &run, place)
                            }
                        }
                        PosShape::Single(shape) => match tail_delegation(reader.catalog, shape) {
                            Some(TailDelegation::Command(_)) => {
                                _ = self.call(&slice_atoms(&run), place.within())
                            }
                            Some(TailDelegation::ArgvWords(cmd)) => {
                                let (line, prefix) = argv_of_atoms(&cmd, &slice_atoms(&run));
                                if prefix > 0 {
                                    self.call(&line, place.within());
                                }
                            }
                            Some(TailDelegation::Script { remote_dest }) => {
                                let mut place = place.within();
                                place.elsewhere |= remote_dest.is_some();
                                self.script(&slice_atoms(&run), place)
                            }
                            Some(TailDelegation::Nushell) | None => {
                                for atom in run.iter().map(|&a| &atoms[a]) {
                                    let whole = 0..atom.text.map_or(0, str::len);
                                    self.value(pos.grammar(reader), shape, atom, whole, place);
                                }
                            }
                        },
                        PosShape::Literal(w) => run
                            .iter()
                            .for_each(|&a| self.paint(word_span(&atoms[a]), literal_role(w))),
                    }
                    i += run.len();
                    continue;
                }
                Kind::Body { slot } => {
                    let run = run_of(&events[i..], Kind::Body { slot });
                    self.call(&slice_atoms(&run), place.within());
                    i += run.len();
                    continue;
                }
                Kind::Ends { .. } | Kind::Terminator => self.paint(word_span(atom), Role::Operator),
                _ => {}
            }
            i += 1;
        }
    }

    /// Paint the value at `range` of `atom`, one of `shape`, which `grammar` reads if it is a
    /// sequence.
    fn value(
        &mut self,
        grammar: Option<&Compiled>,
        shape: &SyntaxShape,
        atom: &Atom<'_>,
        range: Range<usize>,
        place: Place,
    ) {
        if let Some(grammar) = grammar {
            self.chars(grammar, SubId::ROOT, atom, range, place, false);
        } else {
            let span = sub_range(atom, range.clone());
            self.paint_leaf_shape(shape, None, atom, range, span, place);
        }
    }

    fn paint_leaf_shape(
        &mut self,
        shape: &SyntaxShape,
        hole: Option<&CompiledHole>,
        atom: &Atom<'_>,
        range: Range<usize>,
        paint_span: Range<usize>,
        place: Place,
    ) {
        if let Some((cmd, split)) = split_argv_spec(self.reader.catalog, shape) {
            if let Some((line, seps, _)) = split_subword_argv(
                &cmd,
                atom,
                range,
                split.as_deref().unwrap_or(","),
                None,
                false,
            ) {
                seps.into_iter().for_each(|s| self.paint(s, Role::Operator));
                self.call(&line, place.within());
            }
            return;
        }
        let whole = hole.is_none() && range.start == 0;
        match tail_delegation(self.reader.catalog, shape) {
            Some(TailDelegation::Script { remote_dest }) if whole => {
                let mut place = place.within();
                place.elsewhere |= remote_dest.is_some();
                return self.script(std::slice::from_ref(atom), place);
            }
            Some(TailDelegation::Command(_)) => {
                let role = match place.elsewhere {
                    true => Role::CommandElsewhere,
                    false => Role::Command,
                };
                return self.paint(paint_span, role);
            }
            _ => {}
        }
        if let Some(h) = hole {
            match &h.lexeme {
                Lexeme::Number { .. } => return self.paint(paint_span, Role::Value(Value::Int)),
                Lexeme::OneOf { words, .. }
                    if words.iter().all(|w| w == "true" || w == "false") =>
                {
                    return self.paint(paint_span, Role::Value(Value::Bool));
                }
                _ => {}
            }
        }
        let val = match leaf_domain(self.reader.catalog, shape) {
            LeafDomain::Words(_)
            | LeafDomain::Command(_)
            | LeafDomain::Table(_)
            | LeafDomain::System { .. } => Some(Value::String),
            LeafDomain::Paths { dirs } => Some(if dirs { Value::Directory } else { Value::Path }),
            LeafDomain::Int => Some(Value::Int),
            LeafDomain::Bool => Some(Value::Bool),
            _ => hole.filter(|h| h.name.is_some()).map(|_| Value::String),
        };
        if let Some(value) = val {
            self.paint(paint_span, Role::Value(value));
        }
    }

    fn chars(
        &mut self,
        compiled: &Compiled,
        sub: SubId,
        atom: &Atom<'_>,
        slice_range: Range<usize>,
        place: Place,
        glued: bool,
    ) {
        let offset = slice_range.start;
        let Some(text) = atom.text.and_then(|t| t.get(slice_range)) else {
            return;
        };
        let Ok(derivation) = compiled.derive(self.reader, sub, Input::Chars(text)) else {
            return;
        };
        for (i, piece) in derivation.pieces.iter().enumerate() {
            let span = piece.range.clone();
            if let Read::Hole(id) = piece.read {
                let hole = compiled.hole(id);
                let range = offset + span.start..offset + span.end;
                self.paint_leaf_shape(
                    &hole.shape,
                    Some(hole),
                    atom,
                    range.clone(),
                    sub_range(atom, range),
                    place,
                );
            } else if let Some(role) = read_role(
                piece.read,
                &text[span.clone()],
                glued && i == 0 && span.start == 0,
            ) {
                self.paint(
                    sub_range(atom, offset + span.start..offset + span.end),
                    role,
                );
            }
        }
        self.paint_brackets(&derivation, |p| {
            let r = &derivation.pieces[p].range;
            Some((atom, offset + r.start, &text[r.clone()]))
        });
    }

    fn words(&mut self, compiled: &Compiled, atoms: &[Atom<'_>], run: &[usize], place: Place) {
        let words: Vec<Option<&str>> = run.iter().map(|&a| atoms[a].text).collect();
        let input = Input::Words(&words);
        let Ok(derivation) = compiled.derive(self.reader, SubId::ROOT, input) else {
            return;
        };
        let mut pieces = derivation.pieces.iter().peekable();
        while let Some(piece) = pieces.next() {
            let atom = &atoms[run[piece.range.start]];
            let Some(text) = atom.text else { continue };
            if let Read::Hole(id) = piece.read {
                let hole = compiled.hole(id);
                if let Lexeme::Seq(sub) = hole.lexeme {
                    let glued = hole.name.is_none()
                        && compiled
                            .sub_leading_literal(sub)
                            .is_some_and(|lit| lit.starts_with(['-', '+']));
                    self.chars(compiled, sub, atom, 0..text.len(), place, glued);
                } else if command_delegation(self.reader.catalog, &hole.shape).is_some() {
                    let mut cmd = vec![atom.clone()];
                    while let Some(next) = pieces.next_if(|p| p.read == Read::Hole(id)) {
                        cmd.push(atoms[run[next.range.start]].clone());
                    }
                    self.call(&cmd, place.within());
                } else {
                    self.paint_leaf_shape(
                        &hole.shape,
                        Some(hole),
                        atom,
                        0..text.len(),
                        word_span(atom),
                        place,
                    );
                }
            } else if let Some(role) = read_role(piece.read, text, false) {
                self.paint(word_span(atom), role);
            }
        }
        self.paint_brackets(&derivation, |p| {
            let atom = &atoms[run[derivation.pieces[p].range.start]];
            Some((atom, 0, atom.text?))
        });
    }

    fn paint_brackets<'a>(
        &mut self,
        derivation: &Derivation,
        piece_slice: impl Fn(usize) -> Option<(&'a Atom<'a>, usize, &'a str)>,
    ) {
        let pos_of = |piece: usize, find: fn(&str) -> Option<usize>| {
            let (atom, base, slice) = piece_slice(piece)?;
            let at = find(slice)?;
            Some(sub_range(atom, base + at..base + at + 1).start)
        };
        for &(open, close) in &derivation.brackets {
            if let (Some(o), Some(c)) = (
                pos_of(open, opening_bracket),
                pos_of(close, closing_bracket),
            ) {
                self.brackets.push((o, c));
            }
        }
    }
}

fn run_of(events: &[Event], kind: Kind) -> Vec<usize> {
    events
        .iter()
        .take_while(|e| e.kind == kind)
        .map(|e| e.atom)
        .collect()
}

fn word_span(atom: &Atom<'_>) -> Range<usize> {
    atom.inner.clone().unwrap_or_else(|| atom.span.clone())
}

fn literal_role(text: &str) -> Role {
    if text.chars().any(char::is_alphanumeric) {
        Role::Keyword
    } else {
        Role::Operator
    }
}

fn read_role(read: Read, text: &str, glued_head: bool) -> Option<Role> {
    match read {
        Read::Literal if glued_head => Some(Role::Flag),
        Read::Literal => Some(literal_role(text)),
        Read::Flag(_) => Some(Role::Flag),
        Read::Hole(_) | Read::Text => None,
    }
}
