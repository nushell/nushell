//! Nushell's declarative completion language: command specs (`export complete`, `@complete`),
//! bounded regular grammars (`export syntax`), argv parsing profiles, option presence rules,
//! world-scoped relations, and reversible script/word routing.
//!
//! Zero external dependencies — compiles at the base of the workspace graph so `nu-protocol`,
//! `nu-parser`, and `nu-cli` share one source of truth.

pub mod grammar;
pub mod pack;
pub mod router;
pub mod rules;
pub mod scan;
pub mod script;
pub mod spec;

pub use grammar::{Alphabet, Captured, Completion as GrammarCompletion, Grammar, Input, Pool};
pub use pack::{Change, Generated, Route};
pub use router::{
    Admission, Answer, Asked, Atom, Catalog, Deferred, Found, Inventory, Note, Offer, Owner, Part,
    Published, Relation, RelationError, Router, Section, Unpublished, Verdict, Witness, World,
};
pub use rules::{Claim, Standing};
pub use scan::{Event, Kind, Profile, Scan};
pub use spec::{
    Arity, Code, Diagnostic, Domain, Grammars, Lookup, Mount, Provider, Rule, RuleKind, Slot,
    SlotKind, Spec, Terminator, WordItem,
};
