//! The completion language: `extern` bodies, sequences and route names.
//!
//! An `extern` body and bracketed `[ … ]` sequences are read here into the [`Sequence`] AST of
//! `nu_protocol`, keeping the span of every part. Type annotations and `@source`s are parsed by
//! [`crate::parse_shape_specs`].

mod check;
mod definition;
mod reader;

pub use check::{WorkingSetCatalog, head_stem};
pub(crate) use check::{check_declaration, check_route_flags};
pub(crate) use definition::{
    parse_extern_signature, parse_route, project_elements, project_elements_with_working_set,
};

/// Where an element is written, which decides what a bare word means.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    /// The top of an `extern` body: a bare word is an untyped positional, as in a signature,
    /// and `name?:`, `...name:` and `--` are allowed.
    Extern,
    /// A `(...)` group inside an `extern` body: `...name:` is allowed, while bare words name
    /// types as in any nested sequence.
    ExternGroup,
    /// A bracketed `[...]` sequence or anything nested inside one: a bare word is a type, so
    /// `TYPE` alone is an anonymous hole, and `...name:` is rejected.
    Nested,
}

pub(crate) fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') || !byte.is_ascii()
}

pub(crate) fn is_separator(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == b','
}

/// Whether a word ends an element: a separator, or a closer of the enclosing group.
pub(crate) fn ends_word(byte: Option<u8>) -> bool {
    byte.is_none_or(|byte| is_separator(byte) || matches!(byte, b')' | b']' | b'|'))
}

/// A comment-only line that starts like a flag or rest parameter is a commented-out parameter,
/// so it describes nothing (as in a `def` signature).
pub(super) fn is_commented_out_parameter(comment: &str) -> bool {
    ["--", "-", "..."].iter().any(|prefix| {
        comment
            .strip_prefix(prefix)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| c.is_alphabetic() || c == '$' || c == '_')
    })
}
