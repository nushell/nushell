use crate::{
    lex::is_assignment_operator,
    lite_parser::LiteCommand,
    parse_helpers::{
        PERCENT_FORCED_BUILTIN_PARSER_INFO, extract_spread_list, extract_spread_record, garbage,
    },
    parse_literals::{BraceDispatch, BraceKind, classify_brace_expr, dispatch_brace_expr},
    parse_source::{add_script_arguments, find_dirs_var},
    parser::compile_block,
    type_check::type_compatible,
};
use log::trace;
use nu_engine::DIR_VAR_PARSER_INFO;
use nu_protocol::{
    DeclId, Flag, IntoSpanned, ParseError, ParseWarning, PositionalArg, ShellError, Signature,
    Span, Spanned, SyntaxShape, Type, TypeSet,
    ast::*,
    did_you_mean,
    engine::{CommandType, ExampleRecheck, StateWorkingSet, longest_decl_name},
    ir::LIST_SPREAD_HINT,
};
use std::{collections::HashMap, str, sync::Arc};

/// Return type of `check_call`
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CallKind {
    Help,
    Valid,
    Invalid,
}

/// A list whose items fit the parameter, which the spread operator passes one by one.
fn is_list_for_scalar(expected: &Type, found: &Type) -> bool {
    matches!(found, Type::List(item) if type_compatible(expected, item))
}

pub(crate) fn check_call(
    working_set: &mut StateWorkingSet,
    command: Span,
    sig: &Signature,
    call: &Call,
) -> CallKind {
    // Allow the call to pass if they pass in the help flag
    if call.named_iter().any(|(n, _, _)| n.item == "help") {
        return CallKind::Help;
    }

    // `positional_iter` stops at the first `...` spread (historically rest-only). Flag-record
    // spreads (`...{…}` / dual-purpose `...$flags`) do not consume positionals, so arguments
    // after them must still count toward required positionals.
    let has_spread = call
        .arguments
        .iter()
        .any(|arg| matches!(arg, Argument::Spread(_)));
    let positional_exprs: Vec<_> = if has_spread {
        call.arguments
            .iter()
            .filter_map(|arg| match arg {
                Argument::Positional(e) | Argument::Unknown(e) => Some(e),
                _ => None,
            })
            .collect()
    } else {
        call.positional_iter().collect()
    };

    if positional_exprs.len() < sig.required_positional.len() {
        let end_offset = positional_exprs
            .last()
            .map(|last| last.span.end)
            .unwrap_or(command.end);
        // Comparing the types of all signature positional arguments against the parsed
        // expressions found in the call. If one type is not found then it could be assumed
        // that positional argument is missing from the parsed call
        for argument in &sig.required_positional {
            let found = positional_exprs.iter().fold(false, |ac, expr| {
                if argument.shape.to_type() == expr.ty || argument.shape == SyntaxShape::Any {
                    true
                } else {
                    ac
                }
            });
            if !found {
                working_set.error(ParseError::MissingPositional(
                    argument.name.clone(),
                    Span::new(end_offset, end_offset),
                    sig.call_signature(),
                ));
                return CallKind::Invalid;
            }
        }

        let missing = &sig.required_positional[positional_exprs.len()];
        working_set.error(ParseError::MissingPositional(
            missing.name.clone(),
            Span::new(end_offset, end_offset),
            sig.call_signature(),
        ));
        return CallKind::Invalid;
    } else {
        // Spreads may supply required named flags at runtime (`...{flag: val}` / `...$flags`).
        // When any spread is present, skip parse-time MissingRequiredFlag and let runtime /
        // the command fail if a required flag is still missing. This also defers for pure
        // list rest spreads (slightly weaker diagnostics; acceptable for dual-purpose `...$x`).
        if !has_spread {
            for req_flag in sig.named.iter().filter(|x| x.required) {
                if call.named_iter().all(|(n, _, _)| n.item != req_flag.long) {
                    working_set.error(ParseError::MissingRequiredFlag(
                        req_flag.long.clone(),
                        command,
                    ));
                    return CallKind::Invalid;
                }
            }
        }
    }
    CallKind::Valid
}

fn parse_unknown_arg(
    working_set: &mut StateWorkingSet,
    span: Span,
    signature: &Signature,
) -> Expression {
    let shape = signature
        .rest_positional
        .as_ref()
        .map(|arg| arg.shape.clone())
        .unwrap_or(SyntaxShape::Any);

    // The argument goes to another program, which reads a leading `-` as a flag, so `-$x` and
    // `-(expr)` stay the strings they spell, as they do for `^cmd`, instead of negating.
    let shape = match (shape, working_set.get_span_contents(span)) {
        (SyntaxShape::Any, [b'-', b'$' | b'(', ..]) => SyntaxShape::String,
        (shape, _) => shape,
    };

    crate::parser::parse_value(working_set, span, &shape, None)
}

/// Whether `extern --strict` still forwards a flag its signature doesn't declare. `--help`
/// reaches every command, a flag spelled at run time (`-$x`, `--(expr)`) can't be checked when
/// parsing, and `-10` (as in `git log -10`) is a count rather than a cluster of short flags.
fn strict_extern_forwards(word: &[u8]) -> bool {
    match word {
        [b'-', b'-', b'$' | b'(', ..] | [b'-', b'$' | b'(', ..] => true,
        [b'-', b'-', flag @ ..] => flag
            .split(|byte| *byte == b'=')
            .next()
            .is_some_and(|name| name == b"help"),
        [b'-', count @ ..] => !count.is_empty() && count.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

fn parse_external_string(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let contents = working_set.get_span_contents(span);

    if contents.starts_with(b"r#") {
        crate::parser::parse_raw_string(working_set, span)
    } else if contents
        .iter()
        .any(|b| matches!(b, b'"' | b'\'' | b'(' | b')' | b'`'))
    {
        enum State {
            Bare {
                from: usize,
            },
            BackTickQuote {
                from: usize,
            },
            Quote {
                from: usize,
                quote_char: u8,
                escaped: bool,
            },
            Parenthesized {
                from: usize,
                depth: usize,
            },
        }
        // Find the spans of parts of the string that can be parsed as their own strings for
        // concatenation.
        //
        // By passing each of these parts to `parse_string()`, we can eliminate the quotes and also
        // handle string interpolation.
        let make_span = |from: usize, index: usize| Span {
            start: span.start + from,
            end: span.start + index,
        };
        let mut spans = vec![];
        let mut state = State::Bare { from: 0 };
        let mut index = 0;
        while index < contents.len() {
            let ch = contents[index];
            match &mut state {
                State::Bare { from } => match ch {
                    b'"' | b'\'' => {
                        // Push bare string
                        if index != *from {
                            spans.push(make_span(*from, index));
                        }
                        // then transition to other state
                        state = State::Quote {
                            from: index,
                            quote_char: ch,
                            escaped: false,
                        };
                    }
                    b'$' => {
                        if let Some(&quote_char @ (b'"' | b'\'')) = contents.get(index + 1) {
                            // Start a dollar quote (interpolated string)
                            if index != *from {
                                spans.push(make_span(*from, index));
                            }
                            state = State::Quote {
                                from: index,
                                quote_char,
                                escaped: false,
                            };
                            // Skip over two chars (the dollar sign and the quote)
                            index += 2;
                            continue;
                        }
                    }
                    b'`' => {
                        if index != *from {
                            spans.push(make_span(*from, index))
                        }
                        state = State::BackTickQuote { from: index }
                    }
                    b'(' => {
                        if index != *from {
                            spans.push(make_span(*from, index))
                        }
                        state = State::Parenthesized {
                            from: index,
                            depth: 1,
                        }
                    }
                    // Continue to consume
                    _ => (),
                },
                State::Quote {
                    from,
                    quote_char,
                    escaped,
                } => match ch {
                    ch if ch == *quote_char && !*escaped => {
                        // quoted string ended, just make a new span for it.
                        spans.push(make_span(*from, index + 1));
                        // go back to Bare state.
                        state = State::Bare { from: index + 1 };
                    }
                    b'\\' if !*escaped && *quote_char == b'"' => {
                        // The next token is escaped so it doesn't count (only for double quote)
                        *escaped = true;
                    }
                    _ => {
                        *escaped = false;
                    }
                },
                State::BackTickQuote { from } => {
                    if ch == b'`' {
                        spans.push(make_span(*from, index + 1));
                        state = State::Bare { from: index + 1 };
                    }
                }
                State::Parenthesized { from, depth } => {
                    if ch == b')' {
                        if *depth == 1 {
                            spans.push(make_span(*from, index + 1));
                            state = State::Bare { from: index + 1 };
                        } else {
                            *depth -= 1;
                        }
                    } else if ch == b'(' {
                        *depth += 1;
                    }
                }
            }
            index += 1;
        }

        // Add the final span
        match state {
            State::Bare { from }
            | State::Quote { from, .. }
            | State::Parenthesized { from, .. }
            | State::BackTickQuote { from, .. } => {
                if from < contents.len() {
                    spans.push(make_span(from, contents.len()));
                }
            }
        }

        // Log the spans that will be parsed
        if log::log_enabled!(log::Level::Trace) {
            let contents = spans
                .iter()
                .map(|span| String::from_utf8_lossy(working_set.get_span_contents(*span)))
                .collect::<Vec<_>>();

            trace!("parsing: external string, parts: {contents:?}")
        }

        // Check if the whole thing is quoted. If not, it should be a glob
        let quoted =
            (contents.len() >= 3 && contents.starts_with(b"$\"") && contents.ends_with(b"\""))
                || is_quoted(contents);

        // Parse each as its own string
        let exprs: Vec<Expression> = spans
            .into_iter()
            .map(|span| crate::parser::parse_string(working_set, span))
            .collect();

        if exprs
            .iter()
            .all(|expr| matches!(expr.expr, Expr::String(..)))
        {
            // If the exprs are all strings anyway, just collapse into a single string.
            let string = exprs
                .into_iter()
                .map(|expr| {
                    let Expr::String(contents) = expr.expr else {
                        unreachable!("already checked that this was a String")
                    };
                    contents
                })
                .collect::<String>();
            if quoted {
                Expression::new(working_set, Expr::String(string), span, Type::String)
            } else {
                Expression::new(
                    working_set,
                    Expr::GlobPattern(string, false),
                    span,
                    Type::Glob,
                )
            }
        } else {
            // Flatten any string interpolations contained with the exprs.
            let exprs = exprs
                .into_iter()
                .flat_map(|expr| match expr.expr {
                    Expr::StringInterpolation(subexprs) => subexprs,
                    _ => vec![expr],
                })
                .collect();
            // Make an interpolation out of the expressions. Use `GlobInterpolation` if it's a bare
            // word, so that the unquoted state can get passed through to `run-external`.
            if quoted {
                Expression::new(
                    working_set,
                    Expr::StringInterpolation(exprs),
                    span,
                    Type::String,
                )
            } else {
                Expression::new(
                    working_set,
                    Expr::GlobInterpolation(exprs, false),
                    span,
                    Type::Glob,
                )
            }
        }
    } else {
        crate::parser::parse_glob_pattern(working_set, span)
    }
}

fn is_quoted(bytes: &[u8]) -> bool {
    matches!(bytes, [b'\'', .., b'\''] | [b'"', .., b'"'])
}

fn parse_external_arg(working_set: &mut StateWorkingSet, span: Span) -> ExternalArgument {
    let contents = working_set.get_span_contents(span);

    if let Some(Spanned { item: _, span }) = extract_spread_list(contents.into_spanned(span)) {
        ExternalArgument::Spread(crate::parser::parse_value(
            working_set,
            span,
            &SyntaxShape::List(Box::new(SyntaxShape::Any)),
            None,
        ))
    } else {
        ExternalArgument::Regular(parse_regular_external_arg(working_set, span))
    }
}

pub(crate) fn parse_regular_external_arg(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Expression {
    match working_set.get_span_contents(span) {
        [b'$', ..] => crate::parser::parse_dollar_expr(working_set, span, &SyntaxShape::Any, None),
        [b'(', ..] => crate::parser::parse_paren_expr(working_set, span, &SyntaxShape::Any),
        [b'[', ..] => crate::parser::parse_list_expression(working_set, span, &SyntaxShape::Any),
        [b'{', ..] => crate::parser::parse_brace_expr(working_set, span, &SyntaxShape::Any, None),
        _ => parse_external_string(working_set, span),
    }
}

/// Warn about redirections and `&` as in other shells. Nushell passes them to the command as text,
/// so the output would silently go to the wrong place.
///
/// `signature` is the one of a known external.
fn warn_about_other_shell_syntax(
    working_set: &mut StateWorkingSet,
    args: &[Span],
    signature: Option<&Signature>,
) {
    const REDIRECTIONS: [(&str, &str); 8] = [
        ("&>>", "o+e>>"),
        ("&>", "o+e>"),
        ("1>>", "o>>"),
        ("1>", "o>"),
        ("2>>", "e>>"),
        ("2>", "e>"),
        (">>", "o>>"),
        (">", "o>"),
    ];

    for (i, &span) in args.iter().enumerate() {
        let text = |span| String::from_utf8_lossy(working_set.get_span_contents(span));
        let arg = text(span);
        let next = args.get(i + 1).map(|&span| text(span));

        let found = if arg == "&" && next.is_none() {
            Some((
                "&",
                "To run a command in the background, use `job spawn`.".into(),
            ))
        } else if arg == "<" {
            next.map(|file| {
                let help = format!("To read the input from a file, use `open --raw {file} | ...`.");
                ("<", help)
            })
        } else {
            REDIRECTIONS.iter().find_map(|&(operator, replacement)| {
                let rest = arg.strip_prefix(operator)?;
                let file = match rest.chars().next() {
                    None => next.as_deref()?,
                    Some('&') if rest == "&2" => {
                        return Some((
                            operator,
                            "To write to stderr, use `print --stderr`.".into(),
                        ));
                    }
                    // `>=1.0`, or something unknown like `>>>`
                    Some('&' | '=' | '>' | '|') => return None,
                    Some(_) => rest,
                };
                let help = format!("To redirect the output, use `{replacement} {file}`.");
                Some((operator, help))
            })
        };

        // A known external parses the value of a declared `--flag=value` as code.
        let flag_value_is_code = signature.is_some_and(|signature| {
            arg.strip_prefix("--")
                .and_then(|arg| arg.split_once('='))
                .is_some_and(|(name, value)| {
                    signature.get_long_flag(name).is_some()
                        && value.starts_with(['$', '(', '[', '{'])
                })
        });
        if found.is_none() && !flag_value_is_code {
            warn_about_variable_in_bare_word(working_set, span);
        }
        if let Some((operator, help)) = found {
            let warning = ParseWarning::OtherShellSyntax {
                span,
                label: format!("`{operator}` is passed to the command as text"),
                help: format!("{help} If the command needs it as text, put it in quotes."),
            };
            working_set.warning(warning);
        }
    }
}

/// Warn about a variable in the middle of an unquoted argument, like `--prefix=$HOME/x`. Other
/// shells insert its value there, but Nushell passes the name as text.
fn warn_about_variable_in_bare_word(working_set: &mut StateWorkingSet, span: Span) {
    let arg = working_set.get_span_contents(span);
    // At the start, these are parsed as a variable or as code.
    if matches!(arg, [] | [b'$' | b'(' | b'[' | b'{', ..])
        || arg.starts_with(b"r#")
        || extract_spread_list(arg.into_spanned(span)).is_some()
    {
        return;
    }
    let mut first = None;
    let mut replaced = String::new();
    let mut end = 0;
    while let Some((range, name)) = find_bare_variable(&arg[end..]) {
        let name = String::from_utf8_lossy(name);
        let is_env = working_set
            .find_variable(format!("${name}").as_bytes())
            .is_none()
            && (name.bytes().all(|b| !b.is_ascii_lowercase())
                || working_set.get_env_var(&name).is_some());
        let env = if is_env { "env." } else { "" };
        let before = String::from_utf8_lossy(&arg[end..end + range.start]);
        replaced.extend([&*before, "($", env, &*name, ")"]);
        first.get_or_insert(end + range.start..end + range.end);
        end += range.end;
    }
    let Some(first) = first else {
        return;
    };
    replaced.push_str(&String::from_utf8_lossy(&arg[end..]));
    let variable = String::from_utf8_lossy(&arg[first.clone()]).into_owned();

    working_set.warning(ParseWarning::OtherShellSyntax {
        span: Span::new(span.start + first.start, span.start + first.end),
        label: format!("`{variable}` is passed to the command as text"),
        help: format!(
            "To insert the value, use `{replaced}`. If the command needs it as text, put it in \
             quotes."
        ),
    });
}

/// The first `$name` or `${name}` in `arg` that isn't in quotes or parentheses, and its name. The
/// name of `$env` and `$nu` includes the field, as in `$env.HOME`.
fn find_bare_variable(arg: &[u8]) -> Option<(std::ops::Range<usize>, &[u8])> {
    let mut depth = 0;
    let mut quote = None;
    let mut index = 0;
    while index < arg.len() {
        let ch = arg[index];
        match quote {
            Some(end) => {
                if ch == end {
                    quote = None;
                } else if ch == b'\\' && end == b'"' {
                    index += 1;
                }
            }
            None => match ch {
                b'"' | b'\'' | b'`' => quote = Some(ch),
                b'(' => depth += 1,
                b')' => depth -= 1,
                b'$' if depth == 0 => {
                    let rest = &arg[index + 1..];
                    let braces = rest.first() == Some(&b'{');
                    let start = index + 1 + usize::from(braces);
                    let len = variable_name_len(&arg[start..]);
                    let end = start + len + usize::from(braces);
                    if len > 0 && (!braces || arg.get(end - 1) == Some(&b'}')) {
                        return Some((index..end, &arg[start..start + len]));
                    }
                }
                _ => {}
            },
        }
        index += 1;
    }
    None
}

/// The length of the variable name at the start of `text`, or 0 if there is none.
fn variable_name_len(text: &[u8]) -> usize {
    let is_name = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    if !text
        .first()
        .is_some_and(|b| is_name(b) && !b.is_ascii_digit())
    {
        return 0;
    }
    let len = text.iter().take_while(|b| is_name(b)).count();
    if !matches!(&text[..len], b"env" | b"nu") || text.get(len) != Some(&b'.') {
        return len;
    }
    let field = text[len + 1..]
        .iter()
        .take_while(|b| is_name(b) || **b == b'-')
        .count();
    if field == 0 { len } else { len + 1 + field }
}

pub fn parse_external_call(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    call_span: Span,
) -> Expression {
    trace!("parse external");

    let head_span = spans[0];

    let head_contents = working_set.get_span_contents(head_span);

    let head = if let [b'$' | b'(', ..] = head_contents {
        // the expression is inside external_call, so it's a subexpression
        let arg = crate::parser::parse_expression(working_set, &[head_span], None);
        Box::new(arg)
    } else {
        Box::new(parse_external_string(working_set, head_span))
    };

    warn_about_other_shell_syntax(working_set, &spans[1..], None);
    let args = spans[1..]
        .iter()
        .map(|&span| parse_external_arg(working_set, span))
        .collect();

    Expression::new(
        working_set,
        Expr::ExternalCall(head, args),
        call_span,
        Type::Any,
    )
}

fn ensure_flag_arg_type(
    working_set: &mut StateWorkingSet,
    arg_name: String,
    arg: Expression,
    arg_shape: &SyntaxShape,
    long_name_span: Span,
) -> (Spanned<String>, Expression) {
    // `nothing` is allowed so optional named flags can be forwarded with
    // `--flag=$maybe_null`. At runtime: omit if the flag type does not accept
    // nothing; pass through if it does (`any`, `nothing`, `oneof<…, nothing>`).
    if arg.ty != Type::Nothing && !type_compatible(&arg_shape.to_type(), &arg.ty) {
        working_set.error(ParseError::TypeMismatch(
            arg_shape.to_type(),
            arg.ty,
            arg.span,
        ));
        (
            Spanned {
                item: arg_name,
                span: long_name_span,
            },
            Expression::garbage(working_set, arg.span),
        )
    } else {
        (
            Spanned {
                item: arg_name,
                span: long_name_span,
            },
            arg,
        )
    }
}

/// Parse a named flag's value, allowing a bare `null` when requested if its own shape rejects it.
///
/// Parsing the declared shape first preserves its diagnostics and literal interpretations, such
/// as the cell path `$.null`. Known externals disable the fallback to preserve their argument parsing.
///
/// Null flag values are handled according to the flag's signature at evaluation time: they omit
/// flags whose type does not accept `nothing`, and are passed through otherwise.
fn parse_flag_value(
    working_set: &mut StateWorkingSet,
    span: Span,
    shape: &SyntaxShape,
    allow_null: bool,
) -> Expression {
    let starting_error_count = working_set.parse_errors.len();
    let arg = crate::parser::parse_value(working_set, span, shape, None);
    if allow_null
        && working_set.parse_errors.len() > starting_error_count
        && working_set.get_span_contents(span) == b"null"
    {
        working_set.parse_errors.truncate(starting_error_count);
        crate::parser::parse_value(working_set, span, &SyntaxShape::Nothing, None)
    } else {
        arg
    }
}

/// Result of attempting to parse a long flag.
///
/// This enum indicates whether a declared long flag was found, an undeclared one was found,
/// no flag was found, or the end-of-options delimiter `--` was found (which stops all flag
/// parsing).
enum LongFlagParseResult {
    /// A long flag was successfully parsed: (flag_name, value_expression)
    FoundFlag(Spanned<String>, Option<Expression>),
    /// A long flag the signature doesn't declare. Its `UnknownFlag` error is already reported,
    /// and commands that pass unknown arguments through drop it to forward the word instead.
    UnknownFlag(Spanned<String>),
    /// No long flag found at this position
    NoFlag,
    /// End-of-options delimiter `--` found; stop flag parsing
    EndOfOptions,
}

fn parse_long_flag(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    spans_idx: &mut usize,
    sig: &Signature,
    allow_null: bool,
) -> LongFlagParseResult {
    let arg_span = spans[*spans_idx];
    let arg_contents = working_set.get_span_contents(arg_span);

    if arg_contents.starts_with(b"--") {
        // Check for end-of-options delimiter: exactly "--"
        if arg_contents == b"--" {
            return LongFlagParseResult::EndOfOptions;
        }

        // FIXME: only use the first flag you find?
        let split: Vec<_> = arg_contents.split(|x| *x == b'=').collect();
        // Skip the leading "--" in the byte layer to avoid an extra allocation.
        let long_name = String::from_utf8(split[0][2..].into());
        if let Ok(long_name) = long_name {
            if let Some(flag) = sig.get_long_flag(&long_name) {
                if let Some(arg_shape) = &flag.arg {
                    if split.len() > 1 {
                        // and we also have the argument
                        let long_name_len = long_name.len();
                        let mut span = arg_span;
                        span.start += long_name_len + 3; //offset by long flag and '='

                        let arg = parse_flag_value(working_set, span, arg_shape, allow_null);
                        let (arg_name, val_expression) = ensure_flag_arg_type(
                            working_set,
                            long_name,
                            arg,
                            arg_shape,
                            Span::new(arg_span.start, arg_span.start + long_name_len + 2),
                        );
                        LongFlagParseResult::FoundFlag(arg_name, Some(val_expression))
                    } else if let Some(arg) = spans.get(*spans_idx + 1) {
                        let arg = parse_flag_value(working_set, *arg, arg_shape, allow_null);

                        *spans_idx += 1;
                        let (arg_name, val_expression) =
                            ensure_flag_arg_type(working_set, long_name, arg, arg_shape, arg_span);
                        LongFlagParseResult::FoundFlag(arg_name, Some(val_expression))
                    } else {
                        working_set.error(ParseError::MissingFlagParam(
                            arg_shape.to_string(),
                            arg_span,
                        ));
                        // NOTE: still need to cover this incomplete flag in the final expression
                        // see https://github.com/nushell/nushell/issues/16375
                        LongFlagParseResult::FoundFlag(
                            Spanned {
                                item: long_name,
                                span: arg_span,
                            },
                            None,
                        )
                    }
                } else {
                    // A flag with no argument
                    // It can also takes a boolean value like --x=true
                    if split.len() > 1 {
                        // and we also have the argument
                        let long_name_len = long_name.len();
                        let mut span = arg_span;
                        span.start += long_name_len + 3; //offset by long flag and '='

                        let arg =
                            parse_flag_value(working_set, span, &SyntaxShape::Boolean, allow_null);

                        let (arg_name, val_expression) = ensure_flag_arg_type(
                            working_set,
                            long_name,
                            arg,
                            &SyntaxShape::Boolean,
                            Span::new(arg_span.start, arg_span.start + long_name_len + 2),
                        );
                        LongFlagParseResult::FoundFlag(arg_name, Some(val_expression))
                    } else {
                        LongFlagParseResult::FoundFlag(
                            Spanned {
                                item: long_name,
                                span: arg_span,
                            },
                            None,
                        )
                    }
                }
            } else {
                let suggestion = did_you_mean(sig.get_names(), &long_name)
                    .map(|name| format!("Did you mean: `--{name}`?"))
                    .unwrap_or("Use `--help` to see available flags".to_owned());
                working_set.error(ParseError::UnknownFlag(
                    sig.name.clone(),
                    long_name.clone(),
                    arg_span,
                    suggestion,
                ));
                // Move `long_name`; the clone was already consumed above.
                LongFlagParseResult::UnknownFlag(Spanned {
                    item: long_name,
                    span: arg_span,
                })
            }
        } else {
            working_set.error(ParseError::NonUtf8(arg_span));
            LongFlagParseResult::FoundFlag(
                Spanned {
                    item: "--".into(),
                    span: arg_span,
                },
                None,
            )
        }
    } else {
        LongFlagParseResult::NoFlag
    }
}

/// Whether `word`, which starts with `-`, is a negative number that `shape` takes, like `-1`, or
/// a range starting with one, like `-2..`, rather than a word of short flags.
fn is_negative_number_argument(shape: &SyntaxShape, word: &str) -> bool {
    match shape {
        SyntaxShape::Int | SyntaxShape::Number | SyntaxShape::Float => word.parse::<f64>().is_ok(),
        // `-5..-4..-9` steps down, so it is no range, but it is still no flag either: as a range
        // argument it gets the range's own error.
        SyntaxShape::Range => nu_protocol::Range::is_literal(word),
        SyntaxShape::OneOf(shapes) => shapes
            .iter()
            .any(|shape| is_negative_number_argument(shape, word)),
        _ => false,
    }
}

/// The flags named by a word of short flags, such as `-abc`.
struct ShortFlags {
    /// Each flag with its own span (#12925). The spans are contiguous and, without an attached
    /// value, cover the whole word: each one starts where the previous one ended (the first at
    /// the `-`) and the last one runs to the end of the word. So `-ra` gives `-r` and `a`,
    /// characters that aren't known flags (the `z` in `-az` or `-za`) belong to a neighbouring
    /// flag, and a lone `-r` keeps the span of the whole word.
    flags: Vec<(Flag, Span)>,
    /// The flag whose value is the rest of the word, as `-j` takes `8` in `-j8`, and the span of
    /// that value. `flags` ends before that flag.
    attached_value: Option<(Flag, Span)>,
}

/// Parse a word of short flags, such as `-abc`.
///
/// Only the last flag in the word can take a value, from the next word. With `attached_values`,
/// the rest of the word after a flag that takes a value is that value instead, as `getopt` reads
/// `-j8` and `-Zscript`, and no error is reported for it. The caller checks that value.
fn parse_short_flags(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    spans_idx: &mut usize,
    positional_idx: usize,
    sig: &Signature,
    attached_values: bool,
) -> Option<ShortFlags> {
    let arg_span = spans[*spans_idx];

    let arg_contents = working_set.get_span_contents(arg_span);

    if let Ok(arg_contents_uft8_ref) = str::from_utf8(arg_contents) {
        if arg_contents_uft8_ref.starts_with('-') && arg_contents_uft8_ref.len() > 1 {
            let short_flags = &arg_contents_uft8_ref[1..];
            let mut found_short_flags = vec![];
            let mut unmatched_short_flags = vec![];
            let mut attached_value = None;
            for (offset, short_flag) in short_flags.char_indices() {
                let short_flag_span = Span::new(
                    arg_span.start + 1 + offset,
                    arg_span.start + 1 + offset + short_flag.len_utf8(),
                );
                if let Some(flag) = sig.get_short_flag(short_flag) {
                    let is_last = short_flag_span.end == arg_span.end;
                    if flag.arg.is_some() && !is_last {
                        if attached_values {
                            let value_span = Span::new(short_flag_span.end, arg_span.end);
                            attached_value = Some((flag, value_span));
                        } else {
                            working_set
                                .error(ParseError::OnlyLastFlagInBatchCanTakeArg(short_flag_span));
                        }
                        break;
                    }
                    let start = found_short_flags
                        .last()
                        .map_or(arg_span.start, |(_, span): &(Flag, Span)| span.end);
                    found_short_flags.push((flag, Span::new(start, short_flag_span.end)));
                } else {
                    unmatched_short_flags.push(short_flag_span);
                }
            }
            // With an attached value, the rest of the word is that value, not part of a flag,
            // unless an unknown flag makes the caller drop the value.
            if (attached_value.is_none() || !unmatched_short_flags.is_empty())
                && let Some((_, span)) = found_short_flags.last_mut()
            {
                span.end = arg_span.end;
            }

            // A word that starts with a value flag, as `-inf` does with `-i`, is that flag and its
            // value, not a number.
            let starts_with_value_flag =
                attached_value.is_some() && unmatched_short_flags.is_empty();

            if found_short_flags.is_empty()
                // check to see if we have a negative number
                && !starts_with_value_flag
                && sig
                    .get_positional(positional_idx)
                    .is_some_and(|p| {
                        let word = String::from_utf8_lossy(working_set.get_span_contents(arg_span));
                        is_negative_number_argument(&p.shape, &word)
                    })
            {
                return None;
            } else if let Some(first) = unmatched_short_flags.first() {
                let contents = working_set.get_span_contents(*first);
                working_set.error(ParseError::UnknownFlag(
                    sig.name.clone(),
                    format!("-{}", String::from_utf8_lossy(contents)),
                    *first,
                    "Use `--help` to see available flags".to_owned(),
                ));
            }

            Some(ShortFlags {
                flags: found_short_flags,
                attached_value,
            })
        } else {
            None
        }
    } else {
        working_set.error(ParseError::NonUtf8(arg_span));
        None
    }
}

fn first_kw_idx(
    working_set: &StateWorkingSet,
    signature: &Signature,
    spans: &[Span],
    spans_idx: usize,
    positional_idx: usize,
) -> (Option<usize>, usize) {
    for idx in (positional_idx + 1)..signature.num_positionals() {
        if let Some(PositionalArg {
            shape: SyntaxShape::Keyword(kw, ..),
            ..
        }) = signature.get_positional(idx)
        {
            for (span_idx, &span) in spans.iter().enumerate().skip(spans_idx) {
                let contents = working_set.get_span_contents(span);

                if contents == kw {
                    return (Some(idx), span_idx);
                }
            }
        }
    }
    (None, spans.len())
}

fn calculate_end_span(
    working_set: &StateWorkingSet,
    signature: &Signature,
    spans: &[Span],
    spans_idx: usize,
    positional_idx: usize,
) -> usize {
    if signature.rest_positional.is_some() {
        spans.len()
    } else {
        let (kw_pos, kw_idx) =
            first_kw_idx(working_set, signature, spans, spans_idx, positional_idx);

        if let Some(kw_pos) = kw_pos {
            // We found a keyword. Keywords, once found, create a guidepost to
            // show us where the positionals will lay into the arguments. Because they're
            // keywords, they get to set this by being present

            let positionals_between = kw_pos - positional_idx - 1;
            if positionals_between >= (kw_idx - spans_idx) {
                kw_idx
            } else {
                kw_idx - positionals_between
            }
        } else {
            // Make space for the remaining require positionals, if we can
            // spans_idx < spans.len() is an invariant
            let remaining_spans = spans.len() - (spans_idx + 1);
            // positional_idx can be larger than required_positional.len() if we have optional args
            let remaining_positional = signature
                .required_positional
                .len()
                .saturating_sub(positional_idx + 1);
            // Saturates to 0 when we have too few args
            let extra_spans = remaining_spans.saturating_sub(remaining_positional);
            spans_idx + 1 + extra_spans
        }
    }
}

/// Check if a syntax shape accepts nearly any bare word without error. `string`, `path` and
/// `directory` take `5` or `5sec` as a string, `glob` and `external_arg` as a glob, `cell-path`
/// takes `5` as `$.5`, and `any` falls back to a string. `parse_oneof` tries these shapes last.
fn accepts_any_bareword(shape: &SyntaxShape) -> bool {
    matches!(
        shape,
        SyntaxShape::String
            | SyntaxShape::Filepath
            | SyntaxShape::Directory
            | SyntaxShape::GlobPattern
            | SyntaxShape::CellPath
            | SyntaxShape::ExternalArgument
            | SyntaxShape::Any
    )
}

/// Deduplication equivalence class for a `{...}` candidate in `parse_oneof`.
///
/// Shapes in the same class parse the same recursive body, so retrying them after a failure inside
/// the span would repeat the subtree parse (causing O(2^n) blowup on nested unclosed or erroneous
/// blocks, records, and closures).
///
/// Note: nested unclosed spread-record bodies such as `{ ...$r, a: {` still map `Block` to
/// `BlockBody` and `Expression`/`Any` to `SpreadRecord`, so they parse twice per level; that case
/// is left for follow-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BraceAttempt {
    /// `parse_block_expression` (`Block`) or parameterless `parse_closure_expression`
    /// (`Closure` / `Any`).
    ///
    /// Note that these two parsers are not identical with respect to `input_type`:
    /// `parse_block_expression` type-checks the body against the pipeline `$in` type, whereas
    /// `parse_closure_expression` passes `None`. Grouping them intentionally keeps the `Block`
    /// type-check error in `else` and `match` arms instead of silently falling back to a closure.
    BlockBody,
    /// `parse_closure_expression` on a parameterised `{ |...| ... }` span without parameter
    /// count/type checks (`Closure(None)`, `Any`, etc.).
    UncheckedClosure,
    /// `parse_closure_expression` on a parameterised `{ |...| ... }` span with `Closure(Some(_))`
    /// parameter checks. Subsumed when `UncheckedClosure` fails, but never recorded itself because
    /// a parameter-check failure here can still succeed under `Closure(None)`.
    CheckedClosure,
    /// `parse_full_cell_path` (for `{ k: v }` or `{}.a`).
    RecordOrCellPath,
    /// `parse_record` (for `{ ...$r }`); distinct from `BlockBody`, so nested unclosed
    /// spread-record bodies in `OneOf([Block, Expression])` still parse under both.
    SpreadRecord,
}

/// Tracks which [`BraceAttempt`] classes have already failed inside the current `{...}` span
/// during a single `parse_oneof` call.
#[derive(Default)]
struct TriedBraceAttempts {
    block_body: bool,
    unchecked_closure: bool,
    record_or_cell_path: bool,
    spread_record: bool,
}

impl TriedBraceAttempts {
    /// Return `true` if `attempt` is already covered by a previously failed attempt in this span.
    fn is_redundant(&self, attempt: BraceAttempt) -> bool {
        match attempt {
            BraceAttempt::BlockBody => self.block_body,
            BraceAttempt::UncheckedClosure | BraceAttempt::CheckedClosure => self.unchecked_closure,
            BraceAttempt::RecordOrCellPath => self.record_or_cell_path,
            BraceAttempt::SpreadRecord => self.spread_record,
        }
    }

    /// Record a failed attempt so later equivalent shapes can be skipped.
    ///
    /// `CheckedClosure` intentionally records nothing: failing a `Closure(Some(_))` parameter
    /// check does not rule out a later `Closure(None)` candidate, whereas failing
    /// `UncheckedClosure` rules out both.
    fn record(&mut self, attempt: BraceAttempt) {
        match attempt {
            BraceAttempt::BlockBody => self.block_body = true,
            BraceAttempt::UncheckedClosure => self.unchecked_closure = true,
            BraceAttempt::CheckedClosure => {}
            BraceAttempt::RecordOrCellPath => self.record_or_cell_path = true,
            BraceAttempt::SpreadRecord => self.spread_record = true,
        }
    }
}

/// Map a candidate `SyntaxShape` in `parse_oneof` to its [`BraceAttempt`] deduplication class,
/// delegating brace dispatch to [`dispatch_brace_expr`] so `parse_oneof` stays in sync with
/// `parse_brace_expr`.
fn brace_attempt_for_shape(
    brace_kind: BraceKind,
    shape: &SyntaxShape,
    multispan: bool,
    has_assignment_op: bool,
) -> Option<BraceAttempt> {
    if brace_kind == BraceKind::Empty {
        return None;
    }

    let eff_shape = if multispan {
        match shape {
            SyntaxShape::Expression if !has_assignment_op => Some(&SyntaxShape::Any),
            SyntaxShape::Expression => None,
            SyntaxShape::MathExpression => Some(&SyntaxShape::Any),
            SyntaxShape::VarWithOptType
            | SyntaxShape::RowCondition
            | SyntaxShape::OneOf(_)
            | SyntaxShape::Signature
            | SyntaxShape::ExternalSignature
            | SyntaxShape::Keyword(_, _) => None,
            _ => Some(shape),
        }
    } else if matches!(shape, SyntaxShape::OneOf(_)) {
        None
    } else {
        Some(shape)
    }?;

    match dispatch_brace_expr(brace_kind, eff_shape) {
        BraceDispatch::ExpectedNonBlock
        | BraceDispatch::BlockClosureMismatch
        | BraceDispatch::MatchBlock => None,
        BraceDispatch::Block => Some(BraceAttempt::BlockBody),
        BraceDispatch::Closure => match (brace_kind, eff_shape) {
            (BraceKind::Closure, SyntaxShape::Closure(Some(_))) => {
                Some(BraceAttempt::CheckedClosure)
            }
            (BraceKind::Closure, _) => Some(BraceAttempt::UncheckedClosure),
            _ => Some(BraceAttempt::BlockBody),
        },
        BraceDispatch::FullCellPath => Some(BraceAttempt::RecordOrCellPath),
        BraceDispatch::Record => Some(BraceAttempt::SpreadRecord),
    }
}

pub(crate) fn parse_oneof(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    spans_idx: &mut usize,
    possible_shapes: &Vec<SyntaxShape>,
    multispan: bool,
    input_type: Option<&Type>,
) -> Expression {
    let starting_spans_idx = *spans_idx;
    let starting_span = spans[starting_spans_idx];
    let mut best_guess = None;
    let mut best_guess_errors = Vec::new();
    let mut best_guess_warnings = Vec::new();
    let mut best_guess_scopes = Vec::new();
    let mut max_first_error_offset = 0;
    let mut propagate_error = false;
    // The first shape that parses without error wins. Shapes that accept any bare word go
    // last (keeping their declared order among themselves), the same way `SyntaxShape::Any`
    // tries `String` last, so `oneof<string, list<string>>` parses `[a b]` as a list and
    // `oneof<string, int>` parses `5` as an int.
    // `parse_value` handles a value starting with `$`, `(` or `{` (variable, subexpression,
    // interpolation, record, closure) by its first byte under nearly every shape, so no shape
    // claims it the way `string` claims `5`. Such a value keeps the declared order, which still
    // decides the few cases where the shape matters: `oneof<glob, list<glob>>` takes
    // `$"*.($ext)"` as a glob, and `oneof<any, closure>` takes `{...$r}` as a record.
    // `Keyword` shapes whose keyword doesn't match the current word are also deferred so a
    // matching keyword (such as `finally` in `try { ... } finally { ...`) is tried first.
    let first_byte = working_set
        .get_span_contents(starting_span)
        .first()
        .copied();
    let defer_barewords = !matches!(first_byte, Some(b'$' | b'(' | b'{'));
    let matching_keyword = possible_shapes.iter().find_map(|shape| match shape {
        SyntaxShape::Keyword(kw, _)
            if kw.as_slice() == working_set.get_span_contents(starting_span) =>
        {
            Some(kw.as_slice())
        }
        _ => None,
    });
    let deferred = |shape: &SyntaxShape| {
        (defer_barewords && accepts_any_bareword(shape))
            || matches!(
                shape,
                SyntaxShape::Keyword(kw, _) if matching_keyword != Some(kw.as_slice())
            )
    };
    let ordered_shapes = possible_shapes
        .iter()
        .filter(|shape| !deferred(shape))
        .chain(possible_shapes.iter().filter(|shape| deferred(shape)));
    let mut brace_kind = None;
    let mut has_assignment_op = None;
    let mut tried_brace_attempts = TriedBraceAttempts::default();
    let starting_scope_count = working_set.delta.scope.len();
    for shape in ordered_shapes {
        // A mismatched `Keyword` always reports `ExpectedKeyword` at `starting_span.start`, so
        // once any earlier attempt reached at least that offset, it can neither succeed nor beat
        // `max_first_error_offset`.
        if let SyntaxShape::Keyword(kw, _) = shape
            && working_set.get_span_contents(starting_span) != kw.as_slice()
            && max_first_error_offset >= starting_span.start
        {
            continue;
        }

        if let Some(kind) = brace_kind {
            let has_assign = has_assignment_op.unwrap_or(false);
            if brace_attempt_for_shape(kind, shape, multispan, has_assign)
                .is_some_and(|attempt| tried_brace_attempts.is_redundant(attempt))
            {
                continue;
            }
        }

        let starting_error_count = working_set.parse_errors.len();
        let starting_warning_count = working_set.parse_warnings.len();
        let starting_compile_error_count = working_set.compile_errors.len();
        *spans_idx = starting_spans_idx;
        let value = match multispan {
            true => parse_multispan_value(working_set, spans, spans_idx, shape, input_type),
            false => crate::parser::parse_value(working_set, spans[*spans_idx], shape, input_type),
        };

        let new_errors = &working_set.parse_errors[starting_error_count..];
        // no new errors found means success
        let Some(first_error_offset) = new_errors.iter().map(|e| e.span().start).min() else {
            return value;
        };

        // Lazily classify `{...}` only after an attempt fails inside `starting_span`, keeping the
        // happy path (first shape succeeds) free of extra lookahead work.
        if first_byte == Some(b'{') && first_error_offset <= starting_span.end {
            let kind =
                *brace_kind.get_or_insert_with(|| classify_brace_expr(working_set, starting_span));
            let has_assign = *has_assignment_op.get_or_insert_with(|| {
                multispan
                    && spans.len() > starting_spans_idx + 1
                    && spans[starting_spans_idx..]
                        .iter()
                        .any(|s| is_assignment_operator(working_set.get_span_contents(*s)))
            });
            if let Some(attempt) = brace_attempt_for_shape(kind, shape, multispan, has_assign) {
                tried_brace_attempts.record(attempt);
            }
        }

        // A closure with no closing `}` leaves its scope open. Take this attempt's open scopes
        // off the stack, so the next shape doesn't resolve names through them and later
        // definitions don't land in them. Only the best guess's go back, below, because
        // completions inside the unfinished closure need them.
        let scopes = &mut working_set.delta.scope;
        let open_scopes = scopes.split_off(starting_scope_count.min(scopes.len()));

        if first_error_offset > max_first_error_offset {
            // while trying the possible shapes, ignore Expected type errors
            // unless they're inside a block, closure, or expression
            propagate_error = match working_set.parse_errors.last() {
                Some(ParseError::Expected(_, error_span))
                | Some(ParseError::ExpectedWithStringMsg(_, error_span)) => {
                    matches!(
                        shape,
                        SyntaxShape::Block | SyntaxShape::Closure(_) | SyntaxShape::Expression
                    ) && *error_span != spans[*spans_idx]
                }
                _ => true,
            };
            max_first_error_offset = first_error_offset;
            best_guess = Some((value, *spans_idx));
            best_guess_errors.clear();
            best_guess_errors.extend_from_slice(new_errors);
            best_guess_warnings.clear();
            best_guess_warnings
                .extend_from_slice(&working_set.parse_warnings[starting_warning_count..]);
            best_guess_scopes = open_scopes;
        }
        // Discard this attempt's errors, warnings and compile errors. A later shape parses the
        // same code again, or the attempt's closures go unused, so keeping them would report
        // duplicate or spurious problems. If every shape fails, the best guess's errors and
        // warnings are restored below.
        working_set.parse_errors.truncate(starting_error_count);
        working_set.parse_warnings.truncate(starting_warning_count);
        working_set
            .compile_errors
            .truncate(starting_compile_error_count);
    }

    // if best_guess results in new errors further than current span, then accept it
    // or propagate_error is marked as true for it
    if max_first_error_offset > spans[starting_spans_idx].start || propagate_error {
        working_set.parse_errors.extend(best_guess_errors);
        working_set.parse_warnings.extend(best_guess_warnings);
        working_set.delta.scope.extend(best_guess_scopes);
        let (value, end) = best_guess.expect("best_guess should not be None here!");
        *spans_idx = end;
        value
    } else {
        // The garbage covers only the first span. Each attempt moved `spans_idx` forward, so
        // put it back, or the spans the last attempt consumed would get no argument at all.
        *spans_idx = starting_spans_idx;
        working_set.error(ParseError::ExpectedWithStringMsg(
            format!("one of a list of accepted shapes: {possible_shapes:?}"),
            spans[starting_spans_idx],
        ));
        Expression::garbage(working_set, spans[starting_spans_idx])
    }
}

pub fn parse_multispan_value(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    spans_idx: &mut usize,
    shape: &SyntaxShape,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parse multispan value");
    match shape {
        SyntaxShape::VarWithOptType => {
            trace!("parsing: var with opt type");

            let (expr, annotation) = crate::parser::parse_var_with_opt_type(
                working_set,
                spans,
                spans_idx,
                false,
                input_type,
            );
            // `$value | let {$a}` destructures the pipeline input, which only `let` gets here.
            if let (Expr::Pattern(pattern), Some(input_type)) = (&expr.expr, input_type) {
                match annotation {
                    Some(annotation) if !type_compatible(&annotation, input_type) => working_set
                        .error(ParseError::TypeMismatch(
                            annotation,
                            input_type.clone(),
                            expr.span,
                        )),
                    Some(_) => {}
                    None => crate::parse_patterns::check_binding_type(
                        working_set,
                        pattern,
                        input_type,
                        expr.span,
                    ),
                }
            }
            expr
        }
        SyntaxShape::RowCondition => {
            trace!("parsing: row condition");
            let arg = crate::parser::parse_row_condition(working_set, &spans[*spans_idx..]);
            *spans_idx = spans.len() - 1;

            arg
        }
        SyntaxShape::MathExpression => {
            trace!("parsing: math expression");

            let span = Span::concat(&spans[*spans_idx..]);
            let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
                *spans_idx = spans.len().saturating_sub(1);
                return garbage(working_set, span);
            };
            let arg = crate::parser::parse_math_expression(
                working_set,
                &spans[*spans_idx..],
                None,
                input_type,
            );
            *spans_idx = spans.len() - 1;

            arg
        }
        SyntaxShape::OneOf(possible_shapes) => parse_oneof(
            working_set,
            spans,
            spans_idx,
            possible_shapes,
            true,
            input_type,
        ),

        SyntaxShape::Expression => {
            trace!("parsing: expression");

            let span = Span::concat(&spans[*spans_idx..]);
            let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
                *spans_idx = spans.len().saturating_sub(1);
                return garbage(working_set, span);
            };
            // is it subexpression?
            // Not sure, but let's make it not, so the behavior is the same as previous version of nushell.
            let arg =
                crate::parser::parse_expression(working_set, &spans[*spans_idx..], input_type);
            *spans_idx = spans.len().saturating_sub(1);

            arg
        }
        SyntaxShape::Signature => {
            trace!("parsing: signature");

            let sig = crate::parser::parse_full_signature(working_set, &spans[*spans_idx..], false);
            *spans_idx = spans.len().saturating_sub(1);

            sig
        }
        SyntaxShape::ExternalSignature => {
            trace!("parsing: external signature");

            let sig = crate::parser::parse_full_signature(working_set, &spans[*spans_idx..], true);
            *spans_idx = spans.len().saturating_sub(1);

            sig
        }
        SyntaxShape::Keyword(keyword, arg) => {
            trace!(
                "parsing: keyword({}) {:?}",
                String::from_utf8_lossy(keyword),
                arg
            );
            let arg_span = spans[*spans_idx];

            let arg_contents = working_set.get_span_contents(arg_span);

            if arg_contents != keyword {
                // When keywords mismatch, this is a strong indicator of something going wrong.
                // We won't often override the current error, but as this is a strong indicator
                // go ahead and override the current error and tell the user about the missing
                // keyword/literal.
                working_set.error(ParseError::ExpectedKeyword(
                    String::from_utf8_lossy(keyword).into(),
                    arg_span,
                ))
            }

            *spans_idx += 1;
            if *spans_idx >= spans.len() {
                working_set.error(ParseError::KeywordMissingArgument(
                    arg.to_string(),
                    String::from_utf8_lossy(keyword).into(),
                    Span::new(spans[*spans_idx - 1].end, spans[*spans_idx - 1].end),
                ));
                let keyword = Keyword {
                    keyword: keyword.as_slice().into(),
                    span: spans[*spans_idx - 1],
                    expr: Expression::garbage(working_set, arg_span),
                };
                return Expression::new(
                    working_set,
                    Expr::Keyword(Box::new(keyword)),
                    arg_span,
                    Type::Any,
                );
            }

            let keyword = Keyword {
                keyword: keyword.as_slice().into(),
                span: spans[*spans_idx - 1],
                expr: parse_multispan_value(working_set, spans, spans_idx, arg, input_type),
            };

            // Extract fields before boxing so the whole Keyword tree can be moved in.
            let kw_span = keyword.span;
            let expr_span = keyword.expr.span;
            let ty = keyword.expr.ty.clone();
            Expression::new(
                working_set,
                Expr::Keyword(Box::new(keyword)),
                kw_span.merge(expr_span),
                ty,
            )
        }
        _ => {
            // All other cases are single-span values
            let arg_span = spans[*spans_idx];

            crate::parser::parse_value(working_set, arg_span, shape, input_type)
        }
    }
}

pub struct ParsedInternalCall {
    pub call: Box<Call>,
    pub output: Type,
    pub call_kind: CallKind,
}

/// Sometimes the arguments of an internal command need to be parsed in dedicated functions, e.g. `parse_module`.
/// If so, `parse_internal_call` should be called with the appropriate parsing level to avoid repetition.
///
/// Defaults to `ArgumentParsingLevel::Full`
#[derive(Default)]
pub enum ArgumentParsingLevel {
    #[default]
    Full,
    /// Parse only the first `k` arguments
    FirstK { k: usize },
}

/// Build a `Spanned<String>` for a short flag character at the given span.
#[inline]
fn short_spanned(short: char, span: Span) -> Spanned<String> {
    Spanned {
        item: short.to_string(),
        span,
    }
}

/// Fill in the value of a flag that an alias's expansion ends with.
///
/// `alias myfind = find -r` stores `-r` without its value. `myfind 'txt$'` should parse like
/// `find -r 'txt$'`, so the first word after the alias becomes the value. If there is no word,
/// the missing value is reported at `command_span`, the alias's name. `myfind --help` (or `-h`)
/// still asks for help instead of searching for `--help`. Returns how many of `spans` were used.
fn fill_alias_flag_value(
    working_set: &mut StateWorkingSet,
    call: &mut Call,
    signature: &Signature,
    command_span: Span,
    spans: &[Span],
    allow_null: bool,
) -> usize {
    let Some(Argument::Named((long, short, None))) = call.arguments.last() else {
        return 0;
    };
    let flag = match short.as_ref().and_then(|short| short.item.chars().next()) {
        Some(short) if long.item.is_empty() => signature.get_short_flag(short),
        _ => signature.get_long_flag(&long.item),
    };
    // A switch has no value to fill.
    let Some(shape) = flag.and_then(|flag| flag.arg) else {
        return 0;
    };
    let long_name = long.item.clone();

    let Some(&value_span) = spans.first() else {
        working_set.error(ParseError::MissingFlagParam(
            shape.to_string(),
            command_span,
        ));
        return 0;
    };
    let help_short = signature.get_long_flag("help").and_then(|flag| flag.short);
    let asks_for_help = match working_set.get_span_contents(value_span) {
        b"--help" => true,
        [b'-', short] => help_short == Some(char::from(*short)),
        _ => false,
    };
    if asks_for_help {
        return 0;
    }

    // The flag's name spans come from the alias definition, maybe in another file. With the
    // value's span from here, `Argument::span` would run from one to the other, so the name
    // gets an empty span where the value starts. It stays clear of the alias name, which
    // highlighting colors as a command.
    let name_span = Span::new(value_span.start, value_span.start);
    let value = parse_flag_value(working_set, value_span, &shape, allow_null);
    let (_, value) = ensure_flag_arg_type(working_set, long_name, value, &shape, name_span);
    // In a short flag batch such as `-ir`, each flag has its own span (#12925). Before the
    // last flag's name loses its span, hand that part of the word to the flag before it, so
    // the batch's spans still cover the whole word and a completer reads `-ir`, not `-i`.
    if let [
        ..,
        Argument::Named((previous, previous_short, _)),
        Argument::Named((last, _, _)),
    ] = call.arguments.as_mut_slice()
        && previous.span.end == last.span.start
    {
        previous.span.end = last.span.end;
        if let Some(short) = previous_short {
            short.span.end = last.span.end;
        }
    }
    if let Some(Argument::Named((long, short, slot))) = call.arguments.last_mut() {
        long.span = name_span;
        if let Some(short) = short {
            short.span = name_span;
        }
        *slot = Some(value);
    }
    1
}

pub fn parse_internal_call(
    working_set: &mut StateWorkingSet,
    command_span: Span,
    spans: &[Span],
    decl_id: DeclId,
    arg_parsing_level: ArgumentParsingLevel,
    input_type: Option<&Type>,
) -> ParsedInternalCall {
    trace!("parsing: internal call (decl id: {})", decl_id.get());

    let mut call = Call::new(command_span);
    call.decl_id = decl_id;
    call.head = command_span;
    let _ = working_set.add_span(call.head);

    let decl = working_set.get_decl(decl_id);
    let signature = working_set.get_signature_shared(decl_id);

    enum SpecialCmd {
        Let,
        Def,
        Match,
        If,
    }

    impl SpecialCmd {
        fn from_str(s: &str) -> Option<Self> {
            Some(match s {
                "let" => Self::Let,
                "def" => Self::Def,
                "match" => Self::Match,
                "if" => Self::If,
                _ => return None,
            })
        }
    }

    let special_cmd = decl
        .is_keyword()
        .then(|| decl.name())
        .and_then(SpecialCmd::from_str);

    // TODO: Throw an actual error here, instead of leaning on later type checking code
    //
    // `Type::Nothing` is added to inputs to allow uses like:
    // `ls | sort-by { open -r $in.name | lines | length }`
    // see https://github.com/nushell/nushell/pull/14922
    // Incorrect behavior this may cause will be handled by
    // `check_pipeline_type` in crates/nu-parser/src/type_check.rs
    let output = working_set
        .call_output_type(decl_id, &signature, input_type)
        .unwrap_or(Type::Error);

    // This is necessary for some keywords to have proper expression types.
    // `2 | let x | let y`
    // - `$x` should be `int`
    // - `$y` should also be `int`, but for that `let x` as an expression must have the type `int`
    let mut output_override = None;

    let deprecation = decl.deprecation_info();

    // storing the var ID for later due to borrowing issues
    let lib_dirs_var_id = match decl.name() {
        "use" | "overlay use" | "source-env" if decl.is_keyword() => {
            find_dirs_var(working_set, crate::parse_source::LIB_DIRS_VAR)
        }
        "nu-check" if decl.is_builtin() => {
            find_dirs_var(working_set, crate::parse_source::LIB_DIRS_VAR)
        }
        _ => None,
    };

    // The index into the positional parameter in the definition
    let mut positional_idx = 0;

    // The index into the spans of argument data given to parse
    // Starting at the first argument
    let mut spans_idx = 0;

    let mut is_alias = false;
    if let Some(alias) = decl.as_alias() {
        is_alias = true;
        if let Expression {
            expr: Expr::Call(wrapped_call),
            ..
        } = &alias.wrapped_call
        {
            // Replace this command's call with the aliased call, but keep the alias name
            call = *wrapped_call.clone();
            call.head = command_span;
            // Skip positionals passed to aliased call
            positional_idx = call.positional_iter().count();
        } else {
            working_set.error(ParseError::UnknownState(
                "Alias does not point to internal call.".to_string(),
                command_span,
            ));
            return ParsedInternalCall {
                call: Box::new(call),
                output: Type::Any,
                call_kind: CallKind::Invalid,
            };
        }
    }

    if let Some(var_id) = lib_dirs_var_id {
        call.set_parser_info(
            DIR_VAR_PARSER_INFO.to_owned(),
            Expression::new(working_set, Expr::Var(var_id), call.head, Type::Any),
        );
    }

    if signature.creates_scope {
        working_set.enter_scope();
    }

    // After alias resolution, call.decl_id names the aliased command.
    let is_known_external = working_set.get_decl(call.decl_id).is_known_external();
    let allow_null_flag_value = !is_known_external;
    if is_known_external && matches!(arg_parsing_level, ArgumentParsingLevel::Full) {
        warn_about_other_shell_syntax(working_set, spans, Some(&signature));
    }
    let mut end_of_options = false;

    let split_spans_storage = if !is_known_external
        && !is_alias
        && matches!(arg_parsing_level, ArgumentParsingLevel::Full)
    {
        split_missing_space_spans(working_set, &signature, spans)
    } else {
        None
    };
    let spans: &[Span] = split_spans_storage.as_deref().unwrap_or(spans);

    if is_alias {
        spans_idx = fill_alias_flag_value(
            working_set,
            &mut call,
            &signature,
            command_span,
            spans,
            allow_null_flag_value,
        );
    }

    // Commands that pass unknown arguments through (extern, def --wrapped, exec, etc.) forward
    // a flag the signature doesn't declare to the program instead of reporting it.
    // `extern --strict` reports it, except for the words `strict_extern_forwards` accepts.
    let forwards_unknown_flag = |word: &[u8]| {
        signature.allows_unknown_args
            && (!signature.rejects_unknown_flags || strict_extern_forwards(word))
    };

    while spans_idx < spans.len() {
        let arg_span = spans[spans_idx];

        let starting_error_count = working_set.parse_errors.len();

        // If we've seen --, skip all flag parsing and go straight to positional parsing
        if !end_of_options {
            // Check if we're on a long flag, if so, parse
            let flag_parse_result = parse_long_flag(
                working_set,
                spans,
                &mut spans_idx,
                &signature,
                allow_null_flag_value,
            );

            match flag_parse_result {
                LongFlagParseResult::EndOfOptions => {
                    // Switch to positional-only mode so subsequent flags aren't parsed.
                    end_of_options = true;

                    if signature.allows_unknown_args {
                        // For commands that pass through unknown args (extern, def --wrapped,
                        // exec, etc.), -- itself must be forwarded to the underlying program.
                        let arg = parse_unknown_arg(working_set, arg_span, &signature);
                        call.add_unknown(arg);
                    }

                    spans_idx += 1;
                    continue;
                }
                LongFlagParseResult::FoundFlag(long_name, arg) => {
                    // We found a long flag, like --bar. Errors in its value (an unknown flag
                    // in `--bar (ls --baz)`) stay reported.
                    call.add_named((long_name, None, arg));

                    spans_idx += 1;
                    continue;
                }
                LongFlagParseResult::UnknownFlag(long_name) => {
                    if forwards_unknown_flag(working_set.get_span_contents(arg_span)) {
                        working_set.parse_errors.truncate(starting_error_count);
                        let arg = parse_unknown_arg(working_set, arg_span, &signature);

                        call.add_unknown(arg);
                    } else {
                        call.add_named((long_name, None, None));
                    }

                    spans_idx += 1;
                    continue;
                }
                LongFlagParseResult::NoFlag => {
                    // No long flag found, continue to short flag parsing
                }
            }
        }

        // Only try short flag parsing if we haven't seen -- yet
        if !end_of_options {
            let starting_error_count = working_set.parse_errors.len();

            // Check if we're on a short flag or group of short flags, if so, parse.
            // A known external's program reads `-j8` as `-j 8`, so its value can be attached.
            let short_flags = parse_short_flags(
                working_set,
                spans,
                &mut spans_idx,
                positional_idx,
                &signature,
                is_known_external,
            );

            if let Some(ShortFlags {
                flags,
                attached_value,
            }) = short_flags
            {
                let unknown_flag = working_set.parse_errors[starting_error_count..]
                    .iter()
                    .any(|x| matches!(x, ParseError::UnknownFlag(_, _, _, _)));

                if unknown_flag && forwards_unknown_flag(working_set.get_span_contents(arg_span)) {
                    working_set.parse_errors.truncate(starting_error_count);
                    let arg = parse_unknown_arg(working_set, arg_span, &signature);

                    call.add_unknown(arg);
                } else if let Some((flag, value_span)) = attached_value.filter(|_| !unknown_flag) {
                    // A word with an attached value goes to the program as written. It names only
                    // declared flags, so `extern --strict` takes it too. Its value is checked as
                    // `-j 8` checks `8`, and the word is a string, not one of the rest arguments.
                    // A value that starts with `$` or `(` reads differently inside the word
                    // (`-Z$x` stays as written, `-j(1 + 2)` becomes `-j3`), so it isn't checked.
                    let checkable =
                        !matches!(working_set.get_span_contents(value_span), [b'$' | b'(', ..]);
                    if let Some(arg_shape) = flag.arg.as_ref().filter(|_| checkable) {
                        let value = parse_flag_value(
                            working_set,
                            value_span,
                            arg_shape,
                            allow_null_flag_value,
                        );
                        ensure_flag_arg_type(working_set, flag.long, value, arg_shape, value_span);
                    }
                    let arg = crate::parser::parse_value(
                        working_set,
                        arg_span,
                        &SyntaxShape::String,
                        None,
                    );

                    call.add_unknown(arg);
                } else {
                    // Each flag gets its own span, so a batch such as `-ra` isn't
                    // reported as two flags that both cover `-ra` (#12925).
                    for (flag, flag_span) in flags {
                        let _ = working_set.add_span(spans[spans_idx]);

                        if let Some(arg_shape) = flag.arg {
                            if let Some(arg) = spans.get(spans_idx + 1) {
                                let arg = parse_flag_value(
                                    working_set,
                                    *arg,
                                    &arg_shape,
                                    allow_null_flag_value,
                                );
                                let (arg_name, val_expression) = ensure_flag_arg_type(
                                    working_set,
                                    flag.long.clone(),
                                    arg.clone(),
                                    &arg_shape,
                                    flag_span,
                                );

                                if flag.long.is_empty() {
                                    if let Some(short) = flag.short {
                                        call.add_named((
                                            arg_name,
                                            Some(short_spanned(short, flag_span)),
                                            Some(val_expression),
                                        ));
                                    }
                                } else {
                                    call.add_named((arg_name, None, Some(val_expression)));
                                }
                                spans_idx += 1;
                            } else {
                                // Point at the flag that needs the value, not the whole batch.
                                working_set.error(ParseError::MissingFlagParam(
                                    arg_shape.to_string(),
                                    flag_span,
                                ));
                                // NOTE: still need to cover this incomplete flag in the final expression
                                // see https://github.com/nushell/nushell/issues/16375
                                // Preserve the flag's identity so completion can tell
                                // which flag is still awaiting a value.
                                call.add_named((
                                    Spanned {
                                        item: flag.long.clone(),
                                        span: flag_span,
                                    },
                                    flag.short.map(|short| short_spanned(short, flag_span)),
                                    None,
                                ));
                            }
                        } else if flag.long.is_empty() {
                            if let Some(short) = flag.short {
                                call.add_named((
                                    Spanned {
                                        item: String::new(),
                                        span: flag_span,
                                    },
                                    Some(short_spanned(short, flag_span)),
                                    None,
                                ));
                            }
                        } else {
                            call.add_named((
                                Spanned {
                                    item: flag.long.clone(),
                                    span: flag_span,
                                },
                                None,
                                None,
                            ));
                        }
                    }
                }

                spans_idx += 1;
                continue;
            }
        } // end if !end_of_options (short flags)

        {
            let contents = working_set.get_span_contents(spans[spans_idx]);
            let can_rest_spread =
                signature.rest_positional.is_some() || signature.allows_unknown_args;
            // Named flag spreads (`...{flag: value}`) need at least one real named param.
            let can_named_spread = signature.named.iter().any(|n| n.long != "help");

            // Explicit record spread: `...{ preserve: $p, recursive: true }`
            // (must be checked before list extract, which also accepts `$`/`(` forms)
            if let Some(Spanned {
                span: spread_arg_span,
                ..
            }) = extract_spread_record(contents.into_spanned(spans[spans_idx]))
            {
                let after_dots = working_set.get_span_contents(spread_arg_span);
                if after_dots.first() == Some(&b'{') {
                    if !can_named_spread {
                        working_set.error(ParseError::UnexpectedSpreadArg(
                            signature.call_signature(),
                            arg_span,
                        ));
                        call.add_positional(Expression::garbage(working_set, arg_span));
                    } else {
                        // Field types / unknown keys are validated at runtime against the signature.
                        let args = crate::parser::parse_value(
                            working_set,
                            spread_arg_span,
                            &SyntaxShape::Record(std::iter::empty().collect()),
                            None,
                        );
                        call.add_spread(args);
                    }
                    spans_idx += 1;
                    continue;
                }
            }

            if let Some(Spanned {
                span: spread_arg_span,
                ..
            }) = extract_spread_list(contents.into_spanned(spans[spans_idx]))
            {
                let after_dots = working_set.get_span_contents(spread_arg_span);
                let is_explicit_list = after_dots.first() == Some(&b'[');
                // `...$var` / `...(expr)` may be a rest list or a named-flag record at runtime.
                let is_dynamic = matches!(after_dots.first(), Some(b'$' | b'('));

                if is_explicit_list {
                    if !can_rest_spread {
                        working_set.error(ParseError::UnexpectedSpreadArg(
                            signature.call_signature(),
                            arg_span,
                        ));
                        call.add_positional(Expression::garbage(working_set, arg_span));
                    } else if positional_idx < signature.required_positional.len() {
                        working_set.error(ParseError::MissingPositional(
                            signature.required_positional[positional_idx].name.clone(),
                            Span::new(spans[spans_idx].start, spans[spans_idx].start),
                            signature.call_signature(),
                        ));
                        call.add_positional(Expression::garbage(working_set, arg_span));
                    } else {
                        let rest_shape = match &signature.rest_positional {
                            Some(arg) if matches!(arg.shape, SyntaxShape::ExternalArgument) => {
                                // External args aren't parsed inside lists in spread position.
                                SyntaxShape::Any
                            }
                            Some(arg) => arg.shape.clone(),
                            None => SyntaxShape::Any,
                        };
                        let args = crate::parser::parse_value(
                            working_set,
                            spread_arg_span,
                            &SyntaxShape::List(Box::new(rest_shape)),
                            None,
                        );
                        call.add_spread(args);
                        positional_idx = signature.required_positional.len()
                            + signature.optional_positional.len();
                    }
                } else if is_dynamic {
                    if !can_rest_spread && !can_named_spread {
                        working_set.error(ParseError::UnexpectedSpreadArg(
                            signature.call_signature(),
                            arg_span,
                        ));
                        call.add_positional(Expression::garbage(working_set, arg_span));
                    } else if can_rest_spread
                        && !can_named_spread
                        && positional_idx < signature.required_positional.len()
                    {
                        // Pure rest spreads cannot fill required positionals.
                        working_set.error(ParseError::MissingPositional(
                            signature.required_positional[positional_idx].name.clone(),
                            Span::new(spans[spans_idx].start, spans[spans_idx].start),
                            signature.call_signature(),
                        ));
                        call.add_positional(Expression::garbage(working_set, arg_span));
                    } else {
                        // Parse as Any so both lists (rest) and records (named flags) work.
                        // Do not advance positional_idx when named spreads are possible: a
                        // flag record does not consume positionals, so `f ...$flags a` must
                        // still bind `a`. Pure rest-only commands still advance below.
                        let args = crate::parser::parse_value(
                            working_set,
                            spread_arg_span,
                            &SyntaxShape::Any,
                            None,
                        );
                        call.add_spread(args);
                        if can_rest_spread && !can_named_spread {
                            positional_idx = signature.required_positional.len()
                                + signature.optional_positional.len();
                        }
                    }
                } else {
                    // Unreachable for extract_spread_list, but keep a safe fallback.
                    working_set.error(ParseError::UnexpectedSpreadArg(
                        signature.call_signature(),
                        arg_span,
                    ));
                    call.add_positional(Expression::garbage(working_set, arg_span));
                }

                spans_idx += 1;
                continue;
            }
        }

        // Parse a positional arg if there is one
        if let Some(positional) = signature.get_positional(positional_idx) {
            let mut end =
                calculate_end_span(working_set, &signature, spans, spans_idx, positional_idx);

            // When a type annotation has an unclosed `<...>` and the following argument (`{ ... }`,
            // `=`, `in`) hasn't been written yet (e.g. mid-input in the REPL), include the rest of
            // the command in the type span so the parser reports `Unclosed(">")` rather than
            // splitting the unfinished type into the next positional.
            if end < spans.len() {
                let type_spans = match positional.shape {
                    SyntaxShape::Signature
                        if !working_set.get_span_contents(spans[end]).starts_with(b"{") =>
                    {
                        Some(&spans[spans_idx..])
                    }
                    SyntaxShape::VarWithOptType
                        if working_set
                            .get_span_contents(spans[spans_idx])
                            .ends_with(b":")
                            && !spans[end..].iter().any(|&s| {
                                matches!(working_set.get_span_contents(s), b"=" | b"in")
                            }) =>
                    {
                        Some(&spans[spans_idx + 1..])
                    }
                    _ => None,
                };
                if let Some(type_spans) = type_spans {
                    let mut depth = 0;
                    for &span in type_spans {
                        crate::lite_parser::update_type_angle_depth(
                            working_set.get_span_contents(span),
                            &mut depth,
                        );
                    }
                    if depth > 0 {
                        end = spans.len();
                    }
                }
            }

            // Missing arguments before next keyword
            if end == spans_idx {
                let prev_span = if spans_idx == 0 {
                    command_span
                } else {
                    spans[spans_idx - 1]
                };
                let whitespace_span = Span::new(prev_span.end, spans[spans_idx].start);
                working_set.error(ParseError::MissingPositional(
                    positional.name.clone(),
                    whitespace_span,
                    signature.call_signature(),
                ));
                call.add_positional(Expression::garbage(working_set, whitespace_span));
                positional_idx += 1;
                continue;
            }
            debug_assert!(end <= spans.len());

            if spans[..end].is_empty() || spans_idx == end {
                working_set.error(ParseError::MissingPositional(
                    positional.name.clone(),
                    Span::new(spans[spans_idx].end, spans[spans_idx].end),
                    signature.call_signature(),
                ));
                positional_idx += 1;
                continue;
            }

            let compile_error_count = working_set.compile_errors.len();

            // HACK: avoid repeated parsing of argument values in special cases
            // see https://github.com/nushell/nushell/issues/16398
            let arg = match arg_parsing_level {
                ArgumentParsingLevel::FirstK { k } if k <= positional_idx => {
                    Expression::garbage(working_set, spans[spans_idx])
                }
                _ => {
                    let input_type: Option<Type> = match special_cmd {
                        // `let` can assigned from pipeline input, input type is necessary to infer
                        // the variable's type correctly
                        Some(SpecialCmd::Let)
                            if let SyntaxShape::VarWithOptType = &positional.shape =>
                        {
                            output_override = input_type.cloned();
                            input_type.cloned()
                        }
                        // in a def block, the pipeline input type should be inferred based on the
                        // command input-output signature
                        Some(SpecialCmd::Def) if &positional.name == "block" => {
                            // if we're parsing the `block`, the previous item is the signature
                            match call.arguments.last() {
                                Some(Argument::Positional(Expression {
                                    expr: Expr::Signature(sig),
                                    ..
                                })) => Some(sig.get_input_type()),
                                _ => None,
                            }
                        }
                        Some(SpecialCmd::If) if positional_idx >= 1 => input_type.cloned(),
                        Some(SpecialCmd::Match) if &positional.name == "match_block" => {
                            input_type.cloned()
                        }
                        _ => None,
                    };

                    // HACK: `def` block parameter is of type `closure`, which is wrong.
                    // However, that's used to make sure `def` blocks don't capture mutable
                    // variables. (Which is also a HACK)
                    //
                    // Closure bodies do not get pipeline input type, but `def` bodies should.
                    // Thus, we work around the mentioned hack with another one here.
                    //
                    // This is of course unideal, but it's the way to go to fix the issue without a
                    // big refactor, which could neither be done in time for the 0.114.1 patch
                    // release, nor would it be appropriate to include in a patch release.
                    let expr = match special_cmd {
                        Some(SpecialCmd::Def) if &positional.name == "block" => {
                            let starting_error_count = working_set.parse_errors.len();

                            let out = crate::parse_expressions::parse_closure_expression(
                                working_set,
                                &positional.shape,
                                spans[spans_idx],
                                input_type.as_ref(),
                            );

                            if let Expr::Closure(_) = out.expr {
                                out
                            } else {
                                // on failure, we fallback to the normal code path to keep errors
                                // the same as before this hack
                                working_set.parse_errors.truncate(starting_error_count);
                                parse_multispan_value(
                                    working_set,
                                    &spans[..end],
                                    &mut spans_idx,
                                    &positional.shape,
                                    input_type.as_ref(),
                                )
                            }
                        }
                        _ => parse_multispan_value(
                            working_set,
                            &spans[..end],
                            &mut spans_idx,
                            &positional.shape,
                            input_type.as_ref(),
                        ),
                    };

                    match special_cmd {
                        Some(SpecialCmd::Match) if &positional.name == "match_block" => {
                            output_override = Some(expr.ty.clone());
                        }
                        Some(SpecialCmd::If)
                            if positional_idx == 1
                                && let Expr::Block(block_id) = &expr.expr =>
                        {
                            let block = working_set.get_block(*block_id);
                            let ty = match block.pipelines.is_empty() {
                                false => block.output_type(),
                                true => input_type.unwrap_or(Type::Any),
                            };

                            output_override = Some(match output_override {
                                Some(existing_ty) => existing_ty.union(ty),
                                None => ty,
                            });
                        }
                        Some(SpecialCmd::If)
                            if positional_idx == 2
                                && let Expr::Keyword(kw) = &expr.expr =>
                        {
                            let ty = match &kw.expr.expr {
                                Expr::Block(block_id) => {
                                    let block = working_set.get_block(*block_id);
                                    match block.pipelines.is_empty() {
                                        false => block.output_type(),
                                        true => input_type.unwrap_or(Type::Any),
                                    }
                                }
                                _ => kw.expr.ty.clone(),
                            };

                            output_override = Some(match output_override {
                                Some(existing_ty) => existing_ty.union(ty),
                                None => ty,
                            });
                        }
                        _ => {}
                    };

                    expr
                }
            };

            // HACK: try-catch's signature defines the catch block as a Closure, even though it's
            // used like a Block. Because closures are compiled eagerly, this ends up making the
            // following code technically invalid:
            // ```nu
            // loop { try { } catch {|e| break } }
            // ```
            // Thus, we discard the compilation error here, but only the clause's own: when the
            // clause's closure compiled, the error comes from a closure or `def` body nested in
            // it, which is compiled on its own and really is outside any loop.
            if let SyntaxShape::OneOf(ref shapes) = positional.shape {
                for one_shape in shapes {
                    if let SyntaxShape::Keyword(keyword, ..) = one_shape
                        && keyword == b"catch"
                        && let [nu_protocol::CompileError::NotInALoop { .. }] =
                            &working_set.compile_errors[compile_error_count..]
                        && let Expr::Keyword(clause) = &arg.expr
                        && let Expr::Closure(block_id) = clause.expr.expr
                        && working_set.get_block(block_id).ir_block.is_none()
                    {
                        working_set.compile_errors.truncate(compile_error_count);
                    }
                }
            }

            let arg = if !type_compatible(&positional.shape.to_type(), &arg.ty) {
                let expected = positional.shape.to_type();
                // Only the rest parameter can take a spread, so only it gets the hint.
                let is_rest = positional_idx
                    >= signature.required_positional.len() + signature.optional_positional.len();
                let error = if is_rest && is_list_for_scalar(&expected, &arg.ty) {
                    ParseError::TypeMismatchHelp(
                        expected,
                        arg.ty,
                        arg.span,
                        LIST_SPREAD_HINT.into(),
                    )
                } else {
                    ParseError::TypeMismatch(expected, arg.ty, arg.span)
                };
                working_set.error(error);
                Expression::garbage(working_set, arg.span)
            } else {
                arg
            };

            call.add_positional(arg);
            positional_idx += 1;
        } else if signature.allows_unknown_args {
            let arg = parse_unknown_arg(working_set, arg_span, &signature);

            call.add_unknown(arg);
        } else {
            call.add_positional(Expression::garbage(working_set, arg_span));
            working_set.error(ParseError::ExtraPositional(
                signature.call_signature(),
                arg_span,
            ))
        }

        spans_idx += 1;
    }

    // TODO: Inline `check_call`,
    // move missing positional checking into the while loop above with two pointers.
    // Maybe more `CallKind::Invalid` if errors found during argument parsing.
    let call_kind = check_call(working_set, command_span, &signature, &call);

    deprecation
        .into_iter()
        .filter_map(|entry| entry.parse_warning(&signature.name, &call))
        .for_each(|warning| {
            // FIXME: if two flags are deprecated and both are used in one command,
            // the second flag's deprecation won't show until the first flag is removed
            // (but it won't be flagged as reported until it is actually reported)
            working_set.warning(warning);
        });

    if signature.creates_scope {
        working_set.exit_scope();
    }

    match special_cmd {
        // Not having an else branch means the output can be `nothing`
        Some(SpecialCmd::If) if call.arguments.len() < 3 => {
            output_override = output_override.map(|ty| ty.union(Type::Nothing))
        }
        _ => {}
    }

    let output = output_override.unwrap_or(output);

    ParsedInternalCall {
        call: Box::new(call),
        output,
        call_kind,
    }
}

/// Wrap `output` in a `with-env` call for environment shorthands.
pub(crate) fn wrap_with_env(
    working_set: &mut StateWorkingSet,
    output: Expression,
    env_vars: Vec<(Expression, Expression)>,
    record_span: Span,
    closure_span: Span,
) -> Expression {
    if env_vars.is_empty() {
        return output;
    }

    let Some(decl_id) = working_set.find_decl(b"with-env") else {
        return output;
    };

    let ty = output.ty.clone();
    let output_span = output.span;
    let mut block = Block {
        pipelines: vec![Pipeline::from_vec(vec![output])],
        span: Some(closure_span),
        ..Default::default()
    };
    compile_block(working_set, &mut block);
    let block_id = working_set.add_block(Arc::new(block));

    let env_vars = env_vars
        .into_iter()
        .map(|(name, value)| RecordItem::Pair(name, value))
        .collect();
    let arguments = vec![
        Argument::Positional(Expression::new(
            working_set,
            Expr::Record(env_vars),
            record_span,
            Type::Any,
        )),
        Argument::Positional(Expression::new(
            working_set,
            Expr::Closure(block_id),
            output_span,
            Type::Closure,
        )),
    ];
    let expr = Expr::Call(Box::new(Call {
        head: Span::unknown(),
        decl_id,
        arguments,
        parser_info: HashMap::new(),
    }));
    Expression::new(working_set, expr, closure_span, ty)
}

pub fn parse_call(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    head: Span,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: call");
    let call_span = Span::concat(spans);

    if spans.is_empty() {
        working_set.error(ParseError::UnknownState(
            "Encountered command with zero spans".into(),
            call_span,
        ));
        return garbage(working_set, head);
    }

    let call_sigil = match working_set.get_span_contents(spans[0]).first() {
        Some(b'^') => Some(b'^'),
        Some(b'%') => Some(b'%'),
        _ => None,
    };

    let mut adjusted_spans = Vec::new();
    let resolution_spans = match call_sigil {
        Some(b'^') | Some(b'%') => {
            adjusted_spans.reserve(spans.len());
            adjusted_spans.push(Span::new(spans[0].start + 1, spans[0].end));
            adjusted_spans.extend_from_slice(&spans[1..]);
            adjusted_spans.as_slice()
        }
        _ => spans,
    };

    // `^` always forces external command parsing and must bypass declaration
    // resolution, even when an internal command with the same name exists.
    if call_sigil == Some(b'^') {
        trace!("parsing: forced external call");
        return parse_external_call(working_set, resolution_spans, call_span);
    }

    // Check if we have a percent sigil with a dynamic head (variable or expression).
    // Supports two token layouts:
    //   - single token: `%$cmd` or `%($cmd)` — stripping `%` leaves `$cmd` / `($cmd)` in [0]
    //   - two tokens:   `%` and `($cmd)`    — stripping `%` leaves an empty span in [0]; head is [1]
    // If so, defer builtin validation to runtime (the IR compiler will rewrite to `run-internal`).
    if call_sigil == Some(b'%') && !resolution_spans.is_empty() {
        // Locate the actual head span, skipping an empty leading span.
        let (head_idx, head_span) = {
            let first = working_set.get_span_contents(resolution_spans[0]);
            if first.is_empty() && resolution_spans.len() > 1 {
                (1, resolution_spans[1])
            } else {
                (0, resolution_spans[0])
            }
        };

        let dynamic_head_contents = working_set.get_span_contents(head_span);
        let is_dynamic_head = !dynamic_head_contents.is_empty()
            && (dynamic_head_contents[0] == b'$' || dynamic_head_contents[0] == b'(');

        if is_dynamic_head {
            trace!("parsing: dynamic percent builtin dispatch");

            let head_expr = crate::parser::parse_expression(working_set, &[head_span], input_type);

            // Create a placeholder call; the IR compiler will rewrite this to `run-internal`.
            let mut call = Call::new(call_span);
            call.decl_id = DeclId::new(0);

            // Store the head expression for the IR compiler to pick up.
            call.set_parser_info(PERCENT_FORCED_BUILTIN_PARSER_INFO.to_string(), head_expr);

            // The builtin is only known at runtime, so parse its arguments the way `run` parses a
            // script's: without a signature, for `run-internal` to bind to the builtin's.
            add_script_arguments(working_set, &mut call, &resolution_spans[head_idx + 1..]);

            return Expression::new(
                working_set,
                Expr::Call(Box::new(call)),
                call_span,
                Type::Any,
            );
        }
    }

    let (cmd_start, pos, _name, maybe_decl_id) = if call_sigil == Some(b'%') {
        find_longest_decl_with_command_type(working_set, resolution_spans, CommandType::Builtin)
    } else {
        find_longest_decl(working_set, resolution_spans)
    };

    if let Some(decl_id) = maybe_decl_id {
        // Before the internal parsing we check if there is no let or alias declarations
        // that are missing their name, e.g.: let = 1 or alias = 2
        if resolution_spans.len() > 1 {
            let test_equal = working_set.get_span_contents(resolution_spans[1]);

            if test_equal == *b"=" {
                trace!("incomplete statement");

                working_set.error(ParseError::UnknownState(
                    "Incomplete statement".into(),
                    call_span,
                ));
                return garbage(working_set, call_span);
            }
        }

        let decl = working_set.get_decl(decl_id);
        let alias_env_vars = decl
            .as_alias()
            .map(|alias| alias.env_vars.clone())
            .unwrap_or_default();
        let env_span = Span::merge_many(
            alias_env_vars
                .iter()
                .flat_map(|(name, value)| [name.span, value.span]),
        );

        let parsed_call = if let Some(alias) = decl.as_alias() {
            if let Expression {
                expr: Expr::ExternalCall(head, args),
                span: _,
                span_id: _,
                ty,
            } = &alias.clone().wrapped_call
            {
                trace!("parsing: alias of external call");

                let mut head = head.clone();
                head.span = Span::concat(&resolution_spans[cmd_start..pos]); // replacing the spans preserves syntax highlighting

                warn_about_other_shell_syntax(working_set, &resolution_spans[pos..], None);
                let mut final_args = args.clone().into_vec();
                for arg_span in &resolution_spans[pos..] {
                    let arg = parse_external_arg(working_set, *arg_span);
                    final_args.push(arg);
                }

                let expression = Expression::new(
                    working_set,
                    Expr::ExternalCall(head, final_args.into()),
                    Span::concat(spans),
                    ty.clone(),
                );

                return wrap_with_env(working_set, expression, alias_env_vars, env_span, call_span);
            } else {
                trace!("parsing: alias of internal call");
                parse_internal_call(
                    working_set,
                    Span::concat(&resolution_spans[cmd_start..pos]),
                    &resolution_spans[pos..],
                    decl_id,
                    ArgumentParsingLevel::Full,
                    input_type,
                )
            }
        } else {
            trace!("parsing: internal call");
            parse_internal_call(
                working_set,
                Span::concat(&resolution_spans[cmd_start..pos]),
                &resolution_spans[pos..],
                decl_id,
                ArgumentParsingLevel::Full,
                input_type,
            )
        };

        let expression = Expression::new(
            working_set,
            Expr::Call(parsed_call.call),
            call_span,
            parsed_call.output,
        );
        wrap_with_env(working_set, expression, alias_env_vars, env_span, call_span)
    } else {
        if call_sigil == Some(b'%') {
            working_set.error(ParseError::LabeledErrorWithHelp {
                error: "percent sigil requires a built-in command".into(),
                label: "unknown built-in command".into(),
                help:
                    "remove `%` to use normal resolution, or use `^` to run an external command explicitly".into(),
                span: resolution_spans[0],
            });

            // Preserve expression shape for completion while retaining the parse error.
            // Use the sigil-stripped spans so the head span excludes the `%`, matching `^`.
            return parse_external_call(working_set, resolution_spans, call_span);
        }

        // We might be parsing left-unbounded range ("..10")
        let bytes = working_set.get_span_contents(spans[0]);
        trace!("parsing: range {bytes:?}");
        if let (Some(b'.'), Some(b'.')) = (bytes.first(), bytes.get(1)) {
            trace!("-- found leading range indicator");
            let starting_error_count = working_set.parse_errors.len();

            if let Some(range_expr) = crate::parser::parse_range(working_set, spans[0]) {
                trace!("-- successfully parsed range");
                return range_expr;
            }
            working_set.parse_errors.truncate(starting_error_count);
        }
        trace!("parsing: external call");

        // `else` is only a keyword inside an `if` call. Reaching here without `^` means it
        // follows the closing `}` on a new line or after a `;`.
        if working_set.get_span_contents(spans[0]) == b"else" {
            working_set.error(ParseError::ElseOnNewLine(spans[0]));
        } else if call_sigil.is_none() && detect_missing_space_after_command(working_set, spans[0])
        {
            return garbage(working_set, call_span);
        }

        // Otherwise, try external command
        parse_external_call(working_set, spans, call_span)
    }
}

fn find_decl_with_command_type(
    working_set: &StateWorkingSet<'_>,
    name: &[u8],
    command_type: CommandType,
) -> Option<DeclId> {
    // Search all known declarations so `%cmd` can still resolve a built-in even when
    // a custom command with the same name shadows it in normal visibility lookup.
    for idx in (0..working_set.num_decls()).rev() {
        let decl_id = DeclId::new(idx);
        let decl = working_set.get_decl(decl_id);
        if decl.command_type() == command_type && decl.name().as_bytes() == name {
            return Some(decl_id);
        }
    }

    None
}

fn command_name_from_spans(
    working_set: &StateWorkingSet<'_>,
    spans: &[Span],
    prefix: &[u8],
) -> Vec<u8> {
    let mut name = Vec::with_capacity(prefix.len() + spans.len() * 2);
    name.extend(prefix);

    for span in spans {
        let name_part = working_set.get_span_contents(*span);
        if name.is_empty() {
            name.extend(name_part);
        } else {
            name.push(b' ');
            name.extend(name_part);
        }
    }

    name
}

fn find_longest_decl_with_command_type(
    working_set: &StateWorkingSet<'_>,
    spans: &[Span],
    command_type: CommandType,
) -> (
    usize,
    usize,
    Vec<u8>,
    Option<nu_protocol::Id<nu_protocol::marker::Decl>>,
) {
    let mut pos = spans.len();
    let cmd_start = 0;
    let mut name_spans = spans.to_vec();

    let mut name = command_name_from_spans(working_set, &name_spans, b"");

    let mut maybe_decl_id = find_decl_with_command_type(working_set, &name, command_type);

    while maybe_decl_id.is_none() {
        if name_spans.len() <= 1 {
            break;
        }

        name_spans.pop();
        pos -= 1;

        name = command_name_from_spans(working_set, &name_spans, b"");

        maybe_decl_id = find_decl_with_command_type(working_set, &name, command_type);
    }

    (cmd_start, pos, name, maybe_decl_id)
}

pub fn find_longest_decl(
    working_set: &mut StateWorkingSet<'_>,
    spans: &[Span],
) -> (
    usize,
    usize,
    Vec<u8>,
    Option<nu_protocol::Id<nu_protocol::marker::Decl>>,
) {
    find_longest_decl_with_prefix(working_set, spans, b"")
}

pub fn find_longest_decl_with_prefix(
    working_set: &mut StateWorkingSet<'_>,
    spans: &[Span],
    prefix: &[u8],
) -> (
    usize,
    usize,
    Vec<u8>,
    Option<nu_protocol::Id<nu_protocol::marker::Decl>>,
) {
    let cmd_start = 0;

    // Find the longest group of words that could form a command. The longest candidate is built
    // once; shorter candidates are its prefixes, so they are obtained by truncating at the
    // recorded word boundaries instead of rebuilding the name each time. A candidate longer than
    // every declared name cannot match, so the longest candidate built is the longest one within
    // that bound (but always the first word). Otherwise a call like `each { ... }` would copy the
    // whole closure into a name only to have every lookup reject it. The buffer is sized for the
    // call's own words, up to the bound, which one long name anywhere in the process can make large.
    let bound = longest_decl_name();
    let words_len = spans
        .iter()
        .map(|span| span.end.saturating_sub(span.start) + 1)
        .sum::<usize>();
    let mut name = Vec::with_capacity(prefix.len() + words_len.min(bound + 1));
    name.extend(prefix);
    // Entry n includes the alias prefix and the first n words.
    let mut word_ends = Vec::with_capacity(spans.len() + 1);
    word_ends.push(prefix.len());
    for word_span in spans {
        let name_part = working_set.get_span_contents(*word_span);
        let separator = usize::from(!name.is_empty());
        if word_ends.len() > 1 && name.len() + separator + name_part.len() > bound {
            break;
        }
        if separator == 1 {
            name.push(b' ');
        }
        name.extend(name_part);
        word_ends.push(name.len());
    }
    let mut pos = word_ends.len() - 1;

    // An `extern` only declares the signature of an external command. If a
    // shorter candidate names a real command visible at the same or a more
    // inner scope, prefer it so that `foo bar` calls `foo` with an argument
    // instead of jumping to the external program declared by `extern "foo bar"`.
    // A longer extern in an inner scope still shadows a shorter command from an
    // outer one. Keep the longest external candidate as a fallback when no
    // internal command matches.
    let mut extern_fallback: Option<(usize, DeclId, usize, Vec<u8>)> = None;
    let warning_count = working_set.parse_warnings.len();
    let maybe_decl_id = loop {
        // Once an extern matched, don't fall back to the importer for shorter
        // names: that lookup warns, and its ranks don't follow lookup order.
        let found = if extern_fallback.is_some() {
            working_set.find_decl_with_rank(&name)
        } else {
            working_set.find_command_decl_with_rank(
                &name,
                Span::concat(&spans[..pos]),
                &word_ends[..pos],
            )
        };
        if let Some((decl_id, rank)) = found {
            if working_set.get_decl(decl_id).is_known_external() {
                // Keep the longest extern, but shadow with the innermost one.
                match &mut extern_fallback {
                    Some((_, _, extern_rank, _)) => *extern_rank = (*extern_rank).min(rank),
                    None => extern_fallback = Some((pos, decl_id, rank, name.clone())),
                }
            } else {
                let shadowed_by_extern = extern_fallback
                    .as_ref()
                    .is_some_and(|(_, _, extern_rank, _)| rank > *extern_rank);
                if !shadowed_by_extern {
                    // The extern lost, so drop the importer warning its lookup gave.
                    if extern_fallback.is_some() {
                        working_set.parse_warnings.truncate(warning_count);
                    }
                    break Some(decl_id);
                }
            }
        }
        if pos <= 1 {
            break None;
        }
        pos -= 1;
        name.truncate(word_ends[pos]);
    };
    let (pos, maybe_decl_id) = match maybe_decl_id {
        Some(decl_id) => (pos, Some(decl_id)),
        None => match extern_fallback {
            Some((fallback_pos, decl_id, _, fallback_name)) => {
                name = fallback_name;
                (fallback_pos, Some(decl_id))
            }
            None => (pos, None),
        },
    };

    // If there is a declaration and there are remaining spans, check if it's an alias.
    // If it is, try to see if there are sub commands
    if let Some(decl_id) = maybe_decl_id
        && pos < spans.len()
    {
        let decl = working_set.get_decl(decl_id);
        if let Some(alias) = decl.as_alias() {
            // Extract the command name from the alias
            // The wrapped_call should be a Call expression for internal commands
            if let Expression {
                expr: Expr::Call(call),
                ..
            } = &alias.wrapped_call
            {
                let aliased_decl_id = call.decl_id;
                let aliased_name = working_set.get_decl(aliased_decl_id).name().to_string();

                // Try to find a longer match using the aliased command name with remaining spans
                let (_, new_pos, new_name, new_decl_id) = find_longest_decl_with_prefix(
                    working_set,
                    &spans[pos..],
                    aliased_name.as_bytes(),
                );

                // If we find a sub command, use it instead, unless it is an extern and
                // the aliased command is not (the same rule as the loop above).
                if let Some(new_id) = new_decl_id
                    && new_pos > 0
                    && (!working_set.get_decl(new_id).is_known_external()
                        || working_set.get_decl(aliased_decl_id).is_known_external())
                {
                    let total_pos = pos + new_pos;
                    return (cmd_start, total_pos, new_name, new_decl_id);
                }
            }
        }
    }

    (cmd_start, pos, name, maybe_decl_id)
}

/// Re-parse a command head that greedily matched a multi-word subcommand as its next
/// shorter reading, demoting the trailing words to arguments over the real buffer spans.
///
/// `head` must be resolvable in `working_set`; returns `None` for single-word heads.
pub fn parse_shorter_head_reading(
    working_set: &mut StateWorkingSet,
    head: Span,
    input_type: Option<&Type>,
) -> Option<Expression> {
    let (tokens, _) = crate::lex_once::lex_span(working_set, head, &[], &[], true);
    let spans: Vec<Span> = tokens.into_iter().map(|token| token.span).collect();

    // Only multi-word heads have a shorter reading.
    let (_, greedy_pos, _, _) = find_longest_decl(working_set, &spans);
    if greedy_pos <= 1 {
        return None;
    }

    // Longest proper-prefix command; everything past it becomes arguments.
    let call_span = Span::concat(&spans);
    let (cmd_start, pos, _, maybe_decl_id) =
        find_longest_decl(working_set, &spans[..greedy_pos - 1]);

    let expression = match maybe_decl_id {
        Some(decl_id) => {
            let parsed = parse_internal_call(
                working_set,
                Span::concat(&spans[cmd_start..pos]),
                &spans[pos..],
                decl_id,
                ArgumentParsingLevel::Full,
                input_type,
            );
            Expression::new(
                working_set,
                Expr::Call(parsed.call),
                call_span,
                parsed.output,
            )
        }
        // Otherwise the shorter reading is an external call.
        None => parse_external_call(working_set, &spans, call_span),
    };

    Some(expression)
}

pub fn parse_attribute(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
) -> (Attribute, Option<String>) {
    let _ = lite_command
        .parts
        .first()
        .filter(|s| working_set.get_span_contents(**s).starts_with(b"@"))
        .expect("Attributes always start with an `@`");

    assert!(
        lite_command.attribute_idx.is_empty(),
        "attributes can't have attributes"
    );

    let mut spans = lite_command.parts.clone();
    if let Some(first) = spans.first_mut() {
        first.start += 1;
    }
    let spans = spans.as_slice();
    let attr_span = Span::concat(spans);

    let (cmd_start, cmd_end, mut name, decl_id) =
        find_longest_decl_with_prefix(working_set, spans, b"attr");

    debug_assert!(name.starts_with(b"attr "));
    let _ = name.drain(..(b"attr ".len()));

    let name_span = Span::concat(&spans[cmd_start..cmd_end]);

    let Ok(name) = String::from_utf8(name) else {
        working_set.error(ParseError::NonUtf8(name_span));
        return (
            Attribute {
                expr: garbage(working_set, attr_span),
            },
            None,
        );
    };

    let Some(decl_id) = decl_id else {
        working_set.error(ParseError::UnknownCommand(name_span));
        return (
            Attribute {
                expr: garbage(working_set, attr_span),
            },
            None,
        );
    };

    // TODO: Once `const def` is available, we should either disallow aliases as attributes OR
    // allow them but rather than using the aliases' name, use the name of the aliased command
    let alias_of_external = working_set
        .get_decl(decl_id)
        .as_alias()
        .is_some_and(|alias| matches!(alias.wrapped_call.expr, Expr::ExternalCall(..)));
    if alias_of_external {
        let shell_error = ShellError::NotAConstCommand { span: name_span };
        working_set.error(shell_error.wrap(working_set, attr_span));
        return (
            Attribute {
                expr: garbage(working_set, Span::concat(spans)),
            },
            None,
        );
    }

    let parsed_call = if name == "example" {
        parse_example_call(working_set, name_span, &spans[cmd_end..], decl_id)
    } else {
        trace!("parsing: internal call");
        parse_internal_call(
            working_set,
            name_span,
            &spans[cmd_end..],
            decl_id,
            ArgumentParsingLevel::Full,
            None,
        )
    };

    (
        Attribute {
            expr: Expression::new(
                working_set,
                Expr::Call(parsed_call.call),
                Span::concat(spans),
                parsed_call.output,
            ),
        },
        Some(name),
    )
}

/// Parse the arguments of an `@example` attribute, the `attr example` command `decl_id`.
///
/// A module's example calls its commands by their public names (`mymod sub`), so it's parsed as
/// if the module were imported. Otherwise those names resolve in the scope of the caller of
/// `use`, to an external call or to an unrelated command.
///
/// An example is documentation, so an error in its code is a warning and the command still
/// loads. Errors in the attribute itself, like a missing description, stay errors. So do the
/// errors of code that the file's lexer already rejected (an unbalanced delimiter): loading fails
/// on the lexer's error anyway.
fn parse_example_call(
    working_set: &mut StateWorkingSet,
    name_span: Span,
    args: &[Span],
    decl_id: DeclId,
) -> ParsedInternalCall {
    let known_names = working_set.module_example_decls.len();
    let module_scope = (known_names > 0).then(|| {
        let index = working_set.delta.scope.len();
        working_set.enter_scope();
        working_set.use_decls(working_set.module_example_decls.clone());
        index
    });

    let error_count = working_set.parse_errors.len();
    trace!("parsing: example call");
    let parsed_call = parse_internal_call(
        working_set,
        name_span,
        args,
        decl_id,
        ArgumentParsingLevel::Full,
        None,
    );

    // An unclosed example block leaves its own scope open above this one (see `parse_oneof`),
    // so remove this scope by its position rather than popping the last one. If the call popped
    // more scopes than it pushed, this one is already gone, and removing it would panic.
    if let Some(index) = module_scope
        && index < working_set.delta.scope.len()
    {
        working_set.delta.scope.remove(index);
    }

    // The parser only truncates errors to counts taken inside the call, but don't slice past
    // the end if that ever changes.
    let error_count = error_count.min(working_set.parse_errors.len());
    if let Some(code) = parsed_call.call.positional_iter().nth(1)
        && !working_set.parse_errors[..error_count]
            .iter()
            .any(|error| code.span.contains_span(error.span()))
    {
        let (in_code, others): (Vec<_>, Vec<_>) = working_set
            .parse_errors
            .drain(error_count..)
            .partition(|error| code.span.contains_span(error.span()));
        working_set.parse_errors.extend(others);

        // The example may call a command that the module only gets further down, from an
        // `export use` or `export alias` line. Check it again at the end of the module.
        if module_scope.is_some() && !in_code.is_empty() {
            working_set.module_example_rechecks.push(ExampleRecheck {
                name_span,
                args: args.to_vec(),
                decl_id,
                code: code.span,
                known_names,
            });
        }

        for error in in_code {
            working_set.warning(ParseWarning::invalid_example(error));
        }
    }

    parsed_call
}

/// Parse again the `@example`s of the module being parsed that had errors while some of the
/// module's public names were still unknown, now that all of them are known. The warnings of the
/// second parse replace the ones of the first.
pub(crate) fn recheck_module_examples(working_set: &mut StateWorkingSet) {
    let known_names = working_set.module_example_decls.len();
    for example in std::mem::take(&mut working_set.module_example_rechecks) {
        if example.known_names == known_names {
            continue;
        }

        working_set.parse_warnings.retain(|warning| {
            !(matches!(warning, ParseWarning::InvalidExample { .. })
                && example.code.contains_span(warning.span()))
        });

        let error_count = working_set.parse_errors.len();
        let warning_count = working_set.parse_warnings.len();
        parse_example_call(
            working_set,
            example.name_span,
            &example.args,
            example.decl_id,
        );

        // The first parse already reported the attribute's own errors and any other warnings.
        working_set.parse_errors.truncate(error_count);
        let warnings = working_set.parse_warnings.split_off(warning_count);
        working_set.parse_warnings.extend(
            warnings
                .into_iter()
                .filter(|warning| matches!(warning, ParseWarning::InvalidExample { .. })),
        );
    }
}

fn shape_is_block_literal(shape: &SyntaxShape) -> bool {
    matches!(
        shape,
        SyntaxShape::Block | SyntaxShape::Closure(_) | SyntaxShape::MatchBlock
    )
}

fn shape_takes_block_or_closure(shape: &SyntaxShape) -> bool {
    match shape {
        SyntaxShape::Block | SyntaxShape::Closure(_) | SyntaxShape::MatchBlock => true,
        SyntaxShape::Keyword(_, inner) => shape_takes_block_or_closure(inner),
        SyntaxShape::OneOf(shapes) => shapes.iter().any(shape_takes_block_or_closure),
        _ => false,
    }
}

/// Collect clause keywords (e.g. `else`, `catch`, `finally`) whose argument accepts a block or
/// closure. Excludes non-block keywords such as `=`, `in`, and `as`.
fn collect_block_keywords<'a>(
    pos_idx: usize,
    shape: &'a SyntaxShape,
    out: &mut Vec<(usize, &'a [u8])>,
) {
    match shape {
        SyntaxShape::Keyword(kw, inner) if shape_takes_block_or_closure(inner) => {
            if !out.iter().any(|&(_, existing)| existing == kw.as_slice()) {
                out.push((pos_idx, kw.as_slice()));
            }
        }
        SyntaxShape::OneOf(shapes) => {
            for inner in shapes {
                collect_block_keywords(pos_idx, inner, out);
            }
        }
        _ => {}
    }
}

fn missing_space_error(error: String, help: String, span: Span) -> ParseError {
    ParseError::LabeledErrorWithHelp {
        error,
        label: "expected space".into(),
        help,
        span,
    }
}

/// Detect `<command>{ ... }` in command-head position when `<command>` is a known command whose
/// first required argument is a block, closure, or row condition, e.g. `timeit{ echo "foo" }`.
fn detect_missing_space_after_command(working_set: &mut StateWorkingSet, head_span: Span) -> bool {
    let bytes = working_set.get_span_contents(head_span);
    if bytes.starts_with(b"{") || !bytes.contains(&b'{') {
        return false;
    }
    let braces = crate::lex_once::top_level_braces(working_set, head_span);
    let Some(&first_brace) = braces.first() else {
        return false;
    };
    let prefix_span = Span::new(head_span.start, first_brace.start);
    let prefix = working_set.get_span_contents(prefix_span);
    let Some(decl_id) = working_set.find_decl(prefix) else {
        return false;
    };
    let signature = working_set.get_signature_shared(decl_id);
    if !signature.required_positional.first().is_some_and(|arg| {
        shape_is_block_literal(&arg.shape) || arg.shape == SyntaxShape::RowCondition
    }) {
        return false;
    }
    let cmd_name = String::from_utf8_lossy(prefix);
    working_set.error(missing_space_error(
        format!("no space between `{cmd_name}` and block"),
        format!("consider adding a space between `{cmd_name}` and `{{ ... }}`"),
        Span::new(first_brace.start, first_brace.start + 1),
    ));
    true
}

/// Cheap byte-level precheck: could `bytes` contain `}` immediately followed by `kw`?
fn may_have_glued_keyword_after_brace(bytes: &[u8], kw: &[u8]) -> bool {
    bytes.ends_with(kw)
        || bytes
            .windows(kw.len() + 1)
            .any(|w| w[0] == b'}' && &w[1..] == kw)
}

/// Cheap byte-level precheck: could `bytes` have any keyword in `block_keywords` glued to `{` or
/// `}`?
fn may_have_glued_keyword(bytes: &[u8], block_keywords: &[(usize, &[u8])]) -> bool {
    block_keywords.iter().any(|&(_, kw)| {
        (bytes.starts_with(kw) && bytes.get(kw.len()) == Some(&b'{'))
            || may_have_glued_keyword_after_brace(bytes, kw)
    })
}

/// Find the index in `spans` of the token holding the required block positional `block_pos_idx`,
/// stopping before any following clause keyword (e.g. `else` in `if`).
fn find_pre_block_span_idx(
    working_set: &StateWorkingSet,
    spans: &[Span],
    block_pos_idx: usize,
    block_keywords: &[(usize, &[u8])],
) -> Option<usize> {
    for (idx, &span) in spans.iter().enumerate() {
        let bytes = working_set.get_span_contents(span);
        for &(kw_pos, kw) in block_keywords {
            if kw_pos <= block_pos_idx {
                continue;
            }
            if bytes == kw || (bytes.starts_with(kw) && bytes.get(kw.len()) == Some(&b'{')) {
                return idx.checked_sub(1);
            }
            if !crate::lex_once::is_known_single_brace_group(working_set, span)
                && bytes.contains(&b'{')
                && may_have_glued_keyword_after_brace(bytes, kw)
            {
                let braces = crate::lex_once::top_level_braces(working_set, span);
                if braces.iter().enumerate().any(|(j, brace)| {
                    let next_end = braces.get(j + 1).map_or(span.end, |next| next.start);
                    working_set.get_span_contents(Span::new(brace.end, next_end)) == kw
                }) {
                    return Some(idx);
                }
            }
        }
    }
    spans.len().checked_sub(1)
}

/// Split tokens where a block `{ ... }` was glued to an adjacent expression or clause keyword
/// without a space (e.g. `if true{ "t" }else{ "f" }`, `try { 1 }catch{ 2 }finally{ 3 }`),
/// reporting a clear missing-space error for each in source order.
fn split_missing_space_spans(
    working_set: &mut StateWorkingSet,
    signature: &Signature,
    spans: &[Span],
) -> Option<Vec<Span>> {
    let mut block_keywords = Vec::new();
    for (idx, pos) in signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .enumerate()
    {
        collect_block_keywords(idx, &pos.shape, &mut block_keywords);
    }

    // Commands with a required `{ ... }` block at position > 0 (`if`, `while`, `for`, `match`),
    // or a required closure when fewer tokens than required positionals were provided and no
    // flags are present (e.g. `with-env {A: 1}{ $env.A }`). Excludes `def`/`extern` whose
    // signature parser already reports `MissingSpaceBeforeBlock`.
    let block_pos_idx = signature
        .required_positional
        .iter()
        .position(|pos| shape_is_block_literal(&pos.shape))
        .filter(|&idx| {
            idx > 0
                && !matches!(
                    signature.required_positional[idx - 1].shape,
                    SyntaxShape::Signature | SyntaxShape::ExternalSignature
                )
                && (!matches!(
                    signature.required_positional[idx].shape,
                    SyntaxShape::Closure(_)
                ) || (spans.len() < signature.required_positional.len()
                    && !spans
                        .iter()
                        .any(|&s| working_set.get_span_contents(s).starts_with(b"-"))))
        });

    if block_keywords.is_empty() && block_pos_idx.is_none() {
        return None;
    }

    let pre_block_span_idx = block_pos_idx
        .and_then(|bpos| find_pre_block_span_idx(working_set, spans, bpos, &block_keywords));

    let mut rewritten: Option<Vec<Span>> = None;

    for (idx, &span) in spans.iter().enumerate() {
        let bytes = working_set.get_span_contents(span);

        // In `if ... else if ...`, leave the nested `if` clause for the inner `if` call so its
        // errors are attributed and ordered by the inner call.
        if signature.name == "if"
            && bytes == b"else"
            && spans
                .get(idx + 1)
                .is_some_and(|&next| !working_set.get_span_contents(next).starts_with(b"{"))
        {
            if let Some(out) = &mut rewritten {
                out.extend_from_slice(&spans[idx..]);
            }
            break;
        }

        let is_pre_block = pre_block_span_idx == Some(idx);

        if !bytes.contains(&b'{') || crate::lex_once::is_known_single_brace_group(working_set, span)
        {
            if let Some(out) = &mut rewritten {
                out.push(span);
            }
            continue;
        }

        // Fast precheck for small files (without a `BracketTable`): skip plain `{ ... }` blocks
        // that cannot contain a second top-level brace group or a glued clause keyword.
        if bytes.starts_with(b"{")
            && bytes.ends_with(b"}")
            && !bytes[..bytes.len() - 1].contains(&b'}')
        {
            if let Some(out) = &mut rewritten {
                out.push(span);
            }
            continue;
        }

        let check_keywords =
            !block_keywords.is_empty() && may_have_glued_keyword(bytes, &block_keywords);
        if !is_pre_block && !check_keywords {
            if let Some(out) = &mut rewritten {
                out.push(span);
            }
            continue;
        }

        let braces = crate::lex_once::top_level_braces(working_set, span);
        if braces.is_empty() || braces.as_slice() == [span] {
            if let Some(out) = &mut rewritten {
                out.push(span);
            }
            continue;
        }

        let mut token_pieces: Vec<Span> = Vec::new();
        let mut cursor = span.start;
        let mut start_j = 0;

        if is_pre_block {
            let first_kw_brace = braces.iter().enumerate().position(|(j, brace)| {
                let next_end = braces.get(j + 1).map_or(span.end, |next| next.start);
                let gap = working_set.get_span_contents(Span::new(brace.end, next_end));
                block_keywords.iter().any(|&(_, kw)| kw == gap)
            });
            let target_j = first_kw_brace.or_else(|| {
                braces
                    .last()
                    .is_some_and(|last| last.end == span.end)
                    .then_some(braces.len() - 1)
            });

            if let Some(target_j) = target_j {
                let target_brace = braces[target_j];
                if target_brace.start > span.start {
                    let prefix = Span::new(span.start, target_brace.start);
                    let prefix_bytes = working_set.get_span_contents(prefix);
                    if !block_keywords.iter().any(|&(_, kw)| kw == prefix_bytes) {
                        let (error, help) = if signature.name == "if" || signature.name == "while" {
                            (
                                "no space between condition and block".to_string(),
                                format!(
                                    "consider adding a space between the condition and the `{}` block",
                                    signature.name
                                ),
                            )
                        } else {
                            (
                                "no space before block".to_string(),
                                "consider adding a space before `{ ... }`".to_string(),
                            )
                        };
                        working_set.error(missing_space_error(
                            error,
                            help,
                            Span::new(target_brace.start, target_brace.start + 1),
                        ));
                        token_pieces.push(prefix);
                        cursor = target_brace.start;
                        start_j = target_j;
                    }
                }
            }
        }

        let mut stop_after_token = false;
        if check_keywords {
            // The clause keyword that `bytes` spells, if any.
            let block_keyword = |bytes: &[u8]| {
                block_keywords
                    .iter()
                    .map(|&(_, kw)| kw)
                    .find(|&kw| kw == bytes)
            };
            for j in start_j..braces.len() {
                let brace = braces[j];
                let gap_before = Span::new(cursor, brace.start);
                if let Some(kw) = block_keyword(working_set.get_span_contents(gap_before)) {
                    let kw_name = String::from_utf8_lossy(kw);
                    working_set.error(missing_space_error(
                        format!("no space between `{kw_name}` and block"),
                        format!("consider adding a space between `{kw_name}` and `{{ ... }}`"),
                        Span::new(brace.start, brace.start + 1),
                    ));
                    token_pieces.push(gap_before);
                    cursor = brace.start;
                }

                let next_end = braces.get(j + 1).map_or(span.end, |next| next.start);
                let gap_after = Span::new(brace.end, next_end);
                if let Some(kw) = block_keyword(working_set.get_span_contents(gap_after)) {
                    let kw_name = String::from_utf8_lossy(kw);
                    token_pieces.push(Span::new(cursor, brace.end));
                    working_set.error(missing_space_error(
                        format!("no space between block and `{kw_name}`"),
                        format!("consider adding a space between `}}` and `{kw_name}`"),
                        Span::new(gap_after.start, gap_after.start + 1),
                    ));
                    if j + 1 < braces.len() {
                        cursor = gap_after.start;
                    } else {
                        token_pieces.push(gap_after);
                        cursor = gap_after.end;
                        if signature.name == "if"
                            && kw == b"else"
                            && spans.get(idx + 1).is_some_and(|&next| {
                                !working_set.get_span_contents(next).starts_with(b"{")
                            })
                        {
                            stop_after_token = true;
                        }
                    }
                }
            }
        }

        if token_pieces.is_empty() {
            if let Some(out) = &mut rewritten {
                out.push(span);
            }
        } else {
            if cursor < span.end {
                token_pieces.push(Span::new(cursor, span.end));
            }
            let out = rewritten.get_or_insert_with(|| {
                let mut v = Vec::with_capacity(spans.len() + token_pieces.len());
                v.extend_from_slice(&spans[..idx]);
                v
            });
            out.extend(token_pieces);
            if stop_after_token {
                out.extend_from_slice(&spans[idx + 1..]);
                break;
            }
        }
    }

    rewritten
}
