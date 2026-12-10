//! Highlighting the words of a command line directly through the `nu-protocol` externs that
//! declare them.
//!
//! The pass is syntax only: it asks the catalog only for families, type aliases, and type-scoped
//! sections, so no provider runs, and it gives up once it has done what [`BUDGET`] lets it.

use crate::{
    call_view::{CallView, PosShape, is_sequence_shape},
    earley::{
        Compiled, CompiledHole, Derivation, Input, Lexeme, Read, SubId, Work, closing_bracket,
        opening_bracket,
    },
    router::{
        Atom, Declarations, Inherited, LeafDomain, MAX_DEPTH, Route, Routed, SyntaxOnlyCatalog,
        TailDelegation, argv_of_atoms, command_delegation, extern_argv_command, leaf_domain, route,
        ruled_out, split_argv_spec, split_subword_argv, sub_range, tail_delegation,
        unquoted_attached_range,
    },
    scan::{Event, Kind},
    script::Quoting,
    values::Call,
};
use nu_protocol::{Hole as ProtoHole, SyntaxShape};
use std::ops::Range;

/// What highlighting one call may do before it gives up, which is done as each key is
/// pressed: the parses of its words, and of the calls its words hand on, between them.
///
/// A word costs some twenty items where the declaration reads it one way, and as many again
/// for each word before it where every word may begin what the declaration repeats, so this is
/// a call of a thousand words read one way, or of two hundred read every way: some milliseconds.
pub const BUDGET: Work = Work::of(20_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Command,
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

/// Highlight `atoms` (head first) by the families `catalog` declares, doing no more than
/// `work`: `None` for a call that no family reads, and for one that would take more.
pub fn highlight(catalog: &dyn Declarations, atoms: &[Atom<'_>], work: Work) -> Option<Highlights> {
    let mut painter = Painter {
        catalog: SyntaxOnlyCatalog(catalog),
        work,
        spans: Vec::new(),
        brackets: Vec::new(),
    };
    let known = painter.call(atoms, 0);
    (known && !painter.work.is_spent()).then(|| painter.finish())
}

struct Painter<'c> {
    catalog: SyntaxOnlyCatalog<'c>,
    /// What is left of what the call may do. A call that spends it is not painted at all:
    /// half of one would say that the rest of its words are read as nothing.
    work: Work,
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

    fn call(&mut self, atoms: &[Atom<'_>], depth: usize) -> bool {
        let Some(head) = atoms.first() else {
            return false;
        };
        if depth > 0 {
            self.paint(word_span(head), Role::Command);
        }
        if depth >= MAX_DEPTH || self.work.is_spent() {
            return false;
        }
        let end = atoms.last().map_or(0, |a| a.span.end);
        let mut line: Vec<Atom<'_>> = atoms.to_vec();
        line.push(Atom::bare("", end..end));
        let hole = atoms.len();
        let words: Vec<Option<&str>> = line.iter().map(|a| a.text).collect();
        let spreads: Vec<bool> = line.iter().map(|a| a.spread).collect();
        let catalog = self.catalog;
        match route(&catalog, &line, &words, &spreads, 0, hole, false) {
            Routed::Unknown => false,
            Routed::Again { sub_start, end } => {
                self.call(&atoms[..end], depth);
                self.paint(word_span(&atoms[end]), Role::Operator);
                let again: Vec<Atom<'_>> = atoms[..sub_start]
                    .iter()
                    .chain(&atoms[end + 1..])
                    .cloned()
                    .collect();
                if again.len() > sub_start {
                    self.call(&again, depth);
                }
                true
            }
            Routed::Expanded { .. } => true,
            Routed::Call(route) => {
                self.route(&route, &line, &words, hole, depth);
                true
            }
        }
    }

    fn route(
        &mut self,
        route: &Route<'_>,
        atoms: &[Atom<'_>],
        words: &[Option<&str>],
        hole: usize,
        depth: usize,
    ) {
        route
            .route_words
            .iter()
            .for_each(|&at| self.paint(word_span(&atoms[at]), Role::Subcommand));
        for (view, scan, range) in &route.leading {
            let s = scan.events.partition_point(|e| e.atom < range.start);
            let e = scan.events.partition_point(|e| e.atom < range.end);
            self.events(view, &scan.events[s..e], atoms, hole, depth);
        }
        let fits = |_: &str, _: &str| true;
        let chosen = if route.readings.len() <= 1 {
            route.readings.first()
        } else {
            route
                .readings
                .iter()
                .find(|r| {
                    let call = Call {
                        view: &r.view,
                        atoms,
                        words,
                        scan: &r.scan,
                        hole,
                        fits: &fits,
                        inherited: Inherited::default(),
                        keyed: &[],
                        depth,
                    };
                    ruled_out(&call, &self.catalog).is_none()
                })
                .or(route.readings.first())
        };
        if let Some(reading) = chosen {
            self.events(&reading.view, &reading.scan.events, atoms, hole, depth);
        }
    }

    fn events(
        &mut self,
        view: &CallView,
        events: &[Event],
        atoms: &[Atom<'_>],
        hole: usize,
        depth: usize,
    ) {
        let events = &events[..events.partition_point(|ev| ev.atom < hole)];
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
                    if opt.is_glued() {
                        let c =
                            Compiled::for_glued(&self.catalog, &opt.flag, &view.join_keys, true);
                        self.chars(&c, None, atom, whole, depth, true);
                    } else if let Some(shape) = opt.value_shape() {
                        let sub = match atom.text {
                            Some(t) if atom.quoting == Quoting::Bare => {
                                unquoted_attached_range(t, ev.sub.clone()).0
                            }
                            _ => ev.sub.clone(),
                        };
                        self.shape_value(view, shape, None, atom, sub, depth);
                    }
                }
                Kind::Operand { slot } if let Some(holes) = view.options[slot].word_holes() => {
                    let run = run_of(&events[i..], Kind::Operand { slot });
                    self.words(view, holes, atoms, &run, depth);
                    i += run.len();
                    continue;
                }
                Kind::Operand { slot } => {
                    if let Some(shape) = view.options[slot].value_shape() {
                        self.shape_value(view, shape, None, atom, whole, depth);
                    }
                }
                Kind::Positional { slot: Some(slot) } => {
                    let pos = &view.positionals[slot];
                    match &pos.shape {
                        PosShape::Literal(w) => self.paint(sub_range(atom, whole), literal_role(w)),
                        PosShape::Single(s) => {
                            self.shape_value(view, s, Some(&pos.name), atom, whole, depth)
                        }
                        PosShape::Words(h) => self.words(view, h, atoms, &[ev.atom], depth),
                    }
                }
                Kind::Tail { slot } => {
                    let run = run_of(&events[i..], Kind::Tail { slot });
                    let pos = &view.positionals[slot];
                    match &pos.shape {
                        PosShape::Words(holes) => self.words(view, holes, atoms, &run, depth),
                        PosShape::Single(shape) => match tail_delegation(&self.catalog, shape) {
                            Some(TailDelegation::Command(_)) => {
                                _ = self.call(&slice_atoms(&run), depth + 1)
                            }
                            Some(TailDelegation::ArgvWords(cmd)) => {
                                let (line, prefix) = argv_of_atoms(&cmd, &slice_atoms(&run));
                                if prefix > 0 {
                                    self.call(&line, depth + 1);
                                }
                            }
                            Some(TailDelegation::Script { .. }) => {
                                self.paint(word_span(atom), Role::Command)
                            }
                            None => {
                                for &a in &run {
                                    self.shape_value(
                                        view,
                                        shape,
                                        Some(&pos.name),
                                        &atoms[a],
                                        0..atoms[a].text.map_or(0, str::len),
                                        depth,
                                    );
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
                    self.call(&slice_atoms(&run), depth + 1);
                    i += run.len();
                    continue;
                }
                Kind::Ends { .. } | Kind::Terminator => self.paint(word_span(atom), Role::Operator),
                _ => {}
            }
            i += 1;
        }
    }

    fn shape_value(
        &mut self,
        view: &CallView,
        shape: &SyntaxShape,
        name: Option<&str>,
        atom: &Atom<'_>,
        range: Range<usize>,
        depth: usize,
    ) {
        if extern_argv_command(shape).is_none() && is_sequence_shape(&self.catalog, shape) {
            let c = Compiled::chars(&self.catalog, shape, name, &view.join_keys);
            self.chars(&c, None, atom, range, depth, false);
        } else {
            let span = sub_range(atom, range.clone());
            self.paint_leaf_shape(shape, None, atom, range, span, depth);
        }
    }

    fn paint_leaf_shape(
        &mut self,
        shape: &SyntaxShape,
        hole: Option<&CompiledHole>,
        atom: &Atom<'_>,
        range: Range<usize>,
        paint_span: Range<usize>,
        depth: usize,
    ) {
        if let Some((cmd, split)) = split_argv_spec(&self.catalog, shape) {
            if let Some((line, seps, _)) = split_subword_argv(
                &cmd,
                atom,
                range,
                split.as_deref().unwrap_or(","),
                None,
                false,
            ) {
                seps.into_iter().for_each(|s| self.paint(s, Role::Operator));
                self.call(&line, depth + 1);
            }
            return;
        }
        if command_delegation(&self.catalog, shape).is_some() {
            return self.paint(paint_span, Role::Command);
        }
        if let Some(h) = hole {
            match &h.lexeme {
                Lexeme::Int => return self.paint(paint_span, Role::Value(Value::Int)),
                Lexeme::OneOf(ws) if ws.iter().all(|w| w == "true" || w == "false") => {
                    return self.paint(paint_span, Role::Value(Value::Bool));
                }
                _ => {}
            }
        }
        let val = match leaf_domain(&self.catalog, shape) {
            LeafDomain::Words(_)
            | LeafDomain::Command(_)
            | LeafDomain::Ledger(_)
            | LeafDomain::Table(_)
            | LeafDomain::System { .. } => Some(Value::String),
            LeafDomain::Paths { dirs } => Some(if dirs { Value::Directory } else { Value::Path }),
            LeafDomain::Int => Some(Value::Int),
            LeafDomain::Bool => Some(Value::Bool),
            _ => hole.and_then(|h| h.name.as_ref().map(|_| Value::String)),
        };
        if let Some(value) = val {
            self.paint(paint_span, Role::Value(value));
        }
    }

    fn chars(
        &mut self,
        compiled: &Compiled,
        sub: Option<SubId>,
        atom: &Atom<'_>,
        slice_range: Range<usize>,
        depth: usize,
        glued: bool,
    ) {
        let offset = slice_range.start;
        let Some(text) = atom.text.and_then(|t| t.get(slice_range)) else {
            return;
        };
        let Some(derivation) = self.derive(compiled, sub, Input::Chars(text)) else {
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
                    depth,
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

    fn words(
        &mut self,
        view: &CallView,
        holes: &[ProtoHole],
        atoms: &[Atom<'_>],
        run: &[usize],
        depth: usize,
    ) {
        let compiled = Compiled::for_words(&self.catalog, holes, &view.join_keys, true);
        let words: Vec<Option<&str>> = run.iter().map(|&a| atoms[a].text).collect();
        let Some(derivation) = self.derive(&compiled, None, Input::Words(&words)) else {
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
                    self.chars(&compiled, Some(sub), atom, 0..text.len(), depth, glued);
                } else if command_delegation(&self.catalog, &hole.shape).is_some() {
                    let mut cmd = vec![atom.clone()];
                    while let Some(next) = pieces.next_if(|p| p.read == Read::Hole(id)) {
                        cmd.push(atoms[run[next.range.start]].clone());
                    }
                    self.call(&cmd, depth + 1);
                } else {
                    self.paint_leaf_shape(
                        &hole.shape,
                        Some(hole),
                        atom,
                        0..text.len(),
                        word_span(atom),
                        depth,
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

    fn derive(
        &mut self,
        compiled: &Compiled,
        sub: Option<SubId>,
        input: Input<'_>,
    ) -> Option<Derivation> {
        if self.work.is_spent() {
            return None;
        }
        match sub {
            Some(id) => compiled.derive_sub(id, input, &mut self.work),
            None => compiled.derive(input, &mut self.work),
        }
        .ok()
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
        Read::BackRef => Some(Role::Operator),
        Read::Hole(_) | Read::Space | Read::Text | Read::Quoted => None,
    }
}
