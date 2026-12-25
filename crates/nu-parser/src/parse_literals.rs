#![allow(clippy::byte_char_slices)]

use crate::{
    Token, TokenContents,
    lex::{LexState, interp_subexpr_step},
    lex_once::{find_bracket_table, lex_n_tokens_in, lex_span},
    parse_helpers::{
        SPREAD_OPERATOR_STR, extract_spread_record, garbage, is_variable, trim_quotes,
    },
    parse_pipelines::parse_block,
    type_check::check_range_types,
};
use itertools::Itertools;
use log::trace;
use nu_protocol::{
    DateParseError, DidYouMean, FilesizeUnit, IntoSpanned, ParseError, ParseWarning, ShellError,
    Span, Spanned, SyntaxShape, Type, TypeSet, Unit, Value, VarId, ast::*, casing::Casing,
    engine::StateWorkingSet,
};
use std::{borrow::Cow, num::IntErrorKind, sync::Arc};

use crate::parse_expressions::{
    parse_block_expression, parse_closure_expression, parse_match_block_expression, parse_record,
    parse_table_expression,
};
use crate::parse_signatures::parse_signature;

pub fn parse_binary(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: binary");
    let contents = working_set.get_span_contents(span);
    if contents.starts_with(b"0x[") {
        parse_binary_with_base(working_set, span, 16, 2, b"0x[", b"]")
    } else if contents.starts_with(b"0o[") {
        parse_binary_with_base(working_set, span, 8, 3, b"0o[", b"]")
    } else if contents.starts_with(b"0b[") {
        parse_binary_with_base(working_set, span, 2, 8, b"0b[", b"]")
    } else {
        working_set.error(ParseError::Expected("binary", span));
        garbage(working_set, span)
    }
}

fn parse_binary_with_base(
    working_set: &mut StateWorkingSet,
    span: Span,
    base: u32,
    min_digits_per_byte: usize,
    prefix: &[u8],
    suffix: &[u8],
) -> Expression {
    let token = working_set.get_span_contents(span);

    if let Some(token) = token.strip_prefix(prefix)
        && let Some(token) = token.strip_suffix(suffix)
    {
        let digits_start = span.start + prefix.len();
        let digits_span = Span::new(digits_start, digits_start + token.len());
        let (lexed, err) = lex_span(working_set, digits_span, &[b',', b'\r', b'\n'], &[], true);
        if let Some(err) = err {
            working_set.error(err);
        }

        let mut binary_value = vec![];
        for token in lexed {
            match token.contents {
                TokenContents::Item => {
                    let contents = working_set.get_span_contents(token.span);

                    binary_value.extend_from_slice(contents);
                }
                TokenContents::Pipe
                | TokenContents::PipePipe
                | TokenContents::ErrGreaterPipe
                | TokenContents::OutGreaterThan
                | TokenContents::OutErrGreaterPipe
                | TokenContents::OutGreaterGreaterThan
                | TokenContents::ErrGreaterThan
                | TokenContents::ErrGreaterGreaterThan
                | TokenContents::OutErrGreaterThan
                | TokenContents::OutErrGreaterGreaterThan
                | TokenContents::AssignmentOperator => {
                    working_set.error(ParseError::Expected("binary", span));
                    return garbage(working_set, span);
                }
                TokenContents::Comment | TokenContents::Semicolon | TokenContents::Eol => {}
            }
        }

        let required_padding =
            (min_digits_per_byte - binary_value.len() % min_digits_per_byte) % min_digits_per_byte;

        if required_padding != 0 {
            binary_value = {
                let mut tail = binary_value;
                let mut binary_value: Vec<u8> = vec![b'0'; required_padding];
                binary_value.append(&mut tail);
                binary_value
            };
        }

        let str = String::from_utf8_lossy(&binary_value).to_string();

        match decode_with_base(&str, base, min_digits_per_byte) {
            Ok(v) => return Expression::new(working_set, Expr::Binary(v), span, Type::Binary),
            Err(help) => {
                working_set.error(ParseError::InvalidBinaryString(span, help.to_string()));
                return garbage(working_set, span);
            }
        }
    }

    working_set.error(ParseError::Expected("binary", span));
    garbage(working_set, span)
}

fn decode_with_base(s: &str, base: u32, digits_per_byte: usize) -> Result<Vec<u8>, &str> {
    s.chars()
        .chunks(digits_per_byte)
        .into_iter()
        .map(|chunk| {
            let str: String = chunk.collect();
            u8::from_str_radix(&str, base).map_err(|_| match base {
                2 => "binary strings may contain only 0 or 1.",
                8 => "octal strings must have a length that is a multiple of three and contain values between 0o000 and 0o377.",
                16 => "hexadecimal strings may contain only the characters 0–9 and A–F.",
                _ => "internal error: radix other than 2, 8, or 16 is not allowed."
            })
        })
        .collect()
}

/// Lossily decodes `token` with all `_` digit separators removed. Borrows the input when it is
/// valid UTF-8 without underscores, which is the common case for the many bare words that are
/// speculatively tried as numbers.
fn strip_underscores(token: &[u8]) -> Cow<'_, str> {
    let text = String::from_utf8_lossy(token);
    if text.contains('_') {
        Cow::Owned(text.chars().filter(|c| *c != '_').collect())
    } else {
        text
    }
}

/// The first byte of `token` that is not a `_` digit separator, if any.
fn first_non_separator(token: &[u8]) -> Option<u8> {
    token.iter().copied().find(|&byte| byte != b'_')
}

/// Outcome of reading an integer literal, decided before touching the working set so the
/// token bytes can stay borrowed from it.
#[derive(Debug, PartialEq)]
enum IntLiteral {
    Value(i64),
    Empty,
    InvalidDigits {
        radix: u32,
    },
    /// Valid digits for a number that doesn't fit in an `i64`.
    OutOfRange {
        radix: u32,
    },
    NotInt,
}

/// Read `token` as an integer literal: decimal, or binary/octal/hex after `0b`/`0o`/`0x`, with
/// `_` digit separators.
fn read_int(token: &[u8]) -> IntLiteral {
    match first_non_separator(token) {
        // Every integer literal starts with a digit (the radix prefixes included) or a sign.
        // Most tokens that get here are bare words tried as numbers speculatively, so reject
        // them before decoding them.
        Some(first) if !(first.is_ascii_digit() || first == b'+' || first == b'-') => {
            IntLiteral::NotInt
        }
        _ => decode_int(token),
    }
}

/// [`read_int`] without rejecting tokens by their first byte first: what decoding `token` gives.
fn decode_int(token: &[u8]) -> IntLiteral {
    let token = strip_underscores(token);

    // A sign can come before a radix prefix too, as in `-0x10`.
    let (sign, unsigned) = match token.as_bytes().first() {
        Some(&sign @ (b'-' | b'+')) => (Some(sign), &token[1..]),
        _ => (None, &token[..]),
    };

    // Parse as a u64, so that an unsigned 64-bit pattern such as "0xffffffffffffffef" wraps to a
    // negative int instead of being too large. A signed literal is a number that has to fit:
    // `-0x8000000000000000` is `i64::MIN`, and `+0x8000000000000000` is too large.
    // Rust reports an overflow as soon as the digits read so far overflow, before it reaches a
    // later non-digit, so a token is only out of range if it is all digits.
    let all_digits = |digits: &str, radix: u32| digits.chars().all(|c| c.is_digit(radix));
    let extract_int = |digits: &str, radix: u32| match u64::from_str_radix(digits, radix) {
        Ok(num) => {
            let value = match sign {
                Some(b'-') => 0i64.checked_sub_unsigned(num),
                Some(_) => i64::try_from(num).ok(),
                None => Some(num as i64),
            };
            value.map_or(IntLiteral::OutOfRange { radix }, IntLiteral::Value)
        }
        Err(err) if *err.kind() == IntErrorKind::PosOverflow && all_digits(digits, radix) => {
            IntLiteral::OutOfRange { radix }
        }
        Err(_) => IntLiteral::InvalidDigits { radix },
    };

    if token.is_empty() {
        IntLiteral::Empty
    } else if let Some(num) = unsigned.strip_prefix("0b") {
        extract_int(num, 2)
    } else if let Some(num) = unsigned.strip_prefix("0o") {
        extract_int(num, 8)
    } else if let Some(num) = unsigned.strip_prefix("0x") {
        extract_int(num, 16)
    } else {
        match token.parse::<i64>() {
            Ok(num) => IntLiteral::Value(num),
            Err(err)
                if matches!(
                    err.kind(),
                    IntErrorKind::PosOverflow | IntErrorKind::NegOverflow
                ) && all_digits(unsigned, 10) =>
            {
                IntLiteral::OutOfRange { radix: 10 }
            }
            Err(_) => IntLiteral::NotInt,
        }
    }
}

pub fn parse_int(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    match read_int(working_set.get_span_contents(span)) {
        IntLiteral::Value(num) => Expression::new(working_set, Expr::Int(num), span, Type::Int),
        IntLiteral::Empty | IntLiteral::NotInt => {
            working_set.error(ParseError::Expected("int", span));
            garbage(working_set, span)
        }
        IntLiteral::InvalidDigits { radix } => {
            working_set.error(ParseError::InvalidLiteral(
                format!("invalid digits for radix {radix}"),
                "int".into(),
                span,
            ));
            garbage(working_set, span)
        }
        // An int literal never silently becomes a float that has lost precision. Only a decimal
        // number can be written as a float instead: `0x10000000000000000.0` isn't one.
        IntLiteral::OutOfRange { radix } => {
            let msg = if radix == 10 {
                "number too large (add `.0` for a float)"
            } else {
                "number too large for 64 bits"
            };
            working_set.error(ParseError::InvalidLiteral(msg.into(), "int".into(), span));
            garbage(working_set, span)
        }
    }
}

/// The names `f64::from_str` takes for special floats that are also Nushell's: `inf` and `nan`,
/// plus `NaN`, the spelling Nushell prints (so NUON output reads back in). Rust also accepts
/// `infinity` and any letter case, which would make bare words like `Nan` floats.
const SPECIAL_FLOAT_NAMES: [&str; 3] = ["inf", "nan", "NaN"];

/// Read `token` as a float literal, with `_` digit separators.
fn read_float(token: &[u8]) -> Option<f64> {
    // `f64::from_str` only accepts a sign, a digit, `.`, or a special name at the start, so
    // reject everything else before decoding it (see `read_int`).
    let first = first_non_separator(token)?;
    if !(first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.' | b'i' | b'n' | b'N')) {
        return None;
    }
    let text = strip_underscores(token);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(&text);
    // A special float is spelled exactly as one of the names, with no `_` in it (`i_n_f` is a
    // bare word).
    let written = match token {
        [b'+' | b'-', rest @ ..] => rest,
        _ => token,
    };
    if unsigned.starts_with(|c: char| c.is_ascii_alphabetic())
        && !SPECIAL_FLOAT_NAMES
            .iter()
            .any(|name| name.as_bytes() == written)
    {
        return None;
    }
    text.parse::<f64>().ok()
}

pub fn parse_float(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    if let Some(x) = read_float(working_set.get_span_contents(span)) {
        Expression::new(working_set, Expr::Float(x), span, Type::Float)
    } else {
        working_set.error(ParseError::Expected("float", span));

        garbage(working_set, span)
    }
}

pub fn parse_number(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let starting_error_count = working_set.parse_errors.len();

    let result = parse_int(working_set, span);
    // An int too large for 64 bits isn't retried as a float, which would lose precision.
    if working_set.parse_errors.len() == starting_error_count
        || matches!(
            read_int(working_set.get_span_contents(span)),
            IntLiteral::OutOfRange { .. }
        )
    {
        return result;
    }
    // Any other token may still be a float. One with bad radix digits isn't, and ends as
    // "expected number", so that a word like `0xdump` can still name a command.
    working_set.parse_errors.truncate(starting_error_count);

    let result = parse_float(working_set, span);

    if starting_error_count == working_set.parse_errors.len() {
        return result;
    }
    working_set.parse_errors.truncate(starting_error_count);

    working_set.error(ParseError::Expected("number", span));
    garbage(working_set, span)
}

/// Whether `token` contains `..`. Without one, [`parse_range`] only reports an error, so callers
/// that try a token as a range speculatively and discard the error can skip the attempt (and its
/// UTF-8 validation of the token).
pub(crate) fn has_range_operator(token: &[u8]) -> bool {
    memchr::memmem::find(token, b"..").is_some()
}

pub fn parse_range(working_set: &mut StateWorkingSet, span: Span) -> Option<Expression> {
    trace!("parsing: range");
    let starting_error_count = working_set.parse_errors.len();

    // Range follows the following syntax: [<from>][<next_operator><next>]<range_operator>[<to>]
    //   where <next_operator> is ".."
    //   and  <range_operator> is "..", "..=" or "..<"
    //   and one of the <from> or <to> bounds must be present (just '..' is not allowed since it
    //     looks like parent directory)
    //bugbug range cannot be [..] because that looks like parent directory

    let contents = working_set.get_span_contents(span);

    // Everything about the operators is decided on the borrowed token, then errors are
    // reported and the bounds parsed once the borrow is released. Most tokens reaching here are
    // bare words tried speculatively, so this must not copy the token.
    let Ok(token) = std::str::from_utf8(contents) else {
        working_set.error(ParseError::NonUtf8(span));
        return None;
    };

    if token.starts_with(SPREAD_OPERATOR_STR) {
        working_set.error(ParseError::Expected(
            "range operator ('..'), got spread ('...')",
            span,
        ));
        return None;
    }

    if !token.contains("..") {
        working_set.error(ParseError::Expected("at least one range bound set", span));
        return None;
    }

    // The `..`s outside parentheses: those with as many `(` as `)` before them. The parens are
    // counted from one `..` to the next instead of from the start of the token for each `..`, which
    // made a large subexpression with many `..`s in it (`../` paths) quadratic to parse.
    let mut paren_depth = 0isize;
    let mut counted = 0;
    let dotdot_pos: Vec<_> = token
        .match_indices("..")
        .filter_map(|(pos, _)| {
            for byte in &token.as_bytes()[counted..pos] {
                match byte {
                    b'(' => paren_depth += 1,
                    b')' => paren_depth -= 1,
                    _ => {}
                }
            }
            counted = pos;
            (paren_depth == 0).then_some(pos)
        })
        .collect();

    let (next_op_pos, range_op_pos) = match dotdot_pos.len() {
        1 => (None, dotdot_pos[0]),
        2 => (Some(dotdot_pos[0]), dotdot_pos[1]),
        _ => {
            working_set.error(ParseError::Expected(
                "one range operator ('..' or '..<') and optionally one next operator ('..')",
                span,
            ));
            return None;
        }
    };
    // Avoid calling sub-parsers on unmatched parens, to prevent quadratic time on things like ((((1..2))))
    // No need to call the expensive parse_value on "((((1"
    if dotdot_pos[0] > 0 {
        let (_tokens, err) = lex_span(
            working_set,
            Span::new(span.start, span.start + dotdot_pos[0]),
            &[],
            &[b'.', b'?', b'!'],
            true,
        );
        if let Some(_err) = err {
            working_set.error(ParseError::Expected("Valid expression before ..", span));
            return None;
        }
    }

    let (inclusion, range_op_str, range_op_span) = if let Some(pos) = token.find("..<") {
        if pos == range_op_pos {
            let op_str = "..<";
            let op_span = Span::new(
                span.start + range_op_pos,
                span.start + range_op_pos + op_str.len(),
            );
            (RangeInclusion::RightExclusive, "..<", op_span)
        } else {
            working_set.error(ParseError::Expected(
                "inclusive operator preceding second range bound",
                span,
            ));
            return None;
        }
    } else {
        let op_str = if token[range_op_pos..].starts_with("..=") {
            "..="
        } else {
            ".."
        };

        let op_span = Span::new(
            span.start + range_op_pos,
            span.start + range_op_pos + op_str.len(),
        );
        (RangeInclusion::Inclusive, op_str, op_span)
    };

    let has_from = !token.starts_with("..");
    let has_to = !token.ends_with(range_op_str);

    // Now, based on the operator positions, figure out where the bounds & next are located and
    // parse them
    // TODO: Actually parse the next number in the range
    let from = if !has_from {
        // token starts with either next operator, or range operator -- we don't care which one
        None
    } else {
        let from_span = Span::new(span.start, span.start + dotdot_pos[0]);
        Some(crate::parser::parse_value(
            working_set,
            from_span,
            &SyntaxShape::Number,
            None,
        ))
    };

    let to = if !has_to {
        None
    } else {
        let to_span = Span::new(range_op_span.end, span.end);
        Some(crate::parser::parse_value(
            working_set,
            to_span,
            &SyntaxShape::Number,
            None,
        ))
    };

    trace!("-- from: {from:?} to: {to:?}");

    if let (None, None) = (&from, &to) {
        working_set.error(ParseError::Expected("at least one range bound set", span));
        return None;
    }

    let (next, next_op_span) = if let Some(pos) = next_op_pos {
        let next_op_span = Span::new(span.start + pos, span.start + pos + "..".len());
        let next_span = Span::new(next_op_span.end, range_op_span.start);

        (
            Some(crate::parser::parse_value(
                working_set,
                next_span,
                &SyntaxShape::Number,
                None,
            )),
            next_op_span,
        )
    } else {
        (None, span)
    };

    if working_set.parse_errors.len() != starting_error_count {
        return None;
    }

    let operator = RangeOperator {
        inclusion,
        span: range_op_span,
        next_op_span,
    };

    let mut range = Range {
        from,
        next,
        to,
        operator,
    };

    check_range_types(working_set, &mut range);
    warn_if_range_counts_down(working_set, &range, span);

    Some(Expression::new(
        working_set,
        Expr::Range(Box::new(range)),
        span,
        Type::Range,
    ))
}

/// Warn about a range written with number literals that counts down: one whose step counts down,
/// like `5..4..1`, which is an error when it runs, or one whose end is below its start, like
/// `10..1`, which counts nothing. Clippy's `reversed_empty_ranges` lint does the same in Rust.
/// An int range with a negative end and a start that isn't negative, like `1..-1`, gets no
/// warning: it counts nothing, but a slice counts that end back from the end of its input.
fn warn_if_range_counts_down(working_set: &mut StateWorkingSet, range: &Range, span: Span) {
    fn literal(expr: &Option<Expression>) -> Option<Value> {
        match expr.as_ref().map(|expr| &expr.expr) {
            None => Some(Value::nothing(Span::unknown())),
            Some(Expr::Int(val)) => Some(Value::int(*val, Span::unknown())),
            Some(Expr::Float(val)) => Some(Value::float(*val, Span::unknown())),
            Some(_) => None,
        }
    }
    let (Some(from), Some(next), Some(to)) = (
        literal(&range.from),
        literal(&range.next),
        literal(&range.to),
    ) else {
        return;
    };
    // A missing start is 0. A range without an end never counts nothing.
    let start = from.coerce_float().unwrap_or(0.0);
    let end = to.coerce_float().ok();
    // Only an int range is read as a slice.
    let is_int = [&from, &next, &to]
        .iter()
        .all(|value| !matches!(value, Value::Float { .. }));
    match nu_protocol::Range::new(from, next, to, range.operator.inclusion, span) {
        Err(ShellError::RangeCountsUp { label, help, .. }) => {
            working_set.warning(ParseWarning::RangeCountsDown { span, label, help });
        }
        Ok(_)
            if end.is_some_and(|end| end < start && (!is_int || (start < 0.0) == (end < 0.0))) =>
        {
            working_set.warning(ParseWarning::RangeCountsDown {
                span,
                label: "this range is empty, since its end is below its start".into(),
                help: nu_protocol::Range::COUNT_DOWN_HELP.into(),
            });
        }
        _ => {}
    }
}

pub(crate) fn parse_dollar_expr(
    working_set: &mut StateWorkingSet,
    span: Span,
    shape: &SyntaxShape,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: dollar expression");
    let contents = working_set.get_span_contents(span);

    if contents.starts_with(b"$\"") || contents.starts_with(b"$'") {
        if matches!(shape, SyntaxShape::GlobPattern) && is_bare_string_interpolation(contents) {
            parse_glob_pattern(working_set, span)
        } else {
            parse_string_interpolation(working_set, span)
        }
    } else if contents.starts_with(b"$.") {
        parse_simple_cell_path(working_set, Span::new(span.start + 2, span.end))
    } else {
        let starting_error_count = working_set.parse_errors.len();

        if has_range_operator(contents)
            && let Some(expr) = parse_range(working_set, span)
        {
            expr
        } else {
            working_set.parse_errors.truncate(starting_error_count);
            parse_full_cell_path(working_set, None, span, input_type)
        }
    }
}

pub fn parse_raw_string(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: raw-string, with required delimiters");

    let bytes = working_set.get_span_contents(span);

    let prefix_sharp_cnt = if bytes.starts_with(b"r#") {
        // actually `sharp_cnt` is always `index - 1`
        // but create a variable here to make it clearer.
        let mut sharp_cnt = 1;
        let mut index = 2;
        while index < bytes.len() && bytes[index] == b'#' {
            index += 1;
            sharp_cnt += 1;
        }
        sharp_cnt
    } else {
        working_set.error(ParseError::Expected("r#", span));
        return garbage(working_set, span);
    };
    let expect_postfix_sharp_cnt = prefix_sharp_cnt;
    // check the length of whole raw string.
    // the whole raw string should contains at least
    // 1(r) + prefix_sharp_cnt + 1(') + 1(') + postfix_sharp characters
    if bytes.len() < prefix_sharp_cnt + expect_postfix_sharp_cnt + 3 {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("'", open, span));
        return garbage(working_set, span);
    }

    // check for unbalanced # and single quotes.
    let postfix_bytes = &bytes[bytes.len() - expect_postfix_sharp_cnt..bytes.len()];
    if postfix_bytes.iter().any(|b| *b != b'#') {
        working_set.error(ParseError::unbalanced("prefix #", "postfix #", span));
        return garbage(working_set, span);
    }
    // check for unblanaced single quotes.
    if bytes[1 + prefix_sharp_cnt] != b'\''
        || bytes[bytes.len() - expect_postfix_sharp_cnt - 1] != b'\''
    {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("'", open, span));
        return garbage(working_set, span);
    }

    let bytes = &bytes[prefix_sharp_cnt + 1 + 1..bytes.len() - 1 - prefix_sharp_cnt];
    if let Ok(token) = String::from_utf8(bytes.into()) {
        Expression::new(working_set, Expr::RawString(token), span, Type::String)
    } else {
        working_set.error(ParseError::Expected("utf8 raw-string", span));
        garbage(working_set, span)
    }
}

/// Whether `error` is an unmatched `(` or `)`. As the first error of a word that starts with `(`,
/// it shows that the word isn't one parenthesized expression (`(1)+(2)`), so it is read as a
/// string interpolation instead.
pub(crate) fn is_unmatched_paren(error: &ParseError) -> bool {
    match error {
        ParseError::Unclosed(right, ..) => *right == ")",
        ParseError::Unbalanced(left, right, ..) => *left == "(" && *right == ")",
        _ => false,
    }
}

pub fn parse_paren_expr(
    working_set: &mut StateWorkingSet,
    span: Span,
    shape: &SyntaxShape,
) -> Expression {
    let starting_error_count = working_set.parse_errors.len();

    if has_range_operator(working_set.get_span_contents(span))
        && let Some(expr) = parse_range(working_set, span)
    {
        return expr;
    }

    if working_set.parse_errors[starting_error_count..]
        .iter()
        .any(|err| matches!(err, ParseError::NestingTooDeep(_)))
    {
        return garbage(working_set, span);
    }

    working_set.parse_errors.truncate(starting_error_count);

    if let SyntaxShape::Signature = shape {
        return parse_signature(working_set, span, false);
    }

    if let SyntaxShape::ExternalSignature = shape {
        return parse_signature(working_set, span, true);
    }

    let starting_scope_count = working_set.delta.scope.len();
    let fcp_expr = parse_full_cell_path(working_set, None, span, None);
    let fcp_error_count = working_set.parse_errors.len();
    if fcp_error_count > starting_error_count {
        let first_error = &working_set.parse_errors[starting_error_count];
        let malformed_subexpr = is_unmatched_paren(first_error);
        let hit_nesting_limit = working_set.parse_errors[starting_error_count..]
            .iter()
            .any(|err| matches!(err, ParseError::NestingTooDeep(_)));
        // Only fall back to string interpolation when the opening `(` actually closes before the
        // end of `span` (for example `(1)+(2)` or `(1)+(2`), and not after hitting the nesting
        // limit. Otherwise `parse_string_interpolation` reaches the end still inside the same
        // expression and calls `parse_full_cell_path` on `span` again, causing exponential
        // backtracking on nested unclosed `(`.
        if malformed_subexpr
            && !hit_nesting_limit
            && opening_paren_closes(working_set.get_span_contents(span))
        {
            working_set.parse_errors.truncate(starting_error_count);
            while working_set.delta.scope.len() > starting_scope_count {
                working_set.exit_scope();
            }
            if matches!(shape, SyntaxShape::GlobPattern) {
                parse_glob_pattern(working_set, span)
            } else {
                parse_string_interpolation(working_set, span)
            }
        } else {
            fcp_expr
        }
    } else {
        fcp_expr
    }
}

/// Whether the opening `(` at the start of `bytes` is closed by a matching `)` before the end,
/// following the same scan as [`parse_string_interpolation`].
fn opening_paren_closes(bytes: &[u8]) -> bool {
    let mut stack: Vec<(u8, ())> = Vec::new();
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        if interp_subexpr_step(&mut stack, byte, ()) && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if byte == b')' && stack.is_empty() {
            return i + 1 < bytes.len();
        }
        i += 1;
    }
    false
}

/// Syntactic classification of a `{...}` span from its first two tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BraceKind {
    /// Span is too short to hold an opening and closing brace (e.g. a lone `{`).
    Invalid,
    /// No tokens inside `{...}` (`{}` or whitespace/comments only).
    Empty,
    /// Starts with a closure parameter list (`{ |x| ... }` or `{ || ... }`).
    Closure,
    /// Starts with a record key followed by `:` (`{ a: 1 }` or `{ a: 1 }.a`).
    RecordOrCellPath,
    /// Immediately sees `}` inside the span, i.e. an empty-record cell path like `{}.a` (#17896).
    EmptyRecordCellPath,
    /// Starts with a record spread entry (`{ ...$r }`).
    SpreadRecord,
    /// Any other non-empty `{...}` body; parsed as a block, match block, or parameterless closure.
    BlockOrClosure,
    /// Nothing inside yet and no `}`: still being written, it is what its first word makes it,
    /// which is a closure as `{ a` is (a record goes on with a key and a `:`).
    OpenEmpty,
    /// A first word with no `:` after it yet, and no `}`: a block, or a record's key that is
    /// still being typed where only a record is taken.
    OpenBlockOrKey,
}

/// Target parser or immediate error selected for a `(BraceKind, SyntaxShape)` pair.
///
/// Shared by [`parse_brace_expr`] and `parse_oneof` so actual parsing and `OneOf` deduplication
/// use the same dispatch table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BraceDispatch {
    /// Reject `{...}` with a `"non-block value"` error for the expected shape.
    ExpectedNonBlock,
    /// Reject a closure (`{ |x| ... }` / `{ || ... }`) where a `SyntaxShape::Block` is required.
    BlockClosureMismatch,
    /// Parse via `parse_block_expression` (type-checks the body against pipeline `input_type`).
    Block,
    /// Parse via `parse_match_block_expression`.
    MatchBlock,
    /// Parse via `parse_closure_expression` (does not type-check against pipeline `input_type`).
    Closure,
    /// Parse via `parse_record` (for `{}` or `{ ...$r }`).
    Record,
    /// Parse via `parse_full_cell_path` (for `{ k: v }` or `{}.a`).
    FullCellPath,
}

/// Inspect the first two tokens inside a `{...}` span to determine what syntactic construct it
/// represents. Used by both [`parse_brace_expr`] and `parse_oneof` via [`dispatch_brace_expr`].
pub(crate) fn classify_brace_expr(working_set: &StateWorkingSet, span: Span) -> BraceKind {
    if span.end <= (span.start + 1) {
        return BraceKind::Invalid;
    }
    // Text that is still being written has no `}` yet, and its last character is part of the
    // body: `{ g` is not empty.
    let closed = working_set.get_span_contents(span).ends_with(b"}");
    let inner_span = Span::new(span.start + 1, span.end - usize::from(closed));
    // Only the first two tokens decide the kind of value, so lex just those instead of the
    // whole body: the body is lexed again by whichever parser is chosen below, and for nested
    // closures that repeated full scan dominated parse time. Newlines are additional whitespace
    // and comments are skipped here, so no token depends on a later one and the first two
    // tokens are the same as a full lex would produce. Lex errors are ignored as before.
    let table = find_bracket_table(working_set, inner_span);
    let mut lex_state = LexState {
        input: working_set.get_span_contents(inner_span),
        output: Vec::new(),
        error: None,
        span_offset: span.start + 1,
    };
    lex_n_tokens_in(
        &mut lex_state,
        &[b'\r', b'\n', b'\t'],
        &[b':'],
        true,
        2,
        table,
    );
    let tokens = lex_state.output;

    match tokens.as_slice() {
        // Still being written: what the first word makes it.
        [] if !closed => BraceKind::OpenEmpty,
        [] => BraceKind::Empty,
        [
            Token {
                contents: TokenContents::Pipe | TokenContents::PipePipe,
                ..
            },
            ..,
        ] => BraceKind::Closure,
        [_, third, ..] if working_set.get_span_contents(third.span) == b":" => {
            BraceKind::RecordOrCellPath
        }
        [second, ..] => {
            let second_bytes = working_set.get_span_contents(second.span);
            // For edge case of `{}.foo?`, #17896
            if second_bytes == b"}" {
                BraceKind::EmptyRecordCellPath
            } else if extract_spread_record(second_bytes.into_spanned(second.span)).is_some() {
                BraceKind::SpreadRecord
            } else if !closed {
                BraceKind::OpenBlockOrKey
            } else {
                BraceKind::BlockOrClosure
            }
        }
    }
}

/// Select the parser (or immediate error) for a classified `{...}` span and expected `SyntaxShape`.
///
/// Both [`parse_brace_expr`] and `parse_oneof` route through this single table so `OneOf`
/// deduplication cannot drift from actual brace dispatch.
pub(crate) fn dispatch_brace_expr(kind: BraceKind, shape: &SyntaxShape) -> BraceDispatch {
    match (kind, shape) {
        (BraceKind::Invalid, _) => BraceDispatch::ExpectedNonBlock,
        (BraceKind::Closure, SyntaxShape::Block) => BraceDispatch::BlockClosureMismatch,
        (BraceKind::Closure, _) => BraceDispatch::Closure,
        (BraceKind::RecordOrCellPath, _) => BraceDispatch::FullCellPath,
        (_, SyntaxShape::Closure(_)) => BraceDispatch::Closure,
        (_, SyntaxShape::Block) => BraceDispatch::Block,
        (_, SyntaxShape::MatchBlock) => BraceDispatch::MatchBlock,
        // An empty `{}` is not a cell path. Parsing it as a record here would make a shape like
        // `oneof<cell-path, closure>` succeed with a record instead of trying the closure.
        (BraceKind::Empty, SyntaxShape::CellPath) => BraceDispatch::ExpectedNonBlock,
        (BraceKind::Empty | BraceKind::SpreadRecord, _) => BraceDispatch::Record,
        (BraceKind::EmptyRecordCellPath, _) => BraceDispatch::FullCellPath,
        (
            BraceKind::BlockOrClosure | BraceKind::OpenEmpty | BraceKind::OpenBlockOrKey,
            SyntaxShape::Any,
        ) => BraceDispatch::Closure,
        (BraceKind::OpenEmpty | BraceKind::OpenBlockOrKey, _) => BraceDispatch::Record,
        (BraceKind::BlockOrClosure, _) => BraceDispatch::ExpectedNonBlock,
    }
}

pub fn parse_brace_expr(
    working_set: &mut StateWorkingSet,
    span: Span,
    shape: &SyntaxShape,
    input_type: Option<&Type>,
) -> Expression {
    // Try to detect what kind of value we're about to parse
    // FIXME: In the future, we should work over the token stream so we only have to do this once
    // before parsing begins

    // FIXME: we're still using the shape because we rely on it to know how to handle syntax where
    // the parse is ambiguous. We'll need to update the parts of the grammar where this is ambiguous
    // and then revisit the parsing.

    let kind = classify_brace_expr(working_set, span);
    match dispatch_brace_expr(kind, shape) {
        // `{}` is an empty record, so report the type mismatch the record would have hit.
        BraceDispatch::ExpectedNonBlock if kind == BraceKind::Empty => {
            working_set.error(ParseError::TypeMismatch(
                shape.to_type(),
                Type::record(),
                span,
            ));
            Expression::garbage(working_set, span)
        }
        BraceDispatch::ExpectedNonBlock => {
            working_set.error(ParseError::ExpectedWithStringMsg(
                format!("non-block value: {shape}"),
                span,
            ));
            Expression::garbage(working_set, span)
        }
        BraceDispatch::BlockClosureMismatch => {
            working_set.error(ParseError::Mismatch("block".into(), "closure".into(), span));
            Expression::garbage(working_set, span)
        }
        BraceDispatch::Block => parse_block_expression(working_set, span, input_type),
        BraceDispatch::MatchBlock => parse_match_block_expression(working_set, span, input_type),
        BraceDispatch::Closure => parse_closure_expression(working_set, shape, span, None),
        BraceDispatch::Record => parse_record(working_set, span),
        BraceDispatch::FullCellPath => parse_full_cell_path(working_set, None, span, None),
    }
}

pub fn parse_string_interpolation(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    #[derive(PartialEq, Eq, Debug)]
    enum InterpolationMode {
        String,
        Expression,
    }

    let contents = working_set.get_span_contents(span);

    let mut double_quote = false;

    let (start, end) = if contents.starts_with(b"$\"") {
        double_quote = true;

        if let Err(err) = check_string_no_trailing_tokens(contents, span, 1, b'\"') {
            working_set.error(err);
            return garbage(working_set, span);
        }

        let end = if contents.ends_with(b"\"") && contents.len() > 2 {
            span.end - 1
        } else {
            span.end
        };
        (span.start + 2, end)
    } else if contents.starts_with(b"$'") {
        if let Err(err) = check_string_no_trailing_tokens(contents, span, 1, b'\'') {
            working_set.error(err);
            return garbage(working_set, span);
        }

        let end = if contents.ends_with(b"'") && contents.len() > 2 {
            span.end - 1
        } else {
            span.end
        };
        (span.start + 2, end)
    } else {
        (span.start, span.end)
    };

    let inner_span = Span::new(start, end);
    let contents = working_set.get_span_contents(inner_span).to_vec();

    let mut output = vec![];
    let mut mode = InterpolationMode::String;
    let mut token_start = start;

    // Expected closers inside a subexpression, matched by the same shared step
    // the lexer uses (`interp_subexpr_step`), so both scans agree on where the
    // string ends.
    let mut delimiter_stack: Vec<(u8, ())> = vec![];

    let mut consecutive_backslashes: usize = 0;
    let mut literal_paren_depth: usize = 0;

    let mut b = start;

    while b != end {
        let current_byte = contents[b - start];

        if mode == InterpolationMode::String {
            let preceding_consecutive_backslashes = consecutive_backslashes;

            let is_backslash = current_byte == b'\\';
            consecutive_backslashes = if is_backslash {
                preceding_consecutive_backslashes + 1
            } else {
                0
            };

            // `b < token_start` is the `)` that just closed a subexpression.
            if double_quote && b >= token_start {
                let escaped = !preceding_consecutive_backslashes.is_multiple_of(2);
                match current_byte {
                    b'(' if escaped => literal_paren_depth += 1,
                    b')' if literal_paren_depth > 0 => literal_paren_depth -= 1,
                    b')' if !escaped => working_set.error(ParseError::LabeledErrorWithHelp {
                        error: "Unescaped `)` in interpolated string".into(),
                        label: "this `)` does not close a subexpression".into(),
                        help: "To use a literal `)`, escape it as `\\)`.".into(),
                        span: Span::new(b, b + 1),
                    }),
                    _ => {}
                }
            }

            if current_byte == b'('
                && (!double_quote || preceding_consecutive_backslashes.is_multiple_of(2))
            {
                mode = InterpolationMode::Expression;
                if token_start < b {
                    let span = Span::new(token_start, b);
                    let str_contents = working_set.get_span_contents(span);

                    let (str_contents, err) = if double_quote {
                        unescape_string(str_contents, span)
                    } else {
                        (str_contents.to_vec(), None)
                    };
                    if let Some(err) = err {
                        working_set.error(err);
                    }

                    output.push(Expression::new(
                        working_set,
                        Expr::String(String::from_utf8_lossy(&str_contents).to_string()),
                        span,
                        Type::String,
                    ));
                    token_start = b;
                }
            }
        }

        if mode == InterpolationMode::Expression {
            if interp_subexpr_step(&mut delimiter_stack, current_byte, ()) && b + 1 < end {
                // Escape inside a nested double-quoted string: skip the
                // escaped byte too, so `\"` does not close the string.
                b += 2;
                continue;
            }
            if current_byte == b')' && delimiter_stack.is_empty() {
                mode = InterpolationMode::String;

                if token_start < b {
                    let span = Span::new(token_start, b + 1);

                    let expr = parse_full_cell_path(working_set, None, span, None);
                    output.push(expr);
                }

                token_start = b + 1;
                continue;
            }
        }
        b += 1;
    }

    match mode {
        InterpolationMode::String => {
            if token_start < end {
                let span = Span::new(token_start, end);
                let str_contents = working_set.get_span_contents(span);

                let (str_contents, err) = if double_quote {
                    unescape_string(str_contents, span)
                } else {
                    (str_contents.to_vec(), None)
                };
                if let Some(err) = err {
                    working_set.error(err);
                }

                output.push(Expression::new(
                    working_set,
                    Expr::String(String::from_utf8_lossy(&str_contents).to_string()),
                    span,
                    Type::String,
                ));
            }
        }
        InterpolationMode::Expression => {
            if token_start < end {
                let span = Span::new(token_start, end);
                let expr = parse_full_cell_path(working_set, None, span, None);
                output.push(expr);
            }
        }
    }

    Expression::new(
        working_set,
        Expr::StringInterpolation(output),
        span,
        Type::String,
    )
}

pub fn parse_variable_expr(
    working_set: &mut StateWorkingSet,
    span: Span,
    input_type: Option<&Type>,
) -> Expression {
    let contents = working_set.get_span_contents(span);

    if contents == b"$nu" {
        return Expression::new(
            working_set,
            Expr::Var(nu_protocol::NU_VARIABLE_ID),
            span,
            Type::Any,
        );
    } else if contents == b"$in" {
        return Expression::new(
            working_set,
            Expr::Var(nu_protocol::IN_VARIABLE_ID),
            span,
            input_type.cloned().unwrap_or(Type::Any),
        );
    } else if contents == b"$env" {
        return Expression::new(
            working_set,
            Expr::Var(nu_protocol::ENV_VARIABLE_ID),
            span,
            Type::Any,
        );
    } else if contents.strip_prefix(b"$") == Some(nu_protocol::LAST_RESULT_VAR_NAME.as_bytes()) {
        // Interactive last-result special (`LAST_VARIABLE_ID`). The name is reserved
        // (see `RESERVED_VARIABLE_NAMES`); rename site-wide via `LAST_RESULT_VAR_NAME`.
        return Expression::new(
            working_set,
            Expr::Var(nu_protocol::LAST_VARIABLE_ID),
            span,
            Type::Any,
        );
    }

    let name = if contents.starts_with(b"$") {
        String::from_utf8_lossy(&contents[1..]).to_string()
    } else {
        String::from_utf8_lossy(contents).to_string()
    };

    let bytes = working_set.get_span_contents(span);
    let suggestion = |working_set: &StateWorkingSet<'_>| {
        DidYouMean::new(
            &working_set.list_variables(),
            working_set.get_span_contents(span),
        )
    };

    // Bare `$` (often from `$ env` with a space) is a very common config typo.
    if bytes == b"$" {
        working_set.error(ParseError::LabeledErrorWithHelp {
            error: "Incomplete variable".into(),
            label: "expected a variable name after `$`".into(),
            help: "Variable names must be attached to `$` with no space (e.g. `$env`, `$in`). \
                   Did you mean `$env`?"
                .into(),
            span,
        });
        return garbage(working_set, span);
    }

    if !is_variable(bytes) {
        working_set.error(ParseError::ExpectedWithDidYouMean(
            "valid variable name",
            suggestion(working_set),
            span,
        ));
        garbage(working_set, span)
    } else if let Some(id) = working_set
        .find_variable(bytes)
        .or_else(|| working_set.importer_variable(name.as_bytes(), span))
    {
        Expression::new(
            working_set,
            Expr::Var(id),
            span,
            working_set.get_variable(id).ty.clone(),
        )
    } else if working_set.get_env_var(&name).is_some() {
        working_set.error(ParseError::EnvVarNotVar(name, span));
        garbage(working_set, span)
    } else {
        working_set.error(ParseError::VariableNotFound(suggestion(working_set), span));
        garbage(working_set, span)
    }
}

pub fn parse_cell_path(
    working_set: &mut StateWorkingSet,
    tokens: impl Iterator<Item = Token>,
    expect_dot: bool,
) -> Vec<PathMember> {
    enum TokenType {
        Dot,              // .
        DotOrSign,        // . or ? or !
        DotOrExclamation, // . or !
        DotOrQuestion,    // . or ?
        PathMember,       // an int or string, like `1` or `foo`
    }

    enum ModifyMember {
        No,
        Optional,
        Insensitive,
    }

    impl TokenType {
        fn expect(&mut self, byte: u8) -> Result<ModifyMember, &'static str> {
            match (&*self, byte) {
                (Self::PathMember, _) => {
                    *self = Self::DotOrSign;
                    Ok(ModifyMember::No)
                }
                (
                    Self::Dot | Self::DotOrSign | Self::DotOrExclamation | Self::DotOrQuestion,
                    b'.',
                ) => {
                    *self = Self::PathMember;
                    Ok(ModifyMember::No)
                }
                (Self::DotOrSign, b'!') => {
                    *self = Self::DotOrQuestion;
                    Ok(ModifyMember::Insensitive)
                }
                (Self::DotOrSign, b'?') => {
                    *self = Self::DotOrExclamation;
                    Ok(ModifyMember::Optional)
                }
                (Self::DotOrSign, _) => Err(". or ! or ?"),
                (Self::DotOrExclamation, b'!') => {
                    *self = Self::Dot;
                    Ok(ModifyMember::Insensitive)
                }
                (Self::DotOrExclamation, _) => Err(". or !"),
                (Self::DotOrQuestion, b'?') => {
                    *self = Self::Dot;
                    Ok(ModifyMember::Optional)
                }
                (Self::DotOrQuestion, _) => Err(". or ?"),
                (Self::Dot, _) => Err("."),
            }
        }
    }

    // Parsing a cell path is essentially a state machine, and this is the state
    let mut expected_token = if expect_dot {
        TokenType::Dot
    } else {
        TokenType::PathMember
    };

    let mut tail = vec![];

    for path_element in tokens {
        let bytes = working_set.get_span_contents(path_element.span);

        // both parse_int and parse_string require their source to be non-empty
        // all cases where `bytes` is empty is an error
        let Some((&first, rest)) = bytes.split_first() else {
            working_set.error(ParseError::Expected("string", path_element.span));
            return tail;
        };
        let single_char = rest.is_empty();

        if let TokenType::PathMember = expected_token {
            let starting_error_count = working_set.parse_errors.len();

            let expr = parse_int(working_set, path_element.span);
            working_set.parse_errors.truncate(starting_error_count);

            match expr {
                Expression {
                    expr: Expr::Int(val),
                    span,
                    ..
                } => {
                    if val < 0 {
                        working_set.error(ParseError::InvalidLiteral(
                            "negative index is not supported".into(),
                            "cell path".into(),
                            span,
                        ));
                        return tail;
                    }
                    tail.push(PathMember::Int {
                        val: val as usize,
                        span,
                        optional: false,
                    })
                }
                _ => {
                    let result = parse_string(working_set, path_element.span);
                    match result {
                        Expression {
                            expr: Expr::String(string),
                            span,
                            ..
                        } => {
                            tail.push(PathMember::String {
                                val: string,
                                span,
                                optional: false,
                                casing: Casing::Sensitive,
                            });
                        }
                        _ => {
                            working_set.error(ParseError::Expected("string", path_element.span));
                            return tail;
                        }
                    }
                }
            }
            expected_token = TokenType::DotOrSign;
        } else {
            match expected_token.expect(if single_char { first } else { b' ' }) {
                Ok(modify) => {
                    if let Some(last) = tail.last_mut() {
                        match modify {
                            ModifyMember::No => {}
                            ModifyMember::Optional => last.make_optional(),
                            ModifyMember::Insensitive => last.make_insensitive(),
                        }
                    };
                }
                Err(expected) => {
                    working_set.error(ParseError::Expected(expected, path_element.span));
                    return tail;
                }
            }
        }
    }

    tail
}

pub fn parse_simple_cell_path(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let (tokens, err) = lex_span(
        working_set,
        span,
        &[b'\n', b'\r'],
        &[b'.', b'?', b'!'],
        true,
    );
    if let Some(err) = err {
        working_set.error(err)
    }

    let tokens = tokens.into_iter().peekable();

    let cell_path = parse_cell_path(working_set, tokens, false);

    Expression::new(
        working_set,
        Expr::CellPath(CellPath { members: cell_path }),
        span,
        Type::CellPath,
    )
}

pub fn parse_full_cell_path(
    working_set: &mut StateWorkingSet,
    implicit_head: Option<VarId>,
    span: Span,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: full cell path");
    let full_cell_span = span;
    let (tokens, err) = lex_span(
        working_set,
        span,
        &[b'\n', b'\r'],
        &[b'.', b'?', b'!'],
        true,
    );
    if let Some(err) = err {
        working_set.error(err)
    }

    let mut tokens = tokens.into_iter().peekable();
    if let Some(head) = tokens.peek() {
        let bytes = working_set.get_span_contents(head.span);
        let (head, expect_dot) = if bytes.starts_with(b"(") {
            trace!("parsing: paren-head of full cell path");

            let head_span = head.span;
            let mut start = head.span.start;
            let mut end = head.span.end;
            let mut is_closed = true;

            if bytes.starts_with(b"(") {
                start += 1;
            }
            if bytes.ends_with(b")") {
                end -= 1;
            } else {
                let open = Span::new(
                    head_span.start,
                    head_span.start.saturating_add(1).min(head_span.end),
                );
                working_set.error(ParseError::unclosed(")", open, Span::new(end, end)));
                is_closed = false;
            }

            let span = Span::new(start, end);

            let (output, err) = lex_span(working_set, span, &[b'\n', b'\r'], &[], true);
            if let Some(err) = err {
                working_set.error(err)
            }

            // Creating a Type scope to parse the new block. This will keep track of
            // the previous input type found in that block
            let output = parse_block(working_set, &output, span, is_closed, true, None);

            let ty = output.output_type();

            let block_id = working_set.add_block(Arc::new(output));
            tokens.next();

            (
                Expression::new(working_set, Expr::Subexpression(block_id), head_span, ty),
                true,
            )
        } else if bytes.starts_with(b"[") {
            trace!("parsing: table head of full cell path");

            let output = parse_table_expression(working_set, head.span, &SyntaxShape::Any);

            tokens.next();

            (output, true)
        } else if bytes.starts_with(b"{") {
            trace!("parsing: record head of full cell path");
            let output = parse_record(working_set, head.span);

            tokens.next();

            (output, true)
        } else if bytes.starts_with(b"$") {
            trace!("parsing: $variable head of full cell path");

            let out = parse_variable_expr(working_set, head.span, input_type);

            tokens.next();

            (out, true)
        } else if let Some(var_id) = implicit_head {
            trace!("parsing: implicit head of full cell path");
            (
                Expression::new(working_set, Expr::Var(var_id), head.span, Type::Any),
                false,
            )
        } else {
            working_set.error(ParseError::Mismatch(
                "variable or subexpression".into(),
                String::from_utf8_lossy(bytes).to_string(),
                span,
            ));
            return garbage(working_set, span);
        };

        let tail = parse_cell_path(working_set, tokens, expect_dot);
        let ty = if !tail.is_empty() {
            if nu_experimental::CELL_PATH_TYPES.get() {
                let ty = head
                    .ty
                    .follow_cell_path(&tail)
                    .map(|ty| ty.into_owned())
                    .unwrap_or(Type::Any);
                // A missing optional member (`$list.5?`) makes the whole path `null`. Rows missing
                // a projected column (`$table.a?`) give `null` items instead; that isn't modeled.
                if tail.iter().any(PathMember::is_optional) {
                    ty.union(Type::Nothing)
                } else {
                    ty
                }
            } else {
                Type::Any
            }
        } else {
            head.ty.clone()
        };

        Expression::new(
            working_set,
            Expr::FullCellPath(Box::new(FullCellPath { head, tail })),
            full_cell_span,
            ty,
        )
    } else {
        garbage(working_set, span)
    }
}

enum PathLikeKind {
    Directory,
    Filepath,
    Glob,
}

impl PathLikeKind {
    /// Returns the name used for trace logging during parsing.
    fn trace_name(&self) -> &'static str {
        match self {
            PathLikeKind::Directory => "directory",
            PathLikeKind::Filepath => "filepath",
            PathLikeKind::Glob => "glob pattern",
        }
    }

    /// Returns the error message displayed when parsing fails.
    fn error_msg(&self) -> &'static str {
        match self {
            PathLikeKind::Directory => "directory",
            PathLikeKind::Filepath => "filepath",
            PathLikeKind::Glob => "glob pattern string",
        }
    }

    /// Constructs the appropriate `Expr` and its corresponding `Type` for a simple (non-interpolated) path.
    fn to_expr(&self, token: String, quoted: bool) -> (Expr, Type) {
        match self {
            PathLikeKind::Directory => (Expr::Directory(token, quoted), Type::String),
            PathLikeKind::Filepath => (Expr::Filepath(token, quoted), Type::String),
            PathLikeKind::Glob => (Expr::GlobPattern(token, quoted), Type::Glob),
        }
    }

    /// Constructs the appropriate interpolation `Expr` for a path containing subexpressions.
    fn to_interpolation_expr(&self, exprs: Vec<Expression>, quoted: bool) -> Expr {
        match self {
            PathLikeKind::Directory | PathLikeKind::Filepath => Expr::StringInterpolation(exprs),
            PathLikeKind::Glob => Expr::GlobInterpolation(exprs, quoted),
        }
    }
}

/// Common helper for parsing path-like expressions (filepath, directory, glob pattern).
///
/// This function consolidates the repetitive logic for parsing path types, including:
/// - Bare word interpolation detection
/// - Escape sequence processing
/// - Quote state tracking
/// - Error handling
///
/// # Arguments
///
/// * `working_set` - The current parser state
/// * `span` - The source span of the expression
/// * `kind` - The kind of path-like expression to parse
fn parse_path_like(
    working_set: &mut StateWorkingSet,
    span: Span,
    kind: PathLikeKind,
) -> Expression {
    let bytes = working_set.get_span_contents(span);
    let quoted = is_quoted(bytes);
    trace!("parsing: {}", kind.trace_name());

    // Check for bare word interpolation
    if is_bare_string_interpolation(bytes) {
        let interpolation_expr = parse_string_interpolation(working_set, span);

        // Convert StringInterpolation to the appropriate interpolation type
        if let Expr::StringInterpolation(exprs) = interpolation_expr.expr {
            return Expression::new(
                working_set,
                kind.to_interpolation_expr(exprs, quoted),
                span,
                interpolation_expr.ty.clone(),
            );
        }

        return interpolation_expr;
    }

    let (token, err) = unescape_unquote_string(bytes, span);
    let is_quoted_internal = is_quoted(bytes);

    if err.is_none() {
        trace!("-- found {token}");

        let (expr, ty) = kind.to_expr(token, is_quoted_internal);

        Expression::new(working_set, expr, span, ty)
    } else {
        working_set.error(ParseError::Expected(kind.error_msg(), span));

        garbage(working_set, span)
    }
}

fn is_bare_string_interpolation(bytes: &[u8]) -> bool {
    match bytes {
        [] => false,
        [b'\'' | b'"' | b'`', ..] => false,
        _ => bytes.contains(&b'('),
    }
}

pub fn parse_directory(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    parse_path_like(working_set, span, PathLikeKind::Directory)
}

pub fn parse_filepath(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    parse_path_like(working_set, span, PathLikeKind::Filepath)
}

/// Whether `bytes` is written like a date literal: `YYYY-MM-DD`, alone, followed by `T` or `t`
/// and a time that starts `HH:MM`, or followed by a time zone in brackets (`[America/New_York]`,
/// as [`has_zone_annotation`] tells). Any other text after the date (`2023-02-29.log`,
/// `2024-01-15T10-30-00.log`, the glob `2025-03-29[a-z]`) makes the word a bare string. jiff
/// also reads times without the colon or the minutes (`2024-01-15T1030`, `2024-01-15T10`), which
/// name files more often than dates, so those stay strings too.
fn has_date_literal_shape(bytes: &[u8]) -> bool {
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
    };
    let date_shape = digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10);
    let time_follows = match bytes.get(10) {
        None => true,
        Some(b'T' | b't') => digits(11..13) && bytes.get(13) == Some(&b':') && digits(14..16),
        Some(b'[') => bytes.ends_with(b"]") && has_zone_annotation(bytes),
        Some(_) => false,
    };
    date_shape && time_follows
}

/// Whether the first `[...]` in `bytes` holds text written like a time zone: a name with a `/`
/// (`America/New_York`, or a misspelling of one), a name the time zone database has (`UTC`), or
/// an offset (`+05:30`), with or without RFC 9557's critical flag `!`. Other text in brackets
/// (`2025-03-29[ab]`, `2025-03-29[a-z]`) is a glob, so the word stays a string.
fn has_zone_annotation(bytes: &[u8]) -> bool {
    let Some(start) = bytes.iter().position(|&b| b == b'[') else {
        return false;
    };
    let inside = &bytes[start + 1..];
    let Some(end) = inside.iter().position(|&b| b == b']') else {
        return false;
    };
    let name = &inside[..end];
    let name = name.strip_prefix(b"!").unwrap_or(name);
    match name {
        [b'+' | b'-', hours @ ..] => hours.len() >= 2 && hours[..2].iter().all(u8::is_ascii_digit),
        _ => {
            name.contains(&b'/')
                || str::from_utf8(name)
                    .ok()
                    .and_then(nu_protocol::time_zone_named)
                    .is_some()
        }
    }
}

/// Whether `bytes` is written like a date literal (see [`has_date_literal_shape`]) but names a
/// day that doesn't exist (`2023-02-29`, `2023-13-01`). A real day with a time that isn't a
/// valid one (`2024-01-15T25:00`) is a bare string.
fn is_invalid_date_literal(bytes: &[u8]) -> bool {
    has_date_literal_shape(bytes)
        && str::from_utf8(&bytes[..10])
            .ok()
            .and_then(|date| jiff::civil::Date::strptime("%Y-%m-%d", date).ok())
            .is_none()
}

pub fn parse_datetime(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: datetime");

    let bytes = working_set.get_span_contents(span);

    if !has_date_literal_shape(bytes) {
        working_set.error(ParseError::Expected("datetime", span));
        return garbage(working_set, span);
    }

    let token = String::from_utf8_lossy(bytes).to_string();

    // A time zone in brackets: `2025-03-29[America/New_York]` is midnight in the zone,
    // `...T12:33[America/New_York]` a wall-clock time there, and with an offset
    // (`...T12:33-04:00[America/New_York]`) the offset must be the zone's. Brackets that don't
    // hold a zone (`...T12:33[ab]`) fall through to the checks below, which make a string.
    if token.ends_with(']') && has_zone_annotation(token.as_bytes()) {
        match nu_protocol::DateTime::parse_rfc9557(&token) {
            Ok(datetime) => {
                return Expression::new(working_set, Expr::DateTime(datetime), span, Type::Date);
            }
            Err(
                error @ (DateParseError::UnknownTimeZone(_) | DateParseError::ZoneOffsetMismatch),
            ) => {
                working_set.error(ParseError::InvalidLiteral(
                    error.to_string(),
                    "datetime".into(),
                    span,
                ));
                return garbage(working_set, span);
            }
            // Not a date with a zone after all; the checks below decide what it is.
            Err(_) => {}
        }
    }

    if let Ok(datetime) = nu_protocol::DateTime::parse_rfc3339(&token) {
        return Expression::new(working_set, Expr::DateTime(datetime), span, Type::Date);
    }

    // Just the date
    let just_date = token.clone() + "T00:00:00+00:00";
    if let Ok(datetime) = nu_protocol::DateTime::parse_rfc3339(&just_date) {
        return Expression::new(working_set, Expr::DateTime(datetime), span, Type::Date);
    }

    // Date and time, assume UTC
    let datetime = token + "+00:00";
    if let Ok(datetime) = nu_protocol::DateTime::parse_rfc3339(&datetime) {
        return Expression::new(working_set, Expr::DateTime(datetime), span, Type::Date);
    }

    // A token written like a date that isn't a real day (`2023-02-29`) is a typo, not a bare
    // string, the same way `0xZZ` is a bad hex literal rather than a string.
    if is_invalid_date_literal(working_set.get_span_contents(span)) {
        working_set.error(ParseError::InvalidLiteral(
            "not a valid date".into(),
            "datetime".into(),
            span,
        ));
        return garbage(working_set, span);
    }

    working_set.error(ParseError::Expected("datetime", span));

    garbage(working_set, span)
}

/// Parse a duration type, eg '10day'
pub fn parse_duration(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: duration");

    let bytes = working_set.get_span_contents(span);

    match parse_unit_value(bytes, span, DURATION_UNIT_GROUPS, Type::Duration, |x| x) {
        Some(Ok(expr)) => {
            let span_id = working_set.add_span(span);
            expr.with_span_id(span_id)
        }
        Some(Err(mk_err_for)) => {
            working_set.error(mk_err_for("duration"));
            garbage(working_set, span)
        }
        None => {
            working_set.error(ParseError::Expected("duration with valid units", span));
            garbage(working_set, span)
        }
    }
}

/// Parse a unit type, eg '10kb'
pub fn parse_filesize(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: filesize");

    let bytes = working_set.get_span_contents(span);

    // The hex digit `b` might be mistaken for the unit `b` (`0x1b`, `-0x1b`), so rule hex out first.
    if matches!(bytes, [b'0', b'x', ..] | [b'-' | b'+', b'0', b'x', ..]) {
        working_set.error(ParseError::Expected("filesize with valid units", span));
        return garbage(working_set, span);
    }

    match parse_unit_value(bytes, span, FILESIZE_UNIT_GROUPS, Type::Filesize, |x| {
        x.to_ascii_uppercase()
    }) {
        Some(Ok(expr)) => {
            let span_id = working_set.add_span(span);
            expr.with_span_id(span_id)
        }
        Some(Err(mk_err_for)) => {
            working_set.error(mk_err_for("filesize"));
            garbage(working_set, span)
        }
        None => {
            working_set.error(ParseError::Expected("filesize with valid units", span));
            garbage(working_set, span)
        }
    }
}

type ParseUnitResult<'res> = Result<Expression, Box<dyn Fn(&'res str) -> ParseError>>;
type UnitGroup<'unit> = (Unit, &'unit str, Option<(Unit, i64)>);

pub fn parse_unit_value<'res>(
    bytes: &[u8],
    span: Span,
    unit_groups: &[UnitGroup],
    ty: Type,
    transform: fn(String) -> String,
) -> Option<ParseUnitResult<'res>> {
    // A unit value starts like a number: a digit, `.digit`, or a sign and a digit.
    if bytes.len() < 2
        || !(bytes[0].is_ascii_digit()
            || (matches!(bytes[0], b'.' | b'-' | b'+') && bytes[1].is_ascii_digit()))
    {
        return None;
    }

    // Bail if not UTF-8
    let value = transform(str::from_utf8(bytes).ok()?.into());

    if let Some((unit, name, convert)) = unit_groups.iter().find(|x| value.ends_with(x.1)) {
        let lhs_len = value.len() - name.len();
        let lhs = strip_underscores(&value.as_bytes()[..lhs_len]);
        let lhs_span = Span::new(span.start, span.start + lhs_len);
        let unit_span = Span::new(span.start + lhs_len, span.end);
        if lhs.ends_with('$') {
            // If `parse_unit_value` has higher precedence over `parse_range`,
            // a variable with the name of a unit could otherwise not be used as the end of a range.
            return None;
        }

        let (decimal_part, number_part) = modf(match lhs.parse::<f64>() {
            Ok(it) => it,
            Err(_) => {
                let mk_err = move |name| {
                    ParseError::LabeledError(
                        format!("{name} value must be a number"),
                        "not a number".into(),
                        lhs_span,
                    )
                };
                return Some(Err(Box::new(mk_err)));
            }
        });

        let unit = match convert {
            Some(convert_to) => convert_to.0,
            None => *unit,
        };

        // Store every filesize in bytes and every duration in nanoseconds, to minimize loss of
        // precision.
        let (base_unit, factor) = if ty == Type::Filesize {
            (Unit::Filesize(FilesizeUnit::B), unit_to_byte_factor(&unit)?)
        } else {
            (Unit::Nanosecond, unit_to_ns_factor(&unit)?)
        };

        // An integer is scaled exactly, so the largest value fits (`9223372036854775807ns`) and the
        // next one doesn't. A fraction is scaled as an `f64`, where `i64::MAX as f64` rounds up to
        // 2^63, which doesn't fit, so its upper bound is exclusive.
        let num = match lhs.parse::<i128>() {
            Ok(int) => {
                let scale =
                    i128::from(convert.map_or(1, |convert_to| convert_to.1)) * factor as i128;
                int.checked_mul(scale)
                    .and_then(|num| i64::try_from(num).ok())
            }
            Err(_) => {
                let num_float = match convert {
                    Some(convert_to) => {
                        (number_part * convert_to.1 as f64) + (decimal_part * convert_to.1 as f64)
                    }
                    None => number_part,
                } * factor;
                (i64::MIN as f64..i64::MAX as f64)
                    .contains(&num_float)
                    .then_some(num_float as i64)
            }
        };
        let Some(num) = num else {
            let mk_err = move |name: &str| ParseError::LiteralTooLarge(name.into(), span);
            return Some(Err(Box::new(mk_err)));
        };

        trace!("-- found {num} {base_unit:?}");
        let value = ValueWithUnit {
            expr: Expression::new_unknown(Expr::Int(num), lhs_span, Type::Number),
            unit: Spanned {
                item: base_unit,
                span: unit_span,
            },
        };
        let expr = Expression::new_unknown(Expr::ValueWithUnit(Box::new(value)), span, ty);

        Some(Ok(expr))
    } else {
        None
    }
}

pub const FILESIZE_UNIT_GROUPS: &[UnitGroup] = &[
    (
        Unit::Filesize(FilesizeUnit::KB),
        "KB",
        Some((Unit::Filesize(FilesizeUnit::B), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::MB),
        "MB",
        Some((Unit::Filesize(FilesizeUnit::KB), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::GB),
        "GB",
        Some((Unit::Filesize(FilesizeUnit::MB), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::TB),
        "TB",
        Some((Unit::Filesize(FilesizeUnit::GB), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::PB),
        "PB",
        Some((Unit::Filesize(FilesizeUnit::TB), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::EB),
        "EB",
        Some((Unit::Filesize(FilesizeUnit::PB), 1000)),
    ),
    (
        Unit::Filesize(FilesizeUnit::KiB),
        "KIB",
        Some((Unit::Filesize(FilesizeUnit::B), 1024)),
    ),
    (
        Unit::Filesize(FilesizeUnit::MiB),
        "MIB",
        Some((Unit::Filesize(FilesizeUnit::KiB), 1024)),
    ),
    (
        Unit::Filesize(FilesizeUnit::GiB),
        "GIB",
        Some((Unit::Filesize(FilesizeUnit::MiB), 1024)),
    ),
    (
        Unit::Filesize(FilesizeUnit::TiB),
        "TIB",
        Some((Unit::Filesize(FilesizeUnit::GiB), 1024)),
    ),
    (
        Unit::Filesize(FilesizeUnit::PiB),
        "PIB",
        Some((Unit::Filesize(FilesizeUnit::TiB), 1024)),
    ),
    (
        Unit::Filesize(FilesizeUnit::EiB),
        "EIB",
        Some((Unit::Filesize(FilesizeUnit::PiB), 1024)),
    ),
    (Unit::Filesize(FilesizeUnit::B), "B", None),
];

pub const DURATION_UNIT_GROUPS: &[UnitGroup] = &[
    (Unit::Nanosecond, "ns", None),
    // todo start adding aliases for duration units here
    (Unit::Microsecond, "us", Some((Unit::Nanosecond, 1000))),
    (
        // µ Micro Sign
        Unit::Microsecond,
        "\u{00B5}s",
        Some((Unit::Nanosecond, 1000)),
    ),
    (
        // μ Greek small letter Mu
        Unit::Microsecond,
        "\u{03BC}s",
        Some((Unit::Nanosecond, 1000)),
    ),
    (Unit::Millisecond, "ms", Some((Unit::Microsecond, 1000))),
    (Unit::Second, "sec", Some((Unit::Millisecond, 1000))),
    (Unit::Minute, "min", Some((Unit::Second, 60))),
    (Unit::Hour, "hr", Some((Unit::Minute, 60))),
    (Unit::Day, "day", Some((Unit::Minute, 1440))),
    (Unit::Week, "wk", Some((Unit::Day, 7))),
];

fn unit_to_ns_factor(unit: &Unit) -> Option<f64> {
    match unit {
        Unit::Nanosecond => Some(1.0),
        Unit::Microsecond => Some(1_000.0),
        Unit::Millisecond => Some(1_000_000.0),
        Unit::Second => Some(1_000_000_000.0),
        Unit::Minute => Some(60.0 * 1_000_000_000.0),
        Unit::Hour => Some(60.0 * 60.0 * 1_000_000_000.0),
        Unit::Day => Some(24.0 * 60.0 * 60.0 * 1_000_000_000.0),
        Unit::Week => Some(7.0 * 24.0 * 60.0 * 60.0 * 1_000_000_000.0),
        _ => None,
    }
}

fn unit_to_byte_factor(unit: &Unit) -> Option<f64> {
    match unit {
        Unit::Filesize(FilesizeUnit::B) => Some(1.0),
        Unit::Filesize(FilesizeUnit::KB) => Some(1_000.0),
        Unit::Filesize(FilesizeUnit::MB) => Some(1_000_000.0),
        Unit::Filesize(FilesizeUnit::GB) => Some(1_000_000_000.0),
        Unit::Filesize(FilesizeUnit::TB) => Some(1_000_000_000_000.0),
        Unit::Filesize(FilesizeUnit::PB) => Some(1_000_000_000_000_000.0),
        Unit::Filesize(FilesizeUnit::EB) => Some(1_000_000_000_000_000_000.0),
        Unit::Filesize(FilesizeUnit::KiB) => Some(1024.0),
        Unit::Filesize(FilesizeUnit::MiB) => Some(1024.0 * 1024.0),
        Unit::Filesize(FilesizeUnit::GiB) => Some(1024.0 * 1024.0 * 1024.0),
        Unit::Filesize(FilesizeUnit::TiB) => Some(1024.0 * 1024.0 * 1024.0 * 1024.0),
        Unit::Filesize(FilesizeUnit::PiB) => Some(1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0),
        Unit::Filesize(FilesizeUnit::EiB) => {
            Some(1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0)
        }
        _ => None,
    }
}

// Borrowed from libm at https://github.com/rust-lang/libm/blob/master/src/math/modf.rs
fn modf(x: f64) -> (f64, f64) {
    let rv2: f64;
    let mut u = x.to_bits();
    let e = (((u >> 52) & 0x7ff) as i32) - 0x3ff;

    /* no fractional part */
    if e >= 52 {
        rv2 = x;
        if e == 0x400 && (u << 12) != 0 {
            /* nan */
            return (x, rv2);
        }
        u &= 1 << 63;
        return (f64::from_bits(u), rv2);
    }

    /* no integral part*/
    if e < 0 {
        u &= 1 << 63;
        rv2 = f64::from_bits(u);
        return (x, rv2);
    }

    let mask = ((!0) >> 12) >> e;
    if (u & mask) == 0 {
        rv2 = x;
        u &= 1 << 63;
        return (f64::from_bits(u), rv2);
    }
    u &= !mask;
    rv2 = f64::from_bits(u);
    (x - rv2, rv2)
}

pub fn parse_glob_pattern(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    parse_path_like(working_set, span, PathLikeKind::Glob)
}

fn parse_hex_escape(bytes: &[u8], start_idx: usize, span: Span) -> Result<(u8, usize), ParseError> {
    let hex_digits = bytes.get(start_idx + 1..start_idx + 3).ok_or_else(|| {
        ParseError::InvalidLiteral(
            "incomplete hex escape '\\xHH', expected 2 hex digits".into(),
            "string".into(),
            Span::new(span.start + start_idx, span.end),
        )
    })?;
    if !hex_digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(ParseError::InvalidLiteral(
            "invalid hex escape '\\xHH', expected exactly 2 hex digits".into(),
            "string".into(),
            Span::new(span.start + start_idx, span.end),
        ));
    }
    str::from_utf8(hex_digits)
        .ok()
        .and_then(|s| u8::from_str_radix(s, 0x10).ok())
        .map(|byte_val| (byte_val, start_idx + 3))
        .ok_or_else(|| {
            ParseError::InvalidLiteral(
                "invalid hex escape '\\xHH'".into(),
                "string".into(),
                Span::new(span.start + start_idx, span.end),
            )
        })
}

fn parse_unicode_escape(
    bytes: &[u8],
    start_idx: usize,
    span: Span,
) -> Result<(char, usize), ParseError> {
    let mut slice = &bytes[(start_idx + 1)..];
    let mut current_idx = start_idx + 1;

    // NOTE: this is a more defensive approach meant to avoid reading too much, but requires
    //       changing error messages
    // read no more than 8 bytes "{xxxxxx}"
    // slice = &slice[..(8.min(slice.len()))];

    slice = slice.strip_prefix(b"{").ok_or_else(|| {
        ParseError::InvalidLiteral(
            "invalid unicode escape '\\u{...}', must be 1-6 hex digits, max codepoint 0x10FFFF"
                .into(),
            "string".into(),
            Span::new(span.start + start_idx, span.end),
        )
    })?;
    current_idx += 1;

    let end = slice.iter().position(|b| *b == b'}').ok_or_else(|| {
        ParseError::InvalidLiteral(
            "incomplete unicode escape '\\u{...}', missing closing '}'".into(),
            "string".into(),
            Span::new(span.start + start_idx, span.end),
        )
    })?;
    let digits = &slice[..end];
    current_idx += end; // the digits
    current_idx += 1; // closing brace
    let current_idx = current_idx;

    let ch = Some(digits)
        .filter(|b| (1..=6).contains(&b.len()))
        .and_then(|b| str::from_utf8(b).ok())
        .and_then(|s| u32::from_str_radix(s, 0x10).ok())
        .and_then(char::from_u32)
        .ok_or_else(|| {
            ParseError::InvalidLiteral(
                "invalid unicode escape '\\u{...}', must be 1-6 hex digits, max codepoint 0x10FFFF"
                    .into(),
                "string".into(),
                Span::new(span.start + start_idx, span.end),
            )
        })?;

    Ok((ch, current_idx))
}

pub fn unescape_string(bytes: &[u8], span: Span) -> (Vec<u8>, Option<ParseError>) {
    let mut output = Vec::new();
    let mut error = None;

    let mut idx = 0;

    if !bytes.contains(&b'\\') {
        return (bytes.to_vec(), None);
    }

    'us_loop: while idx < bytes.len() {
        if bytes[idx] == b'\\' {
            // We're in an escape
            idx += 1;

            match bytes.get(idx) {
                Some(b'"') => {
                    output.push(b'"');
                    idx += 1;
                }
                Some(b'\'') => {
                    output.push(b'\'');
                    idx += 1;
                }
                Some(b'\\') => {
                    output.push(b'\\');
                    idx += 1;
                }
                Some(b'/') => {
                    output.push(b'/');
                    idx += 1;
                }
                Some(b'(') => {
                    output.push(b'(');
                    idx += 1;
                }
                Some(b')') => {
                    output.push(b')');
                    idx += 1;
                }
                Some(b'{') => {
                    output.push(b'{');
                    idx += 1;
                }
                Some(b'}') => {
                    output.push(b'}');
                    idx += 1;
                }
                Some(b'$') => {
                    output.push(b'$');
                    idx += 1;
                }
                Some(b'^') => {
                    output.push(b'^');
                    idx += 1;
                }
                Some(b'#') => {
                    output.push(b'#');
                    idx += 1;
                }
                Some(b'|') => {
                    output.push(b'|');
                    idx += 1;
                }
                Some(b'~') => {
                    output.push(b'~');
                    idx += 1;
                }
                Some(b' ') => {
                    // Terminals (macOS Terminal, iTerm2, Ghostty) escape spaces in
                    // dropped paths. A space needs no escaping inside quotes, so
                    // accept it as itself.
                    output.push(b' ');
                    idx += 1;
                }
                Some(b'a') => {
                    output.push(0x7);
                    idx += 1;
                }
                Some(b'b') => {
                    output.push(0x8);
                    idx += 1;
                }
                Some(b'e') => {
                    output.push(0x1b);
                    idx += 1;
                }
                Some(b'f') => {
                    output.push(0xc);
                    idx += 1;
                }
                Some(b'n') => {
                    output.push(b'\n');
                    idx += 1;
                }
                Some(b'r') => {
                    output.push(b'\r');
                    idx += 1;
                }
                Some(b't') => {
                    output.push(b'\t');
                    idx += 1;
                }
                Some(b'0') => {
                    output.push(b'\0');
                    idx += 1;
                }
                Some(b'x') => {
                    // Hex escape: \xHH (exactly 2 hex digits)
                    match parse_hex_escape(bytes, idx, span) {
                        Ok((byte_val, new_idx)) => {
                            output.push(byte_val);
                            idx = new_idx;
                        }
                        Err(err) => {
                            error = error.or(Some(err));
                            break 'us_loop;
                        }
                    }
                }
                Some(b'u') => {
                    // Unicode escape: \u{XXXXXX} (1-6 hex digits, max 0x10FFFF)
                    match parse_unicode_escape(bytes, idx, span) {
                        Ok((ch, new_idx)) => {
                            let mut ch_buf = [0u8; 4];
                            output.extend(ch.encode_utf8(&mut ch_buf).as_bytes());
                            idx = new_idx;
                        }
                        Err(err) => {
                            error = error.or(Some(err));
                            break 'us_loop;
                        }
                    }
                }

                Some(other) => {
                    error = error.or(Some(ParseError::InvalidLiteral(
                        format!("unrecognized escape sequence '\\{}'", *other as char),
                        "string".into(),
                        Span::new(span.start + idx, span.end),
                    )));
                    break 'us_loop;
                }
                None => {
                    error = error.or(Some(ParseError::InvalidLiteral(
                        "incomplete escape sequence after '\\'".into(),
                        "string".into(),
                        Span::new(span.end.saturating_sub(1), span.end),
                    )));
                    break 'us_loop;
                }
            }
        } else {
            output.push(bytes[idx]);
            idx += 1;
        }
    }

    (output, error)
}

pub fn unescape_unquote_string(bytes: &[u8], span: Span) -> (String, Option<ParseError>) {
    if bytes.starts_with(b"\"") {
        // Needs unescaping
        let quoted = trim_quotes(bytes);

        let (unescaped, err) = unescape_string(quoted, span);

        match String::from_utf8(unescaped) {
            Ok(token) => (token, err),
            // The source text is UTF-8, so the bytes that aren't came from `\x` escapes.
            Err(_) if err.is_none() && str::from_utf8(quoted).is_ok() => (
                String::new(),
                Some(ParseError::InvalidLiteral(
                    "invalid UTF-8 from `\\x` escapes".into(),
                    "string".into(),
                    span,
                )),
            ),
            Err(_) => (
                String::new(),
                err.or(Some(ParseError::Expected("string", span))),
            ),
        }
    } else {
        let bytes = trim_quotes(bytes);

        if let Ok(token) = String::from_utf8(bytes.into()) {
            (token, None)
        } else {
            (String::new(), Some(ParseError::Expected("string", span)))
        }
    }
}

/// Reject a quoted string with text after its closing quote, such as `'a'b` or `'a'"b"`.
///
/// A quoted word runs from its opening quote to the last quote of the same kind in the word, and
/// quotes of that kind in between are part of the string: `"[{a: "b"}]"` is `[{a: "b"}]` and
/// `'a''b'` is `a''b`. Scripts rely on this for text such as JSON and HTML templates.
fn check_string_no_trailing_tokens(
    bytes: &[u8],
    span: Span,
    opening_quote_pos: usize,
    quote: u8,
) -> Result<(), ParseError> {
    let pos = bytes
        .iter()
        .rposition(|ch| *ch == quote)
        .expect("string begins with quote");
    if pos == bytes.len() - 1 {
        Ok(())
    } else if pos == opening_quote_pos {
        // this may look like an error, but it's not:
        // some code, like completions, requires allowing
        // unterminated strings at this stage.
        Ok(())
    } else {
        let span = Span::new(span.start + pos + 1, span.end);
        Err(ParseError::ExtraTokensAfterClosingDelimiter(span))
    }
}

pub fn parse_string(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: string");

    let bytes = working_set.get_span_contents(span);

    if bytes.is_empty() {
        working_set.error(ParseError::Expected("String", span));
        return Expression::garbage(working_set, span);
    }

    // Check for bare word interpolation
    if is_bare_string_interpolation(bytes) {
        return parse_string_interpolation(working_set, span);
    }

    // Check for unbalanced quotes:
    for quote in [b'\"', b'\''] {
        if bytes[0] == quote
            && let Err(err) = check_string_no_trailing_tokens(bytes, span, 0, quote)
        {
            working_set.error(err);
            return garbage(working_set, span);
        }
    }

    let (s, err) = unescape_unquote_string(bytes, span);
    if let Some(err) = err {
        working_set.error(err);
    }

    Expression::new(working_set, Expr::String(s), span, Type::String)
}

fn is_quoted(bytes: &[u8]) -> bool {
    matches!(bytes, [b'\'', .., b'\''] | [b'"', .., b'"'])
}

pub fn parse_string_strict(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    trace!("parsing: string, with required delimiters");

    let bytes = working_set.get_span_contents(span);

    // Check for unbalanced quotes:
    {
        let bytes = if bytes.starts_with(b"$") {
            &bytes[1..]
        } else {
            bytes
        };
        if bytes.starts_with(b"\"") && (bytes.len() == 1 || !bytes.ends_with(b"\"")) {
            let open = ParseError::opener_span(span, 1);
            working_set.error(ParseError::unclosed("\"", open, span));
            return garbage(working_set, span);
        }
        if bytes.starts_with(b"\'") && (bytes.len() == 1 || !bytes.ends_with(b"\'")) {
            let open = ParseError::opener_span(span, 1);
            working_set.error(ParseError::unclosed("\'", open, span));
            return garbage(working_set, span);
        }
        if bytes.starts_with(b"r#") && (bytes.len() == 1 || !bytes.ends_with(b"#")) {
            let open = ParseError::opener_span(span, 2);
            working_set.error(ParseError::unclosed("r#", open, span));
            return garbage(working_set, span);
        }
    }

    let (bytes, quoted) = if (bytes.starts_with(b"\"") && bytes.ends_with(b"\"") && bytes.len() > 1)
        || (bytes.starts_with(b"\'") && bytes.ends_with(b"\'") && bytes.len() > 1)
    {
        (&bytes[1..(bytes.len() - 1)], true)
    } else if (bytes.starts_with(b"$\"") && bytes.ends_with(b"\"") && bytes.len() > 2)
        || (bytes.starts_with(b"$\'") && bytes.ends_with(b"\'") && bytes.len() > 2)
    {
        (&bytes[2..(bytes.len() - 1)], true)
    } else {
        (bytes, false)
    };

    if let Ok(token) = String::from_utf8(bytes.into()) {
        trace!("-- found {token}");

        if quoted {
            Expression::new(working_set, Expr::String(token), span, Type::String)
        } else if token.contains(' ') {
            working_set.error(ParseError::Expected("string", span));

            garbage(working_set, span)
        } else {
            Expression::new(working_set, Expr::String(token), span, Type::String)
        }
    } else {
        working_set.error(ParseError::Expected("string", span));
        garbage(working_set, span)
    }
}

#[cfg(test)]
mod number_tests {
    use super::*;

    const TOKENS: &[&[u8]] = &[
        b"",
        b"_",
        b"___",
        b"1",
        b"-1",
        b"+1",
        b"+",
        b"-",
        b"1_000",
        b"_1",
        b"1_",
        b"0x_ff",
        b"_0xff",
        b"0_xff",
        b"0xZZ",
        b"0b102",
        b"0o8",
        b"0x",
        b"99999999999999999999",
        b"-9223372036854775808",
        b"abc",
        b"foo_bar",
        b"_foo",
        b"e5",
        b"1e5",
        b".5",
        b"5.",
        b"-.5e-3",
        b"inf",
        b"+inf",
        b"-Infinity",
        b"INFINITY",
        b"nan",
        b"NaN",
        b"-nan",
        b"i",
        b"n",
        b"infinite",
        b"\xc3\xa91",
        b"1\xc3\xa9",
        b"\xff1",
        b"1\xff",
        b"_\xff",
        b"$x",
        b"(1)",
        b"[1]",
        b"1kb",
        b"1sec",
        b"1..2",
    ];

    #[test]
    fn integers_read_as_before() {
        // Rejecting tokens by their first byte changes nothing: `read_int` gives what decoding them
        // gives, as integers were read before.
        for token in TOKENS {
            assert_eq!(
                read_int(token),
                decode_int(token),
                "{:?}",
                String::from_utf8_lossy(token)
            );
        }
    }

    #[test]
    fn floats_read_as_before() {
        // Special float names other than `inf`, `nan` and `NaN` are rejected on purpose; see
        // `special_float_names` below.
        let renamed = [&b"-Infinity"[..], b"INFINITY"];
        for token in TOKENS.iter().filter(|token| !renamed.contains(token)) {
            let before = strip_underscores(token).parse::<f64>().ok();
            let after = read_float(token);
            // Compare bit patterns so that NaN equals NaN.
            assert_eq!(
                after.map(f64::to_bits),
                before.map(f64::to_bits),
                "{:?}",
                String::from_utf8_lossy(token)
            );
        }
    }

    #[test]
    fn special_float_names() {
        for token in ["inf", "+inf", "-inf", "nan", "NaN", "-nan", "+NaN"] {
            assert!(read_float(token.as_bytes()).is_some(), "{token}");
        }
        for token in [
            "INF",
            "Inf",
            "NAN",
            "Nan",
            "infinity",
            "Infinity",
            "-INFINITY",
            // `_` separators belong in numbers, not in names.
            "i_n_f",
            "n_an",
            "_inf",
            "-_inf",
            "inf_",
        ] {
            assert_eq!(read_float(token.as_bytes()), None, "{token}");
        }
    }

    #[test]
    fn signed_radix_ints() {
        assert_eq!(decode_int(b"-0x10"), IntLiteral::Value(-16));
        assert_eq!(decode_int(b"+0b11"), IntLiteral::Value(3));
        assert_eq!(decode_int(b"-0o17"), IntLiteral::Value(-15));
        assert_eq!(
            decode_int(b"-0x8000000000000000"),
            IntLiteral::Value(i64::MIN)
        );
        assert_eq!(
            decode_int(b"-0x8000000000000001"),
            IntLiteral::OutOfRange { radix: 16 }
        );
        assert_eq!(
            decode_int(b"+0x7fffffffffffffff"),
            IntLiteral::Value(i64::MAX)
        );
        // A `+` makes the literal a positive number, which has to fit.
        assert_eq!(
            decode_int(b"+0x8000000000000000"),
            IntLiteral::OutOfRange { radix: 16 }
        );
        // Without a sign, 64-bit patterns still wrap to negative ints.
        assert_eq!(decode_int(b"0xffffffffffffffff"), IntLiteral::Value(-1));
    }

    #[test]
    fn out_of_range_ints() {
        assert_eq!(
            decode_int(b"9223372036854775807"),
            IntLiteral::Value(i64::MAX)
        );
        assert_eq!(
            decode_int(b"-9223372036854775808"),
            IntLiteral::Value(i64::MIN)
        );
        assert_eq!(
            decode_int(b"9223372036854775808"),
            IntLiteral::OutOfRange { radix: 10 }
        );
        assert_eq!(
            decode_int(b"-9223372036854775809"),
            IntLiteral::OutOfRange { radix: 10 }
        );
        assert_eq!(
            decode_int(b"0x10000000000000000"),
            IntLiteral::OutOfRange { radix: 16 }
        );
        assert_eq!(decode_int(b"0xZZ"), IntLiteral::InvalidDigits { radix: 16 });
        // Overflowing digits before a non-digit are not an out-of-range int.
        assert_eq!(decode_int(b"9223372036854775808.0"), IntLiteral::NotInt);
        assert_eq!(decode_int(b"99999999999999999999e3"), IntLiteral::NotInt);
        assert_eq!(
            decode_int(b"0x10000000000000000g"),
            IntLiteral::InvalidDigits { radix: 16 }
        );
    }
}
