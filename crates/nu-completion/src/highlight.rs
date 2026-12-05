//! Highlighting the words of a command line directly through the `nu-protocol` externs that
//! declare them.
//!
//! A call of a command whose family is declared is routed as completion routes it, and each word
//! is cut by what reads it: an option's spelling, the literals, holes and flags of the sequence
//! its value or the rest of the line is, the brackets a sequence writes (`#{…}`, find's `( … )`),
//! and the commands a call runs (`sudo find`, `-exec rm {} +`), which are highlighted the same way
//! in turn.
//!
//! The pass is syntax only: it asks the catalog only for families, type aliases, and type-scoped
//! sections, so no provider runs, and it gives up at a deadline ([`BUDGET`]).

use crate::{
    call_view::{CallView, PosShape, is_sequence_shape, shape_and_completion},
    earley::{
        Compiled, CompiledHole, Derivation, Granularity, Input, Lexeme, Read, SubId,
        closing_bracket, opening_bracket,
    },
    router::{
        Atom, Catalog, Inherited, MAX_DEPTH, Route, Routed, SyntaxOnlyCatalog, argv_of_atoms,
        route, ruled_out, sub_range,
    },
    scan::{Event, Kind},
    values::{Call, extern_argv_command},
};
use nu_protocol::{
    BuiltinCompletion, BuiltinTable, Completion, Delegation, Hole as ProtoHole, SyntaxShape,
    TableRef,
};
use nu_utils::time::Instant;
use std::{ops::Range, time::Duration};

/// How long highlighting one call may take before it gives up.
pub const BUDGET: Duration = Duration::from_millis(5);

/// What a piece of a command line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Command,
    Subcommand,
    Flag,
    Keyword,
    Operator,
    Value(Value),
}

/// The type of a [`Role::Value`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Value {
    String,
    Int,
    Bool,
    Path,
    Directory,
}

/// A piece of a command line and what it is, by its span in the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Highlight {
    pub span: Range<usize>,
    pub role: Role,
}

/// The highlights of a call: pieces in order, not overlapping, and the brackets that pair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Highlights {
    pub spans: Vec<Highlight>,
    pub brackets: Vec<(usize, usize)>,
}

/// Highlight the call of `atoms` (its head first) by the families `catalog` declares, unless
/// that takes past `deadline`.
pub fn highlight(
    catalog: &dyn Catalog,
    atoms: &[Atom<'_>],
    deadline: Instant,
) -> Option<Highlights> {
    let mut painter = Painter {
        catalog: SyntaxOnlyCatalog(catalog),
        deadline,
        spans: Vec::new(),
        brackets: Vec::new(),
        late: false,
    };
    let known = painter.call(atoms, 0);
    if !known || painter.late || Instant::now() >= deadline {
        return None;
    }
    Some(painter.finish())
}

struct Painter<'c> {
    catalog: SyntaxOnlyCatalog<'c>,
    deadline: Instant,
    spans: Vec<Highlight>,
    brackets: Vec<(usize, usize)>,
    late: bool,
}

impl Painter<'_> {
    fn paint(&mut self, span: Range<usize>, role: Role) {
        if span.start < span.end {
            self.spans.push(Highlight { span, role });
        }
    }

    fn finish(mut self) -> Highlights {
        let mut order: Vec<usize> = (0..self.spans.len()).collect();
        order.sort_by_key(|&i| (self.spans[i].span.start, i));
        let mut spans: Vec<Highlight> = Vec::with_capacity(order.len());
        for i in order {
            let span = &self.spans[i];
            if spans
                .last()
                .is_none_or(|last| last.span.end <= span.span.start)
            {
                spans.push(span.clone());
            }
        }
        self.brackets.sort_unstable();
        self.brackets.dedup();
        Highlights {
            spans,
            brackets: self.brackets,
        }
    }

    fn out_of_time(&mut self) -> bool {
        self.late |= Instant::now() >= self.deadline;
        self.late
    }

    fn call(&mut self, atoms: &[Atom<'_>], depth: usize) -> bool {
        let Some(head) = atoms.first() else {
            return false;
        };
        if depth > 0 {
            self.paint(word_span(head), Role::Command);
        }
        if depth >= MAX_DEPTH || self.out_of_time() {
            return false;
        }
        let end = atoms.last().map_or(0, |a| a.span.end);
        let mut line: Vec<Atom<'_>> = atoms.to_vec();
        line.push(Atom::bare("", end..end));
        let hole = atoms.len();
        let words: Vec<Option<&str>> = line.iter().map(|a| a.text).collect();
        let spreads: Vec<bool> = line.iter().map(|a| a.spread).collect();
        let catalog = self.catalog;
        match route(&catalog, &words, &spreads, 0, hole, false) {
            Routed::Unknown => false,
            Routed::Again { sub_start, end } => {
                self.call(&atoms[..end], depth);
                self.paint(word_span(&atoms[end]), Role::Operator);
                let again: Vec<Atom<'_>> = (atoms[..sub_start].iter())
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
        for &at in &route.route_words {
            self.paint(word_span(&atoms[at]), Role::Subcommand);
        }
        for (view, scan, range) in &route.leading {
            let events = (scan.events.iter()).filter(|ev| range.contains(&ev.atom));
            self.events(view, events.cloned().collect(), atoms, hole, depth);
        }
        let chosen = if route.readings.len() <= 1 {
            route.readings.first()
        } else {
            let fits = |_: &str, _: &str| true;
            route
                .readings
                .iter()
                .find(|reading| {
                    let call = Call {
                        view: &reading.view,
                        atoms,
                        words,
                        scan: &reading.scan,
                        hole,
                        fits: &fits,
                        inherited: Inherited::default(),
                        depth,
                    };
                    ruled_out(&call, &self.catalog).is_none()
                })
                .or(route.readings.first())
        };
        if let Some(reading) = chosen {
            let events = reading.scan.events.clone();
            self.events(&reading.view, events, atoms, hole, depth);
        }
    }

    fn events(
        &mut self,
        view: &CallView,
        events: Vec<Event>,
        atoms: &[Atom<'_>],
        hole: usize,
        depth: usize,
    ) {
        let events: Vec<_> = events.into_iter().filter(|ev| ev.atom < hole).collect();
        let mut i = 0;
        while i < events.len() {
            let ev = &events[i];
            let atom = &atoms[ev.atom];
            match ev.kind {
                Kind::Option { .. } => self.paint(sub_range(atom, ev.sub.clone()), Role::Flag),
                Kind::Attached { slot } => {
                    if let Some(text) = atom.text
                        && ev.sub.start > 0
                        && text.get(ev.sub.start - 1..ev.sub.start) == Some("=")
                    {
                        let eq = ev.sub.start - 1..ev.sub.start;
                        self.paint(sub_range(atom, eq), Role::Operator);
                    }
                    let opt = &view.options[slot];
                    if opt.is_glued() {
                        let compiled =
                            Compiled::for_glued(&self.catalog, &opt.flag, &view.join_keys, true);
                        self.chars(&compiled, None, atom, 0, depth, true);
                    } else if let Some(shape) = opt.value_shape() {
                        self.shape_value(view, shape, None, atom, ev.sub.clone(), depth);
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
                        let whole = 0..atom.text.map_or(0, str::len);
                        self.shape_value(view, shape, None, atom, whole, depth);
                    }
                }
                Kind::Positional { slot: Some(slot) } => {
                    let whole = 0..atom.text.map_or(0, str::len);
                    let pos = &view.positionals[slot];
                    match &pos.shape {
                        PosShape::Literal(w) => {
                            self.paint(sub_range(atom, whole), literal_role(w));
                        }
                        PosShape::Single(shape) => {
                            self.shape_value(view, shape, Some(&pos.name), atom, whole, depth);
                        }
                        PosShape::Words(holes) => {
                            self.words(view, holes, atoms, &[ev.atom], depth);
                        }
                    }
                }
                Kind::Tail { slot } => {
                    let run = run_of(&events[i..], Kind::Tail { slot });
                    let pos = &view.positionals[slot];
                    match &pos.shape {
                        PosShape::Words(holes) => {
                            self.words(view, holes, atoms, &run, depth);
                        }
                        PosShape::Single(shape) => {
                            match shape_and_completion(&self.catalog, shape).1 {
                                Some(Completion::Delegation(Delegation::Command { .. })) => {
                                    let tail: Vec<Atom<'_>> =
                                        run.iter().map(|&a| atoms[a].clone()).collect();
                                    self.call(&tail, depth + 1);
                                }
                                Some(Completion::Delegation(Delegation::ArgvOf {
                                    command,
                                    split: None,
                                })) => {
                                    let tail: Vec<Atom<'_>> =
                                        run.iter().map(|&a| atoms[a].clone()).collect();
                                    let (line, prefix) = argv_of_atoms(&command.item, &tail);
                                    if prefix > 0 {
                                        self.call(&line, depth + 1);
                                    }
                                }
                                Some(Completion::Delegation(
                                    Delegation::Script { .. } | Delegation::Remote { .. },
                                )) => {
                                    self.paint(word_span(atom), Role::Command);
                                }
                                _ => {
                                    for &a in &run {
                                        let whole = 0..atoms[a].text.map_or(0, str::len);
                                        self.shape_value(
                                            view,
                                            shape,
                                            Some(&pos.name),
                                            &atoms[a],
                                            whole,
                                            depth,
                                        );
                                    }
                                }
                            }
                        }
                        PosShape::Literal(w) => {
                            for &a in &run {
                                self.paint(word_span(&atoms[a]), literal_role(w));
                            }
                        }
                    }
                    i += run.len();
                    continue;
                }
                Kind::Body { slot } => {
                    let run = run_of(&events[i..], Kind::Body { slot });
                    let body: Vec<Atom<'_>> = run.iter().map(|&a| atoms[a].clone()).collect();
                    self.call(&body, depth + 1);
                    i += run.len();
                    continue;
                }
                Kind::Ends { .. } | Kind::Terminator => {
                    self.paint(word_span(atom), Role::Operator);
                }
                Kind::Positional { slot: None }
                | Kind::Name
                | Kind::Unknown
                | Kind::Spread
                | Kind::Unproved => {}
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
            let compiled = Compiled::for_shape(
                &self.catalog,
                shape,
                name,
                &view.join_keys,
                true,
                Granularity::Chars,
            );
            self.chars(&compiled, None, atom, range.start, depth, false);
            return;
        }
        let paint_span = sub_range(atom, range.clone());
        self.paint_leaf_shape(shape, None, atom, range, paint_span, depth);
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
        if let Some(command) = extern_argv_command(shape) {
            self.argv(command, ",", atom, range, depth);
            return;
        }
        let (base, completion) = shape_and_completion(&self.catalog, shape);
        match completion {
            Some(Completion::Delegation(Delegation::ArgvOf { command, split })) => {
                let split = split.as_deref().unwrap_or(",");
                self.argv(&command.item, split, atom, range, depth);
            }
            Some(Completion::Delegation(Delegation::Command { .. })) => {
                self.paint(paint_span, Role::Command);
            }
            other => {
                let value = match hole {
                    Some(h) => hole_value(h, &base, other.as_ref()),
                    None => value_of_shape(&base, other.as_ref()),
                };
                if let Some(value) = value {
                    self.paint(paint_span, Role::Value(value));
                }
            }
        }
    }

    fn argv(
        &mut self,
        command: &str,
        split: &str,
        atom: &Atom<'_>,
        range: Range<usize>,
        depth: usize,
    ) {
        let Some(text) = atom.text.and_then(|t| t.get(range.clone())) else {
            return;
        };
        let at = |r: Range<usize>| sub_range(atom, range.start + r.start..range.start + r.end);
        let mut line: Vec<Atom<'_>> = command
            .split_whitespace()
            .map(|w| Atom::bare(w, 0..0))
            .collect();
        if line.is_empty() {
            return;
        }
        let mut start = 0;
        for (i, _) in text.match_indices(split).chain([(text.len(), "")]) {
            let span = at(start..i);
            line.push(Atom::bare(&text[start..i], span));
            if i < text.len() {
                self.paint(at(i..i + split.len()), Role::Operator);
            }
            start = i + split.len();
        }
        self.call(&line, depth + 1);
    }

    fn chars(
        &mut self,
        compiled: &Compiled,
        sub: Option<SubId>,
        atom: &Atom<'_>,
        offset: usize,
        depth: usize,
        glued: bool,
    ) {
        let Some(text) = atom.text.and_then(|t| t.get(offset..)) else {
            return;
        };
        let Some(derivation) = self.derive(compiled, sub, Input::Chars(text)) else {
            return;
        };
        let at = |r: Range<usize>| sub_range(atom, offset + r.start..offset + r.end);
        for (i, piece) in derivation.pieces.iter().enumerate() {
            let span = piece.range.clone();
            match piece.read {
                Read::Literal if glued && i == 0 && span.start == 0 => {
                    self.paint(at(span), Role::Flag)
                }
                Read::Literal => self.paint(at(span.clone()), literal_role(&text[span])),
                Read::Flag(_) => self.paint(at(span), Role::Flag),
                Read::BackRef => self.paint(at(span), Role::Operator),
                Read::Hole(id) => {
                    let hole = compiled.hole(id);
                    let range = offset + span.start..offset + span.end;
                    let paint_span = sub_range(atom, range.clone());
                    self.paint_leaf_shape(&hole.shape, Some(hole), atom, range, paint_span, depth);
                }
                Read::Space | Read::Text | Read::Quoted => {}
            }
        }
        for &(open, close) in &derivation.brackets {
            let (open, close) = (
                &derivation.pieces[open].range,
                &derivation.pieces[close].range,
            );
            let (Some(o), Some(c)) = (
                opening_bracket(&text[open.clone()]),
                closing_bracket(&text[close.clone()]),
            ) else {
                continue;
            };
            let (o, c) = (
                at(open.start + o..open.start + o + 1),
                at(close.start + c..close.start + c + 1),
            );
            self.brackets.push((o.start, c.start));
        }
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
            match piece.read {
                Read::Literal => self.paint(word_span(atom), literal_role(text)),
                Read::Flag(_) => self.paint(word_span(atom), Role::Flag),
                Read::BackRef => self.paint(word_span(atom), Role::Operator),
                Read::Hole(id) => {
                    let hole = compiled.hole(id);
                    if let Lexeme::Seq(sub) = hole.lexeme {
                        let glued = hole.name.is_none()
                            && compiled
                                .sub_leading_literal(sub)
                                .is_some_and(|lit| lit.starts_with(['-', '+']));
                        self.chars(&compiled, Some(sub), atom, 0, depth, glued);
                        continue;
                    }
                    if matches!(
                        shape_and_completion(&self.catalog, &hole.shape).1,
                        Some(Completion::Delegation(Delegation::Command { .. }))
                    ) {
                        let mut command = vec![atom.clone()];
                        while let Some(next) = pieces.next_if(|p| p.read == Read::Hole(id)) {
                            command.push(atoms[run[next.range.start]].clone());
                        }
                        self.call(&command, depth + 1);
                        continue;
                    }
                    self.paint_leaf_shape(
                        &hole.shape,
                        Some(hole),
                        atom,
                        0..text.len(),
                        word_span(atom),
                        depth,
                    );
                }
                Read::Space | Read::Text | Read::Quoted => {}
            }
        }
        for &(open, close) in &derivation.brackets {
            let bracket = |piece: usize, find: fn(&str) -> Option<usize>| {
                let atom = &atoms[run[derivation.pieces[piece].range.start]];
                let at = find(atom.text?)?;
                Some(sub_range(atom, at..at + 1).start)
            };
            if let (Some(o), Some(c)) = (
                bracket(open, opening_bracket),
                bracket(close, closing_bracket),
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
        if self.out_of_time() {
            return None;
        }
        let result = match sub {
            Some(sub_id) => compiled.derive_sub(sub_id, input, Some(self.deadline)),
            None => compiled.derive(input, Some(self.deadline)),
        };
        match result {
            Ok(derivation) => Some(derivation),
            Err(_) => {
                self.late |= Instant::now() >= self.deadline;
                None
            }
        }
    }
}

fn run_of(events: &[Event], kind: Kind) -> Vec<usize> {
    (events.iter())
        .take_while(|e| e.kind == kind)
        .map(|e| e.atom)
        .collect()
}

fn word_span(atom: &Atom<'_>) -> Range<usize> {
    atom.inner.clone().unwrap_or_else(|| atom.span.clone())
}

fn literal_role(text: &str) -> Role {
    match text.chars().any(char::is_alphanumeric) {
        true => Role::Keyword,
        false => Role::Operator,
    }
}

fn hole_value(hole: &CompiledHole, base: &SyntaxShape, comp: Option<&Completion>) -> Option<Value> {
    match &hole.lexeme {
        Lexeme::Int => return Some(Value::Int),
        Lexeme::OneOf(words) if words.iter().all(|w| w == "true" || w == "false") => {
            return Some(Value::Bool);
        }
        _ => {}
    }
    value_of_shape(base, comp).or_else(|| hole.name.as_ref().map(|_| Value::String))
}

fn value_of_shape(base: &SyntaxShape, comp: Option<&Completion>) -> Option<Value> {
    if let Some(comp) = comp {
        return match comp {
            Completion::List(_) | Completion::Command(_) | Completion::Ledger(_) => {
                Some(Value::String)
            }
            Completion::Table(source) => match &source.table {
                TableRef::Builtin(BuiltinTable::Cwd) => Some(Value::Directory),
                TableRef::Builtin(BuiltinTable::None) => None,
                _ => Some(Value::String),
            },
            Completion::Builtin(BuiltinCompletion::Path { dirs: true, .. }) => {
                Some(Value::Directory)
            }
            Completion::Builtin(BuiltinCompletion::Path { dirs: false, .. }) => Some(Value::Path),
            Completion::Builtin(BuiltinCompletion::EnvVar | BuiltinCompletion::Process) => {
                Some(Value::String)
            }
            Completion::Builtin(_) | Completion::Delegation(_) => None,
        };
    }
    match base {
        SyntaxShape::Filepath | SyntaxShape::GlobPattern => Some(Value::Path),
        SyntaxShape::Directory => Some(Value::Directory),
        SyntaxShape::Int => Some(Value::Int),
        SyntaxShape::Boolean => Some(Value::Bool),
        _ => None,
    }
}
