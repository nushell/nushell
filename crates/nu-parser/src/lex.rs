use nu_protocol::{ParseError, Span, engine::BracketTable};
use std::cell::{Cell, RefCell};

#[path = "delimiter_diagnostics.rs"]
mod delimiter_diagnostics;
use delimiter_diagnostics::{
    closing_delimiter_str, quote_delimiter_str, unbalanced_closer, unclosed_from_open,
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TokenContents {
    Item,
    Comment,
    Pipe,
    PipePipe,
    AssignmentOperator,
    ErrGreaterPipe,
    OutErrGreaterPipe,
    Semicolon,
    OutGreaterThan,
    OutGreaterGreaterThan,
    ErrGreaterThan,
    ErrGreaterGreaterThan,
    OutErrGreaterThan,
    OutErrGreaterGreaterThan,
    Eol,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Token {
    pub contents: TokenContents,
    pub span: Span,
}

impl Token {
    pub fn new(contents: TokenContents, span: Span) -> Token {
        Token { contents, span }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum BlockKind {
    Paren,
    CurlyBracket,
    SquareBracket,
    AngleBracket,
}

/// An open delimiter on the lexer's nesting stack (kind + opener span only).
///
/// Opener spans are used only to *label* a real unclosed/unbalanced error for
/// miette. Indent/structure heuristics must never invent a parse failure — the
/// stack alone decides whether lexing failed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OpenFrame {
    pub kind: BlockKind,
    pub open_span: Span,
}

// A baseline token is terminated if it's not nested inside of a paired
// delimiter and the next character is one of: `|`, `;` or any
// whitespace.
#[inline]
fn is_item_terminator(
    block_level: &[OpenFrame],
    c: u8,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
) -> bool {
    block_level.is_empty()
        && (c == b' '
            || c == b'\t'
            || c == b'\n'
            || c == b'\r'
            || c == b'|'
            || c == b';'
            || additional_whitespace.contains(&c)
            || special_tokens.contains(&c))
}

/// Assignment operators have special handling distinct from math expressions, as they cause the
/// rest of the pipeline to be consumed.
pub fn is_assignment_operator(bytes: &[u8]) -> bool {
    matches!(bytes, b"=" | b"+=" | b"++=" | b"-=" | b"*=" | b"/=")
}

// A special token is one that is a byte that stands alone as its own token. For example
// when parsing a signature you may want to have `:` be able to separate tokens and also
// to be handled as its own token to notify you you're about to parse a type in the example
// `foo:bar`
#[inline]
fn is_special_item(block_level: &[OpenFrame], c: u8, special_tokens: &[u8]) -> bool {
    block_level.is_empty() && special_tokens.contains(&c)
}

/// A better place to put the "expected closer" miette label when the real stack
/// failure is only known at end-of-token (often far from the human mistake).
///
/// Never used to invent an error — only to choose spans for an error that
/// already exists because `block_level` is non-empty at the end.
#[derive(Clone, Copy, Debug)]
struct CloserLabelHint {
    /// Opener most likely related to the missing closer (often an inner `{|…`).
    open_span: Span,
    /// Where the missing closer probably belongs.
    expected_span: Span,
}

/// True if `c` can legally continue a multi-line construct onto the next line
/// (so a following line starting with `|` is not a missing-`}` signal).
fn continues_onto_next_line(c: u8) -> bool {
    matches!(
        c,
        b'|' | b'{' | b'(' | b'[' | b',' | b':' | b'+' | b'-' | b'*' | b'/' | b'=' | b'.'
    )
}

/// Advance the delimiter matching for one byte inside a subexpression of an
/// interpolated string. Shared by `lex_item` and `parse_string_interpolation`
/// so both scan the same bytes the same way. The stack holds expected closers;
/// `open` is stored alongside a pushed closer (a span for error reporting, or
/// `()` when the caller does not need one).
///
/// While the innermost open delimiter is a quote, only that quote closes it;
/// otherwise quotes open nested strings and parens nest. Escapes exist only in
/// double-quoted strings: returns true when `byte` is a backslash inside a
/// nested `"` string, in which case the caller must also skip the next byte.
pub(crate) fn interp_subexpr_step<T>(stack: &mut Vec<(u8, T)>, byte: u8, open: T) -> bool {
    match stack.last() {
        Some(&(expected, _)) if expected != b')' => {
            if expected == b'"' && byte == b'\\' {
                return true;
            }
            if byte == expected {
                stack.pop();
            }
        }
        _ => match byte {
            b'\'' | b'"' | b'`' => stack.push((byte, open)),
            b'(' => stack.push((b')', open)),
            b')' => {
                stack.pop();
            }
            _ => {}
        },
    }
    false
}

/// What the lexer knows, or learns, about where groups close (see [`crate::lex_once`]).
///
/// A file's first lex scans every group in it, so it records where each one closes
/// ([`RecordBrackets`]). Later lexes of parts of the file are given the resulting [`BracketTable`]
/// and jump from an opening bracket straight past its closer. Everything else uses [`NoBrackets`],
/// which does neither, so that instantiation of the lexer is the plain scan. The default methods
/// neither know nor record anything.
pub(crate) trait Brackets: Copy {
    /// Whether [`close_of`](Self::close_of) can ever answer.
    const JUMPS: bool = false;

    /// The absolute position of the closer of the opening bracket at the absolute position given,
    /// if it is known.
    #[inline(always)]
    fn close_of(self, _open: usize) -> Option<usize> {
        None
    }

    /// The scan found that the group opened at the first absolute position given is closed at the
    /// second.
    #[inline(always)]
    fn record(self, _open: usize, _close: usize) {}

    /// The scan found a matched hint-relevant delimiter opened at the first absolute position and
    /// closed at the second. Dense bracket tables intentionally ignore these extra pairs.
    #[inline(always)]
    fn record_hint_pair(self, _open: usize, _close: usize) {}

    /// Observe bytes inside an interpolated expression. Sparse collectors can use the existing
    /// quote/paren stack to collect additional bracket pairs without changing parser lexing.
    #[inline(always)]
    fn collect_interpolation_byte(self, _byte: u8, _position: usize, _stack: &[(u8, Span)]) {}

    /// The scan reached the end of a token inside `groups`, outermost first, and, when the token
    /// ends in an interpolated string that has an expression open, inside the expression whose
    /// `(` is at `expression`. The token ends `in_comment` when a comment of a group is its last
    /// line. Only the last token of an input ends inside anything.
    #[inline(always)]
    fn left_open(self, _groups: &[OpenFrame], _expression: Option<Span>, _in_comment: bool) {}
}

/// The lexer without a bracket table: every group is scanned.
#[derive(Clone, Copy)]
pub(crate) struct NoBrackets;

impl Brackets for NoBrackets {}

impl Brackets for &BracketTable {
    const JUMPS: bool = true;

    #[inline]
    fn close_of(self, open: usize) -> Option<usize> {
        BracketTable::close_of(self, open)
    }
}

#[derive(Default)]
struct DelimiterCollector {
    pairs: Vec<(usize, usize)>,
    interpolation_brackets: Vec<EmbeddedDelimiter>,
    invalid: bool,
}

struct EmbeddedDelimiter {
    expected: u8,
    open: usize,
    paren_depth: usize,
}

impl DelimiterCollector {
    fn record(&mut self, open: usize, close: usize) {
        if !self.invalid {
            self.pairs.push((open, close));
        }
    }

    fn invalidate(&mut self) {
        self.invalid = true;
        self.pairs.clear();
        self.interpolation_brackets.clear();
    }

    fn interpolation_byte(&mut self, byte: u8, position: usize, stack: &[(u8, Span)]) {
        if self.invalid || stack.last().is_some_and(|(expected, _)| *expected != b')') {
            return;
        }

        // The lexer and parser have specialized handling for comments and raw strings. Do not
        // duplicate those scanners here; leave delimiter mapping unavailable for such candidates.
        if byte == b'#' {
            self.invalidate();
            return;
        }

        // A quote stack top returns above, so every remaining entry is a parenthesis.
        let paren_depth = stack.len();
        match byte {
            b'[' | b'{' => self.interpolation_brackets.push(EmbeddedDelimiter {
                expected: if byte == b'[' { b']' } else { b'}' },
                open: position,
                paren_depth,
            }),
            b']' | b'}' => {
                let expected = byte;
                if let Some(open) = self.interpolation_brackets.last()
                    && open.expected == expected
                    && open.paren_depth == paren_depth
                {
                    if let Some(open) = self.interpolation_brackets.pop() {
                        self.record(open.open, position);
                    } else {
                        self.invalidate();
                    }
                } else {
                    self.invalidate();
                }
            }
            b')' if self
                .interpolation_brackets
                .last()
                .is_some_and(|open| open.paren_depth >= paren_depth) =>
            {
                self.invalidate();
            }
            _ => {}
        }
    }

    fn into_pairs(mut self) -> Vec<(usize, usize)> {
        if !self.interpolation_brackets.is_empty() {
            self.invalidate();
        }
        self.pairs
    }
}

/// Collects matched delimiter positions without allocating an entry for every input byte.
///
/// Unlike [`RecordBrackets`], this collector is not used to accelerate later lexer passes. It is
/// intended for callers that need the matched positions from one lexing pass.
impl Brackets for &RefCell<DelimiterCollector> {
    #[inline]
    fn record(self, open: usize, close: usize) {
        self.borrow_mut().record(open, close);
    }

    #[inline]
    fn record_hint_pair(self, open: usize, close: usize) {
        self.borrow_mut().record(open, close);
    }

    #[inline]
    fn collect_interpolation_byte(self, byte: u8, position: usize, stack: &[(u8, Span)]) {
        self.borrow_mut().interpolation_byte(byte, position, stack);
    }
}

/// Rescans a token without jumping (see [`lex_item`]). It is its own type, rather than
/// [`NoBrackets`], so that the plain lexer's scan keeps a single caller and stays inlined into it.
#[derive(Clone, Copy)]
struct Rescan;

impl Brackets for Rescan {}

/// Scans every group, recording where each closes into the `close` array of a [`BracketTable`]
/// whose covered span starts at `start`.
#[derive(Clone, Copy)]
pub(crate) struct RecordBrackets<'a> {
    pub start: usize,
    pub close: &'a [Cell<u32>],
}

impl Brackets for RecordBrackets<'_> {
    #[inline]
    fn record(self, open: usize, close: usize) {
        if let Some(entry) = open
            .checked_sub(self.start)
            .and_then(|index| self.close.get(index))
        {
            entry.set((close - self.start + 1) as u32);
        }
    }
}

/// Byte classes for the fast path in [`lex_item`] (see `NESTED_FAST_CLASS`).
const CLASS_SLOW: u8 = 0;
const CLASS_ORDINARY: u8 = 1;
const CLASS_SPACE_TAB: u8 = 2;
const CLASS_R: u8 = 3;
const CLASS_NEWLINE: u8 = 4;

/// Classifies bytes for the nested-content fast path of [`lex_item`].
///
/// While the lexer is inside a paired delimiter (and not inside a quote or comment), the only
/// bytes that change its state machine are quotes, `#`, the delimiters themselves, `<`/`>`
/// (signatures), `|` (closer hints) and `r` (possible raw string). Every other non-whitespace
/// byte only records itself as the last significant byte; space and tab do nothing once real
/// content has been seen; a newline only resets the line tracking. The table lets [`lex_item`]
/// skip runs of such bytes with one lookup per byte instead of the full branch chain. Other
/// ASCII whitespace (form feed) is left on the slow path because it clears `at_line_start`
/// without being significant.
const NESTED_FAST_CLASS: [u8; 256] = {
    let mut table = [CLASS_ORDINARY; 256];
    let slow: &[u8] = b"\'\"`#[]{}()<>|\x0c";
    let mut i = 0;
    while i < slow.len() {
        table[slow[i] as usize] = CLASS_SLOW;
        i += 1;
    }
    table[b' ' as usize] = CLASS_SPACE_TAB;
    table[b'\t' as usize] = CLASS_SPACE_TAB;
    table[b'r' as usize] = CLASS_R;
    table[b'\n' as usize] = CLASS_NEWLINE;
    table[b'\r' as usize] = CLASS_NEWLINE;
    table
};

/// What the lexer is reading, for the few rules that depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LexMode {
    /// Code.
    Code,
    /// A signature, where `<` and `>` nest like brackets.
    Signature,
    /// The inside of a list literal, without its own brackets. A `]` that closes no `[` there
    /// would close the list's `[` before the list ends (`[1 2]]`), so it is an error instead of
    /// part of a bare word.
    ListItems,
}

fn lex_item<B: Brackets>(
    input: &[u8],
    curr_offset: &mut usize,
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    mode: LexMode,
    brackets: B,
) -> (Token, Option<ParseError>) {
    let token_start = *curr_offset;
    let (token, err) = lex_item_scan(
        input,
        curr_offset,
        span_offset,
        additional_whitespace,
        special_tokens,
        mode,
        brackets,
    );
    if B::JUMPS && err.is_some() {
        // A jump leaves the bookkeeping that only chooses where an error is labeled (line
        // continuation and missing-closer hints) as it was before the skipped group. The group
        // itself cannot contain the error, so rescanning the token without jumping reports the
        // error exactly as the plain scan does. (A token that jumped over nothing scans the same
        // way again.)
        *curr_offset = token_start;
        return lex_item_scan(
            input,
            curr_offset,
            span_offset,
            additional_whitespace,
            special_tokens,
            mode,
            Rescan,
        );
    }
    (token, err)
}

/// Scan one item (see [`lex_item`]), jumping over the groups whose closers `brackets` knows.
fn lex_item_scan<B: Brackets>(
    input: &[u8],
    curr_offset: &mut usize,
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    mode: LexMode,
    brackets: B,
) -> (Token, Option<ParseError>) {
    // Tracks the opening quote character and its span while inside a string.
    let mut quote_start: Option<(u8, Span)> = None;

    // True while the current string is an interpolated one (its opening quote
    // directly follows `$`). Inside such a string an unescaped `(` starts a
    // subexpression, where quotes and parens nest.
    let mut quote_is_interp = false;

    // Expected closers (with opener spans) while inside a subexpression of an
    // interpolated string. Non-empty means the string's own closing quote does
    // not end it yet. Mirrors the delimiter matching that
    // `parse_string_interpolation` later applies to the same bytes, so the
    // token ends exactly where the parser will end the string.
    let mut interp_expr_level: Vec<(u8, Span)> = vec![];

    let mut in_comment = false;

    let token_start = *curr_offset;

    // Paired delimiters with opener spans (for labeling real unclosed errors only).
    let mut block_level: Vec<OpenFrame> = vec![];

    // Presentation-only: first place a missing `}` may belong (e.g. before a
    // pipeline step that should have been outside a closure). Used solely when
    // the stack still has openers at end-of-token — never to invent failures.
    let mut closer_label_hint: Option<CloserLabelHint> = None;

    // Line tracking for the presentation hint above (not for inventing errors).
    let mut at_line_start = true;
    // Last non-whitespace, non-comment char on the previous line (if any).
    let mut prev_line_continue = false;
    let mut last_sig_char: Option<u8> = None;

    // The process of slurping up a baseline token repeats:
    //
    // - String literal, which begins with `'` or `"`, and continues until
    //   the same character is encountered again.
    // - Delimiter pair, which begins with `[`, `(`, or `{`, and continues until
    //   the matching closing delimiter is found, skipping comments and string
    //   literals.
    // - When not nested inside of a delimiter pair, when a terminating
    //   character (whitespace, `|`, `;` or `#`) is encountered, the baseline
    //   token is done.
    // - Otherwise, accumulate the character into the current baseline token.
    //
    // Parse *failure* is decided only by the delimiter stack / quotes — never by
    // line-shape heuristics. Heuristics may only choose spans/help when a real
    // failure is reported.
    let mut previous_char = None;
    while let Some(c) = input.get(*curr_offset) {
        let c = *c;

        // Fast paths: consume a run of bytes that cannot start or end anything in the current
        // state, then fall through to the full state machine below for the byte that stopped
        // the run. Each run mirrors the "plain byte" arms of that machine: non-whitespace bytes
        // become `last_sig_char` and clear `at_line_start`, space/tab inside a paired delimiter
        // leave the state alone, and `previous_char` tracks the last byte consumed. The bytes
        // that open or close a string or comment still go through the slow path; only the
        // bodies are skipped here.
        if let Some((start, _)) = quote_start {
            // Inside a plain (non-subexpression) part of a string only the closing quote, an
            // escape in a double-quoted string, and `(` in an interpolated string matter; every
            // other byte is significant content.
            if interp_expr_level.is_empty() {
                let run_start = *curr_offset;
                let rest = &input[run_start..];
                let stop = match (start, quote_is_interp) {
                    (b'"', true) => memchr::memchr3(b'"', b'\\', b'(', rest),
                    (b'"', false) => memchr::memchr2(b'"', b'\\', rest),
                    (_, true) => memchr::memchr2(start, b'(', rest),
                    (_, false) => memchr::memchr(start, rest),
                };
                let idx = run_start + stop.unwrap_or(rest.len());
                if idx > run_start {
                    last_sig_char = Some(input[idx - 1]);
                    at_line_start = false;
                    previous_char = Some(input[idx - 1]);
                    *curr_offset = idx;
                    continue;
                }
            }
        } else if in_comment {
            // A comment runs to the end of the line; its bytes change nothing but
            // `previous_char`. At the top level of the token the item terminators still apply
            // (checked by the slow path), so the run stops at them too.
            let run_start = *curr_offset;
            let mut idx = run_start;
            if block_level.is_empty() {
                while let Some(&b) = input.get(idx) {
                    if b == b'\n'
                        || b == b'\r'
                        || is_item_terminator(
                            &block_level,
                            b,
                            additional_whitespace,
                            special_tokens,
                        )
                    {
                        break;
                    }
                    idx += 1;
                }
            } else {
                let rest = &input[run_start..];
                idx += memchr::memchr2(b'\n', b'\r', rest).unwrap_or(rest.len());
            }
            if idx > run_start {
                previous_char = Some(input[idx - 1]);
                *curr_offset = idx;
                continue;
            }
        } else {
            let run_start = *curr_offset;
            let mut idx = run_start;
            let mut last_ordinary = None;
            if block_level.is_empty() {
                // Top level of the token: whitespace, `;` and the caller's extra whitespace or
                // special bytes end the token, so a run stops at any of them (the slow path then
                // decides how). `|` and `#` are already in the slow class.
                while let Some(&b) = input.get(idx) {
                    let ordinary = match NESTED_FAST_CLASS[b as usize] {
                        CLASS_ORDINARY => true,
                        CLASS_R => input.get(idx + 1) != Some(&b'#'),
                        _ => false,
                    };
                    if !ordinary
                        || b == b';'
                        || additional_whitespace.contains(&b)
                        || special_tokens.contains(&b)
                    {
                        break;
                    }
                    last_ordinary = Some(b);
                    idx += 1;
                }
            } else {
                while let Some(&b) = input.get(idx) {
                    match NESTED_FAST_CLASS[b as usize] {
                        CLASS_ORDINARY => last_ordinary = Some(b),
                        CLASS_SPACE_TAB => {}
                        CLASS_R if input.get(idx + 1) != Some(&b'#') => last_ordinary = Some(b),
                        // Same line bookkeeping as the newline arm below; inside a delimiter a
                        // newline never ends the token. `\r\n` is committed once, on the `\n`.
                        CLASS_NEWLINE if b == b'\n' || input.get(idx + 1) != Some(&b'\n') => {
                            let last_sig = last_ordinary.or(last_sig_char);
                            prev_line_continue = last_sig.is_some_and(continues_onto_next_line);
                            at_line_start = true;
                            last_sig_char = None;
                            last_ordinary = None;
                        }
                        CLASS_NEWLINE => {}
                        _ => break,
                    }
                    idx += 1;
                }
            }
            if idx > run_start {
                if let Some(b) = last_ordinary {
                    last_sig_char = Some(b);
                    at_line_start = false;
                }
                previous_char = Some(input[idx - 1]);
                *curr_offset = idx;
                continue;
            }
        }

        if let Some((start, open_span)) = quote_start {
            if !interp_expr_level.is_empty() {
                // Inside a subexpression of an interpolated string; the shared
                // step keeps this scan and `parse_string_interpolation` on the
                // same rules, so the token ends where the parser ends the
                // string.
                let open = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
                brackets.collect_interpolation_byte(
                    c,
                    span_offset + *curr_offset,
                    &interp_expr_level,
                );
                let matched_open = interp_expr_level
                    .last()
                    .filter(|(expected, _)| *expected == c)
                    .map(|(_, open)| open.start);
                if interp_subexpr_step(&mut interp_expr_level, c, open)
                    && input.get(*curr_offset + 1).is_some()
                {
                    // Escape inside a nested double-quoted string: consume the
                    // escaped byte too, so `\"` does not close the string.
                    *curr_offset += 2;
                    previous_char = Some(c);
                    at_line_start = false;
                    continue;
                }
                if let Some(open) = matched_open {
                    brackets.record_hint_pair(open, span_offset + *curr_offset);
                }
                last_sig_char = Some(c);
                at_line_start = false;
                *curr_offset += 1;
                previous_char = Some(c);
                continue;
            }
            // Check if we're in an escape sequence
            if c == b'\\' && start == b'"' {
                // Go ahead and consume the escape character if possible
                if input.get(*curr_offset + 1).is_some() {
                    // Successfully escaped the character
                    *curr_offset += 2;
                    previous_char = Some(c);
                    at_line_start = false;
                    continue;
                }
                // Nothing is left to escape: the string is unclosed, which the end of the scan
                // reports. The token ends before the backslash.
                break;
            }
            // If we encountered the closing quote character for the current
            // string, we're done with the current string.
            if c == start {
                // Also need to check to make sure we aren't escaped
                brackets.record_hint_pair(open_span.start, span_offset + *curr_offset);
                quote_start = None;
            } else if quote_is_interp && c == b'(' {
                // An unescaped `(` in an interpolated string starts a
                // subexpression (an escaped one was already consumed by the
                // escape handling above). The string's closing quote cannot
                // end it until the matching `)` is found.
                interp_expr_level.push((
                    b')',
                    Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1),
                ));
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'#' && !in_comment {
            // To start a comment, It either need to be the first character of the token or prefixed with whitespace.
            // Only ASCII whitespace counts: the bytes 0x85 and 0xA0 end UTF-8 characters such as
            // `à`, and `[voilà#tag]` is not a comment.
            in_comment = previous_char
                .is_none_or(|previous| previous.is_ascii() && char::from(previous).is_whitespace());
        } else if c == b'\n' || c == b'\r' {
            in_comment = false;
            if is_item_terminator(&block_level, c, additional_whitespace, special_tokens) {
                break;
            }
            // Commit previous line's trailing significant char for next-line `|` hints.
            // For `\r\n`, only commit/reset on `\n` so we don't double-reset.
            let is_newline_end = c == b'\n' || input.get(*curr_offset + 1) != Some(&b'\n');
            if is_newline_end {
                prev_line_continue = last_sig_char.is_some_and(continues_onto_next_line);
                at_line_start = true;
                last_sig_char = None;
            }
        } else if in_comment {
            if is_item_terminator(&block_level, c, additional_whitespace, special_tokens) {
                break;
            }
        } else if is_special_item(&block_level, c, special_tokens) && token_start == *curr_offset {
            *curr_offset += 1;
            break;
        } else if c == b'\'' || c == b'"' || c == b'`' {
            let open_span = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
            quote_start = Some((c, open_span));
            // `$"` and `$'` open interpolated strings, where `(` starts a
            // subexpression. Backtick strings never interpolate.
            quote_is_interp = c != b'`' && previous_char == Some(b'$');
            last_sig_char = Some(c);
            at_line_start = false;
        } else if B::JUMPS
            && mode != LexMode::Signature
            && (c == b'[' || c == b'{' || c == b'(')
            && let Some(close) = brackets.close_of(span_offset + *curr_offset)
            && close - span_offset < input.len()
        {
            // The table knows where this group closes and the closer is in this input: skip the
            // group, leaving the state the scan would leave after consuming the closer. Signature
            // lexing never jumps, because there `<` and `>` nest too and can change where a group
            // closes.
            let close = close - span_offset;
            *curr_offset = close + 1;
            previous_char = Some(input[close]);
            last_sig_char = previous_char;
            at_line_start = false;
            continue;
        } else if c == b'[' {
            let open_span = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
            block_level.push(OpenFrame {
                kind: BlockKind::SquareBracket,
                open_span,
            });
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'<' && mode == LexMode::Signature {
            let open_span = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
            block_level.push(OpenFrame {
                kind: BlockKind::AngleBracket,
                open_span,
            });
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'>' && mode == LexMode::Signature {
            if let Some(OpenFrame {
                kind: BlockKind::AngleBracket,
                ..
            }) = block_level.last()
            {
                let _ = block_level.pop();
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b']' {
            // Closing `]` — pop matching `[`, else real mismatch if another opener is open. A
            // stray `]` in a bare word (`a]`, the glob `[]]*`) is allowed, except inside a list,
            // where it closes the list early: `[1 2]]` would otherwise parse as `[1, "2]"]`.
            if let Some(frame) =
                block_level.pop_if(|frame| matches!(frame.kind, BlockKind::SquareBracket))
            {
                brackets.record(frame.open_span.start, span_offset + *curr_offset);
            } else if !block_level.is_empty() || mode == LexMode::ListItems {
                *curr_offset += 1;
                let span = Span::new(span_offset + token_start, span_offset + *curr_offset);
                let close_span = Span::new(span.end - 1, span.end);
                return (
                    Token {
                        contents: TokenContents::Item,
                        span,
                    },
                    Some(unbalanced_closer("]", "[", &block_level, close_span)),
                );
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'{' {
            // Presentation only: `def name [\n  param\n {` without `]` — the body
            // `{` is where `]` should have been. Record for labeling if the `[`
            // is still open at end-of-token (real stack failure).
            if closer_label_hint.is_none()
                && let Some(frame) = block_level.last()
                && matches!(frame.kind, BlockKind::SquareBracket)
            {
                closer_label_hint = Some(CloserLabelHint {
                    open_span: frame.open_span,
                    expected_span: Span::new(
                        span_offset + *curr_offset,
                        span_offset + *curr_offset + 1,
                    ),
                });
            }
            let open_span = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
            block_level.push(OpenFrame {
                kind: BlockKind::CurlyBracket,
                open_span,
            });
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'}' {
            // Closing `}` — pop matching `{`, else real mismatch against stack top.
            if let Some(frame) =
                block_level.pop_if(|frame| matches!(frame.kind, BlockKind::CurlyBracket))
            {
                brackets.record(frame.open_span.start, span_offset + *curr_offset);
            } else {
                *curr_offset += 1;
                let span = Span::new(span_offset + token_start, span_offset + *curr_offset);
                let close_span = Span::new(span.end - 1, span.end);
                return (
                    Token {
                        contents: TokenContents::Item,
                        span,
                    },
                    Some(unbalanced_closer("}", "{", &block_level, close_span)),
                );
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'(' {
            let open_span = Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1);
            block_level.push(OpenFrame {
                kind: BlockKind::Paren,
                open_span,
            });
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b')' {
            // Closing `)` — pop matching `(`, else real mismatch against stack top.
            if let Some(frame) = block_level.pop_if(|frame| matches!(frame.kind, BlockKind::Paren))
            {
                brackets.record(frame.open_span.start, span_offset + *curr_offset);
            } else {
                *curr_offset += 1;
                let span = Span::new(span_offset + token_start, span_offset + *curr_offset);
                let close_span = Span::new(span.end - 1, span.end);
                return (
                    Token {
                        contents: TokenContents::Item,
                        span,
                    },
                    Some(unbalanced_closer(")", "(", &block_level, close_span)),
                );
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if c == b'r' && input.get(*curr_offset + 1) == Some(b'#').as_ref() {
            // already checked `r#` pattern, so it's a raw string.
            let lex_result = lex_raw_string(input, curr_offset, span_offset);
            let span = Span::new(span_offset + token_start, span_offset + *curr_offset);
            if let Err(e) = lex_result {
                return (
                    Token {
                        contents: TokenContents::Item,
                        span,
                    },
                    Some(e),
                );
            }
            last_sig_char = Some(b'#');
            at_line_start = false;
        } else if c == b'|' && is_redirection(&input[token_start..*curr_offset]) {
            // matches err>| etc.
            *curr_offset += 1;
            break;
        } else if is_item_terminator(&block_level, c, additional_whitespace, special_tokens) {
            break;
        } else if !c.is_ascii_whitespace() {
            // Presentation hint only: a new line starting with `|` while nested
            // in `{…}`, when the previous line did not end with a continue char,
            // often means a missing `}` before this pipeline step (e.g. forgot
            // to close `{|n| … }` before `| upsert …`).
            //
            // We only *record* this; an error is emitted only if the stack is
            // still non-empty at end-of-token.
            if c == b'|'
                && at_line_start
                && !prev_line_continue
                && closer_label_hint.is_none()
                && let Some(frame) = block_level
                    .iter()
                    .rev()
                    .find(|f| matches!(f.kind, BlockKind::CurlyBracket))
            {
                closer_label_hint = Some(CloserLabelHint {
                    open_span: frame.open_span,
                    expected_span: Span::new(
                        span_offset + *curr_offset,
                        span_offset + *curr_offset + 1,
                    ),
                });
            }
            last_sig_char = Some(c);
            at_line_start = false;
        } else if at_line_start && (c == b' ' || c == b'\t') {
            // stay at line start until real content
        } else {
            at_line_start = false;
        }

        *curr_offset += 1;
        previous_char = Some(c);
    }

    let span = Span::new(span_offset + token_start, span_offset + *curr_offset);
    let end_span = if span.end > span.start {
        Span::new(span.end - 1, span.end)
    } else {
        span
    };

    brackets.left_open(
        &block_level,
        interp_expr_level.first().map(|(_, open)| *open),
        in_comment,
    );

    // An open delimiter inside an interpolated string's subexpression is more
    // precise than the enclosing quote. Report the oldest one: in the common
    // `$"foo (2 + 3"` typo the trailing quote was meant to close the string,
    // and the actual mistake is the unclosed `(`.
    if let Some((closer, open_span)) = interp_expr_level.first() {
        let closer_str = match closer {
            b')' => ")",
            delim => quote_delimiter_str(*delim),
        };
        return (
            Token {
                contents: TokenContents::Item,
                span,
            },
            Some(unclosed_from_open(
                input,
                span_offset,
                closer_str,
                *open_span,
                end_span,
            )),
        );
    }

    if let Some((delim, open_span)) = quote_start {
        // The non-lite parse trims quotes on both sides, so we add the expected quote so that
        // anyone wanting to consume this partial parse (e.g., completions) will be able to get
        // correct information from the non-lite parse.
        return (
            Token {
                contents: TokenContents::Item,
                span,
            },
            Some(unclosed_from_open(
                input,
                span_offset,
                quote_delimiter_str(delim),
                open_span,
                end_span,
            )),
        );
    }

    // Still-unclosed openers at end of token: real stack failure.
    // Prefer a recorded closer-label hint when it refers to the *same* open frame
    // still on the stack (presentation only — error already exists).
    if let Some(frame) = block_level.last() {
        let (label_open, label_end) = closer_label_hint
            .filter(|h| h.open_span == frame.open_span)
            .map(|h| (h.open_span, h.expected_span))
            .unwrap_or((frame.open_span, end_span));

        let cause = unclosed_from_open(
            input,
            span_offset,
            closing_delimiter_str(frame.kind),
            label_open,
            label_end,
        );

        return (
            Token {
                contents: TokenContents::Item,
                span,
            },
            Some(cause),
        );
    }

    // If we didn't accumulate any characters, it's an unexpected error.
    if *curr_offset - token_start == 0 {
        return (
            Token {
                contents: TokenContents::Item,
                span,
            },
            Some(ParseError::UnexpectedEof("command".to_string(), span)),
        );
    }

    // In lists and table rows, redirection words are data. Otherwise `lite_parse`
    // would consume the word (and for file redirections, the next item) as a redirection.
    let allow_redirection = mode != LexMode::ListItems;
    let mut err = None;
    let output = match &input[(span.start - span_offset)..(span.end - span_offset)] {
        bytes if is_assignment_operator(bytes) => Token {
            contents: TokenContents::AssignmentOperator,
            span,
        },
        b"out>" | b"o>" if allow_redirection => Token {
            contents: TokenContents::OutGreaterThan,
            span,
        },
        b"out>>" | b"o>>" if allow_redirection => Token {
            contents: TokenContents::OutGreaterGreaterThan,
            span,
        },
        b"out>|" | b"o>|" if allow_redirection => {
            err = Some(ParseError::Expected(
                "`|`.  Redirecting stdout to a pipe is the same as normal piping.",
                span,
            ));
            Token {
                // HACK: For more accurate parsing aligned with user intention
                contents: TokenContents::Pipe,
                span,
            }
        }
        b"err>" | b"e>" if allow_redirection => Token {
            contents: TokenContents::ErrGreaterThan,
            span,
        },
        b"err>>" | b"e>>" if allow_redirection => Token {
            contents: TokenContents::ErrGreaterGreaterThan,
            span,
        },
        b"err>|" | b"e>|" if allow_redirection => Token {
            contents: TokenContents::ErrGreaterPipe,
            span,
        },
        b"out+err>" | b"err+out>" | b"o+e>" | b"e+o>" if allow_redirection => Token {
            contents: TokenContents::OutErrGreaterThan,
            span,
        },
        b"out+err>>" | b"err+out>>" | b"o+e>>" | b"e+o>>" if allow_redirection => Token {
            contents: TokenContents::OutErrGreaterGreaterThan,
            span,
        },
        b"out+err>|" | b"err+out>|" | b"o+e>|" | b"e+o>|" if allow_redirection => Token {
            contents: TokenContents::OutErrGreaterPipe,
            span,
        },
        b"&&" => {
            err = Some(ParseError::ShellAndAnd(span));
            Token {
                // HACK: For more accurate parsing aligned with user intention
                contents: TokenContents::Pipe,
                span,
            }
        }
        b"2>" if allow_redirection => {
            err = Some(ParseError::ShellErrRedirect(span));
            Token {
                // HACK: For more accurate parsing aligned with user intention
                contents: TokenContents::ErrGreaterThan,
                span,
            }
        }
        b"2>&1" if allow_redirection => {
            err = Some(ParseError::ShellOutErrRedirect(span));
            Token {
                // HACK: For more accurate parsing aligned with user intention
                contents: TokenContents::Pipe,
                span,
            }
        }
        _ => Token {
            contents: TokenContents::Item,
            span,
        },
    };
    (output, err)
}

fn lex_raw_string(
    input: &[u8],
    curr_offset: &mut usize,
    span_offset: usize,
) -> Result<(), ParseError> {
    // A raw string literal looks like `echo r#'Look, I can use 'single quotes'!'#`
    // If the next character is `#` we're probably looking at a raw string literal
    // so we need to read all the text until we find a closing `#`. This raw string
    // can contain any character, including newlines and double quotes without needing
    // to escape them.
    //
    // A raw string can contain many `#` as prefix,
    // incase if there is a `'#` or `#'` in the string itself.
    // E.g: r##'I can use '#' in a raw string'##
    let mut prefix_sharp_cnt = 0;
    let start = *curr_offset;
    while let Some(b'#') = input.get(start + prefix_sharp_cnt + 1) {
        prefix_sharp_cnt += 1;
    }

    // curr_offset is the character `r`, we need to move forward and skip all `#`
    // characters.
    //
    // e.g: r###'<body>
    //      ^
    //      ^
    //   curr_offset
    *curr_offset += prefix_sharp_cnt + 1;
    // the next one should be a single quote.
    if input.get(*curr_offset) != Some(&b'\'') {
        return Err(ParseError::Expected(
            "'",
            Span::new(span_offset + *curr_offset, span_offset + *curr_offset + 1),
        ));
    }

    *curr_offset += 1;
    // The closing quote sits here at the earliest, in an empty raw string. Without this bound
    // the opening quote passes for the closing one in a body that starts with `#`, and
    // `r#'# x'#` would end as `r#'#`.
    let body_start = *curr_offset;
    let mut matches = false;
    while let Some(ch) = input.get(*curr_offset) {
        // check for postfix '###
        if *ch == b'#' {
            let quote = *curr_offset - prefix_sharp_cnt;
            let start_ch = input[quote];
            let postfix = &input[quote + 1..=*curr_offset];
            if quote >= body_start && start_ch == b'\'' && postfix.iter().all(|x| *x == b'#') {
                matches = true;
                break;
            }
        }
        *curr_offset += 1
    }
    if !matches {
        // Report it like any other unclosed string, with the closer this raw string needs.
        let mut expected = '\''.to_string();
        expected.push_str(&"#".repeat(prefix_sharp_cnt));
        let opener = Span::new(
            span_offset + start,
            span_offset + start + prefix_sharp_cnt + 2,
        );
        // Label the last byte, as the other unclosed strings do.
        let end = span_offset + *curr_offset;
        return Err(unclosed_from_open(
            input,
            span_offset,
            expected,
            opener,
            Span::new(end - 1, end),
        ));
    }
    Ok(())
}

pub fn lex_signature(
    input: &[u8],
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
) -> (Vec<Token>, Option<ParseError>) {
    let mut state = LexState {
        input,
        output: Vec::new(),
        error: None,
        span_offset,
    };
    lex_internal(
        &mut state,
        additional_whitespace,
        special_tokens,
        skip_comment,
        LexMode::Signature,
        None,
        NoBrackets,
    );
    (state.output, state.error)
}

#[derive(Debug)]
pub struct LexState<'a> {
    pub input: &'a [u8],
    pub output: Vec<Token>,
    pub error: Option<ParseError>,
    pub span_offset: usize,
}

/// Lex until the output is `max_tokens` longer than before the call, or until the input is exhausted.
/// The return value indicates how many tokens the call added to / removed from the output.
///
/// The behaviour here is non-obvious when `additional_whitespace` doesn't include newline:
/// If you pass a `state` where the last token in the output is an Eol, this might *remove* tokens.
pub fn lex_n_tokens(
    state: &mut LexState,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
    max_tokens: usize,
) -> isize {
    lex_n_tokens_with(
        state,
        additional_whitespace,
        special_tokens,
        skip_comment,
        max_tokens,
        NoBrackets,
    )
}

/// [`lex_n_tokens`], jumping over the groups whose closers `brackets` knows.
pub(crate) fn lex_n_tokens_with<B: Brackets>(
    state: &mut LexState,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
    max_tokens: usize,
    brackets: B,
) -> isize {
    let n_tokens = state.output.len();
    lex_internal(
        state,
        additional_whitespace,
        special_tokens,
        skip_comment,
        LexMode::Code,
        Some(max_tokens),
        brackets,
    );
    // If this lex_internal call reached the end of the input, there may now be fewer tokens
    // in the output than before.
    let tokens_n_diff = (state.output.len() as isize) - (n_tokens as isize);
    let next_offset = state.output.last().map(|token| token.span.end);
    if let Some(next_offset) = next_offset {
        state.input = &state.input[next_offset - state.span_offset..];
        state.span_offset = next_offset;
    }
    tokens_n_diff
}

pub fn lex(
    input: &[u8],
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
) -> (Vec<Token>, Option<ParseError>) {
    lex_with(
        input,
        span_offset,
        additional_whitespace,
        special_tokens,
        skip_comment,
        NoBrackets,
    )
}

/// Lex input and return positions of matched `()`, `[]`, `{}`, and ordinary quote delimiters.
///
/// Positions use the same absolute coordinates as token spans: `span_offset` is added to each
/// input-relative byte position. The pairs are reported in closing-delimiter order. Brackets
/// inside ordinary string literal contents and comments are ignored, while delimiter pairs inside
/// interpolated-string subexpressions are reported, including nested `[]` and `{}` pairs. Quote
/// pairs include single, double, and backtick strings, including quotes in interpolated
/// subexpressions. Delimiter crossings or a `)` that crosses an open `[]`/`{}` make the
/// interpolation mapping unavailable. Raw string boundaries are not reported because their
/// closing delimiter also includes `#` bytes. Since comment and raw string syntax inside
/// interpolation needs more context than the shared quote/paren scanner provides, the collector
/// returns no pairs for an interpolation expression containing an unquoted `#` or `r#`.
///
/// Callers that need the result for a safety decision should reject the input when the returned
/// parse error is `Some`, since the pair list may then describe only the portion lexed before the
/// error.
pub fn lex_with_delimiter_pairs(
    input: &[u8],
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
) -> (Vec<Token>, Option<ParseError>, Vec<(usize, usize)>) {
    let pairs = RefCell::new(DelimiterCollector::default());
    let (tokens, error) = lex_with(
        input,
        span_offset,
        additional_whitespace,
        special_tokens,
        skip_comment,
        &pairs,
    );
    (tokens, error, pairs.into_inner().into_pairs())
}

/// What a text ends inside of, as the lexer reads it: see [`ending`].
#[derive(Debug, Default)]
pub struct Ending {
    /// Where the groups that the text ends inside of open, outermost first: every `(`, `[` and
    /// `{` that nothing closes, and every `(` of an interpolated string likewise.
    pub groups: Vec<usize>,
    /// Whether the text ends in a comment.
    pub in_comment: bool,
    /// The `(` of the interpolated expression the last lex ended inside of.
    expression: Option<usize>,
}

impl Brackets for &RefCell<Ending> {
    fn left_open(self, groups: &[OpenFrame], expression: Option<Span>, in_comment: bool) {
        let mut ending = self.borrow_mut();
        ending
            .groups
            .extend(groups.iter().map(|group| group.open_span.start));
        ending.expression = expression.map(|open| open.start);
        ending.in_comment = in_comment;
    }
}

/// How many interpolated strings, one inside the expression of another, [`ending`] looks into.
/// Each costs a lex of what follows, and nobody writes this many.
const NESTED_INTERPOLATIONS: usize = 16;

/// What `input` ends inside of.
///
/// Positions are in the coordinates of token spans, `span_offset` added to each. This is the
/// lexer's own state at the end of `input` and not a second reading of the text, so it agrees with
/// the tokens about what is a string, a comment or a bare word. What an expression of an
/// interpolated string holds is lexed by itself, as the parser reads it.
pub fn ending(input: &[u8], span_offset: usize) -> Ending {
    let ending = RefCell::new(Ending::default());
    let mut lexed_from = 0;
    for _ in 0..=NESTED_INTERPOLATIONS {
        let (tokens, _) = lex_with(
            &input[lexed_from..],
            span_offset + lexed_from,
            &[],
            &[],
            false,
            &ending,
        );
        let mut ending = ending.borrow_mut();
        // A comment outside every group is a token of its own, and the last one.
        ending.in_comment |= tokens.last().is_some_and(|last| {
            last.contents == TokenContents::Comment && last.span.end == span_offset + input.len()
        });
        let Some(expression) = ending.expression.take() else {
            break;
        };
        ending.groups.push(expression);
        lexed_from = expression + 1 - span_offset;
    }
    ending.into_inner()
}

/// [`lex`], jumping over the groups whose closers `brackets` knows.
pub(crate) fn lex_with<B: Brackets>(
    input: &[u8],
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
    brackets: B,
) -> (Vec<Token>, Option<ParseError>) {
    lex_in_mode(
        input,
        span_offset,
        additional_whitespace,
        special_tokens,
        skip_comment,
        LexMode::Code,
        brackets,
    )
}

/// [`lex_with`], reading `input` as `mode` says.
pub(crate) fn lex_in_mode<B: Brackets>(
    input: &[u8],
    span_offset: usize,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
    mode: LexMode,
    brackets: B,
) -> (Vec<Token>, Option<ParseError>) {
    let mut state = LexState {
        input,
        // Rough token density of Nushell source; avoids most regrowth of the output while
        // keeping the small inputs the parser re-lexes constantly at a single allocation.
        output: Vec::with_capacity((input.len() / 8).max(4)),
        error: None,
        span_offset,
    };
    lex_internal(
        &mut state,
        additional_whitespace,
        special_tokens,
        skip_comment,
        mode,
        None,
        brackets,
    );
    (state.output, state.error)
}

fn lex_internal<B: Brackets>(
    state: &mut LexState,
    additional_whitespace: &[u8],
    special_tokens: &[u8],
    skip_comment: bool,
    mode: LexMode,
    max_tokens: Option<usize>,
    brackets: B,
) {
    let initial_output_len = state.output.len();

    let mut curr_offset = 0;

    let mut is_complete = true;
    while let Some(c) = state.input.get(curr_offset) {
        if max_tokens
            .is_some_and(|max_tokens| state.output.len() >= initial_output_len + max_tokens)
        {
            break;
        }
        let c = *c;
        if c == b'|' {
            // If the next character is `|`, it's either `|` or `||`.
            let idx = curr_offset;
            let prev_idx = idx;
            curr_offset += 1;

            // If the next character is `|`, we're looking at a `||`.
            if let Some(c) = state.input.get(curr_offset)
                && *c == b'|'
            {
                let idx = curr_offset;
                curr_offset += 1;
                state.output.push(Token::new(
                    TokenContents::PipePipe,
                    Span::new(state.span_offset + prev_idx, state.span_offset + idx + 1),
                ));
                continue;
            }

            // Otherwise, it's just a regular `|` token.

            // Before we push, check to see if the previous character was a newline.
            // If so, then this is a continuation of the previous line
            if let Some(prev) = state.output.last_mut() {
                match prev.contents {
                    TokenContents::Eol => {
                        *prev = Token::new(
                            TokenContents::Pipe,
                            Span::new(state.span_offset + idx, state.span_offset + idx + 1),
                        );
                        // And this is a continuation of the previous line if previous line is a
                        // comment line (combined with EOL + Comment)
                        //
                        // Initially, the last one token is TokenContents::Pipe, we don't need to
                        // check it, so the beginning offset is 2.
                        let mut offset = 2;
                        while state.output.len() > offset {
                            let index = state.output.len() - offset;
                            if state.output[index].contents == TokenContents::Comment
                                && state.output[index - 1].contents == TokenContents::Eol
                            {
                                state.output.remove(index - 1);
                                offset += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    _ => {
                        state.output.push(Token::new(
                            TokenContents::Pipe,
                            Span::new(state.span_offset + idx, state.span_offset + idx + 1),
                        ));
                    }
                }
            } else {
                state.output.push(Token::new(
                    TokenContents::Pipe,
                    Span::new(state.span_offset + idx, state.span_offset + idx + 1),
                ));
            }

            is_complete = false;
        } else if c == b';' {
            // If the next character is a `;`, we're looking at a semicolon token.

            if !is_complete && state.error.is_none() {
                state.error = Some(ParseError::ExtraTokens(Span::new(
                    state.span_offset + curr_offset,
                    state.span_offset + curr_offset + 1,
                )));
            }
            let idx = curr_offset;
            curr_offset += 1;
            state.output.push(Token::new(
                TokenContents::Semicolon,
                Span::new(state.span_offset + idx, state.span_offset + idx + 1),
            ));
        } else if c == b'\r' {
            // Ignore a stand-alone carriage return
            curr_offset += 1;
        } else if c == b'\n' {
            // If the next character is a newline, we're looking at an EOL (end of line) token.
            let idx = curr_offset;
            curr_offset += 1;
            if !additional_whitespace.contains(&c) {
                state.output.push(Token::new(
                    TokenContents::Eol,
                    Span::new(state.span_offset + idx, state.span_offset + idx + 1),
                ));
            }
        } else if c == b'#' {
            // If the next character is `#`, we're at the beginning of a line
            // comment. The comment continues until the next newline.
            let mut start = curr_offset;

            // The comment ends at the newline, which is left for the main loop to turn into
            // an `Eol` token.
            if let Some(newline) = memchr::memchr(b'\n', &state.input[curr_offset..]) {
                let span_end = if state.input[curr_offset + newline - 1] == b'\r' {
                    curr_offset + newline - 1
                } else {
                    curr_offset + newline
                };

                curr_offset += newline;

                if !skip_comment {
                    state.output.push(Token::new(
                        TokenContents::Comment,
                        Span::new(state.span_offset + start, state.span_offset + span_end),
                    ));
                }
                start = curr_offset;
            } else {
                curr_offset = state.input.len();
            }
            if start != curr_offset && !skip_comment {
                state.output.push(Token::new(
                    TokenContents::Comment,
                    Span::new(state.span_offset + start, state.span_offset + curr_offset),
                ));
            }
        } else if c == b' ' || c == b'\t' || additional_whitespace.contains(&c) {
            // If the next character is non-newline whitespace, skip it.
            curr_offset += 1;
        } else {
            let (token, err) = lex_item(
                state.input,
                &mut curr_offset,
                state.span_offset,
                additional_whitespace,
                special_tokens,
                mode,
                brackets,
            );
            if state.error.is_none() {
                state.error = err;
            }
            is_complete = true;
            state.output.push(token);
        }
    }
}

/// True if this the start of a redirection. Does not match `>>` or `>|` forms.
fn is_redirection(token: &[u8]) -> bool {
    matches!(
        token,
        b"o>" | b"out>" | b"e>" | b"err>" | b"o+e>" | b"e+o>" | b"out+err>" | b"err+out>"
    )
}

#[cfg(test)]
mod delimiter_pair_tests {
    use super::{lex, lex_with_delimiter_pairs};

    #[test]
    fn delimiter_pairs_are_sparse_nested_and_ignore_string_contents() {
        let input = br#"f(([1], {x: ")"}))"#;
        let (tokens, error, pairs) = lex_with_delimiter_pairs(input, 40, b"", b"", false);

        assert!(error.is_none());
        assert_eq!(tokens, lex(input, 40, b"", b"", false).0);
        assert_eq!(
            pairs,
            vec![(43, 45), (52, 54), (48, 55), (42, 56), (41, 57)]
        );
        assert_eq!(&input[pairs[0].0 - 40..=pairs[0].1 - 40], b"[1]");
        assert_eq!(&input[pairs[1].0 - 40..=pairs[1].1 - 40], b"\")\"");
        assert_eq!(&input[pairs[2].0 - 40..=pairs[2].1 - 40], br#"{x: ")"}"#);
    }

    #[test]
    fn delimiter_pairs_return_the_lexer_error_for_ambiguous_input() {
        let (_, error, _) = lex_with_delimiter_pairs(b"f([)]", 0, b"", b"", false);

        assert!(error.is_some());
    }

    #[test]
    fn raw_string_boundaries_are_not_reported_as_quote_pairs() {
        let (_, error, pairs) = lex_with_delimiter_pairs(b"r#'raw)'#", 0, b"", b"", true);

        assert!(error.is_none());
        assert!(pairs.is_empty());
    }

    #[test]
    fn interpolated_subexpression_pairs_follow_quote_escape_rules() {
        let input = br#"$"x (f("inner \" ) still")) y""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 100, b"", b"", true);

        assert!(error.is_none());
        assert_eq!(pairs, vec![(107, 124), (106, 125), (104, 126), (101, 129)]);
        assert_eq!(&input[17..18], b")");
        assert_eq!(&input[15..16], b"\"");
    }

    #[test]
    fn interpolated_square_brackets_are_reported() {
        let input = br#"echo $"([1 2] | length)""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 0, b"", b"", true);

        assert!(error.is_none());
        assert_eq!(pairs, vec![(8, 12), (7, 22), (6, 23)]);

        let input = br#"echo $"([{x: 1}] | length)""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 0, b"", b"", true);

        assert!(error.is_none());
        assert_eq!(pairs, vec![(9, 14), (8, 15), (7, 25), (6, 26)]);
    }

    #[test]
    fn interpolated_brackets_ignore_quoted_fake_closers() {
        let input = br#"echo $"([")]} ", 1] | length)""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 0, b"", b"", true);

        assert!(error.is_none());
        assert_eq!(pairs, vec![(9, 14), (8, 18), (7, 28), (6, 29)]);
    }

    #[test]
    fn mismatched_interpolated_brackets_are_not_reported_as_pairs() {
        let input = br#"echo $"([1} | length)""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 0, b"", b"", true);

        assert!(error.is_none());
        assert!(pairs.is_empty());

        let input = br#"echo $"([)]""#;
        let (_, error, pairs) = lex_with_delimiter_pairs(input, 0, b"", b"", true);

        assert!(error.is_none());
        assert!(pairs.is_empty());
    }

    #[test]
    fn comments_and_raw_strings_in_interpolation_disable_pair_collection() {
        let commented = b"$\"x ([1] # comment\n)\"";
        let (_, _error, pairs) = lex_with_delimiter_pairs(commented, 0, b"", b"", true);
        assert!(pairs.is_empty());

        let raw = b"$\"x (r#'raw ]'#)\"";
        let (_, error, pairs) = lex_with_delimiter_pairs(raw, 0, b"", b"", true);
        assert!(error.is_none());
        assert!(pairs.is_empty());
    }
}

#[cfg(test)]
mod ending_tests {
    use super::ending;
    use rstest::rstest;

    /// Where the groups a text ends inside of open, outermost first, and whether it ends in a
    /// comment.
    #[rstest]
    #[case::closed("ls (get a)", &[], false)]
    #[case::a_call("ls (get a", &[3], false)]
    #[case::nested("{a: [1, (", &[0, 4, 8], false)]
    #[case::an_interpolation("$\"a (b (c", &[4, 7], false)]
    #[case::one_inside_another("$\"x ($\"y (z", &[4, 9], false)]
    #[case::a_comment_in_a_group("(ls # a comment", &[0], true)]
    #[case::a_bracket_in_a_comment("ls # (", &[], true)]
    #[case::a_bracket_in_a_string("\"(unclosed", &[], false)]
    fn ending_reads_what_the_lexer_leaves_open(
        #[case] text: &str,
        #[case] groups: &[usize],
        #[case] in_comment: bool,
    ) {
        let offset = 100;
        let read = ending(text.as_bytes(), offset);
        let opened: Vec<_> = read.groups.iter().map(|at| at - offset).collect();
        assert_eq!((opened.as_slice(), read.in_comment), (groups, in_comment));
    }
}
