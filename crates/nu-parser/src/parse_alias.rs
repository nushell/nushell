use crate::{
    is_math_expression_like,
    lex::{TokenContents, lex},
    lite_parser::LiteCommand,
    parse_expressions::parse_env_shorthand,
    parse_helpers::{garbage, garbage_pipeline},
    parse_keywords::{is_uncallable_name, reject_parser_keyword_name},
    parse_pipelines::redirecting_builtin_error,
    parser::{
        ArgumentParsingLevel, CallKind, ParsedInternalCall, parse_call, parse_expression,
        parse_internal_call,
    },
};

use nu_protocol::{
    Alias, ParseError, Span, Type,
    ast::{Argument, Expr, Expression, Pipeline, RecordItem},
    engine::StateWorkingSet,
};

use crate::ALIASABLE_PARSER_KEYWORDS;

/// Declaration ID of the alias being defined, stored as an `Expr::Int` for highlighting.
pub(crate) const ALIAS_DECL_ID: &str = "alias_decl_id";

/// Find the first `|` or redirection (`o>`, `e>|`, ...) at the top level of an alias's expansion.
///
/// The `=` in `alias name = ...` makes the lite parser keep pipes and redirections as words of the
/// command, as it does for `let x = a | b`. An alias is a single command call, so either one would
/// otherwise reach the command as an argument. Returns what was found (`"pipeline"` or
/// `"redirection"`) and its span. A quoted `'|'`, or a pipe inside `( ... )`, is part of a word and
/// isn't reported.
fn find_pipe_or_redirection(
    working_set: &StateWorkingSet,
    replacement_spans: &[Span],
) -> Option<(&'static str, Span)> {
    let span = Span::concat(replacement_spans);
    let (tokens, _) = lex(
        working_set.get_span_contents(span),
        span.start,
        &[],
        &[],
        false,
    );

    tokens.iter().find_map(|token| match token.contents {
        TokenContents::Pipe
        | TokenContents::PipePipe
        | TokenContents::ErrGreaterPipe
        | TokenContents::OutErrGreaterPipe => Some(("pipeline", token.span)),
        TokenContents::OutGreaterThan
        | TokenContents::OutGreaterGreaterThan
        | TokenContents::ErrGreaterThan
        | TokenContents::ErrGreaterGreaterThan
        | TokenContents::OutErrGreaterThan
        | TokenContents::OutErrGreaterGreaterThan => Some(("redirection", token.span)),
        TokenContents::Item
        | TokenContents::Comment
        | TokenContents::AssignmentOperator
        | TokenContents::Semicolon
        | TokenContents::Eol => None,
    })
}

fn check_alias_name<'a>(working_set: &mut StateWorkingSet, spans: &'a [Span]) -> Option<&'a Span> {
    let command_len = if !spans.is_empty() {
        if working_set.get_span_contents(spans[0]) == b"export" {
            2
        } else {
            1
        }
    } else {
        return None;
    };

    if spans.len() == command_len {
        None
    } else if spans.len() < command_len + 3 {
        if working_set.get_span_contents(spans[command_len]) == b"=" {
            let name = String::from_utf8_lossy(
                working_set.get_span_contents(Span::concat(&spans[..command_len])),
            );
            working_set.error(ParseError::AssignmentMismatch(
                format!("{name} missing name"),
                "missing name".into(),
                spans[command_len],
            ));
            Some(&spans[command_len])
        } else {
            None
        }
    } else if working_set.get_span_contents(spans[command_len + 1]) != b"=" {
        let name = String::from_utf8_lossy(
            working_set.get_span_contents(Span::concat(&spans[..command_len])),
        );
        working_set.error(ParseError::AssignmentMismatch(
            format!("{name} missing sign"),
            "missing equal sign".into(),
            spans[command_len + 1],
        ));
        Some(&spans[command_len + 1])
    } else {
        None
    }
}

/// If `expr` is a `with-env` wrapper, returns the wrapped command expression and its env pairs.
fn unwrap_with_env(
    working_set: &StateWorkingSet,
    expr: &Expression,
) -> Option<(Expression, Vec<(Expression, Expression)>)> {
    let Expr::Call(call) = &expr.expr else {
        return None;
    };
    if working_set.get_decl(call.decl_id).name() != "with-env" {
        return None;
    }
    let mut positionals = call.positional_iter();
    let env_expr = positionals.next()?;
    let closure_expr = positionals.next()?;
    if positionals.next().is_some() {
        return None;
    }
    let Expr::Record(items) = &env_expr.expr else {
        return None;
    };
    let mut env_vars = Vec::with_capacity(items.len());
    for item in items {
        let RecordItem::Pair(name, value) = item else {
            return None;
        };
        env_vars.push((name.clone(), value.clone()));
    }
    let Expr::Closure(block_id) = closure_expr.expr else {
        return None;
    };
    let block = working_set.get_block(block_id);
    if block.pipelines.len() != 1 || block.pipelines[0].elements.len() != 1 {
        return None;
    }
    Some((block.pipelines[0].elements[0].expr.clone(), env_vars))
}

pub fn parse_alias(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> Pipeline {
    let spans = &lite_command.parts;

    let (name_span, split_id) =
        if spans.len() > 1 && working_set.get_span_contents(spans[0]) == b"export" {
            (spans[1], 2)
        } else {
            (spans[0], 1)
        };

    let name = working_set.get_span_contents(name_span);

    if name != b"alias" {
        working_set.error(ParseError::InternalError(
            "Alias statement unparsable".into(),
            Span::concat(spans),
        ));
        return garbage_pipeline(working_set, spans);
    }
    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("alias", redirection));
        return garbage_pipeline(working_set, spans);
    }

    if let Some(span) = check_alias_name(working_set, spans) {
        return Pipeline::from_vec(vec![garbage(working_set, *span)]);
    }

    if let Some(decl_id) = working_set.find_decl(b"alias") {
        let (command_spans, rest_spans) = spans.split_at(split_id);

        let original_starting_error_count = working_set.parse_errors.len();

        let ParsedInternalCall {
            call: alias_call,
            output,
            call_kind,
        } = parse_internal_call(
            working_set,
            Span::concat(command_spans),
            rest_spans,
            decl_id,
            ArgumentParsingLevel::Full,
            None,
        );

        let call_errors = working_set
            .parse_errors
            .split_off(original_starting_error_count);

        let mut alias_pipeline = Pipeline::from_vec(vec![Expression::new(
            working_set,
            Expr::Call(alias_call.clone()),
            Span::concat(spans),
            output,
        )]);

        if call_kind == CallKind::Help {
            return alias_pipeline;
        }

        let Some(alias_name_expr) = alias_call.positional_iter().next() else {
            working_set.parse_errors.extend(call_errors);
            return alias_pipeline;
        };

        let alias_name = if let Some(name) = alias_name_expr.as_string() {
            if is_uncallable_name(working_set, &name, alias_name_expr.span) {
                working_set.error(ParseError::AliasNotValid(alias_name_expr.span));
                return garbage_pipeline(working_set, spans);
            } else if reject_parser_keyword_name(working_set, &name, "alias", alias_name_expr.span)
            {
                return garbage_pipeline(working_set, spans);
            } else {
                name
            }
        } else {
            working_set.error(ParseError::AliasNotValid(alias_name_expr.span));
            return garbage_pipeline(working_set, spans);
        };

        if spans.len() >= split_id + 3 {
            if let Some(mod_name) = module_name {
                if alias_name.as_bytes() == mod_name {
                    working_set.error(ParseError::NamedAsModule(
                        "alias".to_string(),
                        alias_name,
                        "main".to_string(),
                        spans[split_id],
                    ));

                    return alias_pipeline;
                }

                if alias_name == "main" {
                    working_set.error(ParseError::ExportMainAliasNotAllowed(spans[split_id]));
                    return alias_pipeline;
                }
            }

            let _equals = working_set.get_span_contents(spans[split_id + 1]);

            let replacement_spans = &spans[(split_id + 2)..];
            let (env_len, mut env_vars) = parse_env_shorthand(working_set, replacement_spans);
            let command_spans = if env_len > 0 && env_len < replacement_spans.len() {
                &replacement_spans[env_len..]
            } else {
                env_vars.clear();
                replacement_spans
            };
            let first_bytes = working_set.get_span_contents(command_spans[0]);

            let is_overlay_statement = first_bytes == b"overlay"
                && command_spans.get(1).is_some_and(|span| {
                    matches!(
                        working_set.get_span_contents(*span),
                        b"use" | b"hide" | b"new"
                    )
                });
            if is_overlay_statement && !env_vars.is_empty() {
                working_set.error(ParseError::IncorrectValue(
                    "environment shorthand".into(),
                    Span::concat(&replacement_spans[..env_len]),
                    "Environment shorthands cannot be used in aliases of `overlay use`, `overlay hide` or `overlay new` because overlays are handled when the alias body is parsed".into(),
                ));
                return garbage_pipeline(working_set, replacement_spans);
            }

            if first_bytes != b"if"
                && first_bytes != b"match"
                && is_math_expression_like(working_set, command_spans[0])
            {
                let starting_error_count = working_set.parse_errors.len();
                let expr = parse_expression(working_set, command_spans, None);
                working_set.parse_errors.truncate(starting_error_count);

                working_set.error(ParseError::CantAliasExpression(
                    expr.expr.description().to_string(),
                    command_spans[0],
                ));
                return alias_pipeline;
            }

            if let Some((what, span)) = find_pipe_or_redirection(working_set, command_spans) {
                working_set.error(ParseError::CantAliasExpression(what.into(), span));
                return alias_pipeline;
            }

            let starting_error_count = working_set.parse_errors.len();
            working_set.search_predecls = false;

            let mut expr = parse_call(working_set, command_spans, command_spans[0], None);

            // The source head can be `f bar` even though lookup resolved `foo bar`.
            // Keep the original resolution through alias chains and later rebindings.
            let (_, _, mut resolved_name, decl_id) =
                crate::parse_calls::find_longest_decl(working_set, command_spans);
            if let Some(id) = decl_id
                && let Some(alias) = working_set.get_decl(id).as_alias()
            {
                resolved_name.clone_from(&alias.resolved_name);
            }

            working_set.search_predecls = true;

            if starting_error_count != working_set.parse_errors.len()
                && let Some(e) = working_set.parse_errors.get(starting_error_count)
            {
                if let ParseError::MissingPositional(..)
                | ParseError::MissingRequiredFlag(..)
                | ParseError::MissingFlagParam(..) = e
                {
                    working_set
                        .parse_errors
                        .truncate(original_starting_error_count);
                } else if matches!(e, ParseError::ExtraPositional(..)) {
                    // Mid-typing subcommands (`str repl`) parse as an extra positional.
                    // Keep the enriched alias call so completion can still descend into
                    // the replacement expression, while retaining the parse error.
                    return alias_pipeline;
                } else {
                    return garbage_pipeline(working_set, replacement_spans);
                }
            }

            // Aliasing a command that uses env shorthands keeps those shorthands on this alias
            // instead of treating the `with-env` wrapper as the aliased command.
            if let Some((inner, mut inner_env_vars)) = unwrap_with_env(working_set, &expr) {
                // The outer alias's shorthand overrides a variable set by an inner alias.
                inner_env_vars.retain(|(name, _)| {
                    !env_vars
                        .iter()
                        .any(|(outer, _)| outer.as_string() == name.as_string())
                });
                env_vars.append(&mut inner_env_vars);
                expr = inner;
            }
            if !env_vars.is_empty() {
                expr.span = Span::concat(replacement_spans);
            }

            let (command, wrapped_call) = match expr {
                Expression {
                    expr: Expr::Call(ref rhs_call),
                    ..
                } => {
                    let cmd = working_set.get_decl(rhs_call.decl_id);

                    // The lookup above sees `%update`, but parse_call resolves `%update cells`
                    // to the builtin.
                    if decl_id.is_none() {
                        resolved_name = cmd.name().into();
                    }

                    if cmd.is_keyword()
                        && !ALIASABLE_PARSER_KEYWORDS.contains(&cmd.name().as_bytes())
                    {
                        working_set.error(ParseError::CantAliasKeyword(
                            ALIASABLE_PARSER_KEYWORDS
                                .iter()
                                .map(|bytes| String::from_utf8_lossy(bytes).to_string())
                                .collect::<Vec<String>>()
                                .join(", "),
                            rhs_call.head,
                        ));
                        return alias_pipeline;
                    }

                    (Some(cmd.clone_box()), expr)
                }
                Expression {
                    expr: Expr::ExternalCall(..),
                    ..
                } => (None, expr),
                _ => {
                    working_set.error(ParseError::InternalError(
                        "Parsed call not a call".into(),
                        expr.span,
                    ));
                    return alias_pipeline;
                }
            };

            let (description, extra_description) = match lite_command.comments.is_empty() {
                false => working_set.build_desc(&lite_command.comments),
                true => match alias_call.arguments.get(1) {
                    Some(Argument::Positional(Expression {
                        expr: Expr::Keyword(kw),
                        ..
                    })) => {
                        let aliased = working_set.get_span_contents(kw.expr.span);
                        (
                            format!("Alias for `{}`", String::from_utf8_lossy(aliased)),
                            String::new(),
                        )
                    }
                    _ => ("User declared alias".into(), String::new()),
                },
            };

            let decl = Alias {
                name: alias_name,
                command,
                wrapped_call,
                env_vars,
                resolved_name,
                description,
                extra_description,
            };

            let decl_id = working_set.add_decl(Box::new(decl));

            // Leave the signature's arguments intact for completion. A copy of the
            // wrapped call would share blocks with the alias, so rewriting `$in`
            // in the definition would also rewrite the alias's input.
            if let Some(element) = alias_pipeline.elements.first_mut()
                && let Expr::Call(call) = &mut element.expr.expr
            {
                let id = Expr::Int(decl_id.get() as i64);
                let info = Expression::new(working_set, id, call.head, Type::Int);
                call.set_parser_info(ALIAS_DECL_ID.into(), info);
            }
        }

        if spans.len() == 2 && working_set.get_span_contents(spans[1]).contains(&b'=') {
            let arg = String::from_utf8_lossy(working_set.get_span_contents(spans[1]));

            let (name, initial_value) = arg.split_once('=').unwrap_or((&arg, ""));

            let name = if name.is_empty() { "{name}" } else { name };
            let initial_value = if initial_value.is_empty() {
                "{initial_value}"
            } else {
                initial_value
            };

            working_set.error(ParseError::IncorrectValue(
                "alias argument".into(),
                spans[1],
                format!("Make sure to put spaces around '=': alias {name} = {initial_value}"),
            ))
        } else if spans.len() < 4 {
            working_set.error(ParseError::IncorrectValue(
                "Incomplete alias".into(),
                Span::concat(&spans[..split_id]),
                "incomplete alias".into(),
            ));
        }

        return alias_pipeline;
    }

    working_set.error(ParseError::InternalError(
        "Alias statement unparsable".into(),
        Span::concat(spans),
    ));

    garbage_pipeline(working_set, spans)
}
