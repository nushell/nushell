//! The engine of Nushell's completion language: recursive sequences compiled directly from
//! `nu-protocol` shapes and parsed by an Earley chart, the scanner of a call's words, option
//! presence rules, tables of values and how fresh they are, highlighting, status-line signature
//! help, and reversible script/word routing.
//!
//! It depends only on `nu-protocol` and `nu-utils` (no parser, engine, or OS crates), so
//! `nu-parser`, `nu-cli`, and `nu-lsp` share one source of truth over `nu-protocol` data.

mod call_view;
pub mod check;
mod earley;
pub mod highlight;
mod refresh;
mod router;
mod rules;
mod scan;
pub mod script;
mod table;
mod values;

pub use call_view::{CallView, Terminator};
pub use check::check;
pub use highlight::{Highlight, Highlights, Role, highlight};
pub use refresh::{
    CacheEntry, Depth, FileRead, FileReads, Kept, Request, RequestKind, SourceKey, Stop,
    TableCache, Ticket, WeakStop, Weigh,
};
pub use router::{
    ActiveSlot, Answer, Asked, At, Atom, Bound, CallHelp, Catalog, Declarations, Deferred, Files,
    Freshness, Given, Note, Offer, Order, Owner, Part, Provided, ReadingHelp, Router, Said,
    Section, Site, SlotSummary, SyntaxOnlyCatalog, TypeDef, Verdict, World,
};
pub use table::{Table, completions_of, offered};
pub use values::{is_version_like, natural_version_cmp};
