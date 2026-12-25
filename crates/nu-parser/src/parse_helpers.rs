use nu_protocol::{ParseError, Span, Spanned, ast::*, engine::StateWorkingSet};
use std::{
    collections::{HashMap, hash_map::Entry},
    hash::Hash,
};

pub(crate) const PERCENT_FORCED_BUILTIN_PARSER_INFO: &str = "percent_forced_builtin";

/// Record that `name` is used at `span`, and give the span of its first use if it was used
/// before. Callers report a repeated record field, table column or parameter with their own error.
pub(crate) fn earlier_use<T: Eq + Hash>(
    uses: &mut HashMap<T, Span>,
    name: T,
    span: Span,
) -> Option<Span> {
    match uses.entry(name) {
        Entry::Occupied(first) => Some(*first.get()),
        Entry::Vacant(entry) => {
            entry.insert(span);
            None
        }
    }
}

/// three dots b"..."
pub(crate) const SPREAD_OPERATOR: &[u8; 3] = b"...";

/// three dots "..."
pub(crate) const SPREAD_OPERATOR_STR: &str = "...";

#[inline]
fn extract_spread_value(
    delim: u8,
    Spanned { item, mut span }: Spanned<&[u8]>,
) -> Option<Spanned<&[u8]>> {
    let item = item.strip_prefix(SPREAD_OPERATOR)?;
    span.start += SPREAD_OPERATOR.len();
    match item {
        [b'$' | b'(', ..] => Some(Spanned { item, span }),
        [head, ..] if *head == delim => Some(Spanned { item, span }),
        _ => None,
    }
}

pub(crate) fn extract_spread_list(spanned: Spanned<&[u8]>) -> Option<Spanned<&[u8]>> {
    extract_spread_value(b'[', spanned)
}

pub(crate) fn extract_spread_record(spanned: Spanned<&[u8]>) -> Option<Spanned<&[u8]>> {
    extract_spread_value(b'{', spanned)
}

pub fn garbage(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    Expression::garbage(working_set, span)
}

pub fn garbage_pipeline(working_set: &mut StateWorkingSet, spans: &[Span]) -> Pipeline {
    Pipeline::from_vec(vec![garbage(working_set, Span::concat(spans))])
}

fn is_identifier_byte(b: &u8) -> bool {
    // A `match` rather than a search of the list of these bytes: this runs for every byte of
    // every word the parser checks for being a variable name.
    !matches!(
        b,
        b'.' | b'['
            | b'('
            | b'{'
            | b'+'
            | b'-'
            | b'*'
            | b'^'
            | b'%'
            | b'/'
            | b'='
            | b'!'
            | b'<'
            | b'>'
            | b'&'
            | b'|'
    )
}

fn is_identifier(bytes: &[u8]) -> bool {
    bytes.iter().all(is_identifier_byte)
}

pub fn is_variable(bytes: &[u8]) -> bool {
    match bytes {
        [b'$', var @ ..] | var if !var.is_empty() => is_identifier(var),
        _ => false,
    }
}

/// The characters that are not allowed in a variable name, for use in error messages.
const FORBIDDEN_VARIABLE_NAME_CHARS: &str = ". [ ( { + - * ^ % / = ! < > & |";

/// The characters that are not allowed in a long flag name. `-` is allowed and becomes `_` in
/// the variable the flag sets.
const FORBIDDEN_LONG_FLAG_NAME_CHARS: &str = ". [ ( { + * ^ % / = ! < > & |";

fn invalid_name_error(
    name: &[u8],
    span: Span,
    kind: &str,
    forbidden_chars: &str,
    examples: &str,
) -> ParseError {
    let (label, help) = match name.iter().find(|b| !is_identifier_byte(b)) {
        Some(b) => (
            format!("`{}` is not allowed in a {kind}", char::from(*b)),
            format!("a {kind} cannot contain any of these characters: `{forbidden_chars}`"),
        ),
        None => (
            format!("expected a non-empty {kind}"),
            format!("add a name, such as {examples}"),
        ),
    };
    ParseError::InvalidVariableName(span, label, help)
}

/// The parse error for a name that is not a valid variable name, such as `bar-bar`.
///
/// It names the first character in `name` that is not allowed, so the user can see what to change.
pub(crate) fn invalid_variable_name(name: &[u8], span: Span) -> ParseError {
    invalid_name_error(
        name,
        span,
        "variable name",
        FORBIDDEN_VARIABLE_NAME_CHARS,
        "`x` or `my_var`",
    )
}

/// The parse error for a name that is not a valid flag name.
pub(crate) fn invalid_flag_name(name: &[u8], span: Span, long: bool) -> ParseError {
    let forbidden_chars = if long {
        FORBIDDEN_LONG_FLAG_NAME_CHARS
    } else {
        FORBIDDEN_VARIABLE_NAME_CHARS
    };
    invalid_name_error(name, span, "flag name", forbidden_chars, "`--verbose`")
}

#[rustfmt::skip]
pub fn trim_quotes(bytes: &[u8]) -> &[u8] {
    match bytes {
          [b'\'', trimmed @ .., b'\'']
        | [ b'"', trimmed @ ..,  b'"']
        | [ b'`', trimmed @ ..,  b'`'] => trimmed,
        not_trimmed => not_trimmed,
    }
}

#[rustfmt::skip]
pub fn trim_quotes_str(s: &str) -> &str {
    match s.as_bytes() {
          [b'\'', .., b'\'']
        | [ b'"', ..,  b'"']
        | [ b'`', ..,  b'`'] => &s[1..(s.len() - 1)],
        _ => s,
    }
}

/// Minimum stack headroom kept free before aborting recursive parsing with
/// [`ParseError::NestingTooDeep`].
///
/// Checking remaining stack adapts automatically across build profiles (debug
/// frames are much larger than release frames) and thread stack sizes (from
/// 8 MiB main threads down to 2 MiB worker threads).
///
/// 256 KiB leaves headroom for unwinding and the non-guarded helper
/// frames between recursive parser entry points in unoptimized builds.
const PARSE_STACK_RED_ZONE: usize = 256 * 1024;

/// Fallback nesting depth limit used only on targets where
/// [`stacker::remaining_stack`] returns `None`.
pub(crate) const MAX_PARSE_DEPTH: usize = 1024;

std::thread_local! {
    static PARSE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII guard that tracks fallback parse nesting depth when remaining stack
/// cannot be queried.
pub(crate) struct ParseDepthGuard {
    decrement: bool,
}

impl Drop for ParseDepthGuard {
    fn drop(&mut self) {
        if self.decrement {
            PARSE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }
}

/// Runs `f` on a stacker-allocated 8 MiB stack on musl, once per thread.
///
/// musl's `pthread_getattr_np` reports only the mapped part of the main thread's
/// stack (rust-lang/stacker#155), so `stacker::remaining_stack` is right there
/// only inside a stack that stacker allocated. Other targets call `f` directly.
pub(crate) fn with_parse_stack<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_env = "musl")]
    {
        std::thread_local! {
            static IN_GROWN_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !IN_GROWN_STACK.get() {
            struct ResetGuard;
            impl Drop for ResetGuard {
                fn drop(&mut self) {
                    IN_GROWN_STACK.set(false);
                }
            }
            IN_GROWN_STACK.set(true);
            let _reset = ResetGuard;
            return stacker::grow(8 * 1024 * 1024, f);
        }
    }
    f()
}

/// Record entry into a nested parser construct.
///
/// Returns `None` and records [`ParseError::NestingTooDeep`] when the thread
/// is running low on stack space (or when [`MAX_PARSE_DEPTH`] would be exceeded
/// on targets where remaining stack cannot be queried).
pub(crate) fn enter_parse_depth(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Option<ParseDepthGuard> {
    let guard = match stacker::remaining_stack() {
        Some(remaining) if remaining < PARSE_STACK_RED_ZONE => None,
        Some(_) => Some(ParseDepthGuard { decrement: false }),
        None => PARSE_DEPTH.with(|depth| {
            let current = depth.get();
            if current >= MAX_PARSE_DEPTH {
                return None;
            }
            depth.set(current + 1);
            Some(ParseDepthGuard { decrement: true })
        }),
    };
    if guard.is_some() {
        return guard;
    }
    if !matches!(
        working_set.parse_errors.last(),
        Some(ParseError::NestingTooDeep(_))
    ) {
        working_set.error(ParseError::NestingTooDeep(span));
    }
    None
}

#[cfg(test)]
mod identifier_tests {
    use super::is_identifier_byte;

    #[test]
    fn identifier_bytes_exclude_exactly_the_operator_bytes() {
        for b in 0..=u8::MAX {
            assert_eq!(
                is_identifier_byte(&b),
                !b".[({+-*^%/=!<>&|".contains(&b),
                "{b}"
            );
        }
    }
}
