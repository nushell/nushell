use crate::{
    known_external::{KnownExternal, StructuredOutput, project_extern_signature},
    lite_parser::LiteCommand,
    parse_captures_compile::discover_closure_captures,
    parse_helpers::{SPREAD_OPERATOR, garbage},
    parse_keywords::{find_keyword_decl, is_uncallable_name, reject_parser_keyword_name},
    parse_patterns::check_binding_type,
    parse_pipelines::redirecting_builtin_error,
    parse_sequence::{
        check_declaration, check_route_flags, parse_route, project_elements_with_working_set,
        sequence_of_type_alias,
    },
    parse_shape_specs::BUILTIN_TYPE_NAMES,
    parse_type_alias::is_valid_type_alias_name,
    parser::{
        ArgumentParsingLevel, CallKind, ParsedInternalCall, compile_block_with_id, parse_attribute,
        parse_full_signature, parse_internal_call, parse_raw_string, parse_string,
    },
    type_check::check_block_input_output,
};

use itertools::Itertools;
use nu_protocol::{
    Category, CommandWideCompleter, CustomExample, DeclId, ExternDecl, ExternReading, ExternRule,
    FromValue, GlobalFlags, ParseError, PositionalArg, RefreshPolicy, RoutePart, RuleKind,
    Signature, Span, Spanned, Spreads, SyntaxShape, Type, Value,
    ast::{Argument, AttributeBlock, Call, Expr, Expression, Pipeline},
    category_from_string,
    engine::Command,
    engine::{CommandType, StateWorkingSet},
    eval_const::eval_constant,
    shell_error::generic::GenericError,
};
use std::{any::Any, collections::HashMap, sync::Arc};

fn rest_param_is_type_annotated(signature_source: &[u8], rest_name: &str) -> bool {
    let mut needle = Vec::with_capacity(rest_name.len() + 3);
    needle.extend_from_slice(SPREAD_OPERATOR);
    needle.extend_from_slice(rest_name.as_bytes());

    if signature_source.len() < needle.len() {
        return false;
    }

    for start in 0..=(signature_source.len() - needle.len()) {
        if signature_source[start..start + needle.len()] != needle {
            continue;
        }

        let mut idx = start + needle.len();
        while idx < signature_source.len() && signature_source[idx].is_ascii_whitespace() {
            idx += 1;
        }

        if idx < signature_source.len() && signature_source[idx] == b':' {
            return true;
        }
    }

    false
}

/// Predeclare the `def` or `extern` in `spans`, so that calls above the definition can see it.
/// Returns the id of the predeclared command.
pub fn parse_def_predecl(working_set: &mut StateWorkingSet, spans: &[Span]) -> Option<DeclId> {
    let mut pos = 0;

    // This runs for every pipeline of every block, so decide on the borrowed head bytes
    // whether there is anything to predeclare before doing any work.
    let is_extern = if spans.len() >= 3 {
        let first_word = working_set.get_span_contents(spans[0]);

        if first_word == b"export" {
            pos += 2;
        } else {
            pos += 1;
        }

        match working_set.get_span_contents(spans[pos - 1]) {
            b"def" => false,
            b"extern" => true,
            b"type" => {
                // Every valid `type` statement in the block is predeclared with a `TypeAliasId`
                // before statements run; the statement fills its shape in, and the post-block
                // check allows forward/recursive edges only through `Sequence`.
                if let [name, equals, ..] = spans[pos..]
                    && working_set.get_span_contents(equals) == b"="
                {
                    let name = working_set.get_span_contents(name).to_vec();
                    if is_valid_type_alias_name(&name)
                        && !BUILTIN_TYPE_NAMES.contains(&name.as_slice())
                    {
                        let statement = Span::concat(spans);
                        working_set.add_type_predecl(name, statement);
                    }
                }
                return None;
            }
            _ => return None,
        }
    } else {
        return None;
    };

    while pos < spans.len() && working_set.get_span_contents(spans[pos]).starts_with(b"-") {
        pos += 1;
    }

    if pos >= spans.len() {
        return None;
    }

    let name_pos = pos;

    let name_expr = if working_set
        .get_span_contents(spans[name_pos])
        .starts_with(b"r#")
    {
        parse_raw_string(working_set, spans[name_pos])
    } else {
        parse_string(working_set, spans[name_pos])
    };
    let name = name_expr.as_string()?;

    // A name that could never be called is rejected where it is defined.
    if is_uncallable_name(working_set, &name, spans[name_pos]) {
        working_set.error(ParseError::CommandDefNotValid(spans[name_pos]));
        return None;
    }

    if reject_parser_keyword_name(working_set, &name, "command", spans[name_pos]) {
        return None;
    }

    let mut signature_pos = None;

    while pos < spans.len() {
        if working_set.get_span_contents(spans[pos]).starts_with(b"[")
            || working_set.get_span_contents(spans[pos]).starts_with(b"(")
        {
            signature_pos = Some(pos);
            break;
        }

        pos += 1;
    }

    let signature_pos = signature_pos?;

    let mut allow_unknown_args = false;

    for span in spans {
        if working_set.get_span_contents(*span) == b"--wrapped" && !is_extern {
            allow_unknown_args = true;
        }
    }

    let starting_error_count = working_set.parse_errors.len();

    working_set.enter_scope();
    let sig = parse_full_signature(working_set, &spans[signature_pos..], is_extern);
    working_set.parse_errors.truncate(starting_error_count);
    working_set.exit_scope();

    let mut signature = match sig.expr {
        Expr::Signature(sig) => *sig,
        Expr::ExternSignature(decl) => {
            project_extern_signature(working_set, &decl, &[], Category::Default)
        }
        _ => return None,
    };

    signature.name = name;

    if allow_unknown_args {
        if let Some(rest) = &mut signature.rest_positional
            && !rest_param_is_type_annotated(
                working_set.get_span_contents(spans[signature_pos]),
                &rest.name,
            )
        {
            rest.shape = SyntaxShape::ExternalArgument;
        }
        signature.allows_unknown_args = true;
    }

    let command_type = if is_extern {
        CommandType::External
    } else {
        CommandType::Custom
    };

    // Another `extern` of the same name in the same block is another reading of it, parsed in
    // its turn (see `parse_extern_inner`).
    if is_extern
        && let Some(existing) = working_set.find_predecl_in_current_scope(signature.name.as_bytes())
        && working_set.get_decl(existing).command_type() == CommandType::External
    {
        return Some(existing);
    }

    let decl = signature.predeclare_with_command_type(command_type);

    if working_set.add_predecl(decl).is_some() {
        working_set.error(ParseError::DuplicateCommandDef(spans[name_pos]));
    }

    // `add_predecl` pushes the command as the last declaration.
    Some(DeclId::new(working_set.num_decls() - 1))
}

pub fn parse_for(working_set: &mut StateWorkingSet, lite_command: &LiteCommand) -> Expression {
    let spans = &lite_command.parts;
    if working_set.get_span_contents(spans[0]) != b"for" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for 'for' function".into(),
            Span::concat(spans),
        ));
        return garbage(working_set, spans[0]);
    }
    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("for", redirection));
        return garbage(working_set, spans[0]);
    }

    let Some(decl_id) = working_set.find_decl(b"for") else {
        working_set.error(ParseError::UnknownState(
            "internal error: for declaration not found".into(),
            Span::concat(spans),
        ));
        return garbage(working_set, spans[0]);
    };

    let starting_error_count = working_set.parse_errors.len();
    working_set.enter_scope();
    let ParsedInternalCall {
        call,
        output,
        call_kind,
    } = parse_internal_call(
        working_set,
        spans[0],
        &spans[1..],
        decl_id,
        ArgumentParsingLevel::Full,
        None,
    );

    if working_set
        .parse_errors
        .get(starting_error_count..)
        .is_none_or(|new_errors| {
            new_errors
                .iter()
                .all(|e| !matches!(e, ParseError::Unclosed(token, ..) if *token == "}"))
        })
    {
        working_set.exit_scope();
    }

    let call_span = Span::concat(spans);
    let decl = working_set.get_decl(decl_id);
    let sig = decl.signature();

    if call_kind != CallKind::Valid {
        return Expression::new(working_set, Expr::Call(call), call_span, output);
    }

    let [var_decl, iteration_expr, block_expr] = call
        .positional_iter()
        .next_array()
        .expect("for call already checked");

    if let Expression {
        expr: Expr::Block(block_id) | Expr::RowCondition(block_id),
        ..
    } = block_expr
    {
        let block = working_set.get_block_mut(*block_id);

        *block.signature = sig;
    };

    // `oneof` is usually flat, but yielded-type inference is recursive by
    // definition: every union alternative may itself be an iterable.
    fn yielded_type(ty: Type) -> Type {
        match ty {
            Type::List(item) => *item,
            Type::Table(columns) => Type::Record(columns),
            Type::Range => Type::Number,
            Type::OneOf(types) => Type::one_of(types.into_iter().map(yielded_type)),
            ty => ty,
        }
    }

    // Infer the loop variable from yielded values, not from the iterable itself.
    // Filter commands can return unions like `oneof<table, binary, list<any>>`,
    // which yield records, binary chunks, or list items respectively.
    let var_type = match iteration_expr.ty.clone() {
        Type::OneOf(types) => Type::one_of(types.into_iter().map(yielded_type)),
        ty => yielded_type(ty),
    };

    // `for {$name, $size} in (ls) { ... }` destructures each value. As for a single loop
    // variable, the body's signature declares the pattern's variables.
    if let (Expr::Pattern(pattern), Some(block_id)) = (&var_decl.expr, block_expr.as_block()) {
        let value_span = iteration_expr
            .as_keyword()
            .map_or(iteration_expr.span, |expr| expr.span);
        check_binding_type(working_set, pattern, &var_type, value_span);
        let params = pattern
            .variables()
            .into_iter()
            .map(|var_id| PositionalArg {
                name: String::new(),
                desc: String::new(),
                shape: working_set.get_variable(var_id).ty.to_shape(),
                var_id: Some(var_id),
                default_value: None,
                completion: None,
            })
            .collect::<Vec<_>>();
        let block = working_set.get_block_mut(block_id);
        block.signature.required_positional.splice(0..0, params);
    }

    if let (Some(var_id), Some(block_id)) = (var_decl.as_var(), block_expr.as_block()) {
        working_set.set_variable_type(var_id, var_type.clone());

        let block = working_set.get_block_mut(block_id);
        block.signature.required_positional.insert(
            0,
            PositionalArg {
                name: String::new(),
                desc: String::new(),
                shape: var_type.to_shape(),
                var_id: Some(var_id),
                default_value: None,
                completion: None,
            },
        );
    }

    Expression::new(working_set, Expr::Call(call), call_span, Type::Nothing)
}

pub fn parse_attribute_block(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
) -> Pipeline {
    let attributes = lite_command
        .attribute_commands()
        .map(|cmd| parse_attribute(working_set, &cmd).0)
        .collect::<Vec<_>>();

    let last_attr_span = attributes
        .last()
        .expect("Attribute block must contain at least one attribute")
        .expr
        .span;

    working_set.error(ParseError::AttributeRequiresDefinition(last_attr_span));
    let cmd_span = if lite_command.command_parts().is_empty() {
        last_attr_span.past()
    } else {
        Span::concat(lite_command.command_parts())
    };
    let cmd_expr = garbage(working_set, cmd_span);
    let ty = cmd_expr.ty.clone();

    let attr_block_span = Span::merge_many(
        attributes
            .first()
            .map(|x| x.expr.span)
            .into_iter()
            .chain(Some(cmd_span)),
    );

    Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::AttributeBlock(AttributeBlock {
            attributes,
            item: Box::new(cmd_expr),
        }),
        attr_block_span,
        ty,
    )])
}

pub fn parse_def(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> (Pipeline, Option<(Vec<u8>, DeclId)>) {
    let mut attributes = vec![];
    let mut attribute_vals = vec![];

    for attr_cmd in lite_command.attribute_commands() {
        let (attr, name) = parse_attribute(working_set, &attr_cmd);
        if let Some(name) = name {
            let val = eval_constant(working_set, &attr.expr);
            match val {
                Ok(val) => attribute_vals.push((name, val)),
                Err(e) => working_set.error(e.wrap(working_set, attr.expr.span)),
            }
        }
        attributes.push(attr);
    }

    let (expr, decl) = parse_def_inner(working_set, attribute_vals, lite_command, module_name);

    let ty = expr.ty.clone();

    let attr_block_span = Span::merge_many(
        attributes
            .first()
            .map(|x| x.expr.span)
            .into_iter()
            .chain(Some(expr.span)),
    );

    let expr = if attributes.is_empty() {
        expr
    } else {
        Expression::new(
            working_set,
            Expr::AttributeBlock(AttributeBlock {
                attributes,
                item: Box::new(expr),
            }),
            attr_block_span,
            ty,
        )
    };

    (Pipeline::from_vec(vec![expr]), decl)
}

/// Parse an `extern` definition. Like `parse_def`, it also returns the name and id of the
/// declaration it added, so `export extern` can export it.
pub fn parse_extern(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> (Pipeline, Option<(Vec<u8>, DeclId)>) {
    let mut attributes = vec![];
    let mut attribute_vals = vec![];

    for attr_cmd in lite_command.attribute_commands() {
        let (attr, name) = parse_attribute(working_set, &attr_cmd);
        if let Some(name) = name {
            let val = eval_constant(working_set, &attr.expr);
            match val {
                Ok(val) => attribute_vals.push((name, val)),
                Err(e) => working_set.error(e.wrap(working_set, attr.expr.span)),
            }
        }
        attributes.push(attr);
    }

    let (expr, decl) = parse_extern_inner(working_set, attribute_vals, lite_command, module_name);

    let ty = expr.ty.clone();

    let attr_block_span = Span::merge_many(
        attributes
            .first()
            .map(|x| x.expr.span)
            .into_iter()
            .chain(Some(expr.span)),
    );

    let expr = if attributes.is_empty() {
        expr
    } else {
        Expression::new(
            working_set,
            Expr::AttributeBlock(AttributeBlock {
                attributes,
                item: Box::new(expr),
            }),
            attr_block_span,
            ty,
        )
    };

    (Pipeline::from_vec(vec![expr]), decl)
}

fn parse_def_inner(
    working_set: &mut StateWorkingSet,
    attributes: Vec<(String, Value)>,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> (Expression, Option<(Vec<u8>, DeclId)>) {
    let spans = lite_command.command_parts();

    let (desc, extra_desc) = working_set.build_desc(&lite_command.comments);
    let garbage_result =
        |working_set: &mut StateWorkingSet<'_>| (garbage(working_set, Span::concat(spans)), None);

    let (name_span, split_id) =
        if spans.len() > 1 && working_set.get_span_contents(spans[0]) == b"export" {
            (spans[1], 2)
        } else {
            (spans[0], 1)
        };

    let def_call = working_set.get_span_contents(name_span);
    if def_call != b"def" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for def function".into(),
            Span::concat(spans),
        ));
        return garbage_result(working_set);
    }
    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("def", redirection));
        return garbage_result(working_set);
    }

    // Prefer the keyword declaration so a previously-shadowed `def` command cannot
    // hijack parsing (which previously panicked on incomplete input in the REPL).
    let Some(decl_id) = find_keyword_decl(working_set, def_call)
        .or_else(|| working_set.permanent_state.find_decl(def_call, &[]))
    else {
        working_set.error(ParseError::UnknownState(
            "internal error: def declaration not found".into(),
            Span::concat(spans),
        ));
        return garbage_result(working_set);
    };

    working_set.enter_scope();
    let (command_spans, rest_spans) = spans.split_at(split_id);

    if let Some(name_span) = decl_name_span(working_set, rest_spans)
        && let Some(err) = detect_params_in_name(working_set, name_span, decl_id, false)
    {
        working_set.error(err);
        return garbage_result(working_set);
    }

    let starting_error_count = working_set.parse_errors.len();
    // The body is the last word; this compiles it below, after closing its scope.
    let outer_def_body_span =
        std::mem::replace(&mut working_set.def_body_span, rest_spans.last().copied());
    let ParsedInternalCall {
        call,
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
    working_set.def_body_span = outer_def_body_span;

    if working_set
        .parse_errors
        .get(starting_error_count..)
        .is_none_or(|new_errors| {
            new_errors
                .iter()
                .all(|e| !matches!(e, ParseError::Unclosed(token, ..) if *token == "}"))
        })
    {
        working_set.exit_scope();
    }

    let call_span = Span::concat(spans);
    let decl = working_set.get_decl(decl_id);
    let sig = decl.signature();

    match call.positional_iter().nth(2) {
        Some(Expression {
            expr: Expr::Closure(block_id),
            ..
        }) => {
            compile_block_with_id(working_set, *block_id);
            *working_set.get_block_mut(*block_id).signature = sig;
        }
        Some(arg) => working_set.error(ParseError::Expected(
            "definition body closure { ... }",
            arg.span,
        )),
        None => (),
    }

    if call_kind != CallKind::Valid {
        // `def --help` only shows the help of `def`. It defines nothing, so drop the predeclaration
        // the definition would have replaced. A call to the name then fails to resolve instead of
        // reaching a declaration without a body.
        if call_kind == CallKind::Help
            && let Some(name) = call
                .positional_iter()
                .next()
                .and_then(Expression::as_string)
        {
            working_set.remove_predecl(name.as_bytes());
        }
        return (
            Expression::new(working_set, Expr::Call(call), call_span, output),
            None,
        );
    }

    let Ok(has_env) = has_flag_const(working_set, &call, "env") else {
        return garbage_result(working_set);
    };
    let Ok(has_wrapped) = has_flag_const(working_set, &call, "wrapped") else {
        return garbage_result(working_set);
    };

    let Some([name_expr, sig_expr, block_expr]) = call.positional_iter().next_array() else {
        working_set.error(ParseError::UnknownState(
            "internal error: def call missing required positionals".into(),
            call_span,
        ));
        return garbage_result(working_set);
    };

    let Some(name) = name_expr.as_string() else {
        working_set.error(ParseError::UnknownState(
            "Could not get string from string expression".into(),
            name_expr.span,
        ));
        return garbage_result(working_set);
    };

    if reject_parser_keyword_name(working_set, &name, "command", name_expr.span) {
        return (
            Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
            None,
        );
    }

    if let Some(mod_name) = module_name
        && name.as_bytes() == mod_name
    {
        let name_expr_span = name_expr.span;

        working_set.error(ParseError::NamedAsModule(
            "command".to_string(),
            name,
            "main".to_string(),
            name_expr_span,
        ));
        return (
            Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
            None,
        );
    }

    let mut result = None;

    if let (Some(mut signature), Some(block_id)) = (sig_expr.as_signature(), block_expr.as_block())
    {
        if has_wrapped {
            let Some(rest) = signature.rest_positional.as_mut() else {
                working_set.error(ParseError::MissingPositional(
                    "...rest-like positional argument".to_string(),
                    name_expr.span,
                    "def --wrapped must have a ...rest-like positional argument. \
                            Add '...rest: string' to the command's signature."
                        .to_string(),
                ));

                return (
                    Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
                    result,
                );
            };

            if !rest_param_is_type_annotated(
                working_set.get_span_contents(sig_expr.span),
                &rest.name,
            ) {
                rest.shape = SyntaxShape::ExternalArgument;
            }

            if let Some(var_id) = rest.var_id {
                let rest_var = &working_set.get_variable(var_id);

                if rest_var.ty != Type::Any && rest_var.ty != Type::List(Box::new(Type::String)) {
                    working_set.error(ParseError::TypeMismatchHelp(
                        Type::List(Box::new(Type::String)),
                        rest_var.ty.clone(),
                        rest_var.declaration_span,
                        format!(
                            "...rest-like positional argument used in 'def --wrapped' supports only strings. \
                                Change the type annotation of ...{} to 'string'.",
rest.name
                        ),
                    ));

                    return (
                        Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
                        result,
                    );
                }
            }
        }

        if let Some(decl_id) = working_set.find_predecl(name.as_bytes()) {
            signature.name.clone_from(&name);
            if !has_wrapped {
                // `--help` always shows the command's help before the body runs, so a flag of
                // that name could never be set. (`-h` stays usable as another flag's short form.)
                if let Some(flag) = signature.get_long_flag("help") {
                    let span = flag.var_id.map_or(call_span, |var_id| {
                        working_set.get_variable(var_id).declaration_span
                    });
                    working_set.error(ParseError::LabeledErrorWithHelp {
                        error: "The `--help` flag is reserved".into(),
                        label: "every command already has `--help`".into(),
                        help: "Rename this flag. `--help` always shows the command's help.".into(),
                        span,
                    });
                }
                *signature = signature.add_help();
            }
            signature.description = desc;
            signature.extra_description = extra_desc;
            signature.allows_unknown_args = has_wrapped;

            let (attribute_vals, examples, refresh) =
                handle_special_attributes(attributes, working_set, &mut signature);

            let declaration = working_set.get_decl_mut(decl_id);

            *declaration =
                signature
                    .clone()
                    .into_block_command(block_id, attribute_vals, examples, refresh);

            let block = working_set.get_block_mut(block_id);
            block.signature = signature;
            block.redirect_env = has_env;

            if block.signature.input_output_types.is_empty() {
                block
                    .signature
                    .input_output_types
                    .push((Type::Any, Type::Any));
            }

            let block = working_set.get_block(block_id);

            let typecheck_errors = check_block_input_output(working_set, block);

            working_set
                .parse_errors
                .extend_from_slice(&typecheck_errors);

            result = Some((name.as_bytes().to_vec(), decl_id));
        } else {
            working_set.error(ParseError::InternalError(
                "Predeclaration failed to add declaration".into(),
                name_expr.span,
            ));
        };
    }

    working_set.merge_predecl(name.as_bytes());

    (
        Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
        result,
    )
}

fn parse_extern_inner(
    working_set: &mut StateWorkingSet,
    attributes: Vec<(String, Value)>,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> (Expression, Option<(Vec<u8>, DeclId)>) {
    let spans = lite_command.command_parts();

    let (description, extra_description) = working_set.build_desc(&lite_command.comments);

    let (name_span, split_id) =
        if spans.len() > 1 && (working_set.get_span_contents(spans[0]) == b"export") {
            (spans[1], 2)
        } else {
            (spans[0], 1)
        };

    let extern_call = working_set.get_span_contents(name_span);
    if extern_call != b"extern" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for extern command".into(),
            Span::concat(spans),
        ));
        return (garbage(working_set, Span::concat(spans)), None);
    }
    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("extern", redirection));
        return (garbage(working_set, Span::concat(spans)), None);
    }

    let (mut call, call_span) = match find_keyword_decl(working_set, extern_call)
        .or_else(|| working_set.permanent().find_decl(extern_call, &[]))
    {
        None => {
            working_set.error(ParseError::UnknownState(
                "internal error: extern declaration not found".into(),
                Span::concat(spans),
            ));
            return (garbage(working_set, Span::concat(spans)), None);
        }
        Some(decl_id) => {
            working_set.enter_scope();

            let (command_spans, rest_spans) = spans.split_at(split_id);

            if let Some(name_span) = decl_name_span(working_set, rest_spans)
                && let Some(err) = detect_params_in_name(working_set, name_span, decl_id, true)
            {
                working_set.error(err);
                return (garbage(working_set, Span::concat(spans)), None);
            }

            let ParsedInternalCall { call, .. } = parse_internal_call(
                working_set,
                Span::concat(command_spans),
                rest_spans,
                decl_id,
                ArgumentParsingLevel::Full,
                None,
            );
            working_set.exit_scope();

            let call_span = Span::concat(spans);

            (call, call_span)
        }
    };

    let Ok(strict) = has_flag_const(working_set, &call, "strict") else {
        return (garbage(working_set, Span::concat(spans)), None);
    };

    let mut result = None;
    // The route and attributes read below, kept on the call's `Expr::ExternSignature` for editors.
    let mut written_decl = None;

    let (name_and_sig_exprs, body_expr) = {
        let mut positional_iter = call.positional_iter();
        (positional_iter.next_array::<2>(), positional_iter.next())
    };

    if let Some([name_expr, sig]) = name_and_sig_exprs {
        if let (Some(name), Some(mut decl)) =
            (&name_expr.as_string(), sig.as_extern_signature().cloned())
        {
            if reject_parser_keyword_name(working_set, name, "command", name_expr.span) {
                return (
                    Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
                    None,
                );
            }

            if let Some(mod_name) = module_name
                && name.as_bytes() == mod_name
            {
                let name_expr_span = name_expr.span;
                working_set.error(ParseError::NamedAsModule(
                    "known external".to_string(),
                    name.clone(),
                    "main".to_string(),
                    name_expr_span,
                ));
                return (
                    Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
                    None,
                );
            }

            let predecl = working_set.find_predecl(name.as_bytes());
            // A second `extern` of a name in the same scope appends a symmetric reading onto the
            // same `KnownExternal` (`DeclId`).
            let existing_id = predecl
                .is_none()
                .then(|| earlier_reading_id(working_set, name.as_bytes()))
                .flatten();
            if predecl.is_some() || existing_id.is_some() {
                let external_name = if let Some(mod_name) = module_name {
                    if name.as_bytes() == b"main" {
                        String::from_utf8_lossy(mod_name).to_string()
                    } else {
                        name.clone()
                    }
                } else {
                    name.clone()
                };

                decl.name = external_name.clone();
                if let Some(reading) = decl.readings.first_mut() {
                    reading.span = call_span;
                    reading.description = description;
                    reading.extra_description = extra_description;
                    reading.strict = strict;
                }

                // `@structured` belongs to a `KnownExternal`, so it is taken out before the
                // attributes shared with `def`. When there is more than one, the last one wins.
                let (structured, attributes): (Vec<_>, Vec<_>) = attributes
                    .into_iter()
                    .partition(|(name, _)| name == "structured");
                let structured = structured.into_iter().last().and_then(|(_, value)| {
                    let span = value.span();
                    StructuredOutput::from_value(value)
                        .map_err(|err| working_set.error(err.wrap(working_set, span)))
                        .ok()
                });
                // Like a `def` body, the decode block reads the `let` variables around it when
                // it runs, and can't use `mut` ones.
                if let Some(structured) = &structured {
                    let block = working_set.get_block(structured.decode.block_id);
                    match discover_closure_captures(working_set, block, &mut HashMap::new()) {
                        Ok(_) => compile_block_with_id(working_set, structured.decode.block_id),
                        Err(err) => working_set.error(err),
                    }
                }

                // The completion language's attributes describe the extern's arguments.
                let (extern_attributes, attributes): (Vec<_>, Vec<_>) = attributes
                    .into_iter()
                    .partition(|(name, _)| EXTERN_ATTRIBUTES.contains(&name.as_str()));
                decl.route = parse_route(working_set, name_expr.span);
                apply_extern_attributes(working_set, extern_attributes, &mut decl);
                check_route_flags(working_set, &decl.route);
                if let Some(reading) = decl.readings.first() {
                    check_declaration(working_set, &reading.elements, Some(&decl.route));
                }

                let mut attr_sig = Signature::new(external_name);
                let (attribute_vals, examples, refresh) =
                    handle_special_attributes(attributes, working_set, &mut attr_sig);
                if refresh.is_some() {
                    working_set.error(ParseError::LabeledError(
                        "`@refresh` only applies to a `def`".into(),
                        "an extern provides no rows".into(),
                        name_expr.span,
                    ));
                }
                if let Some(reading) = decl.readings.first_mut() {
                    reading.complete = attr_sig.complete;
                }

                let decl = Arc::new(decl);
                written_decl = Some(Arc::clone(&decl));

                let block_id = body_expr.and_then(|x| x.as_block());
                if block_id.is_some() && predecl.is_none() {
                    working_set.error(ParseError::LabeledError(
                        "An extern with a body has a single reading".into(),
                        "declared earlier in this scope".into(),
                        name_expr.span,
                    ));
                }

                if let Some(block_id) = block_id {
                    if let Some(decl_id) = predecl {
                        let mut signature = attr_sig;
                        signature.description = decl.description().to_owned();
                        signature.extra_description = decl.extra_description().to_owned();
                        signature.allows_unknown_args = true;
                        signature.rejects_unknown_flags = strict;
                        signature.input_output_types = decl.input_output_types.clone();
                        if let Some(reading) = decl.readings.first() {
                            project_elements_with_working_set(
                                working_set,
                                &reading.elements,
                                &mut signature,
                            );
                        }
                        if signature.rest_positional.is_none() {
                            working_set.error(ParseError::InternalError(
                                "Extern block must have a rest positional argument".into(),
                                name_expr.span,
                            ));
                        } else {
                            let declaration = signature.clone().into_block_command(
                                block_id,
                                attribute_vals,
                                examples,
                                None,
                            );
                            *working_set.get_block_mut(block_id).signature = signature;
                            *working_set.get_decl_mut(decl_id) = declaration;
                        }
                        result = Some((name.as_bytes().to_vec(), decl_id));
                    }
                } else if let Some(decl_id) = predecl {
                    let projected_signature = project_extern_signature(
                        working_set,
                        &decl,
                        &attr_sig.search_terms,
                        attr_sig.category.clone(),
                    );
                    let known = KnownExternal {
                        decl,
                        projected_signature,
                        attributes: attribute_vals,
                        examples,
                        search_terms: attr_sig.search_terms,
                        category: attr_sig.category,
                        structured,
                        span: call_span,
                    };
                    *working_set.get_decl_mut(decl_id) = Box::new(known);
                    result = Some((name.as_bytes().to_vec(), decl_id));
                } else if let Some(existing_id) = existing_id {
                    let mut updated = None;
                    {
                        let cmd: &mut dyn Command = &mut **working_set.get_decl_mut(existing_id);
                        if let Some(existing) =
                            (cmd as &mut dyn Any).downcast_mut::<KnownExternal>()
                        {
                            Arc::make_mut(&mut existing.decl)
                                .merge_reading(Arc::unwrap_or_clone(decl));
                            existing.attributes.extend(attribute_vals);
                            existing.examples.extend(examples);
                            existing.search_terms.extend(attr_sig.search_terms);
                            if attr_sig.category != Category::Default {
                                existing.category = attr_sig.category;
                            }
                            if structured.is_some() {
                                existing.structured = structured;
                            }
                            updated = Some((
                                Arc::clone(&existing.decl),
                                existing.search_terms.clone(),
                                existing.category.clone(),
                            ));
                        }
                    }
                    if let Some((merged_decl, merged_terms, merged_cat)) = updated {
                        let projected = project_extern_signature(
                            working_set,
                            &merged_decl,
                            &merged_terms,
                            merged_cat,
                        );
                        let cmd: &mut dyn Command = &mut **working_set.get_decl_mut(existing_id);
                        if let Some(existing) =
                            (cmd as &mut dyn Any).downcast_mut::<KnownExternal>()
                        {
                            existing.projected_signature = projected;
                        }
                    }
                    result = Some((name.as_bytes().to_vec(), existing_id));
                }
            } else {
                working_set.error(ParseError::InternalError(
                    "Predeclaration failed to add declaration".into(),
                    spans[split_id],
                ));
            };
        }
        if let Some(name) = name_expr.as_string() {
            working_set.merge_predecl(name.as_bytes());
        } else {
            working_set.error(ParseError::UnknownState(
                "Could not get string from string expression".into(),
                name_expr.span,
            ));
        }
    }

    if let Some(decl) = written_decl {
        let target = call
            .arguments
            .iter_mut()
            .find_map(|argument| match argument {
                Argument::Positional(Expression {
                    expr: Expr::ExternSignature(stored),
                    ..
                }) => Some(stored),
                _ => None,
            });
        if let Some(stored) = target {
            *stored = decl;
        }
    }

    (
        Expression::new(working_set, Expr::Call(call), call_span, Type::Any),
        result,
    )
}

fn handle_special_attributes(
    attributes: Vec<(String, Value)>,
    working_set: &mut StateWorkingSet<'_>,
    signature: &mut Signature,
) -> (
    Vec<(String, Value)>,
    Vec<CustomExample>,
    Option<RefreshPolicy>,
) {
    let mut attribute_vals = vec![];
    let mut examples = vec![];
    let mut search_terms = vec![];
    let mut category = String::new();
    let mut refresh = None;

    for (name, value) in attributes {
        let val_span = value.span();
        match name.as_str() {
            "example" => match CustomExample::from_value(value) {
                Ok(example) => examples.push(example),
                Err(_) => {
                    let e = nu_protocol::ShellError::Generic(
                        GenericError::new(
                            "nu::shell::invalid_example",
                            "Value couldn't be converted to an example",
                            val_span,
                        )
                        .with_help("Is `attr example` shadowed?"),
                    );
                    working_set.error(e.wrap(working_set, val_span));
                }
            },
            "search-terms" => match <Vec<String>>::from_value(value) {
                Ok(mut terms) => {
                    search_terms.append(&mut terms);
                }
                Err(_) => {
                    let e = nu_protocol::ShellError::Generic(
                        GenericError::new(
                            "nu::shell::invalid_search_terms",
                            "Value couldn't be converted to search-terms",
                            val_span,
                        )
                        .with_help("Is `attr search-terms` shadowed?"),
                    );
                    working_set.error(e.wrap(working_set, val_span));
                }
            },
            "category" => match <String>::from_value(value) {
                Ok(term) => {
                    category.push_str(&term);
                }
                Err(_) => {
                    let e = nu_protocol::ShellError::Generic(
                        GenericError::new(
                            "nu::shell::invalid_category",
                            "Value couldn't be converted to category",
                            val_span,
                        )
                        .with_help("Is `attr category` shadowed?"),
                    );
                    working_set.error(e.wrap(working_set, val_span));
                }
            },
            "complete" => match <Spanned<String>>::from_value(value) {
                Ok(Spanned { item, span }) => {
                    if let Some(decl) = working_set.find_decl(item.as_bytes()) {
                        signature.complete = Some(CommandWideCompleter::Command(decl));
                    } else {
                        working_set.error(ParseError::UnknownCommand(span));
                    }
                }
                Err(_) => {
                    let e = nu_protocol::ShellError::Generic(
                        GenericError::new(
                            "nu::shell::invalid_completer",
                            "Value couldn't be converted to a completer",
                            val_span,
                        )
                        .with_help("Is `attr complete` shadowed?"),
                    );
                    working_set.error(e.wrap(working_set, val_span));
                }
            },
            "refresh" => match refresh_policy(&value) {
                Ok(policy) => refresh = Some(policy),
                Err(err) => working_set.error(err),
            },
            name if EXTERN_ATTRIBUTES.contains(&name) => {
                working_set.error(ParseError::LabeledError(
                    format!("`@{name}` only applies to an `extern`"),
                    "not an extern".into(),
                    val_span,
                ))
            }
            // `parse_extern_inner` takes `@structured` out before it gets here.
            "structured" => working_set.error(ParseError::LabeledError(
                "`@structured` only applies to `extern`".into(),
                "not an extern".into(),
                val_span,
            )),
            "complete external" => match value {
                nu_protocol::Value::Nothing { .. } => {
                    signature.complete = Some(CommandWideCompleter::External);
                }
                _ => {
                    let e = nu_protocol::ShellError::Generic(
                        GenericError::new(
                            "nu::shell::invalid_completer",
                            "This attribute shouldn't return anything",
                            val_span,
                        )
                        .with_help("Is `attr complete` shadowed?"),
                    );
                    working_set.error(e.wrap(working_set, val_span));
                }
            },
            _ => {
                attribute_vals.push((name, value));
            }
        }
    }

    signature.search_terms = search_terms;
    signature.category = category_from_string(&category);

    (attribute_vals, examples, refresh)
}

/// The attributes of the completion language that describe an `extern`'s arguments.
const EXTERN_ATTRIBUTES: &[&str] = &[
    "alias",
    "prefix",
    "no-terminator",
    "global",
    "expand",
    "bundle",
    "options-first",
    "at-most-one",
    "requires",
];

/// The `DeclId` of the `KnownExternal` this block already declared under `name`, which a second
/// `extern` of the same name joins as a symmetric reading.
fn earlier_reading_id(working_set: &StateWorkingSet, name: &[u8]) -> Option<DeclId> {
    let decl_id = working_set.find_decl_in_current_scope(name)?;
    if decl_id.get() < working_set.permanent_state.num_decls() {
        return None;
    }
    let decl = working_set.get_decl(decl_id);
    (decl.as_extern().is_some() && decl.block_id().is_none()).then_some(decl_id)
}

/// Set the completion language's attributes (`@alias`, `@prefix`, `@global`, `@requires`, …) on
/// an extern declaration.
fn apply_extern_attributes(
    working_set: &mut StateWorkingSet,
    attributes: Vec<(String, Value)>,
    decl: &mut ExternDecl,
) {
    let strings = |working_set: &StateWorkingSet,
                   value: &Value|
     -> Result<Vec<Spanned<String>>, ParseError> {
        let span = value.span();
        let items = match value {
            Value::List { vals, .. } => vals.iter().collect(),
            _ => vec![value],
        };
        items
            .into_iter()
            .map(|item| {
                item.coerce_string()
                    .map(|text| Spanned {
                        item: text,
                        span: item.span(),
                    })
                    .map_err(|err| err.wrap(working_set, span))
            })
            .collect()
    };
    let join_items = |flags: &[Spanned<String>]| -> String {
        flags
            .iter()
            .map(|f| f.item.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };

    for (name, value) in attributes {
        let span = value.span();
        let applied = match name.as_str() {
            // A command's other names are nushell's aliases; `@alias` names a subcommand's.
            "alias" if decl.route.len() < 2 => Err(ParseError::LabeledErrorWithHelp {
                error: "`@alias` names other spellings of a subcommand".into(),
                label: "this extern is a command".into(),
                help: format!(
                    "give the command another name with an alias: `export alias {} = {}`",
                    strings(working_set, &value)
                        .ok()
                        .and_then(|names| names.first().map(|name| name.item.clone()))
                        .unwrap_or_else(|| "other".into()),
                    decl.name
                ),
                span,
            }),
            "alias" => strings(working_set, &value).map(|names| decl.aliases.extend(names)),
            "prefix" | "no-terminator" | "bundle" | "options-first" => {
                if let Some(reading) = decl.readings.first_mut() {
                    *match name.as_str() {
                        "prefix" => &mut reading.prefix,
                        "no-terminator" => &mut reading.no_terminator,
                        "bundle" => &mut reading.bundle,
                        _ => &mut reading.options_first,
                    } = true;
                }
                Ok(())
            }
            // What a reading's `@global` marks are its own flags, not another reading's.
            "global" => match (&value, decl.readings.first_mut()) {
                (_, None) | (Value::Bool { val: false, .. }, _) => Ok(()),
                (Value::Bool { val: true, .. }, Some(reading)) => {
                    reading.global.merge(GlobalFlags::All);
                    Ok(())
                }
                (_, Some(reading)) => strings(working_set, &value).and_then(|flags| {
                    check_declared_flags(working_set, reading, &flags)?;
                    reading.global.merge(GlobalFlags::Flags(flags));
                    Ok(())
                }),
            },
            "expand" => strings(working_set, &value).and_then(|names| match names.as_slice() {
                [provider] => match working_set.find_decl(provider.item.as_bytes()) {
                    Some(decl_id) => {
                        decl.expand = Some(Spanned {
                            item: decl_id,
                            span: provider.span,
                        });
                        Ok(())
                    }
                    None => Err(ParseError::UnknownCommand(provider.span)),
                },
                _ => Err(ParseError::Expected("a provider name", span)),
            }),
            "at-most-one" => strings(working_set, &value).and_then(|flags| {
                if let Some(reading) = decl.readings.first_mut() {
                    let canonical =
                        canonical_declared_flags(working_set, reading, &decl.route, &flags)?;
                    let label = format!("@at-most-one [{}]", join_items(&flags));
                    reading.rules.push(ExternRule {
                        kind: RuleKind::AtMostOne,
                        group: canonical,
                        needs: Vec::new(),
                        label,
                        span,
                    });
                }
                Ok(())
            }),
            "requires" => {
                let Value::Record { val: record, .. } = &value else {
                    return working_set.error(ParseError::Expected(
                        "a `@requires [when] [needs]` attribute",
                        span,
                    ));
                };
                match (record.get("when"), record.get("needs")) {
                    (Some(when_val), Some(needs_val)) => {
                        strings(working_set, when_val).and_then(|when_flags| {
                            strings(working_set, needs_val).and_then(|needs_flags| {
                                if let Some(reading) = decl.readings.first_mut() {
                                    let when = canonical_declared_flags(
                                        working_set,
                                        reading,
                                        &decl.route,
                                        &when_flags,
                                    )?;
                                    // A need is a flag, or a positional the reading declares.
                                    let (positionals, flags): (Vec<_>, Vec<_>) =
                                        needs_flags.iter().cloned().partition(|need| {
                                            !need.item.starts_with(['-', '+', '/'])
                                                && reading.declares_positional(&need.item)
                                        });
                                    let mut needs = canonical_declared_flags(
                                        working_set,
                                        reading,
                                        &decl.route,
                                        &flags,
                                    )?;
                                    needs.extend(positionals.into_iter().map(|p| p.item));
                                    let label = format!(
                                        "@requires [{}] [{}]",
                                        join_items(&when_flags),
                                        join_items(&needs_flags)
                                    );
                                    reading.rules.push(ExternRule {
                                        kind: RuleKind::Requires,
                                        group: when,
                                        needs,
                                        label,
                                        span: when_val.span().merge(needs_val.span()),
                                    });
                                }
                                Ok(())
                            })
                        })
                    }
                    _ => Err(ParseError::Expected(
                        "`@requires [when] [needs]` flag lists",
                        span,
                    )),
                }
            }
            _ => Ok(()),
        };
        if let Err(err) = applied {
            working_set.error(err);
        }
    }
}

/// Check that each spelling names a flag of `reading` (including `...type` spreads).
fn check_declared_flags(
    working_set: &StateWorkingSet,
    reading: &ExternReading,
    flags: &[Spanned<String>],
) -> Result<(), ParseError> {
    canonical_declared_flags(working_set, reading, &[], flags).map(|_| ())
}

/// Check that each spelling names a flag of `reading` (including `...type` spreads), or a flag
/// that reaches it as `@global` from an extern named by the first words of `route`, and normalize
/// aliases (`-s` -> `--long`).
fn canonical_declared_flags(
    working_set: &StateWorkingSet,
    reading: &ExternReading,
    route: &[RoutePart],
    flags: &[Spanned<String>],
) -> Result<Vec<String>, ParseError> {
    let resolve = |spread_id| sequence_of_type_alias(working_set, spread_id);
    let words: Vec<&str> = (route.iter())
        .filter_map(|part| match part {
            RoutePart::Word(word) => Some(word.item.as_str()),
            _ => None,
        })
        .collect();
    let ancestors: Vec<&ExternDecl> = (1..words.len())
        .filter_map(|len| working_set.find_decl(words[..len].join(" ").as_bytes()))
        .filter_map(|id| working_set.get_decl(id).as_extern())
        .filter(|ancestor| ancestor.has_global())
        .collect();
    flags
        .iter()
        .map(|flag| {
            let inherited = || {
                (ancestors.iter())
                    .flat_map(|ancestor| &ancestor.readings)
                    .filter_map(|r| {
                        r.flag_with(&flag.item, &mut Spreads::new(&resolve))
                            .filter(|spec| r.global.matches_flag(spec))
                    })
                    .next()
            };
            reading
                .flag_with(&flag.item, &mut Spreads::new(&resolve))
                .or_else(inherited)
                .and_then(|spec| spec.canonical_spelling(&flag.item))
                .ok_or_else(|| {
                    ParseError::LabeledError(
                        format!("No flag `{}` in this extern", flag.item),
                        "not declared in the body, nor `@global` above it".into(),
                        flag.span,
                    )
                })
        })
        .collect()
}

/// The policy an `@refresh` attribute gives: the record `attr refresh` returns, with `when`
/// (`once`, `live` or a duration) and `watch` (paths).
fn refresh_policy(value: &Value) -> Result<RefreshPolicy, ParseError> {
    let span = value.span();
    let invalid = |label: &str| {
        ParseError::LabeledErrorWithHelp {
            error: "Invalid `@refresh`".into(),
            label: label.into(),
            help: "`@refresh once`, `@refresh live`, `@refresh 30sec`, `@refresh --watch [paths]`, or a duration with `--watch`".into(),
            span,
        }
    };
    let Value::Record { val: record, .. } = value else {
        return Err(invalid("Is `attr refresh` shadowed?"));
    };
    let paths = match record.get("watch") {
        None | Some(Value::Nothing { .. }) => None,
        Some(Value::List { vals, .. }) => Some(
            vals.iter()
                .map(|path| {
                    path.coerce_string()
                        .map(std::path::PathBuf::from)
                        .map_err(|_| invalid("not a path"))
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => return Err(invalid("`--watch` takes a list of paths")),
    };
    let ttl = match record.get("when") {
        None | Some(Value::Nothing { .. }) => None,
        Some(Value::String { val, .. }) if val == "once" && paths.is_none() => {
            return Ok(RefreshPolicy::Once);
        }
        Some(Value::String { val, .. }) if val == "live" && paths.is_none() => {
            return Ok(RefreshPolicy::Live);
        }
        // Once a session, or whenever the files change: the files decide.
        Some(Value::String { val, .. }) if val == "once" => None,
        Some(Value::String { val, .. }) if val == "live" => {
            return Err(invalid(
                "a live source is never cached, so it watches nothing",
            ));
        }
        Some(Value::Duration { val, .. }) if *val > 0 => {
            Some(std::time::Duration::from_nanos(*val as u64))
        }
        Some(_) => return Err(invalid("expected `once`, `live` or a positive duration")),
    };
    match (ttl, paths) {
        (ttl, Some(paths)) => Ok(RefreshPolicy::Watch { paths, ttl }),
        (Some(ttl), None) => Ok(RefreshPolicy::Ttl(ttl)),
        (None, None) => Err(invalid("says nothing about when to refresh")),
    }
}

/// The span of the name in the words after `def` or `extern`, which follows any flags, as in
/// `extern --strict name [...]`.
fn decl_name_span(working_set: &StateWorkingSet, rest_spans: &[Span]) -> Option<Span> {
    rest_spans
        .iter()
        .copied()
        .find(|span| !working_set.get_span_contents(*span).starts_with(b"-"))
}

fn detect_params_in_name(
    working_set: &StateWorkingSet,
    name_span: Span,
    decl_id: DeclId,
    is_extern: bool,
) -> Option<ParseError> {
    let name = working_set.get_span_contents(name_span);
    if is_extern && name.starts_with(b"r#") && name.ends_with(b"#") {
        return None;
    }
    // Quoted extern route names (`"z import <s: string@[a b]>"`) and route holes may hold
    // brackets; only unquoted `[` or `(` outside quotes/holes indicates missing whitespace.
    let mut in_hole = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (offset, &byte) in name.iter().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if q == b'"' && byte == b'\\' {
                escaped = true;
            } else if byte == q {
                quote = None;
            }
            continue;
        }
        if is_extern && matches!(byte, b'"' | b'\'' | b'`') {
            quote = Some(byte);
            continue;
        }
        match byte {
            b'<' if is_extern => in_hole += 1,
            b'>' => in_hole = in_hole.saturating_sub(1),
            _ => {}
        }
        if in_hole == 0 && (byte == b'[' || byte == b'(') {
            return Some(ParseError::LabeledErrorWithHelp {
                error: "no space between name and parameters".into(),
                label: "expected space".into(),
                help: format!(
                    "consider adding a space between the `{}` command's name and its parameters",
                    working_set.get_decl(decl_id).name()
                ),
                span: Span::new(
                    (offset + name_span.start).saturating_sub(1),
                    (offset + name_span.start).saturating_sub(1),
                ),
            });
        }
    }

    None
}

pub(crate) fn has_flag_const(
    working_set: &mut StateWorkingSet,
    call: &Call,
    name: &str,
) -> Result<bool, ()> {
    call.has_flag_const(working_set, name).map_err(|err| {
        working_set.error(err.wrap(working_set, call.span()));
    })
}
