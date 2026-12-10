//! How the declaration of a call reads its words before the call is run: the parameter the word
//! at the cursor is for, and what the words before it give the parameters they bind.
//!
//! This is the scan and nothing more, so no provider is asked and no word is evaluated. A
//! completer is told of a call from here, whether its values come from a provider of the
//! declaration or from a command of the shell that completes the whole call.

use super::{
    Atom, Inherited, Quoting, Router, SyntaxOnlyCatalog, event_value_text,
    route::{resolve_route, ruled_out},
};
use crate::{
    call_view::{OptionArity, PosKind, PosShape},
    scan::{Event, Kind},
    values::{Call, superseded_switches, switch_target},
};
use nu_protocol::SyntaxShape;
use std::ops::Range;

/// A word that is given to a parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// What a word that is written out says, without its quotes.
    Text(String),
    /// Where a word is that is code, which says nothing until it is run.
    Code(Range<usize>),
}

/// What the words of a call give one of its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// A switch that is written, or one whose negation is.
    Switch(bool),
    /// The word given to a parameter that takes one: the last, where it is given again.
    One(Said),
    /// Every word given to a parameter that takes several.
    Many(Vec<Said>),
}

/// What the words of a call give one of its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    /// The name the parameter binds.
    pub parameter: String,
    pub bound: Bound,
    /// The byte of the line at which the first of the words begins.
    pub start: usize,
}

/// Where a word is among the parameters of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    /// The name of a flag.
    FlagName,
    /// The value of the flag that binds `flag`.
    FlagValue { flag: String },
    /// A positional, after `index` words that are positionals too, which binds `parameter`
    /// where the declaration has a positional for it.
    Positional {
        index: usize,
        parameter: Option<String>,
    },
}

impl At {
    /// The name that the parameter binds which the word is a value of.
    pub fn parameter(&self) -> Option<&str> {
        match self {
            Self::FlagName => None,
            Self::FlagValue { flag } => Some(flag),
            Self::Positional { parameter, .. } => parameter.as_deref(),
        }
    }
}

/// The place of a word in a call, as the declaration of the call reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Site {
    /// Where the word is; `None` for a word the declaration has no place for.
    pub at: Option<At>,
    /// The shape the parameter is declared with, where the word is a value of one.
    pub shape: Option<SyntaxShape>,
    /// What the words before this one give the parameters of the call, in the order the
    /// parameters are first given.
    pub arguments: Vec<Given>,
}

impl Site {
    /// The byte of the line at which what the call gives `parameter` begins, where a word
    /// before this one is given to it.
    pub fn start_of(&self, parameter: &str) -> Option<usize> {
        let given = self
            .arguments
            .iter()
            .find(|given| given.parameter == parameter)?;
        Some(given.start)
    }
}

impl Call<'_, '_> {
    /// The place of the word at the hole, which the scan reads as `event`.
    pub(crate) fn site(&self, event: Option<&Event>) -> Site {
        let view = self.view;
        let value_of = |slot: usize| {
            let option = &view.options[slot];
            let flag = option.bind_key();
            (Some(At::FlagValue { flag }), option.value_shape().cloned())
        };
        let positional = |slot: Option<usize>| {
            let index = self
                .before()
                .filter(|ev| matches!(ev.kind, Kind::Positional { .. } | Kind::Tail { .. }))
                .count();
            let positional = slot.map(|slot| &view.positionals[slot]);
            let shape = positional.and_then(|positional| match &positional.shape {
                PosShape::Single(shape) => Some(shape.clone()),
                PosShape::Literal(_) | PosShape::Words(_) => None,
            });
            let parameter = positional.map(|positional| positional.bind_key().to_owned());
            (Some(At::Positional { index, parameter }), shape)
        };
        let (at, shape) = match event.map(|ev| ev.kind) {
            Some(Kind::Option { slot }) if view.options[slot].is_glued() => value_of(slot),
            Some(Kind::Option { .. } | Kind::Name) => (Some(At::FlagName), None),
            Some(
                Kind::Operand { slot }
                | Kind::Attached { slot }
                | Kind::Body { slot }
                | Kind::Ends { slot },
            ) => value_of(slot),
            Some(Kind::Positional { slot }) => positional(slot),
            Some(Kind::Tail { slot }) => positional(Some(slot)),
            Some(Kind::Terminator | Kind::Unknown | Kind::Spread | Kind::Unproved) | None => {
                (None, None)
            }
        };
        Site {
            at,
            shape,
            arguments: self.arguments(),
        }
    }

    /// The events of the words before the hole.
    fn before(&self) -> impl Iterator<Item = &Event> {
        self.scan.events.iter().filter(|ev| ev.atom < self.hole)
    }

    /// What the words before the hole give the parameters of the call. A flag that reads its
    /// value out of its own spelling gives none.
    fn arguments(&self) -> Vec<Given> {
        let view = self.view;
        let superseded = superseded_switches(view, self.scan);
        let said = |ev: &Event| match event_value_text(self.atoms, self.words, ev) {
            Some(text) => Said::Text(text.into_owned()),
            None => Said::Code(self.atoms[ev.atom].span.clone()),
        };
        let mut arguments: Vec<Given> = Vec::new();
        for ev in self.before() {
            let (parameter, bound) = match ev.kind {
                Kind::Option { slot }
                    if view.options[slot].arity == OptionArity::Switch
                        && !superseded.contains(&ev.atom) =>
                {
                    let (option, on) = switch_target(view, slot);
                    (option.bind_key(), Bound::Switch(on))
                }
                Kind::Operand { slot } | Kind::Attached { slot } | Kind::Body { slot }
                    if !view.options[slot].is_glued() =>
                {
                    let option = &view.options[slot];
                    let several = !option.once
                        || matches!(
                            option.arity,
                            OptionArity::Words(_) | OptionArity::UntilOption
                        );
                    (option.bind_key(), bound_of(said(ev), several))
                }
                Kind::Positional { slot: Some(slot) } | Kind::Tail { slot } => {
                    let positional = &view.positionals[slot];
                    let several = positional.kind == PosKind::Rest;
                    (
                        positional.bind_key().to_owned(),
                        bound_of(said(ev), several),
                    )
                }
                _ => continue,
            };
            let given = arguments
                .iter_mut()
                .find(|given| given.parameter == parameter);
            match (given, bound) {
                (Some(given), Bound::Many(more)) => match &mut given.bound {
                    Bound::Many(all) => all.extend(more),
                    other => *other = Bound::Many(more),
                },
                (Some(given), bound) => given.bound = bound,
                (None, bound) => arguments.push(Given {
                    parameter,
                    bound,
                    start: self.begins_at(ev),
                }),
            }
        }
        arguments
    }

    /// The byte of the line at which the word that `event` reads begins: the value, where it
    /// is attached to the option it is given to.
    fn begins_at(&self, event: &Event) -> usize {
        let atom = &self.atoms[event.atom];
        let attached = matches!(event.kind, Kind::Attached { .. }) && atom.quoting == Quoting::Bare;
        atom.span.start + if attached { event.sub.start } else { 0 }
    }
}

/// One word as what a parameter is given, which takes `several` or one.
fn bound_of(said: Said, several: bool) -> Bound {
    if several {
        Bound::Many(vec![said])
    } else {
        Bound::One(said)
    }
}

impl Router<'_> {
    /// The place of the word at `hole`, `typed_in_hole` bytes into it, in the call that `atoms`
    /// are the words of. `None` where no declaration reads the call.
    pub fn site_at(&self, atoms: &[Atom<'_>], hole: usize, typed_in_hole: usize) -> Option<Site> {
        let catalog = SyntaxOnlyCatalog(self.catalog);
        resolve_route(
            &catalog,
            atoms,
            0,
            hole,
            0,
            false,
            &mut |atoms, words, route, hole, depth| {
                let fits_all = |_: &str, _: &str| true;
                let mut calls = route.readings.iter().map(|reading| Call {
                    view: &reading.view,
                    atoms,
                    words,
                    scan: &reading.scan,
                    hole,
                    fits: &fits_all,
                    inherited: Inherited {
                        cwd: route.root_cwd,
                        values: &route.ancestors,
                    },
                    keyed: &[],
                    depth,
                });
                // Of several readings, the first that the words do not rule out.
                let call = calls
                    .clone()
                    .find(|call| ruled_out(call, &catalog).is_none())
                    .or_else(|| calls.next())?;
                Some(call.site(call.scan.at(hole, typed_in_hole)))
            },
        )
        .flatten()
    }
}
