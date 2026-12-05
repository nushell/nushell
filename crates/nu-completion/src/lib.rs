//! The engine of Nushell's completion language: recursive sequences compiled directly from
//! `nu-protocol` shapes and parsed by an Earley chart, the scanner of a call's words, option
//! presence rules, tables of values and how fresh they are, highlighting, status-line signature
//! help, and reversible script/word routing.
//!
//! It depends only on `nu-protocol` and `nu-utils` (no parser, engine, or OS crates), so
//! `nu-parser`, `nu-cli`, and `nu-lsp` share one source of truth over `nu-protocol` data.

pub mod call_view;
pub mod earley;
pub mod highlight;
pub mod refresh;
pub mod router;
pub mod rules;
pub mod scan;
pub mod script;
pub mod table;
mod values;

pub use call_view::{
    CallView, OptionArity, OptionView, PosKind, PosShape, PositionalView, RuleKind, RuleView,
    Terminator,
};
pub use earley::{
    Binding, Candidate, Compiled, CompiledFlag, CompiledHole, Cursor, Derivation, Expect, FlagId,
    Granularity, HoleId, Input, Lexeme, Overflow, Parse, Piece, Read, Reading, SubId,
};
pub use highlight::{Highlight, Highlights, Role, highlight};
pub use refresh::{
    CacheEntry, FileRead, FileReads, Kept, Request, RequestKind, SourceKey, TableCache, Ticket,
};
pub use router::{
    ActiveSlot, Admission, Answer, Asked, Atom, CallHelp, Catalog, Deferred, Freshness, Note,
    Offer, Owner, Part, Provided, ReadingHelp, Router, Section, SlotSummary, Verdict, Witness,
    World,
};
pub use rules::{Claim, Standing};
pub use scan::{Event, Kind, Scan};
pub use table::{Table, TableError};
