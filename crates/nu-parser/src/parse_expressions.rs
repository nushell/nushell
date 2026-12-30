#![allow(clippy::byte_char_slices)]

use crate::{
    Token, TokenContents,
    lex::{LexState, is_assignment_operator},
    lex_once::{find_bracket_table, lex_list_items, lex_n_tokens_in, lex_span},
    lite_parser::{LiteCommand, lite_parse},
    parse_calls::wrap_with_env,
    parse_helpers::{
        PERCENT_FORCED_BUILTIN_PARSER_INFO, earlier_use, extract_spread_list,
        extract_spread_record, garbage, garbage_pipeline,
    },
    parse_keywords::{
        is_unaliasable_parser_keyword, parse_alias, parse_attribute_block, parse_const, parse_def,
        parse_export_env, parse_export_in_block, parse_extern, parse_for, parse_hide,
        parse_keyword, parse_let, parse_module, parse_mut, parse_overlay_hide, parse_overlay_new,
        parse_overlay_use, parse_run, parse_run_expr, parse_source, parse_type_alias, parse_use,
        parse_where, parse_where_expr,
    },
    parse_literals::{has_range_operator, is_unmatched_paren},
    parse_patterns::{
        annotate_binding, check_assignment_types, parse_assignment_pattern, parse_pattern,
    },
    parse_pipelines::{parse_block, parse_pipeline_element, redirecting_builtin_error},
    parse_signatures::parse_closure_signature,
    parser::{
        compile_block, expand_to_cell_path, parse_binary, parse_brace_expr, parse_call,
        parse_datetime, parse_directory, parse_dollar_expr, parse_duration, parse_filepath,
        parse_filesize, parse_float, parse_full_cell_path, parse_glob_pattern, parse_int,
        parse_multispan_value, parse_number, parse_oneof, parse_paren_expr, parse_range,
        parse_raw_string, parse_regular_external_arg, parse_signature, parse_simple_cell_path,
        parse_string, parse_string_strict,
    },
    type_check::{math_result_type, negation_type},
};
use itertools::Itertools;
use log::trace;
use nu_protocol::{
    CollectionColumns, CompareTypes, IntoSpanned, ParseError, PositionalArg, Signature, Span,
    Spanned, SyntaxShape, Type, TypeSet, VarId, ast::*, engine::StateWorkingSet,
};
use std::{collections::HashMap, sync::Arc};

pub fn is_math_expression_like(working_set: &mut StateWorkingSet, span: Span) -> bool {
    let bytes = working_set.get_span_contents(span);
    match bytes {
        [] => return false,
        b"true" | b"false" | b"null" | b"not" | b"if" | b"match" => return true,
        [b'r', b'#', ..] => return true,
        [b'(' | b'{' | b'[' | b'$' | b'"' | b'\'', ..] => return true,
        // Unary negation (`-$x`, `-(expr)`) and `-(` bareword interpolations start with `-`,
        // while negative literals (`-1`, `-10kb`, `-5sec`, `-1..5`) are matched by
        // `is_literal_like` below; other leading-`-` words are command names (#11723).
        [b'-', b'$', _, ..] | [b'-', b'(', ..] => return true,
        _ => {}
    }

    is_literal_like(working_set, span)
}

/// Whether the token reads as a literal value: a number, a filesize, a duration, a datetime, a
/// binary literal, a range, or a boolean/nothing keyword.
///
/// The call site reads the head word this way before it looks it up as a command, so a name
/// that this accepts can never be called: the value wins at the call site.
pub(crate) fn is_literal_like(working_set: &mut StateWorkingSet, span: Span) -> bool {
    if matches!(
        working_set.get_span_contents(span),
        b"true" | b"false" | b"null"
    ) {
        return true;
    }

    let starting_error_count = working_set.parse_errors.len();

    // A token that a literal parser accepts is a value. So is one it rejects as an invalid
    // literal of its kind (`9223372036854775808`, `2023-02-29`, `9223372036854775808ns`): parsing
    // it as a value reports that error instead of running the token as an external command.
    // Other errors mean the token isn't that kind of literal (`42m_b` and `0xdump` are commands).
    let is_literal_error = |error: Option<&ParseError>| {
        matches!(
            error,
            Some(ParseError::InvalidLiteral(..) | ParseError::LiteralTooLarge(..))
        )
    };
    let literal_parsers: [fn(&mut StateWorkingSet, Span) -> Expression; 4] =
        [parse_number, parse_filesize, parse_duration, parse_datetime];
    for parse_literal in literal_parsers {
        parse_literal(working_set, span);
        let first_error = working_set.parse_errors.get(starting_error_count);
        let is_literal = first_error.is_none() || is_literal_error(first_error);
        working_set.parse_errors.truncate(starting_error_count);
        if is_literal {
            return true;
        }
    }

    parse_binary(working_set, span);
    // We need an additional negate match to check if the last error was unexpected
    // or more specifically, if it was `ParseError::InvalidBinaryString`.
    // If so, we suppress the error and stop parsing to the next (which is `parse_range()`).
    if working_set.parse_errors.len() == starting_error_count {
        return true;
    } else if !matches!(
        working_set.parse_errors.last(),
        Some(ParseError::Expected(_, _))
    ) {
        working_set.parse_errors.truncate(starting_error_count);
        return true;
    }
    working_set.parse_errors.truncate(starting_error_count);

    // A bound that is an invalid literal (`1..99999999999999999999`) makes a range too, as above.
    let is_range = has_range_operator(working_set.get_span_contents(span))
        && (parse_range(working_set, span).is_some()
            || is_literal_error(working_set.parse_errors.get(starting_error_count)));
    working_set.parse_errors.truncate(starting_error_count);
    is_range
}

/// Whether `bytes` is a name that a `NAME=value` environment shorthand can set.
pub(crate) fn is_env_variable_name(bytes: &[u8]) -> bool {
    match bytes {
        [first, rest @ ..] if first == &b'_' || first.is_ascii_alphabetic() => {
            rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
        }
        _ => false,
    }
}

pub fn parse_list_expression(
    working_set: &mut StateWorkingSet,
    span: Span,
    element_shape: &SyntaxShape,
) -> Expression {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        return garbage(working_set, span);
    };
    parse_list_expression_lexed(working_set, span, ListItems::Values(element_shape), None)
}

/// What the items of a list literal are.
#[derive(Clone, Copy)]
enum ListItems<'a> {
    /// Values of a shape.
    Values(&'a SyntaxShape),
    /// The column names of a table's header row, each parsed like a record key (see
    /// [`parse_field_name`]).
    Names,
}

/// Lex the inside of a `[ ... ]` literal (`inner_span`, without the brackets), whose items are
/// separated by whitespace, newlines or commas. The table parser and the list parser both lex it
/// this way, so that the list parser can take the table parser's tokens.
fn lex_list_inner(
    working_set: &StateWorkingSet,
    inner_span: Span,
) -> (Vec<Token>, Option<ParseError>) {
    lex_list_items(working_set, inner_span)
}

/// [`parse_list_expression`], given the tokens of the list's inside (see [`lex_list_inner`]) when
/// the caller has already lexed it. A caller that passes them has already reported a missing `]`
/// and the error lexing them gave, so this reports those only when it lexes the inside itself.
fn parse_list_expression_lexed(
    working_set: &mut StateWorkingSet,
    span: Span,
    items: ListItems,
    tokens: Option<Vec<Token>>,
) -> Expression {
    let bytes = working_set.get_span_contents(span);

    let mut start = span.start;
    let mut end = span.end;

    if bytes.starts_with(b"[") {
        start += 1;
    }
    let closed = bytes.ends_with(b"]");
    if closed {
        end -= 1;
    }

    let inner_span = Span::new(start, end);
    let output = match tokens {
        Some(tokens) => tokens,
        None => {
            if !closed {
                let open = ParseError::opener_span(span, 1);
                working_set.error(ParseError::unclosed("]", open, Span::new(end, end)));
            }
            let (tokens, err) = lex_list_inner(working_set, inner_span);
            if let Some(err) = err {
                working_set.error(err)
            }
            tokens
        }
    };

    if let Some(token) = output
        .iter()
        .find(|token| token.contents == TokenContents::Semicolon)
    {
        working_set.error(ParseError::LabeledErrorWithHelp {
            error: "Unexpected semicolon in list".into(),
            label: "not a valid list separator".into(),
            help: "Use commas or whitespace to separate list items.".into(),
            span: token.span,
        });
    }

    let (mut output, err) = lite_parse(&output, working_set);
    if let Some(err) = err {
        working_set.error(err)
    }

    let mut args = vec![];

    let mut contained_type: Option<Type> = None;

    if !output.block.is_empty() {
        for mut command in output.block.remove(0).commands {
            let mut spans_idx = 0;

            while spans_idx < command.parts.len() {
                let curr_span = command.parts[spans_idx];
                let curr_tok = working_set.get_span_contents(curr_span);
                let (arg, ty) = if let Some(Spanned {
                    span: trimmed_span, ..
                }) = extract_spread_list(curr_tok.into_spanned(curr_span))
                {
                    // Parse the spread operator
                    // Remove "..." before parsing argument to spread operator
                    command.parts[spans_idx] = trimmed_span;
                    let element_shape = match items {
                        ListItems::Values(shape) => shape.clone(),
                        ListItems::Names => SyntaxShape::String,
                    };
                    let spread_arg = parse_multispan_value(
                        working_set,
                        &command.parts,
                        &mut spans_idx,
                        &SyntaxShape::List(Box::new(element_shape)),
                        None,
                    );
                    let elem_ty = match &spread_arg.ty {
                        Type::List(elem_ty) => *elem_ty.clone(),
                        Type::Range => Type::Number,
                        _ => Type::Any,
                    };
                    let span = Span::new(curr_span.start, curr_span.start + 3);
                    (ListItem::Spread(span, spread_arg), elem_ty)
                } else {
                    let arg = match items {
                        ListItems::Values(element_shape) => parse_multispan_value(
                            working_set,
                            &command.parts,
                            &mut spans_idx,
                            element_shape,
                            None,
                        ),
                        ListItems::Names => parse_field_name(working_set, curr_span),
                    };
                    let ty = arg.ty.clone();
                    (ListItem::Item(arg), ty)
                };

                contained_type = match contained_type {
                    Some(ctype) => Some(ctype.union(ty)),
                    None => Some(ty),
                };

                args.push(arg);

                spans_idx += 1;
            }
        }
    }

    Expression::new(
        working_set,
        Expr::List(args),
        span,
        Type::List(Box::new(if let Some(ty) = contained_type {
            ty
        } else {
            Type::Any
        })),
    )
}

fn parse_table_row(
    working_set: &mut StateWorkingSet,
    span: Span,
    items: ListItems,
) -> Result<(Vec<Expression>, Span), Span> {
    let list = parse_list_expression_lexed(working_set, span, items, None);
    let Expression {
        expr: Expr::List(list),
        span,
        ..
    } = list
    else {
        unreachable!("the item must be a list")
    };

    list.into_iter()
        .map(|item| match item {
            ListItem::Item(expr) => Ok(expr),
            ListItem::Spread(_, spread) => Err(spread.span),
        })
        .collect::<Result<_, _>>()
        .map(|exprs| (exprs, span))
}

pub(crate) fn parse_table_expression(
    working_set: &mut StateWorkingSet,
    span: Span,
    list_element_shape: &SyntaxShape,
) -> Expression {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        return garbage(working_set, span);
    };
    let bytes = working_set.get_span_contents(span);
    let inner_span = {
        let start = if bytes.starts_with(b"[") {
            span.start + 1
        } else {
            span.start
        };

        let end = if bytes.ends_with(b"]") {
            span.end - 1
        } else {
            let end = span.end;
            let open = ParseError::opener_span(span, 1);
            working_set.error(ParseError::unclosed("]", open, Span::new(end, end)));
            span.end
        };

        Span::new(start, end)
    };

    // A list's inside is the same span lexed with the same settings, so a list takes these tokens.
    // The errors reported here (a missing `]` above, and the lex error) then stand for the list's
    // too, and the list parser doesn't report them again.
    let (tokens, err) = lex_list_inner(working_set, inner_span);
    if let Some(err) = err {
        working_set.error(err);
    }

    // Check that we have all arguments first, before trying to parse the first
    // in order to avoid exponential parsing time
    let list_items = ListItems::Values(list_element_shape);
    let [first, second, rest @ ..] = &tokens[..] else {
        return parse_list_expression_lexed(working_set, span, list_items, Some(tokens));
    };

    if !working_set.get_span_contents(first.span).starts_with(b"[")
        || second.contents != TokenContents::Semicolon
    {
        return parse_list_expression_lexed(working_set, span, list_items, Some(tokens));
    }

    let head = parse_table_row(working_set, first.span, ListItems::Names);

    let errors = working_set.parse_errors.len();

    let (head, rows) = match head {
        Ok((head, _)) => {
            let mut names = HashMap::new();
            for column in &head {
                check_duplicate_name(working_set, &mut names, column);
            }

            if rest.is_empty() {
                working_set.error(ParseError::Expected(
                    "table row",
                    Span::new(second.span.end, second.span.end),
                ));
            }

            let rows = rest
                .iter()
                .filter_map(|it| {
                    use std::cmp::Ordering;

                    match working_set.get_span_contents(it.span) {
                        b"," => None,
                        text if !text.starts_with(b"[") => {
                            let err = ParseError::LabeledErrorWithHelp {
                                error: String::from("Table item not list"),
                                label: String::from("not a list"),
                                span: it.span,
                                help: String::from("All table items must be lists"),
                            };
                            working_set.error(err);
                            None
                        }
                        _ => match parse_table_row(
                            working_set,
                            it.span,
                            ListItems::Values(&SyntaxShape::Any),
                        ) {
                            Ok((list, span)) => {
                                match list.len().cmp(&head.len()) {
                                    Ordering::Less => {
                                        let err = ParseError::MissingColumns(head.len(), span);
                                        working_set.error(err);
                                    }
                                    Ordering::Greater => {
                                        let span = {
                                            let start = list[head.len()].span.start;
                                            let end = span.end;
                                            Span::new(start, end)
                                        };
                                        let err = ParseError::ExtraColumns(head.len(), span);
                                        working_set.error(err);
                                    }
                                    Ordering::Equal => {}
                                }
                                Some(list)
                            }
                            Err(span) => {
                                let err = ParseError::LabeledError(
                                    String::from("Cannot spread in a table row"),
                                    String::from("invalid spread here"),
                                    span,
                                );
                                working_set.error(err);
                                None
                            }
                        },
                    }
                })
                .collect();

            (head, rows)
        }
        Err(span) => {
            let err = ParseError::LabeledError(
                String::from("Cannot spread in a table row"),
                String::from("invalid spread here"),
                span,
            );
            working_set.error(err);
            (Vec::new(), Vec::new())
        }
    };

    let ty = if working_set.parse_errors.len() == errors {
        let (ty, errs) = table_type(&head, &rows);
        working_set.parse_errors.extend(errs);
        ty
    } else {
        Type::table()
    };

    let table = Table {
        columns: head.into(),
        rows: rows.into_iter().map(Into::into).collect(),
    };

    Expression::new(working_set, Expr::Table(table), span, ty)
}

/// Parse a record key or a table column name. A bare word is the string it spells, even one that
/// would be a keyword, number or date as a value (`true`, `1`, `2023-02-29`). Variables,
/// subexpressions and quoted strings are parsed as they are anywhere else.
fn parse_field_name(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    match working_set.get_span_contents(span) {
        // The `string` shape rejects these keywords for command arguments, but a name is a name.
        b"true" | b"false" | b"null" => parse_string(working_set, span),
        _ => parse_value(working_set, span, &SyntaxShape::String, None),
    }
}

/// Report a record field or table column that a literal names twice. `names` holds the names
/// seen so far, with where each was first used. Names only known at runtime (`$k`, spreads) are
/// checked when the literal runs.
fn check_duplicate_name(
    working_set: &mut StateWorkingSet,
    names: &mut HashMap<String, Span>,
    name: &Expression,
) {
    let (Expr::String(name_str) | Expr::RawString(name_str)) = &name.expr else {
        return;
    };
    if let Some(first) = earlier_use(names, name_str.clone(), name.span) {
        working_set.error(ParseError::ColumnDefinedTwice(
            name_str.clone(),
            name.span,
            first,
        ));
    }
}

fn table_type(head: &[Expression], rows: &[Vec<Expression>]) -> (Type, Vec<ParseError>) {
    let mut errors = vec![];
    let mut rows: Vec<_> = rows.iter().map(|row| row.iter()).collect();

    let column_types = std::iter::from_fn(move || {
        let column = rows
            .iter_mut()
            .filter_map(|row| row.next())
            .map(|col| col.ty.clone());
        Some(Type::supertype_of(column).unwrap_or(Type::Any))
    });

    let mk_error = |span| ParseError::LabeledErrorWithHelp {
        error: "Table column name not string".into(),
        label: "must be a string".into(),
        help: "Table column names should be able to be converted into strings".into(),
        span,
    };

    let ty = head
        .iter()
        .zip(column_types)
        .filter_map(|(expr, col_ty)| {
            if !Type::String.is_subtype_of(&expr.ty) {
                errors.push(mk_error(expr.span));
                None
            } else {
                expr.as_string().zip(Some(col_ty))
            }
        })
        .collect();

    (Type::Table(ty), errors)
}

pub fn parse_block_expression(
    working_set: &mut StateWorkingSet,
    span: Span,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: block expression");

    let bytes = working_set.get_span_contents(span);

    let mut start = span.start;
    let mut end = span.end;
    let mut is_closed = true;

    if bytes.starts_with(b"{") {
        start += 1;
    } else {
        working_set.error(ParseError::Expected("block", span));
        return garbage(working_set, span);
    }
    if bytes.ends_with(b"}") {
        end -= 1;
    } else {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("}", open, Span::new(end, end)));
        is_closed = false;
    }

    let inner_span = Span::new(start, end);

    let (output, err) = lex_span(working_set, inner_span, &[], &[], false);
    if let Some(err) = err {
        working_set.error(err);
    }

    working_set.enter_scope();

    // Check to see if we have closure parameters
    if let Some(Token {
        contents: TokenContents::Pipe,
        span,
    }) = output.first()
    {
        working_set.error(ParseError::Expected("block but found closure", *span));
    }

    let mut output = parse_block(working_set, &output, span, false, false, input_type);

    output.span = Some(span);
    output.scope_bindings = working_set.snapshot_scope_bindings(span);

    if is_closed {
        working_set.exit_scope();
    }

    let block_id = working_set.add_block(Arc::new(output));

    Expression::new(working_set, Expr::Block(block_id), span, Type::Block)
}

pub fn parse_match_block_expression(
    working_set: &mut StateWorkingSet,
    span: Span,
    input_type: Option<&Type>,
) -> Expression {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        return garbage(working_set, span);
    };
    let bytes = working_set.get_span_contents(span);

    let mut start = span.start;
    let mut end = span.end;
    let mut is_closed = true;

    if bytes.starts_with(b"{") {
        start += 1;
    } else {
        working_set.error(ParseError::Expected("closure", span));
        return garbage(working_set, span);
    }
    if bytes.ends_with(b"}") {
        end -= 1;
    } else {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("}", open, Span::new(end, end)));
        is_closed = false;
    }

    let inner_span = Span::new(start, end);

    let (output, err) = lex_span(
        working_set,
        inner_span,
        &[b' ', b'\r', b'\n', b',', b'|'],
        &[],
        true,
    );
    if let Some(err) = err {
        working_set.error(err);
    }

    let mut position = 0;

    let mut output_matches = vec![];
    let mut output_type = Type::one_of([]);

    while position < output.len() {
        // Each match gets its own scope

        working_set.enter_scope();

        // First parse the pattern
        let mut pattern = parse_pattern(working_set, output[position].span);

        position += 1;

        if position >= output.len() {
            working_set.error(ParseError::Mismatch(
                "=>".into(),
                "end of input".into(),
                Span::new(output[position - 1].span.end, output[position - 1].span.end),
            ));

            working_set.exit_scope();
            break;
        }

        let mut connector = working_set.get_span_contents(output[position].span);

        // Multiple patterns connected by '|'
        if connector == b"|" && position < output.len() {
            let mut or_pattern = vec![pattern];

            while connector == b"|" && position < output.len() {
                connector = b"";

                position += 1;

                if position >= output.len() {
                    working_set.error(ParseError::Mismatch(
                        "pattern".into(),
                        "end of input".into(),
                        Span::new(output[position - 1].span.end, output[position - 1].span.end),
                    ));
                    break;
                }

                let pattern = parse_pattern(working_set, output[position].span);
                or_pattern.push(pattern);

                position += 1;
                if position >= output.len() {
                    working_set.error(ParseError::Mismatch(
                        "=>".into(),
                        "end of input".into(),
                        Span::new(output[position - 1].span.end, output[position - 1].span.end),
                    ));
                    break;
                } else {
                    connector = working_set.get_span_contents(output[position].span);
                }
            }

            let start = or_pattern
                .first()
                .expect("internal error: unexpected state of or-pattern")
                .span
                .start;
            let end = or_pattern
                .last()
                .expect("internal error: unexpected state of or-pattern")
                .span
                .end;

            pattern = MatchPattern {
                pattern: Pattern::Or(or_pattern),
                span: Span::new(start, end),
            }
        }
        // A match guard
        let mut guard = None;
        if connector == b"if" {
            let if_end = {
                let end = output[position].span.end;
                Span::new(end, end)
            };

            position += 1;

            let mk_err = || ParseError::LabeledErrorWithHelp {
                error: "Match guard without an expression".into(),
                label: "expected an expression".into(),
                help: "The `if` keyword must be followed with an expression".into(),
                span: if_end,
            };

            if output.get(position).is_none() {
                working_set.error(mk_err());
                return garbage(working_set, span);
            };

            let (tokens, found) = if let Some((pos, _)) = output[position..]
                .iter()
                .find_position(|t| working_set.get_span_contents(t.span) == b"=>")
            {
                if position + pos == position {
                    working_set.error(mk_err());
                    return garbage(working_set, span);
                }

                (&output[position..position + pos], true)
            } else {
                (&output[position..], false)
            };

            let mut start = 0;
            guard = Some(Box::new(parse_multispan_value(
                working_set,
                &tokens.iter().map(|tok| tok.span).collect_vec(),
                &mut start,
                &SyntaxShape::MathExpression,
                None,
            )));
            position += if found { start + 1 } else { start };
            connector = working_set.get_span_contents(output[position].span);
        }
        // Then the `=>` arrow
        if connector != b"=>" {
            working_set.error(ParseError::Mismatch(
                "=>".into(),
                "end of input".into(),
                Span::new(output[position - 1].span.end, output[position - 1].span.end),
            ));
        } else {
            position += 1;
        }

        // Finally, the value/expression/block that we will run to produce the result
        if position >= output.len() {
            working_set.error(ParseError::Mismatch(
                "match result".into(),
                "end of input".into(),
                Span::new(output[position - 1].span.end, output[position - 1].span.end),
            ));

            working_set.exit_scope();
            break;
        }

        let body = parse_multispan_value(
            working_set,
            &[output[position].span],
            &mut 0,
            &SyntaxShape::OneOf(vec![SyntaxShape::Block, SyntaxShape::Expression]),
            input_type,
        );
        position += 1;
        if is_closed {
            working_set.exit_scope();
        }

        let branch_output_type = match &body.expr {
            Expr::Block(block_id) => {
                let block = working_set.get_block(*block_id);
                match block.pipelines.is_empty() {
                    false => block.output_type(),
                    true => input_type.cloned().unwrap_or(Type::Any),
                }
            }
            _ => body.ty.clone(),
        };
        output_type = output_type.union(branch_output_type);

        output_matches.push(MatchArm {
            pattern,
            guard,
            body,
        });
    }

    let has_wildcard = output_matches.iter().any(MatchArm::is_wildcard);
    if !has_wildcard {
        output_type = output_type.union(Type::Nothing);
    }

    Expression::new(
        working_set,
        Expr::MatchBlock(output_matches),
        span,
        output_type,
    )
}

pub fn parse_closure_expression(
    working_set: &mut StateWorkingSet,
    shape: &SyntaxShape,
    span: Span,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: closure expression");

    let bytes = working_set.get_span_contents(span);

    let mut start = span.start;
    let mut end = span.end;
    let mut is_closed = true;

    if bytes.starts_with(b"{") {
        start += 1;
    } else {
        working_set.error(ParseError::Expected("closure", span));
        return garbage(working_set, span);
    }
    if bytes.ends_with(b"}") {
        end -= 1;
    } else {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("}", open, Span::new(end, end)));
        is_closed = false;
    }

    let inner_span = Span::new(start, end);

    let (output, err) = lex_span(working_set, inner_span, &[], &[], false);
    if let Some(err) = err {
        working_set.error(err);
    }

    working_set.enter_scope();

    let mut parameter_patterns = vec![];

    // Check to see if we have parameters. Comments can come before them.
    let start_of_params = output
        .iter()
        .position(|token| !matches!(token.contents, TokenContents::Comment | TokenContents::Eol))
        .unwrap_or(0);
    let first_token = output.get(start_of_params);
    let (signature, amt_to_skip): (Option<(Box<Signature>, Span)>, usize) = match first_token {
        Some(Token {
            contents: TokenContents::Pipe,
            span,
        }) => {
            // We've found a parameter list
            let start_point = span.start;
            let closing_pipe = output
                .iter()
                .enumerate()
                .skip(start_of_params + 1)
                .find_map(|(idx, token)| match token {
                    Token {
                        contents: TokenContents::Pipe,
                        span,
                    } => Some((idx, *span)),
                    _ => None,
                });

            let (end_point, amt_to_skip) = if let Some((idx, span)) = closing_pipe {
                (span.end, idx + 1)
            } else {
                let open = Span::new(start_point, start_point.saturating_add(1).min(end));
                working_set.error(ParseError::unclosed("|", open, Span::new(end, end)));
                // The unclosed signature consumes the rest of the closure, so skip all
                // remaining tokens rather than re-parsing them as the closure body.
                (end, output.len())
            };

            let signature_span = Span::new(start_point, end_point);
            let (signature, patterns) = parse_closure_signature(working_set, signature_span);
            // A pattern parameter's annotation is the type of the value it takes apart, and its
            // variables take their types from it, as in `let`.
            for (var_id, pattern) in &patterns {
                let ty = working_set.get_variable(*var_id).ty.clone();
                annotate_binding(working_set, pattern, &ty, pattern.span);
            }
            parameter_patterns = patterns;

            (Some((signature, signature_span)), amt_to_skip)
        }
        Some(Token {
            contents: TokenContents::PipePipe,
            span,
        }) => (
            Some((Box::new(Signature::new("closure".to_string())), *span)),
            start_of_params + 1,
        ),
        _ => (None, 0),
    };

    // A `def` takes its parameters from its `[...]` list and replaces the body's signature with
    // it, so a closure parameter list on the body would be silently dropped (#9737).
    if working_set.def_body_span == Some(span)
        && let Some((_, sig_span)) = &signature
    {
        working_set.error(ParseError::IncorrectValue(
            "closure parameters".into(),
            *sig_span,
            "Declare the command's parameters in the [...] list after its name, like `def foo [x: int] { ... }`".into(),
        ));
    }

    // TODO: Finish this
    if let SyntaxShape::Closure(Some(v)) = shape
        && let Some((sig, sig_span)) = &signature
    {
        if sig.num_positionals() > v.len() {
            working_set.error(ParseError::ExpectedWithStringMsg(
                format!(
                    "{} closure parameter{}",
                    v.len(),
                    if v.len() > 1 { "s" } else { "" }
                ),
                *sig_span,
            ));
        }

        for (expected, PositionalArg { name, shape, .. }) in
            v.iter().zip(sig.required_positional.iter())
        {
            if expected != shape && *shape != SyntaxShape::Any {
                working_set.error(ParseError::ParameterMismatchType(
                    name.to_owned(),
                    expected.to_string(),
                    shape.to_string(),
                    *sig_span,
                ));
            }
        }
    }

    let mut output = parse_block(
        working_set,
        &output[amt_to_skip..],
        span,
        false,
        false,
        input_type,
    );
    output.parameter_patterns = parameter_patterns;
    // The compiler looks at the parameters.
    if let Some(signature) = signature {
        output.signature = signature.0;
    }

    // NOTE: closures need to be compiled eagerly due to these reasons:
    //  - their `Block`s (which contains their `IrBlock`) are stored in the working_set
    //  - Ir compiler does not have mutable access to the working_set and can't attach `IrBlock`s
    //  to existing `Block`s
    // so they can't be compiled as part of their parent `Block`'s compilation
    //
    // If the compiler used a mechanism similar to the `EngineState`/`StateWorkingSet` divide, we
    // could defer all compilation and apply the generated delta to `StateWorkingSet` afterwards.
    //
    // The body of a `def` is the exception: `parse_def` compiles it once its scope is closed, so
    // compiling it here too would only be thrown away.
    if working_set.parse_errors.is_empty() && working_set.def_body_span != Some(span) {
        compile_block(working_set, &mut output);
    }

    output.span = Some(span);
    output.scope_bindings = working_set.snapshot_scope_bindings(span);

    if is_closed {
        working_set.exit_scope();
    }

    let block_id = working_set.add_block(Arc::new(output));

    Expression::new(working_set, Expr::Closure(block_id), span, Type::Closure)
}

/// Parse `-$x` or `-(expr)` as the negation of a number, duration or filesize, with the
/// operand's own errors (`-$x+1` is as wrong as `$x+1`). Every other word gives `None`, with
/// nothing parsed, so it keeps its meaning: the range `-$x..5`, and the bare string
/// interpolations `-(1)px` and `-(1)+(2)`, whose `(` closes before the end of the word.
///
/// Values negate wherever they are parsed, a flag's value and an argument after `--` included.
/// A command's other arguments don't get here as `-$x`, which is read as a flag first, and an
/// argument passed through to an external command stays the string it spells (see
/// `parse_unknown_arg`).
fn parse_negation(
    working_set: &mut StateWorkingSet,
    span: Span,
    input_type: Option<&Type>,
) -> Option<Expression> {
    let operand_span = Span::new(span.start + 1, span.end);
    let operand = match working_set.get_span_contents(span) {
        bytes @ [b'-', b'$', _, ..] if !has_range_operator(bytes) => {
            parse_dollar_expr(working_set, operand_span, &SyntaxShape::Any, input_type)
        }
        [b'-', b'(', .., b')'] => {
            // Lexing the inside shows whether the `(` closes at the end of the word without
            // parsing it: the inside of `-(1)+(2)` has an extra `)`. Deciding before parsing
            // keeps each word parsed once, however often its shapes are tried.
            let inside = Span::new(span.start + 2, span.end - 1);
            let (_, err) = lex_span(working_set, inside, &[b'\n', b'\r'], &[], true);
            if err.as_ref().is_some_and(is_unmatched_paren) {
                return None;
            }
            parse_paren_expr(working_set, operand_span, &SyntaxShape::Any)
        }
        _ => return None,
    };

    let ty = negation_type(&operand.ty).unwrap_or_else(|| {
        working_set.error(ParseError::OperatorUnsupportedType {
            op: "-",
            unsupported: operand.ty.clone(),
            op_span: Span::new(span.start, span.start + 1),
            unsupported_span: operand.span,
            help: Some("Only numbers, durations and filesizes can be negated."),
        });
        Type::Any
    });
    Some(Expression::new(
        working_set,
        Expr::UnaryMinus(Box::new(operand)),
        span,
        ty,
    ))
}

pub fn parse_value(
    working_set: &mut StateWorkingSet,
    span: Span,
    shape: &SyntaxShape,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: value: {shape}");

    let bytes = working_set.get_span_contents(span);

    if bytes.is_empty() {
        working_set.error(ParseError::IncompleteParser(span));
        return garbage(working_set, span);
    }
    let starts_with_minus = bytes[0] == b'-';

    if let SyntaxShape::OneOf(possible_shapes) = shape {
        return parse_oneof(
            working_set,
            &[span],
            &mut 0,
            possible_shapes,
            false,
            input_type,
        );
    }

    if starts_with_minus
        && matches!(
            shape,
            SyntaxShape::Any
                | SyntaxShape::Number
                | SyntaxShape::Int
                | SyntaxShape::Float
                | SyntaxShape::Duration
                | SyntaxShape::Filesize
        )
        && let Some(negation) = parse_negation(working_set, span, input_type)
    {
        return negation;
    }
    let bytes = working_set.get_span_contents(span);

    match bytes[0] {
        b'$' => return parse_dollar_expr(working_set, span, shape, input_type),
        b'(' => return parse_paren_expr(working_set, span, shape),
        b'{' => return parse_brace_expr(working_set, span, shape, input_type),
        b'[' => match shape {
            SyntaxShape::Any
            | SyntaxShape::List(_)
            | SyntaxShape::Table(_)
            | SyntaxShape::Signature
            | SyntaxShape::ExternalSignature
            | SyntaxShape::Filepath
            | SyntaxShape::String
            | SyntaxShape::GlobPattern
            | SyntaxShape::ExternalArgument => {}

            _ => {
                working_set.error(ParseError::ExpectedWithStringMsg(shape.to_string(), span));
                return Expression::garbage(working_set, span);
            }
        },
        b'r' if bytes.len() > 1 && bytes[1] == b'#' => {
            return parse_raw_string(working_set, span);
        }
        _ => {}
    }

    match shape {
        SyntaxShape::Number => parse_number(working_set, span),
        SyntaxShape::Float => parse_float(working_set, span),
        SyntaxShape::Int => parse_int(working_set, span),
        SyntaxShape::Duration => parse_duration(working_set, span),
        SyntaxShape::DateTime => parse_datetime(working_set, span),
        SyntaxShape::Filesize => parse_filesize(working_set, span),
        SyntaxShape::Range => {
            parse_range(working_set, span).unwrap_or_else(|| garbage(working_set, span))
        }
        // Check for reserved keyword values
        SyntaxShape::Nothing | SyntaxShape::Any if bytes == b"null" => {
            Expression::new(working_set, Expr::Nothing, span, Type::Nothing)
        }
        SyntaxShape::Boolean | SyntaxShape::Any if bytes == b"true" => {
            Expression::new(working_set, Expr::Bool(true), span, Type::Bool)
        }
        SyntaxShape::Boolean | SyntaxShape::Any if bytes == b"false" => {
            Expression::new(working_set, Expr::Bool(false), span, Type::Bool)
        }
        // A `string` parameter should accept keyword-like bare words as text. `null`
        // stays reserved so it can still mean an omitted/absent flag value.
        SyntaxShape::String if matches!(bytes, b"true" | b"false") => {
            parse_string(working_set, span)
        }
        SyntaxShape::Filepath
        | SyntaxShape::Directory
        | SyntaxShape::GlobPattern
        | SyntaxShape::String
        // TODO: this serves for backward compatibility.
        // As a consequence, for commands like `def foo [foo: path] {}`,
        // it forbids usage like `foo true`, have to call it explicitly with `foo "true"`.
        // On the other hand, given current `SyntaxShape` based `parse_value`, `foo 10.0` doesn't raise any error.
        // We want to fix this discrepancy in the future.
            if matches!(bytes, b"true" | b"false" | b"null") =>
        {
            working_set.error(ParseError::ExpectedWithStringMsg(shape.to_string(), span));
            garbage(working_set, span)
        }
        SyntaxShape::Filepath => parse_filepath(working_set, span),
        SyntaxShape::Directory => parse_directory(working_set, span),
        SyntaxShape::GlobPattern => parse_glob_pattern(working_set, span),
        SyntaxShape::String => parse_string(working_set, span),
        SyntaxShape::Binary => parse_binary(working_set, span),
        SyntaxShape::Signature if bytes.starts_with(b"[") => parse_signature(working_set, span, false),
        SyntaxShape::ExternalSignature if bytes.starts_with(b"[") => parse_signature(working_set, span, true),
        SyntaxShape::List(elem) if bytes.starts_with(b"[") => {
            parse_table_expression(working_set, span, elem)
        }
        SyntaxShape::Table(_) if bytes.starts_with(b"[") => {
            parse_table_expression(working_set, span, &SyntaxShape::Any)
        }
        SyntaxShape::CellPath => parse_simple_cell_path(working_set, span),

        // Be sure to return ParseError::Expected(..) if invoked for one of these shapes, but lex
        // stream doesn't start with '{'} -- parsing in SyntaxShape::Any arm depends on this error variant.
        SyntaxShape::Block | SyntaxShape::Closure(..) | SyntaxShape::Record(_) => {
            working_set.error(ParseError::Expected("block, closure or record", span));

            Expression::garbage(working_set, span)
        }

        SyntaxShape::ExternalArgument => parse_regular_external_arg(working_set, span),

        SyntaxShape::Any => {
            if bytes.starts_with(b"[") {
                //parse_value(working_set, span, &SyntaxShape::Table)
                parse_full_cell_path(working_set, None, span, None)
            } else {
                let shapes = [
                    SyntaxShape::Binary,
                    SyntaxShape::Range,
                    SyntaxShape::Filesize,
                    SyntaxShape::Duration,
                    SyntaxShape::DateTime,
                    SyntaxShape::Int,
                    SyntaxShape::Number,
                    SyntaxShape::String,
                ];
                for shape in shapes.iter() {
                    let starting_error_count = working_set.parse_errors.len();

                    let s = parse_value(working_set, span, shape, None);

                    if starting_error_count == working_set.parse_errors.len() {
                        return s;
                    } else {
                        match working_set.parse_errors.get(starting_error_count) {
                            Some(
                                ParseError::Expected(_, _)
                                | ParseError::ExpectedWithStringMsg(_, _),
                            ) => {
                                working_set.parse_errors.truncate(starting_error_count);
                                continue;
                            }
                            _ => {
                                return s;
                            }
                        }
                    }
                }
                working_set.error(ParseError::Expected("any shape", span));
                garbage(working_set, span)
            }
        }
        _ => {
            working_set.error(ParseError::ExpectedWithStringMsg(shape.to_string(), span));
            garbage(working_set, span)
        }
    }
}

pub fn parse_assignment_operator(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let contents = working_set.get_span_contents(span);

    let operator = match contents {
        b"=" => Operator::Assignment(Assignment::Assign),
        b"+=" => Operator::Assignment(Assignment::AddAssign),
        b"-=" => Operator::Assignment(Assignment::SubtractAssign),
        b"*=" => Operator::Assignment(Assignment::MultiplyAssign),
        b"/=" => Operator::Assignment(Assignment::DivideAssign),
        b"++=" => Operator::Assignment(Assignment::ConcatenateAssign),
        _ => {
            working_set.error(ParseError::Expected("assignment operator", span));
            return garbage(working_set, span);
        }
    };

    Expression::new(working_set, Expr::Operator(operator), span, Type::Any)
}

pub fn parse_assignment_expression(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: assignment expression");
    let expr_span = Span::concat(spans);

    // Assignment always has the most precedence, and its right-hand side can be a pipeline
    let Some(op_index) = spans
        .iter()
        .position(|span| is_assignment_operator(working_set.get_span_contents(*span)))
    else {
        working_set.error(ParseError::Expected("assignment expression", expr_span));
        return garbage(working_set, expr_span);
    };

    let lhs_spans = &spans[0..op_index];
    let op_span = spans[op_index];
    let rhs_spans = &spans[(op_index + 1)..];

    if lhs_spans.is_empty() {
        working_set.error(ParseError::Expected(
            "left hand side of assignment",
            op_span,
        ));
        return garbage(working_set, expr_span);
    }

    if rhs_spans.is_empty() {
        working_set.error(ParseError::Expected(
            "right hand side of assignment",
            op_span,
        ));
        // Mirror an incomplete math expression: a `BinaryOp` with a garbage RHS, so AST
        // consumers can still find the operator and lhs. The mutable-variable checks are
        // skipped since the error above already reports the malformed assignment; the three
        // parts are bound separately as each borrows `working_set` mutably.
        let lhs = parse_expression(working_set, lhs_spans, None);
        let operator = parse_assignment_operator(working_set, op_span);
        let rhs = garbage(working_set, Span::point(op_span.end));
        return Expression::new(
            working_set,
            Expr::BinaryOp(Box::new(lhs), Box::new(operator), Box::new(rhs)),
            expr_span,
            Type::Any,
        );
    }

    // `[$a, $b] = [$b, $a]` and `{$x, $y} = $point` assign to existing `mut` variables.
    let pattern_span = match lhs_spans {
        [span]
            if matches!(
                working_set.get_span_contents(*span).first(),
                Some(b'[' | b'{')
            ) =>
        {
            Some(*span)
        }
        _ => None,
    };
    let mut lhs = if let Some(span) = pattern_span {
        let pattern = parse_assignment_pattern(working_set, span);
        Expression::new(
            working_set,
            Expr::AssignmentPattern(Box::new(pattern)),
            span,
            Type::Any,
        )
    } else {
        // Parse the lhs and operator as usual for a math expression
        let lhs = parse_expression(working_set, lhs_spans, None);
        // make sure that lhs is a mutable variable.
        match &lhs.expr {
            Expr::FullCellPath(p) => {
                if let Expr::Var(var_id) = p.head.expr
                    && var_id != nu_protocol::ENV_VARIABLE_ID
                    && !working_set.get_variable(var_id).mutable
                {
                    working_set.error(ParseError::AssignmentRequiresMutableVar(lhs.span))
                }
            }
            _ => working_set.error(ParseError::AssignmentRequiresVar(lhs.span)),
        }
        lhs
    };

    let mut operator = parse_assignment_operator(working_set, op_span);
    if pattern_span.is_some()
        && !matches!(
            operator.expr,
            Expr::Operator(Operator::Assignment(Assignment::Assign))
        )
    {
        working_set.error(ParseError::LabeledErrorWithHelp {
            error: "Only `=` can assign to a pattern".into(),
            label: "not `=`".into(),
            help: "Update each variable on its own, as in `$a += 1`.".into(),
            span: op_span,
        });
    }

    // Re-parse the right-hand side as a subexpression
    let rhs_span = Span::concat(rhs_spans);

    let (rhs_tokens, rhs_error) = lex_span(working_set, rhs_span, &[], &[], false);
    working_set.parse_errors.extend(rhs_error);

    trace!("parsing: assignment right-hand side subexpression");
    let rhs_block = parse_block(working_set, &rhs_tokens, rhs_span, false, true, input_type);
    let rhs_ty = rhs_block.output_type();

    // TEMP: double-check that if the RHS block starts with an external call, it must start with a
    // caret. This is to mitigate the change in assignment parsing introduced in 0.97.0 which could
    // result in unintentional execution of commands.
    if let Some(Expr::ExternalCall(head, ..)) = rhs_block
        .pipelines
        .first()
        .and_then(|pipeline| pipeline.elements.first())
        .map(|element| &element.expr.expr)
    {
        let contents = working_set.get_span_contents(Span {
            start: head.span.start - 1,
            end: head.span.end,
        });
        if !contents.starts_with(b"^") {
            working_set.parse_errors.push(ParseError::LabeledErrorWithHelp {
                error: "External command calls must be explicit in assignments".into(),
                label: "add a caret (^) before the command name if you intended to run and capture its output".into(),
                help: "the parsing of assignments was changed in 0.97.0, and this would have previously been treated as a string. Alternatively, quote the string with single or double quotes to avoid it being interpreted as a command name. This restriction may be removed in a future release.".into(),
                span: head.span,
            });
        }
    }

    let rhs_block_id = working_set.add_block(Arc::new(rhs_block));
    let mut rhs = Expression::new(
        working_set,
        Expr::Subexpression(rhs_block_id),
        rhs_span,
        rhs_ty,
    );

    if let Expr::AssignmentPattern(pattern) = &lhs.expr {
        check_assignment_types(working_set, pattern, &rhs.ty, rhs.span);
    }

    let (result_ty, err) = math_result_type(working_set, &mut lhs, &mut operator, &mut rhs);
    if let Some(err) = err {
        working_set.parse_errors.push(err);
    }

    Expression::new(
        working_set,
        Expr::BinaryOp(Box::new(lhs), Box::new(operator), Box::new(rhs)),
        expr_span,
        result_ty,
    )
}

/// The binary operator spelled by `bytes`, if it is one. Unlike [`parse_operator`], this reports
/// nothing, so it can look ahead at tokens.
fn operator_from_bytes(bytes: &[u8]) -> Option<Operator> {
    Some(match bytes {
        b"==" => Operator::Comparison(Comparison::Equal),
        b"!=" => Operator::Comparison(Comparison::NotEqual),
        b"<" => Operator::Comparison(Comparison::LessThan),
        b"<=" => Operator::Comparison(Comparison::LessThanOrEqual),
        b">" => Operator::Comparison(Comparison::GreaterThan),
        b">=" => Operator::Comparison(Comparison::GreaterThanOrEqual),
        b"=~" | b"like" => Operator::Comparison(Comparison::RegexMatch),
        b"!~" | b"not-like" => Operator::Comparison(Comparison::NotRegexMatch),
        b"in" => Operator::Comparison(Comparison::In),
        b"not-in" => Operator::Comparison(Comparison::NotIn),
        b"has" => Operator::Comparison(Comparison::Has),
        b"not-has" => Operator::Comparison(Comparison::NotHas),
        b"starts-with" => Operator::Comparison(Comparison::StartsWith),
        b"not-starts-with" => Operator::Comparison(Comparison::NotStartsWith),
        b"ends-with" => Operator::Comparison(Comparison::EndsWith),
        b"not-ends-with" => Operator::Comparison(Comparison::NotEndsWith),
        b"older-than" => Operator::Comparison(Comparison::OlderThan),
        b"newer-than" => Operator::Comparison(Comparison::NewerThan),
        b"+" => Operator::Math(Math::Add),
        b"-" => Operator::Math(Math::Subtract),
        b"*" => Operator::Math(Math::Multiply),
        b"/" => Operator::Math(Math::Divide),
        b"//" => Operator::Math(Math::FloorDivide),
        b"mod" => Operator::Math(Math::Modulo),
        b"**" => Operator::Math(Math::Pow),
        b"++" => Operator::Math(Math::Concatenate),
        b"bit-or" => Operator::Bits(Bits::BitOr),
        b"bit-xor" => Operator::Bits(Bits::BitXor),
        b"bit-and" => Operator::Bits(Bits::BitAnd),
        b"bit-shl" => Operator::Bits(Bits::ShiftLeft),
        b"bit-shr" => Operator::Bits(Bits::ShiftRight),
        b"or" => Operator::Boolean(Boolean::Or),
        b"xor" => Operator::Boolean(Boolean::Xor),
        b"and" => Operator::Boolean(Boolean::And),
        _ => return None,
    })
}

pub fn parse_operator(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let contents = working_set.get_span_contents(span);

    let operator = match contents {
        contents if let Some(operator) = operator_from_bytes(contents) => operator,
        // WARNING: not actual operators below! Error handling only
        pow @ (b"^" | b"pow") => {
            working_set.error(ParseError::UnknownOperator(
                match pow {
                    b"^" => "^",
                    b"pow" => "pow",
                    _ => unreachable!(),
                },
                "Use '**' for exponentiation or 'bit-xor' for bitwise XOR.",
                span,
            ));
            return garbage(working_set, span);
        }
        equality @ (b"is" | b"===") => {
            working_set.error(ParseError::UnknownOperator(
                match equality {
                    b"is" => "is",
                    b"===" => "===",
                    _ => unreachable!(),
                },
                "Did you mean '=='?",
                span,
            ));
            return garbage(working_set, span);
        }
        b"contains" => {
            working_set.error(ParseError::UnknownOperator(
                "contains",
                "Did you mean 'has'?",
                span,
            ));
            return garbage(working_set, span);
        }
        b"%" => {
            working_set.error(ParseError::UnknownOperator(
                "%",
                "Did you mean 'mod'?",
                span,
            ));
            return garbage(working_set, span);
        }
        b"&" => {
            working_set.error(ParseError::UnknownOperator(
                "&",
                "Did you mean 'bit-and'?",
                span,
            ));
            return garbage(working_set, span);
        }
        b"<<" => {
            working_set.error(ParseError::UnknownOperator(
                "<<",
                "Did you mean 'bit-shl'?",
                span,
            ));
            return garbage(working_set, span);
        }
        b">>" => {
            working_set.error(ParseError::UnknownOperator(
                ">>",
                "Did you mean 'bit-shr'?",
                span,
            ));
            return garbage(working_set, span);
        }
        bits @ (b"bits-and" | b"bits-xor" | b"bits-or" | b"bits-shl" | b"bits-shr") => {
            working_set.error(ParseError::UnknownOperator(
                match bits {
                    b"bits-and" => "bits-and",
                    b"bits-xor" => "bits-xor",
                    b"bits-or" => "bits-or",
                    b"bits-shl" => "bits-shl",
                    b"bits-shr" => "bits-shr",
                    _ => unreachable!(),
                },
                match bits {
                    b"bits-and" => "Did you mean 'bit-and'?",
                    b"bits-xor" => "Did you mean 'bit-xor'?",
                    b"bits-or" => "Did you mean 'bit-or'?",
                    b"bits-shl" => "Did you mean 'bit-shl'?",
                    b"bits-shr" => "Did you mean 'bit-shr'?",
                    _ => unreachable!(),
                },
                span,
            ));
            return garbage(working_set, span);
        }
        op if is_assignment_operator(op) => {
            working_set.error(ParseError::Expected("a non-assignment operator", span));
            return garbage(working_set, span);
        }
        _ => {
            working_set.error(ParseError::Expected("operator", span));
            return garbage(working_set, span);
        }
    };

    Expression::new(working_set, Expr::Operator(operator), span, Type::Any)
}

/// Expands the bare-word operands of a row-condition binary operation to `$it` cell paths.
///
/// A bare word on the left of any operator is a column (`where size > 1kb`). On the right it
/// stays a string after a comparison (`where name == foo`), but `and`/`or`/`xor` need booleans
/// on both sides, so there it is a column too (`where a and not b`).
fn expand_row_condition_operands(
    working_set: &mut StateWorkingSet,
    lhs: &mut Expression,
    op: &Expression,
    rhs: &mut Expression,
    row_var_id: VarId,
) {
    expand_to_cell_path(working_set, lhs, row_var_id, None);
    if matches!(op.expr, Expr::Operator(Operator::Boolean(_))) {
        expand_to_cell_path(working_set, rhs, row_var_id, None);
    }
}

/// Parse the operand of a math expression at `spans[*idx]` and move `idx` past it.
///
/// An operand can start with `not`. `not` has precedence [`NOT_PRECEDENCE`], so it negates
/// everything up to the next operator that binds looser than it (`and`, `xor`, `or`): `not a ==
/// b` is `not (a == b)`, and `not a and b` is `(not a) and b`. Returns `None` after reporting an
/// error when a `not` has nothing to negate.
fn parse_math_operand(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    idx: &mut usize,
    lhs_row_var_id: Option<VarId>,
    input_type: Option<&Type>,
) -> Option<Expression> {
    let is_not =
        |working_set: &StateWorkingSet, span: Span| working_set.get_span_contents(span) == b"not";

    let first_not = *idx;
    while *idx < spans.len() && is_not(working_set, spans[*idx]) {
        *idx += 1;
    }

    if *idx == first_not {
        let operand = parse_value(working_set, spans[*idx], &SyntaxShape::Any, input_type);
        *idx += 1;
        return Some(operand);
    }

    if *idx == spans.len() {
        let end = spans[*idx - 1].end;
        working_set.error(ParseError::Expected("expression", Span::new(end, end)));
        return None;
    }

    // Find where the negated operand ends: at the first operator that binds looser than `not`,
    // or anything else that isn't an operator. Operands in between may start with `not` too.
    // `if` and `match` take the rest of the expression, as in `parse_math_expression`.
    let operand_end = |working_set: &StateWorkingSet, at: usize| match spans
        .get(at)
        .map(|span| working_set.get_span_contents(*span))
    {
        Some(b"if" | b"match") | None => spans.len(),
        Some(_) => at + 1,
    };
    let start = *idx;
    let mut end = operand_end(working_set, start);
    while let Some(&op_span) = spans.get(end)
        && operator_from_bytes(working_set.get_span_contents(op_span))
            .is_some_and(|op| op.precedence() > NOT_PRECEDENCE)
    {
        end += 1;
        while end < spans.len() && is_not(working_set, spans[end]) {
            end += 1;
        }
        end = operand_end(working_set, end);
    }

    let mut operand =
        parse_math_expression(working_set, &spans[start..end], lhs_row_var_id, input_type);
    for not_span in spans[first_not..start].iter().rev() {
        operand = Expression::new(
            working_set,
            Expr::UnaryNot(Box::new(operand)),
            Span::new(not_span.start, spans[end - 1].end),
            Type::Bool,
        );
    }
    *idx = end;
    Some(operand)
}

pub fn parse_math_expression(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    lhs_row_var_id: Option<VarId>,
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: math expression");

    // As the expr_stack grows, we increase the required precedence to grow larger
    // If, at any time, the operator we're looking at is the same or lower precedence
    // of what is in the expression stack, we collapse the expression stack.
    //
    // This leads to an expression stack that grows under increasing precedence and collapses
    // under decreasing/sustained precedence
    //

    // The end result is a stack that we can fold into binary operations as right associations
    // safely.

    let mut expr_stack: Vec<Expression> = vec![];

    let mut idx = 0;
    let mut last_prec = u8::MAX;

    let first_span = working_set.get_span_contents(spans[0]);

    if first_span == b"if" || first_span == b"match" {
        // If expression
        if spans.len() > 1 {
            return parse_call(working_set, spans, spans[0], input_type);
        } else {
            working_set.error(ParseError::Expected(
                "expression",
                Span::new(spans[0].end, spans[0].end),
            ));
            return garbage(working_set, spans[0]);
        }
    }

    let Some(mut lhs) =
        parse_math_operand(working_set, spans, &mut idx, lhs_row_var_id, input_type)
    else {
        return garbage(working_set, spans[spans.len() - 1]);
    };

    if idx >= spans.len() {
        // We already found the one part of our expression, so let's expand
        if let Some(row_var_id) = lhs_row_var_id {
            expand_to_cell_path(working_set, &mut lhs, row_var_id, input_type);
        }
    }

    expr_stack.push(lhs);

    while idx < spans.len() {
        let op = parse_operator(working_set, spans[idx]);

        let op_prec = op.precedence();

        idx += 1;

        if idx == spans.len() {
            // The final fold reports IncompleteMathExpression for the garbage operator.
            // Keep the missing operand's span separate for editor tooling.
            expr_stack.push(Expression::garbage(working_set, spans[idx - 1]));
            let missing_span = Span::new(spans[idx - 1].end, spans[idx - 1].end);
            expr_stack.push(Expression::garbage(working_set, missing_span));

            break;
        }

        let content = working_set.get_span_contents(spans[idx]);
        // `if` and `match` consume the rest of the expression, but must still go through the
        // precedence-collapse loop below so higher- or equal-precedence operations fold first.
        let rhs = if content == b"if" || content == b"match" {
            let rhs = parse_call(working_set, &spans[idx..], spans[0], None);
            idx = spans.len();
            rhs
        } else {
            let Some(rhs) =
                parse_math_operand(working_set, spans, &mut idx, lhs_row_var_id, input_type)
            else {
                return garbage(working_set, spans[spans.len() - 1]);
            };
            rhs
        };

        // Parsing power must be right-associative unlike most operations which are left
        // Hence, we should not collapse if the last and current operations are both power
        let is_left_associative =
            op.expr != Expr::Operator(Operator::Math(Math::Pow)) && op_prec <= last_prec;

        while is_left_associative && expr_stack.len() > 1 {
            // Collapse the right associated operations first
            // so that we can get back to a stack with a lower precedence
            let mut rhs = expr_stack
                .pop()
                .expect("internal error: expression stack empty");
            let mut op = expr_stack
                .pop()
                .expect("internal error: expression stack empty");

            last_prec = op.precedence();

            if last_prec < op_prec {
                expr_stack.push(op);
                expr_stack.push(rhs);
                break;
            }

            let mut lhs = expr_stack
                .pop()
                .expect("internal error: expression stack empty");

            if let Some(row_var_id) = lhs_row_var_id {
                expand_row_condition_operands(working_set, &mut lhs, &op, &mut rhs, row_var_id);
            }

            let (result_ty, err) = math_result_type(working_set, &mut lhs, &mut op, &mut rhs);
            if let Some(err) = err {
                working_set.error(err);
            }

            let op_span = Span::append(lhs.span, rhs.span);
            expr_stack.push(Expression::new(
                working_set,
                Expr::BinaryOp(Box::new(lhs), Box::new(op), Box::new(rhs)),
                op_span,
                result_ty,
            ));
        }
        expr_stack.push(op);
        expr_stack.push(rhs);

        last_prec = op_prec;
    }

    while expr_stack.len() != 1 {
        let mut rhs = expr_stack
            .pop()
            .expect("internal error: expression stack empty");
        let mut op = expr_stack
            .pop()
            .expect("internal error: expression stack empty");
        let mut lhs = expr_stack
            .pop()
            .expect("internal error: expression stack empty");

        if let Some(row_var_id) = lhs_row_var_id {
            expand_row_condition_operands(working_set, &mut lhs, &op, &mut rhs, row_var_id);
        }

        let (result_ty, err) = math_result_type(working_set, &mut lhs, &mut op, &mut rhs);
        if let Some(err) = err {
            working_set.error(err)
        }

        let binary_op_span = Span::append(lhs.span, rhs.span);
        expr_stack.push(Expression::new(
            working_set,
            Expr::BinaryOp(Box::new(lhs), Box::new(op), Box::new(rhs)),
            binary_op_span,
            result_ty,
        ));
    }

    expr_stack
        .pop()
        .expect("internal error: expression stack empty")
}

/// Command heads that `parse_expression` treats specially when they appear in a pipeline.
enum HeadKind {
    Builtin,
    Source,
    Assign,
    Overlay,
    Where,
    Run,
    #[cfg(feature = "plugin")]
    Plugin,
    Other,
}

/// Parses leading `NAME=value` environment shorthands from `spans`.
///
/// Returns how many spans were consumed and the parsed `(name, value)` pairs.
pub(crate) fn parse_env_shorthand(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
) -> (usize, Vec<(Expression, Expression)>) {
    let mut pos = 0;
    let mut shorthand = vec![];

    while pos < spans.len() {
        // Check if there is any environment shorthand
        let name = working_set.get_span_contents(spans[pos]);

        // `NAME=value` shorthand: split at the first `=` (same as `splitn(2, ..)`, without the
        // temporary `Vec`).
        let Some(equals) = name.iter().position(|x| *x == b'=') else {
            break;
        };
        if !is_env_variable_name(&name[..equals]) {
            break;
        }

        let point = equals + 1;
        let rhs_starts_with_dollar = name[point..].starts_with(b"$");
        let rhs_is_interpolation =
            name[point..].starts_with(b"$\"") || name[point..].starts_with(b"$'");
        // `{x}` would be a closure under `Any`, so `{` only takes a record.
        let rhs_shape = match name[point..].first() {
            Some(b'(' | b'[') => Some(SyntaxShape::Any),
            Some(b'{') => Some(SyntaxShape::Record(std::iter::empty().collect())),
            _ => None,
        };
        let starting_error_count = working_set.parse_errors.len();

        let rhs = if spans[pos].start + point < spans[pos].end {
            let rhs_span = Span::new(spans[pos].start + point, spans[pos].end);
            if rhs_starts_with_dollar {
                parse_dollar_expr(working_set, rhs_span, &SyntaxShape::Any, None)
            } else if let Some(shape) = &rhs_shape {
                let value = parse_value(working_set, rhs_span, shape, None);
                if working_set.parse_errors.len() > starting_error_count {
                    // Not a complete value (`[a-z]*`, `{a}b`): keep it as text, as before.
                    working_set.parse_errors.truncate(starting_error_count);
                    parse_string_strict(working_set, rhs_span)
                } else {
                    value
                }
            } else {
                parse_string_strict(working_set, rhs_span)
            }
        } else {
            Expression::new(
                working_set,
                Expr::String(String::new()),
                Span::unknown(),
                Type::Nothing,
            )
        };

        let lhs_span = Span::new(spans[pos].start, spans[pos].start + point - 1);
        let lhs = parse_string_strict(working_set, lhs_span);

        if starting_error_count == working_set.parse_errors.len()
            || (rhs_is_interpolation && pos + 1 < spans.len())
        {
            shorthand.push((lhs, rhs));
            pos += 1;
        } else {
            if !rhs_is_interpolation {
                working_set.parse_errors.truncate(starting_error_count);
            }
            break;
        }
    }

    (pos, shorthand)
}

pub fn parse_expression(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
    input_type: Option<&Type>,
) -> Expression {
    trace!("parsing: expression");

    let (pos, shorthand) = parse_env_shorthand(working_set, spans);

    if pos == spans.len() {
        working_set.error(ParseError::UnknownCommand(spans[0]));
        return garbage(working_set, Span::concat(spans));
    }

    let output = if spans[pos..]
        .iter()
        .any(|span| is_assignment_operator(working_set.get_span_contents(*span)))
    {
        parse_assignment_expression(working_set, &spans[pos..], input_type)
    } else if is_math_expression_like(working_set, spans[pos]) {
        parse_math_expression(working_set, &spans[pos..], None, input_type)
    } else {
        // Classify the head first so the span bytes are only copied on the (error) paths that
        // need an owned name.
        let head = working_set.get_span_contents(spans[pos]);
        let head_kind = match head {
            b"def" | b"extern" | b"for" | b"module" | b"type" | b"use" | b"alias" | b"export"
            | b"export-env" | b"hide" => HeadKind::Builtin,
            b"source" => HeadKind::Source,
            b"const" | b"mut" => HeadKind::Assign,
            b"overlay" => HeadKind::Overlay,
            b"where" => HeadKind::Where,
            b"run" => HeadKind::Run,
            #[cfg(feature = "plugin")]
            b"plugin" => HeadKind::Plugin,
            _ => HeadKind::Other,
        };

        // For now, check for special parses of certain keywords
        match head_kind {
            HeadKind::Builtin => {
                working_set.error(ParseError::BuiltinCommandInPipeline(
                    String::from_utf8(working_set.get_span_contents(spans[pos]).to_vec())
                        .expect("builtin commands bytes should be able to convert to string"),
                    spans[0],
                ));

                parse_call(working_set, &spans[pos..], spans[0], input_type)
            }
            HeadKind::Source => {
                working_set.error(ParseError::SourceInPipeline(spans[0]));
                parse_call(working_set, &spans[pos..], spans[0], input_type)
            }
            HeadKind::Assign => {
                working_set.error(ParseError::AssignInPipeline(
                    String::from_utf8(working_set.get_span_contents(spans[pos]).to_vec())
                        .expect("builtin commands bytes should be able to convert to string"),
                    String::from_utf8_lossy(match spans.len() {
                        1..=3 => b"value",
                        _ => working_set.get_span_contents(spans[3]),
                    })
                    .to_string(),
                    String::from_utf8_lossy(match spans.len() {
                        1 => b"variable",
                        _ => working_set.get_span_contents(spans[1]),
                    })
                    .to_string(),
                    spans[0],
                ));
                parse_call(working_set, &spans[pos..], spans[0], input_type)
            }
            HeadKind::Overlay => {
                if spans.len() > 1 && working_set.get_span_contents(spans[1]) == b"list" {
                    // whitelist 'overlay list'
                    parse_call(working_set, &spans[pos..], spans[0], input_type)
                } else {
                    working_set.error(ParseError::BuiltinCommandInPipeline(
                        "overlay".into(),
                        spans[0],
                    ));

                    parse_call(working_set, &spans[pos..], spans[0], input_type)
                }
            }
            HeadKind::Where => parse_where_expr(working_set, &spans[pos..]),
            HeadKind::Run => parse_run_expr(working_set, &spans[pos..]),
            #[cfg(feature = "plugin")]
            HeadKind::Plugin => {
                if spans.len() > 1 && working_set.get_span_contents(spans[1]) == b"use" {
                    // only 'plugin use' is banned
                    working_set.error(ParseError::BuiltinCommandInPipeline(
                        "plugin use".into(),
                        spans[0],
                    ));
                }

                parse_call(working_set, &spans[pos..], spans[0], input_type)
            }

            HeadKind::Other => parse_call(working_set, &spans[pos..], spans[0], input_type),
        }
    };

    wrap_with_env(
        working_set,
        output,
        shorthand,
        Span::concat(&spans[..pos]),
        Span::concat(spans),
    )
}

pub fn parse_builtin_commands(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    input_type: Option<&Type>,
) -> Pipeline {
    trace!("parsing: builtin commands");
    if !is_math_expression_like(working_set, lite_command.parts[0])
        && !is_unaliasable_parser_keyword(working_set, &lite_command.parts)
    {
        trace!("parsing: not math expression or unaliasable parser keyword");
        let name = working_set.get_span_contents(lite_command.parts[0]);
        if let Some(decl_id) = working_set.find_decl(name) {
            let cmd = working_set.get_decl(decl_id);
            if cmd.is_alias() {
                // Parse keywords that can be aliased. Note that we check for "unaliasable" keywords
                // because alias can have any name, therefore, we can't check for "aliasable" keywords.
                let call_expr = parse_call(
                    working_set,
                    &lite_command.parts,
                    lite_command.parts[0],
                    None,
                );

                if let Expression {
                    expr: Expr::Call(call),
                    ..
                } = call_expr
                    && !call
                        .parser_info
                        .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO)
                {
                    // Apply parse keyword side effects
                    let cmd = working_set.get_decl(call.decl_id);
                    match cmd.name() {
                        "overlay hide" => return parse_overlay_hide(working_set, call),
                        "overlay new" => return parse_overlay_new(working_set, call),
                        "overlay use" => return parse_overlay_use(working_set, call),
                        _ => { /* this alias is not a parser keyword */ }
                    }
                }
            }
        }
    }

    trace!("parsing: checking for keywords");
    let name = lite_command
        .command_parts()
        .first()
        .map(|s| working_set.get_span_contents(*s))
        .unwrap_or(b"");

    match name {
        // `parse_def` and `parse_extern` work both with and without attributes
        b"def" => parse_def(working_set, lite_command, None).0,
        b"extern" => parse_extern(working_set, lite_command, None).0,
        // `parse_export_in_block` also handles attributes by itself
        b"export" => parse_export_in_block(working_set, lite_command),
        b"export-env" => parse_export_env(working_set, &lite_command.parts).0,
        // Other definitions can't have attributes, so we handle attributes here with parse_attribute_block
        _ if lite_command.has_attributes() => parse_attribute_block(working_set, lite_command),
        b"type" => parse_type_alias(working_set, lite_command).0,
        b"let" => parse_let(
            working_set,
            &lite_command
                .parts_including_redirection()
                .collect::<Vec<Span>>(),
            input_type,
        ),
        b"const" => parse_const(working_set, &lite_command.parts).0,
        b"mut" => parse_mut(
            working_set,
            &lite_command
                .parts_including_redirection()
                .collect::<Vec<Span>>(),
        ),
        b"for" => {
            let expr = parse_for(working_set, lite_command);
            Pipeline::from_vec(vec![expr])
        }
        b"alias" => parse_alias(working_set, lite_command, None),
        b"module" => parse_module(working_set, lite_command, None).0,
        b"use" => parse_use(working_set, lite_command, None).0,
        b"overlay" => {
            if let Some(redirection) = lite_command.redirection.as_ref() {
                working_set.error(redirecting_builtin_error("overlay", redirection));
                return garbage_pipeline(working_set, &lite_command.parts);
            }
            parse_keyword(working_set, lite_command)
        }
        b"source" | b"source-env" => parse_source(working_set, lite_command),
        b"run" => parse_run(working_set, lite_command),
        b"hide" => parse_hide(working_set, lite_command),
        b"where" => parse_where(working_set, lite_command),
        // Only "plugin use" is a keyword
        #[cfg(feature = "plugin")]
        b"plugin"
            if lite_command
                .parts
                .get(1)
                .is_some_and(|span| working_set.get_span_contents(*span) == b"use") =>
        {
            if let Some(redirection) = lite_command.redirection.as_ref() {
                working_set.error(redirecting_builtin_error("plugin use", redirection));
                return garbage_pipeline(working_set, &lite_command.parts);
            }
            parse_keyword(working_set, lite_command)
        }
        _ => {
            let element =
                parse_pipeline_element(working_set, lite_command, input_type.unwrap_or(&Type::Any));

            // There is still a chance to make `parse_pipeline_element` parse into
            // some keyword that should apply side effects first, Example:
            //
            // module a { export alias b = overlay use first.nu };
            // use a
            // a b
            //
            // In this case, `a b` will be parsed as a pipeline element, which leads
            // to the `overlay use` command.
            // In this case, we need to ensure that the side effects of these keywords
            // are applied.
            if let Expression {
                expr: Expr::Call(call),
                ..
            } = &element.expr
            {
                // Dynamic percent dispatch stores a placeholder call plus parser
                // metadata for later IR rewrite. Skip parser-keyword side-effects lookup here,
                // because there is no declaration to resolve yet.
                if call
                    .parser_info
                    .contains_key(PERCENT_FORCED_BUILTIN_PARSER_INFO)
                {
                    return Pipeline {
                        elements: vec![element],
                    };
                }

                // Apply parse keyword side effects
                let cmd = working_set.get_decl(call.decl_id);
                match cmd.name() {
                    "overlay hide" => return parse_overlay_hide(working_set, call.clone()),
                    "overlay new" => return parse_overlay_new(working_set, call.clone()),
                    "overlay use" => return parse_overlay_use(working_set, call.clone()),
                    _ => { /* this alias is not a parser keyword */ }
                }
            }
            Pipeline {
                elements: vec![element],
            }
        }
    }
}

fn check_record_key_or_value(
    working_set: &StateWorkingSet,
    expr: &Expression,
    position: &str,
) -> Option<ParseError> {
    let bareword_error = |string_value: &Expression| {
        working_set
            .get_span_contents(string_value.span)
            .iter()
            .find_position(|b| **b == b':')
            .map(|(i, _)| {
                let colon_position = i + string_value.span.start;
                ParseError::InvalidLiteral(
                    "colon".to_string(),
                    format!("bare word specifying record {position}"),
                    Span::new(colon_position, colon_position + 1),
                )
            })
    };
    let value_span = working_set.get_span_contents(expr.span);
    match expr.expr {
        Expr::String(_) => {
            if ![b'"', b'\'', b'`'].contains(&value_span[0]) {
                bareword_error(expr)
            } else {
                None
            }
        }
        Expr::StringInterpolation(ref expressions) => {
            if value_span[0] != b'$' {
                expressions
                    .iter()
                    .filter(|expr| matches!(expr.expr, Expr::String(_)))
                    .filter_map(bareword_error)
                    .next()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Help text when a non-key token appears where a record key is expected.
fn record_key_position_help(found: &[u8]) -> String {
    match found {
        b";" => "Records use newlines or commas between fields, not `;`. \
                 `;` separates pipelines/statements in Nushell."
            .into(),
        b"," => "Unexpected comma here. Put commas between fields as `key: value, key2: value2`, \
                 or use a newline instead."
            .into(),
        b"|" | b"||" => "Unexpected pipe in a record. Use `key: value` fields, or write a \
                         closure with `|params|` if you meant a block."
            .into(),
        b"=" => "Record fields use `key: value` (colon), not `key = value`.".into(),
        other => {
            let token = String::from_utf8_lossy(other);
            format!(
                "Expected a record key, found `{token}`. Fields look like `key: value` \
                 separated by newlines or commas."
            )
        }
    }
}

/// Removes the field `name` from `fields` if it only came from an optional field of a spread record.
fn forget_optional_field(
    fields: &mut Vec<(String, Type)>,
    optional_fields: &mut Vec<String>,
    name: &str,
) {
    if let Some(idx) = optional_fields.iter().position(|field| field == name) {
        optional_fields.remove(idx);
        fields.retain(|(field, _)| field != name);
    }
}

pub fn parse_record(working_set: &mut StateWorkingSet, span: Span) -> Expression {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        return garbage(working_set, span);
    };
    let bytes = working_set.get_span_contents(span);

    let mut start = span.start;
    let mut end = span.end;

    if bytes.starts_with(b"{") {
        start += 1;
    } else {
        working_set.error(ParseError::Expected("{", Span::new(start, start + 1)));
        return garbage(working_set, span);
    }

    let mut unclosed = false;
    let mut extra_tokens = false;
    if bytes.ends_with(b"}") {
        end -= 1;
    } else {
        unclosed = true;
    }

    let inner_span = Span::new(start, end);

    let table = find_bracket_table(working_set, inner_span);
    let mut lex_state = LexState {
        input: working_set.get_span_contents(inner_span),
        output: Vec::new(),
        error: None,
        span_offset: start,
    };
    while !lex_state.input.is_empty() {
        if let Some(ParseError::Unbalanced(left, right, ..)) = lex_state.error.as_ref()
            && *left == "{"
            && *right == "}"
        {
            extra_tokens = true;
            unclosed = false;
            break;
        }
        let additional_whitespace = &[b'\n', b'\r', b','];
        if lex_n_tokens_in(
            &mut lex_state,
            additional_whitespace,
            &[b':'],
            true,
            1,
            table,
        ) < 1
        {
            break;
        };
        let span = lex_state
            .output
            .last()
            .expect("should have gotten 1 token")
            .span;
        let contents = working_set.get_span_contents(span);
        if extract_spread_record(contents.into_spanned(span)).is_some() {
            // This was a spread operator, so there's no value
            continue;
        }
        // Get token for colon
        if lex_n_tokens_in(
            &mut lex_state,
            additional_whitespace,
            &[b':'],
            true,
            1,
            table,
        ) < 1
        {
            break;
        };
        // Get token for value
        if lex_n_tokens_in(&mut lex_state, additional_whitespace, &[], true, 1, table) < 1 {
            break;
        };
    }
    let (tokens, err) = (lex_state.output, lex_state.error);

    if unclosed {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed("}", open, Span::new(end, end)));
    } else if extra_tokens {
        working_set.error(ParseError::ExtraTokensAfterClosingDelimiter(Span::new(
            lex_state.span_offset,
            end,
        )));
    }

    if let Some(err) = err {
        working_set.error(err);
    }

    let mut output = vec![];
    let mut idx = 0;

    let mut field_types = Some(vec![]);
    // Fields that only come from an optional field of a spread record.
    let mut optional_fields: Vec<String> = vec![];
    let mut field_names = HashMap::new();
    while idx < tokens.len() {
        let curr_span = tokens[idx].span;
        let curr_tok = working_set.get_span_contents(curr_span);
        if let Some(Spanned { span, .. }) = extract_spread_record(curr_tok.into_spanned(curr_span))
        {
            // Parse spread operator
            let inner = parse_value(working_set, span, &SyntaxShape::record(), None);
            idx += 1;

            match &inner.ty {
                Type::Record(inner_fields) => {
                    if let Some(fields) = &mut field_types {
                        for (field, ty) in inner_fields.iter() {
                            // An optional field may be missing from the spread record, so the
                            // same field can be given elsewhere, and that one counts.
                            if !inner_fields.is_optional(field) {
                                forget_optional_field(fields, &mut optional_fields, field);
                            } else if let Some((_, known)) =
                                fields.iter_mut().find(|(name, _)| name == field)
                            {
                                // Either spread may leave it out, so either type can end up here.
                                if optional_fields.contains(field) {
                                    *known = known.clone().union(ty.clone());
                                }
                                continue;
                            } else {
                                optional_fields.push(field.clone());
                            }
                            fields.push((field.clone(), ty.clone()));
                        }
                    }
                }
                _ => {
                    // We can't properly see all the field types
                    // so fall back to the Any type later
                    field_types = None;
                }
            }
            output.push(RecordItem::Spread(
                Span::new(curr_span.start, curr_span.start + 3),
                inner,
            ));
        } else {
            // Normal key-value pair
            let field_token = &tokens[idx];
            let field = if field_token.contents != TokenContents::Item {
                let found = working_set.get_span_contents(field_token.span);
                let help = record_key_position_help(found);
                working_set.error(ParseError::LabeledErrorWithHelp {
                    error: "Unexpected token in record".into(),
                    label: "expected a record key here".into(),
                    help,
                    span: field_token.span,
                });
                garbage(working_set, curr_span)
            } else {
                let field = parse_field_name(working_set, curr_span);
                if let Some(error) = check_record_key_or_value(working_set, &field, "key") {
                    working_set.error(error);
                    garbage(working_set, field.span)
                } else {
                    check_duplicate_name(working_set, &mut field_names, &field);
                    field
                }
            };

            idx += 1;
            if idx == tokens.len() {
                working_set.error(ParseError::LabeledErrorWithHelp {
                    error: "Incomplete record field".into(),
                    label: "expected `:` after this key".into(),
                    help: "Record fields look like `key: value`. Add a colon after the key.".into(),
                    span: Span::new(curr_span.end, curr_span.end),
                });
                output.push(RecordItem::Pair(
                    garbage(working_set, curr_span),
                    garbage(working_set, Span::new(curr_span.end, curr_span.end)),
                ));
                break;
            }
            let colon_span = tokens[idx].span;
            let colon = working_set.get_span_contents(colon_span);
            idx += 1;
            if colon != b":" {
                let found = String::from_utf8_lossy(colon);
                working_set.error(ParseError::LabeledErrorWithHelp {
                    error: "Expected `:` after record key".into(),
                    label: format!("expected `:`, found `{found}`"),
                    help: "Record fields look like `key: value`. A missing colon often causes this field to be parsed as a block or closure."
                        .into(),
                    span: colon_span,
                });
                output.push(RecordItem::Pair(
                    field,
                    garbage(
                        working_set,
                        Span::new(colon_span.start, tokens[tokens.len() - 1].span.end),
                    ),
                ));
                break;
            }
            if idx == tokens.len() {
                working_set.error(ParseError::Expected(
                    "value for record field",
                    Span::new(colon_span.end, colon_span.end),
                ));
                output.push(RecordItem::Pair(
                    garbage(working_set, Span::new(curr_span.start, colon_span.end)),
                    garbage(
                        working_set,
                        Span::new(colon_span.end, tokens[tokens.len() - 1].span.end),
                    ),
                ));
                break;
            }

            let value_token = &tokens[idx];
            let value = if value_token.contents != TokenContents::Item {
                let found = working_set.get_span_contents(value_token.span);
                let found_disp = String::from_utf8_lossy(found);
                working_set.error(ParseError::LabeledErrorWithHelp {
                    error: "Unexpected token in record value".into(),
                    label: format!("expected a value, found `{found_disp}`"),
                    help: "After `key:`, provide a value (string, number, record, list, …).".into(),
                    span: value_token.span,
                });
                garbage(
                    working_set,
                    Span::new(value_token.span.start, value_token.span.end),
                )
            } else {
                let value = parse_value(working_set, tokens[idx].span, &SyntaxShape::Any, None);
                if let Some(parse_error) = check_record_key_or_value(working_set, &value, "value") {
                    working_set.error(parse_error);
                    garbage(working_set, value.span)
                } else {
                    value
                }
            };
            idx += 1;

            if let Some(field) = field.as_string() {
                if let Some(fields) = &mut field_types {
                    forget_optional_field(fields, &mut optional_fields, &field);
                    fields.push((field, value.ty.clone()));
                }
            } else {
                // We can't properly see all the field types
                // so fall back to the Any type later
                field_types = None;
            }
            output.push(RecordItem::Pair(field, value));
        }
    }

    Expression::new(
        working_set,
        Expr::Record(output),
        span,
        if let Some(fields) = field_types {
            Type::Record(
                CollectionColumns::from(fields)
                    .with_optional(|name| optional_fields.iter().any(|field| field == name)),
            )
        } else {
            Type::Any
        },
    )
}
