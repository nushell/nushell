//! The engine of Nushell's completion language: recursive sequences compiled directly from
//! `nu-protocol` shapes and parsed by an Earley chart, the scanner of a call's words, option
//! presence rules, tables of values and how fresh they are, highlighting, status-line signature
//! help, and reversible script/word routing.
//!
//! It depends only on `nu-protocol` and `nu-utils` (no parser, engine, or OS crates), so
//! `nu-parser`, `nu-cli`, and `nu-lsp` share one source of truth over `nu-protocol` data.

pub mod call_view;
pub mod check;
pub mod earley;
pub mod highlight;
pub mod refresh;
pub mod router;
pub mod rules;
pub mod scan;
pub mod script;
pub mod table;
#[cfg(test)]
pub(crate) mod test_support;
mod values;

pub use call_view::{
    CallView, FormPart, OptionArity, OptionView, PosKind, PosShape, PositionalView, RuleView,
    Terminator, spread_group_title, word_form,
};
pub use check::check;
pub use earley::{
    Binding, Candidate, Compiled, CompiledFlag, CompiledHole, Cursor, Derivation, Expect, FlagId,
    Granularity, HoleId, Input, Lexeme, Overflow, Parse, Piece, Read, Reading, SubId, Work,
};
pub use highlight::{Highlight, Highlights, Role, highlight};
pub use refresh::{
    CacheEntry, FileRead, FileReads, Kept, Request, RequestId, RequestKind, SourceKey, Stop,
    TableCache, Ticket, WeakStop, Weigh,
};
pub use router::{
    ActiveSlot, Answer, Asked, At, Atom, Bound, CallHelp, Catalog, Declarations, Deferred, Files,
    Freshness, Given, Note, Offer, Owner, Part, Provided, ReadingHelp, Router, Said, Section, Site,
    SlotSummary, SyntaxOnlyCatalog, TypeDef, Verdict, Witness, World,
};
pub use rules::{Claim, Standing};
pub use scan::{Event, Kind, Scan};
pub use table::{Rows, Table, TableError};
pub use values::{is_version_like, natural_version_cmp};
