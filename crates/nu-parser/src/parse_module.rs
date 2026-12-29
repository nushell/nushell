use crate::{
    Token, TokenContents,
    exportable::Exportable,
    lex_once::lex_file,
    lite_parser::{LiteCommand, lite_parse},
    parse_calls::recheck_module_examples,
    parse_helpers::garbage_pipeline,
    parse_pipelines::redirecting_builtin_error,
    parser::{
        ArgumentParsingLevel, CallKind, ParsedInternalCall, compile_block_with_id,
        parse_import_pattern, parse_internal_call, parse_string,
    },
    unescape_unquote_string,
};

use crate::parse_alias::{ALIAS_DECL_ID, parse_alias};
use crate::parse_bindings::parse_const;
use crate::parse_def::{
    has_flag_const, parse_attribute_block, parse_def, parse_def_predecl, parse_extern,
};
use crate::parse_type_alias::parse_type_alias;

use nu_protocol::{
    BlockId, DeclId, Module, ModuleId, ParseError, ResolvedImportPattern, Span, Type,
    ast::{
        Argument, Block, Call, Expr, Expression, ImportPattern, ImportPatternHead,
        ImportPatternMember, Pipeline,
    },
    engine::StateWorkingSet,
    eval_const::eval_constant,
};
use std::{collections::HashSet, sync::Arc};

use nu_protocol::parser_path::ParserPath;

fn warp_export_call(
    working_set: &mut StateWorkingSet,
    pipeline: &mut Pipeline,
    full_name: &str,
    spans: &[Span],
) -> bool {
    let Some(export_decl_id) = working_set.find_decl(full_name.as_bytes()) else {
        let error_span = spans.first().cloned().unwrap_or(Span::unknown());
        working_set.error(ParseError::InternalError(
            format!("missing '{full_name}' command"),
            error_span,
        ));
        return false;
    };
    match pipeline.elements.first_mut().map(|e| {
        e.expr.span = Span::concat(spans);
        &mut e.expr.expr
    }) {
        Some(Expr::Call(def_call)) => {
            def_call.head = Span::concat(&spans[0..=1]);
            def_call.decl_id = export_decl_id;
            return true;
        }
        Some(Expr::AttributeBlock(ab)) => {
            if let Expr::Call(def_call) = &mut ab.item.expr {
                def_call.decl_id = export_decl_id;
                return true;
            }
            if matches!(ab.item.expr, Expr::Garbage) {
                return true;
            }
        }
        // Inner parsers already report the parse error before returning `garbage_pipeline`.
        Some(Expr::Garbage) => return true,
        _ => {}
    };
    working_set.error(ParseError::InternalError(
        "unexpected output from parsing a definition".into(),
        Span::concat(&spans[1..]),
    ));
    true
}

pub fn parse_export_in_block(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
) -> Pipeline {
    let parts = lite_command.command_parts();
    let full_name = if parts.len() > 1 {
        let sub = working_set.get_span_contents(parts[1]);
        match sub {
            b"alias" => "export alias",
            b"def" => "export def",
            b"extern" => "export extern",
            b"use" => "export use",
            b"module" => "export module",
            b"const" => "export const",
            b"type" => "export type",
            _ => "export",
        }
    } else {
        "export"
    };

    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error(full_name, redirection));
        return garbage_pipeline(working_set, &lite_command.parts);
    }

    let mut pipeline = match full_name {
        "export def" => parse_def(working_set, lite_command, None).0,
        "export extern" => parse_extern(working_set, lite_command, None).0,
        _ if lite_command.has_attributes() => parse_attribute_block(working_set, lite_command),
        "export alias" => parse_alias(working_set, lite_command, None),
        "export const" => parse_const(working_set, &lite_command.parts[1..]).0,
        "export use" => parse_use(working_set, lite_command, None).0,
        "export module" => parse_module(working_set, lite_command, None).0,
        "export type" => parse_type_alias(working_set, lite_command).0,
        _ => {
            if let Some(decl_id) = working_set.find_decl(full_name.as_bytes()) {
                let starting_error_count = working_set.parse_errors.len();
                let ParsedInternalCall {
                    call,
                    output,
                    call_kind,
                } = parse_internal_call(
                    working_set,
                    parts[0],
                    &parts[1..],
                    decl_id,
                    ArgumentParsingLevel::Full,
                    None,
                );

                if call_kind != CallKind::Valid {
                    return Pipeline::from_vec(vec![Expression::new(
                        working_set,
                        Expr::Call(call),
                        Span::concat(&lite_command.parts),
                        output,
                    )]);
                }
                working_set.parse_errors.truncate(starting_error_count);
                working_set.error(ParseError::UnexpectedKeyword(
                    full_name.into(),
                    lite_command.parts[0],
                ));
            } else {
                working_set.error(ParseError::UnknownState(
                    format!("internal error: '{full_name}' declaration not found",),
                    Span::concat(&lite_command.parts),
                ));
            };
            garbage_pipeline(working_set, &lite_command.parts)
        }
    };

    warp_export_call(working_set, &mut pipeline, full_name, &lite_command.parts);
    pipeline
}

pub fn parse_export_in_module(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    module_name: &[u8],
    parent_module: &mut Module,
) -> (Pipeline, Vec<Exportable>) {
    let spans = lite_command.command_parts();

    let export_span = if let Some(sp) = spans.first() {
        if working_set.get_span_contents(*sp) != b"export" {
            working_set.error(ParseError::UnknownState(
                "expected export statement".into(),
                Span::concat(spans),
            ));
            return (garbage_pipeline(working_set, spans), vec![]);
        }

        *sp
    } else {
        working_set.error(ParseError::UnknownState(
            "got empty input for parsing export statement".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), vec![]);
    };

    let (pipeline, exportables) = if let Some(kw_span) = spans.get(1) {
        let kw_name = working_set.get_span_contents(*kw_span);
        match kw_name {
            b"def" => {
                let (mut pipeline, cmd_result) =
                    parse_def(working_set, lite_command, Some(module_name));

                let mut result = vec![];

                if let Some((decl_name, decl_id)) = cmd_result {
                    result.push(Exportable::Decl {
                        name: decl_name.to_vec(),
                        id: decl_id,
                    });
                }

                if !warp_export_call(working_set, &mut pipeline, "export def", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                (pipeline, result)
            }
            b"extern" => {
                let (mut pipeline, cmd_result) =
                    parse_extern(working_set, lite_command, Some(module_name));

                let mut result = vec![];

                if let Some((decl_name, decl_id)) = cmd_result {
                    result.push(Exportable::Decl {
                        name: decl_name,
                        id: decl_id,
                    });
                }

                if !warp_export_call(working_set, &mut pipeline, "export extern", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                (pipeline, result)
            }
            _ if lite_command.has_attributes() => {
                (parse_attribute_block(working_set, lite_command), vec![])
            }
            b"alias" => {
                let lite_command = LiteCommand {
                    comments: lite_command.comments.clone(),
                    parts: spans[1..].to_vec(),
                    pipe: lite_command.pipe,
                    redirection: lite_command.redirection.clone(),
                    attribute_idx: vec![],
                };
                let mut pipeline = parse_alias(working_set, &lite_command, Some(module_name));

                if !warp_export_call(working_set, &mut pipeline, "export alias", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                let mut result = vec![];

                if let Some(element) = pipeline.elements.first()
                    && let Expr::Call(call) = &element.expr.expr
                    && let Some(Expression {
                        expr: Expr::Int(id),
                        ..
                    }) = call.get_parser_info(ALIAS_DECL_ID)
                {
                    let alias_id = DeclId::new(*id as usize);
                    let alias_name = working_set.get_decl(alias_id).name().as_bytes().to_vec();
                    result.push(Exportable::Decl {
                        name: alias_name,
                        id: alias_id,
                    });
                }

                (pipeline, result)
            }
            b"use" => {
                let lite_command = LiteCommand {
                    comments: lite_command.comments.clone(),
                    parts: spans[1..].to_vec(),
                    pipe: lite_command.pipe,
                    redirection: lite_command.redirection.clone(),
                    attribute_idx: vec![],
                };
                let (mut pipeline, exportables) =
                    parse_use(working_set, &lite_command, Some(parent_module));

                if !warp_export_call(working_set, &mut pipeline, "export use", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                (pipeline, exportables)
            }
            b"module" => {
                let (mut pipeline, maybe_module_id) =
                    parse_module(working_set, lite_command, Some(module_name));

                if !warp_export_call(working_set, &mut pipeline, "export module", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                let mut result = vec![];

                if let Some(module_id) = maybe_module_id {
                    result.push(Exportable::Module {
                        name: working_set.get_module(module_id).name(),
                        id: module_id,
                    });
                }

                (pipeline, result)
            }
            b"type" => {
                let (mut pipeline, type_alias) = parse_type_alias(working_set, lite_command);

                if !warp_export_call(working_set, &mut pipeline, "export type", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                let result = type_alias
                    .map(|(name, id)| Exportable::TypeAlias { name, id })
                    .into_iter()
                    .collect();

                (pipeline, result)
            }
            b"const" => {
                let starting_error_count = working_set.parse_errors.len();
                let (mut pipeline, constants) = parse_const(working_set, &spans[1..]);

                if !warp_export_call(working_set, &mut pipeline, "export const", spans) {
                    return (garbage_pipeline(working_set, spans), vec![]);
                }

                let mut result = vec![];

                for (name, id) in constants {
                    if let Err(err) = working_set.get_constant(id) {
                        if working_set.parse_errors.len() == starting_error_count {
                            working_set.error(err);
                        }
                    } else {
                        result.push(Exportable::VarDecl { name, id });
                    }
                }

                (pipeline, result)
            }
            _ => {
                working_set.error(ParseError::Expected(
                    "def, alias, use, module, const, extern or type keyword",
                    spans[1],
                ));

                (garbage_pipeline(working_set, spans), vec![])
            }
        }
    } else {
        working_set.error(ParseError::MissingPositional(
            "def, alias, use, module, const, extern or type keyword".to_string(),
            Span::new(export_span.end, export_span.end),
            "def, alias, use, module, const, extern or type keyword".to_string(),
        ));

        (garbage_pipeline(working_set, spans), vec![])
    };

    (pipeline, exportables)
}

pub fn parse_export_env(
    working_set: &mut StateWorkingSet,
    spans: &[Span],
) -> (Pipeline, Option<BlockId>) {
    if !spans.is_empty() && working_set.get_span_contents(spans[0]) != b"export-env" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for 'export-env' command".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), None);
    }

    if spans.len() < 2 {
        working_set.error(ParseError::MissingPositional(
            "block".into(),
            Span::concat(spans),
            "export-env <block>".into(),
        ));
        return (garbage_pipeline(working_set, spans), None);
    }

    let call = match working_set.find_decl(b"export-env") {
        Some(decl_id) => {
            let ParsedInternalCall {
                call,
                output,
                call_kind,
            } = parse_internal_call(
                working_set,
                spans[0],
                &[spans[1]],
                decl_id,
                ArgumentParsingLevel::Full,
                None,
            );

            if call_kind != CallKind::Valid {
                return (
                    Pipeline::from_vec(vec![Expression::new(
                        working_set,
                        Expr::Call(call),
                        Span::concat(spans),
                        output,
                    )]),
                    None,
                );
            }

            call
        }
        None => {
            working_set.error(ParseError::UnknownState(
                "internal error: 'export-env' declaration not found".into(),
                Span::concat(spans),
            ));
            return (garbage_pipeline(working_set, spans), None);
        }
    };

    let block_id = if let Some(block) = call.positional_iter().next() {
        if let Some(block_id) = block.as_block() {
            block_id
        } else {
            working_set.error(ParseError::UnknownState(
                "internal error: 'export-env' block is not a block".into(),
                block.span,
            ));
            return (garbage_pipeline(working_set, spans), None);
        }
    } else {
        working_set.error(ParseError::UnknownState(
            "internal error: 'export-env' block is missing".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), None);
    };

    let pipeline = Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(call),
        Span::concat(spans),
        Type::Any,
    )]);

    compile_block_with_id(working_set, block_id);

    (pipeline, Some(block_id))
}

fn collect_first_comments(working_set: &StateWorkingSet, tokens: &[Token]) -> Vec<Span> {
    let mut comments = vec![];

    let mut tokens_iter = tokens.iter().peekable();
    while let Some(token) = tokens_iter.next() {
        match token.contents {
            TokenContents::Comment => {
                let comment = working_set.get_span_contents(token.span);

                if comments.is_empty() && comment.starts_with(b"#!") {
                    continue;
                }

                comments.push(token.span);
            }
            TokenContents::Eol => {
                if let Some(Token {
                    contents: TokenContents::Eol,
                    ..
                }) = tokens_iter.peek()
                    && !comments.is_empty()
                {
                    break;
                }
            }
            _ => {
                comments.clear();
                break;
            }
        }
    }

    comments
}

/// The name `use <module>` gives the module's command `name`: `mymod sub`, or `mymod` for `main`.
fn public_decl_name(module_name: &[u8], name: &[u8]) -> Vec<u8> {
    if name == b"main" {
        module_name.to_vec()
    } else {
        [module_name, b" ", name].concat()
    }
}

pub fn parse_module_block(
    working_set: &mut StateWorkingSet,
    span: Span,
    module_name: &[u8],
) -> (Block, Module, Vec<Span>) {
    crate::parse_helpers::with_parse_stack(|| {
        parse_module_block_inner(working_set, span, module_name)
    })
}

fn parse_module_block_inner(
    working_set: &mut StateWorkingSet,
    span: Span,
    module_name: &[u8],
) -> (Block, Module, Vec<Span>) {
    let Some(_depth) = crate::parse_helpers::enter_parse_depth(working_set, span) else {
        let mut block = Block::new();
        block.span = Some(span);
        return (block, Module::from_span(module_name.to_vec(), span), vec![]);
    };
    working_set.enter_scope();

    // A bracket table recorded for the module's file serves only this parse (see `lex_file`).
    let bracket_tables = working_set.bracket_tables.len();
    let (output, err) = lex_file(working_set, span, &[], &[], false);
    if let Some(err) = err {
        working_set.error(err)
    }

    let module_comments = collect_first_comments(working_set, &output);

    let (output, err) = lite_parse(&output, working_set);
    if let Some(err) = err {
        working_set.error(err)
    }

    let mut example_decls = vec![];
    for pipeline in &output.block {
        if let [command] = pipeline.commands.as_slice() {
            let parts = command.command_parts();
            if let Some(decl_id) = parse_def_predecl(working_set, parts)
                && parts
                    .first()
                    .is_some_and(|part| working_set.get_span_contents(*part) == b"export")
            {
                let name = working_set.get_decl(decl_id).name().as_bytes();
                example_decls.push((public_decl_name(module_name, name), decl_id));
            }
        }
    }
    let outer_example_decls =
        std::mem::replace(&mut working_set.module_example_decls, example_decls);
    let outer_example_rechecks = std::mem::take(&mut working_set.module_example_rechecks);

    let mut module = Module::from_span(module_name.to_vec(), span);

    let mut block = Block::new_with_capacity(output.block.len());
    block.span = Some(span);
    working_set.module_imports_stack.push(Vec::new());

    for pipeline in output.block.iter() {
        if pipeline.commands.len() == 1 {
            let command = &pipeline.commands[0];

            let name = command
                .command_parts()
                .first()
                .map(|s| working_set.get_span_contents(*s))
                .unwrap_or(b"");

            match name {
                b"def" => block
                    .pipelines
                    .push(parse_def(working_set, command, None).0),
                b"extern" => block
                    .pipelines
                    .push(parse_extern(working_set, command, None).0),
                b"export" => {
                    let (pipe, exportables) =
                        parse_export_in_module(working_set, command, module_name, &mut module);

                    // `export def` and `export extern` were predeclared above. A command that
                    // `export use` or `export alias` adds is known only from here on, so the
                    // examples below this line see it under its public name. The examples above
                    // it that had errors are checked again at the end of the module.
                    let predeclared = command.command_parts().get(1).is_some_and(|keyword| {
                        matches!(working_set.get_span_contents(*keyword), b"def" | b"extern")
                    });
                    if !predeclared {
                        for exportable in &exportables {
                            if let Exportable::Decl { name, id } = exportable {
                                working_set
                                    .module_example_decls
                                    .push((public_decl_name(module_name, name), *id));
                            }
                        }
                    }

                    for exportable in exportables {
                        match exportable {
                            Exportable::Decl { name, id } => {
                                if &name == b"main" {
                                    // Additional readings of `export extern main` share the same
                                    // `DeclId`; only a distinct `main` declaration is a duplicate.
                                    if module.main.is_some_and(|main| main != id) {
                                        let err_span = if !pipe.elements.is_empty() {
                                            if let Expr::Call(call) = &pipe.elements[0].expr.expr {
                                                call.head
                                            } else {
                                                pipe.elements[0].expr.span
                                            }
                                        } else {
                                            span
                                        };
                                        working_set.error(ParseError::ModuleDoubleMain(
                                            String::from_utf8_lossy(module_name).to_string(),
                                            err_span,
                                        ));
                                    } else {
                                        module.main = Some(id);
                                    }
                                } else {
                                    module.add_decl(name, id);
                                }
                            }
                            Exportable::Module { name, id } => {
                                if &name == b"mod" {
                                    let (
                                        submodule_main,
                                        submodule_decls,
                                        submodule_submodules,
                                        submodule_type_aliases,
                                    ) = {
                                        let submodule = working_set.get_module(id);
                                        (
                                            submodule.main,
                                            submodule.decls(),
                                            submodule.submodules(),
                                            submodule.type_aliases.clone(),
                                        )
                                    };

                                    for (decl_name, decl_id) in submodule_decls {
                                        module.add_decl(decl_name, decl_id);
                                    }

                                    for (alias_name, type_alias_id) in submodule_type_aliases {
                                        module.add_type_alias(alias_name, type_alias_id);
                                    }

                                    if let Some(main_decl_id) = submodule_main {
                                        if module.main.is_some() {
                                            let err_span = if !pipe.elements.is_empty() {
                                                if let Expr::Call(call) =
                                                    &pipe.elements[0].expr.expr
                                                {
                                                    call.head
                                                } else {
                                                    pipe.elements[0].expr.span
                                                }
                                            } else {
                                                span
                                            };
                                            working_set.error(ParseError::ModuleDoubleMain(
                                                String::from_utf8_lossy(module_name).to_string(),
                                                err_span,
                                            ));
                                        } else {
                                            module.main = Some(main_decl_id);
                                        }
                                    }

                                    for (submodule_name, submodule_id) in submodule_submodules {
                                        module.add_submodule(submodule_name, submodule_id);
                                    }
                                } else {
                                    module.add_submodule(name, id);
                                }
                            }
                            Exportable::VarDecl { name, id } => {
                                module.add_variable(name, id);
                            }
                            Exportable::TypeAlias { name, id } => {
                                module.add_type_alias(name, id);
                            }
                        }
                    }

                    block.pipelines.push(pipe)
                }
                _ if command.has_attributes() => block
                    .pipelines
                    .push(parse_attribute_block(working_set, command)),
                b"const" => block
                    .pipelines
                    .push(parse_const(working_set, &command.parts).0),
                b"alias" => block
                    .pipelines
                    .push(parse_alias(working_set, command, None)),
                b"type" => block
                    .pipelines
                    .push(parse_type_alias(working_set, command).0),
                b"use" => {
                    let (pipeline, _) = parse_use(working_set, command, Some(&mut module));

                    block.pipelines.push(pipeline)
                }
                b"module" => {
                    let (pipeline, _) = parse_module(working_set, command, None);

                    block.pipelines.push(pipeline)
                }
                b"export-env" => {
                    let (pipe, maybe_env_block) = parse_export_env(working_set, &command.parts);

                    if let Some(block_id) = maybe_env_block {
                        module.add_env_block(block_id);
                    }

                    block.pipelines.push(pipe)
                }
                _ => {
                    working_set.error(ParseError::ExpectedKeyword(
                        "def, const, extern, alias, type, use, module, export or export-env keyword"
                            .into(),
                        command.parts[0],
                    ));

                    block
                        .pipelines
                        .push(garbage_pipeline(working_set, &command.parts))
                }
            }
        } else {
            working_set.error(ParseError::Expected("not a pipeline", span));
            block.pipelines.push(garbage_pipeline(working_set, &[span]))
        }
    }

    let nested_imports = working_set.module_imports_stack.pop().unwrap_or_default();
    module.track_imported_modules(&nested_imports);

    recheck_module_examples(working_set);
    crate::parse_sequence::finish_block(working_set);

    working_set.bracket_tables.truncate(bracket_tables);
    working_set.module_example_decls = outer_example_decls;
    working_set.module_example_rechecks = outer_example_rechecks;
    working_set.exit_scope();

    (block, module, module_comments)
}

/// Returns true if the module's file has changed on disk. Modules without a file, and files
/// that can no longer be read, count as unchanged.
fn file_changed(working_set: &StateWorkingSet, module_id: ModuleId) -> bool {
    let Some((file_path, file_id)) = &working_set.get_module(module_id).file else {
        return false;
    };
    matches!(
        (working_set.get_contents_of_file(*file_id), file_path.read(working_set)),
        (Some(existing), Some(new)) if existing != new
    )
}

/// The modules reachable from `module_id` through submodules or imports.
///
/// Each module is listed once: modules are commonly reachable through many paths (e.g. a utility
/// module imported by most siblings).
fn reachable_modules(working_set: &StateWorkingSet, module_id: ModuleId) -> Vec<ModuleId> {
    fn walk(
        working_set: &StateWorkingSet,
        module_id: ModuleId,
        seen: &mut HashSet<ModuleId>,
        found: &mut Vec<ModuleId>,
    ) {
        let module = working_set.get_module(module_id);
        for id in module
            .submodules
            .iter()
            .map(|(_, id)| *id)
            .chain(module.imported_modules.iter().copied())
        {
            if seen.insert(id) {
                found.push(id);
                walk(working_set, id, seen, found);
            }
        }
    }

    let mut found = vec![];
    walk(working_set, module_id, &mut HashSet::new(), &mut found);
    found
}

/// Returns true if any module reachable from `module_id` has changed on disk since it was parsed.
///
/// Each file is read at most once per call, which matters where file opens are expensive.
fn module_needs_reloading(working_set: &StateWorkingSet, module_id: ModuleId) -> bool {
    reachable_modules(working_set, module_id)
        .into_iter()
        .any(|id| file_changed(working_set, id))
}

fn parse_module_file(
    working_set: &mut StateWorkingSet,
    path: ParserPath,
    path_span: Span,
    name_override: Option<String>,
) -> Option<ModuleId> {
    let module_name = if let Some(name) = name_override {
        name
    } else if let Some(stem) = path.file_stem() {
        stem.to_string_lossy().to_string()
    } else {
        working_set.error(ParseError::ModuleNotFound(
            path_span,
            path.path().to_string_lossy().to_string(),
        ));
        return None;
    };

    let contents = if let Some(contents) = path.read(working_set) {
        contents
    } else {
        working_set.error(ParseError::ModuleNotFound(
            path_span,
            path.path().to_string_lossy().to_string(),
        ));
        return None;
    };

    let file_id = working_set.add_file(&path.path().to_string_lossy(), &contents);
    let new_span = working_set.get_span_for_file(file_id);

    let previous = working_set.find_module(module_name.as_bytes());

    let module_id = if let Some(module_id) = working_set.find_module_by_span(new_span)
        && !module_needs_reloading(working_set, module_id)
    {
        module_id
    } else {
        if let Err(e) = working_set.files.push_parser_path(&path, path_span) {
            working_set.error(e);
            return None;
        }
        working_set.record_file_import_span(new_span);

        // These bindings say where to find files, not what names mean (#11801).
        let dirs_vars = [crate::parse_source::LIB_DIRS_VAR, "NU_PLUGIN_DIRS"]
            .map(|name| (name, crate::parse_source::find_dirs_var(working_set, name)));

        // Parse the file without the importer's scope, so its names resolve the same way
        // whoever imports it (#11801). Putting the frames back also drops any scope an
        // unclosed block in the file left open.
        working_set.enter_module_file(new_span);
        for (name, var_id) in dirs_vars {
            if let Some(var_id) = var_id {
                working_set.insert_variable_into_scope(name.into(), var_id);
            }
        }
        let (block, mut module, module_comments) =
            parse_module_block(working_set, new_span, module_name.as_bytes());
        working_set.exit_module_file();

        working_set.files.pop();

        let _ = working_set.add_block(Arc::new(block));
        module.file = Some((path, file_id));
        working_set.add_module(&module_name, module, module_comments)
    };

    if let Some(previous) = previous
        && previous != module_id
        && same_module_file(working_set, previous, module_id)
    {
        refresh_imports(working_set, previous, module_id, path_span);
        // Point the name at this version: one found in the cache wasn't added above.
        working_set.use_modules(vec![(module_name.into_bytes(), module_id)]);
    }

    Some(module_id)
}

/// Re-reads a module that was found by name if its file, or a file it imports, changed on disk.
///
/// Returns the module to use: the new version, or `module_id` itself when nothing changed, when
/// the module wasn't loaded from a file, or while the highlighter is skipping module loads.
///
/// A module added during this parse was only just read, so it isn't checked. That keeps the
/// `export module x.nu; export use x` idiom from walking the disk once per module in a tree.
fn reload_changed_module(
    working_set: &mut StateWorkingSet,
    module_id: ModuleId,
    span: Span,
) -> ModuleId {
    let added_in_this_parse = module_id.get() >= working_set.permanent().num_modules();
    if working_set.skip_module_load
        || added_in_this_parse
        || !(file_changed(working_set, module_id) || module_needs_reloading(working_set, module_id))
    {
        return module_id;
    }

    let module = working_set.get_module(module_id);
    let Some((path, _)) = module.file.clone() else {
        return module_id;
    };
    let name = String::from_utf8_lossy(&module.name).to_string();

    parse_module_file(working_set, path, span, Some(name)).unwrap_or(module_id)
}

/// Whether two modules came from the same file, which makes one a newer version of the other.
fn same_module_file(working_set: &StateWorkingSet, first: ModuleId, second: ModuleId) -> bool {
    match (
        &working_set.get_module(first).file,
        &working_set.get_module(second).file,
    ) {
        (Some((first, _)), Some((second, _))) => first == second,
        _ => false,
    }
}

/// What `use <module> *` brings into scope.
fn glob_exports(
    working_set: &StateWorkingSet,
    module_id: ModuleId,
    span: Span,
) -> ResolvedImportPattern {
    let (exports, _) = working_set.get_module(module_id).resolve_import_pattern(
        working_set,
        module_id,
        &[ImportPatternMember::Glob { span }],
        None,
        span,
        &mut vec![],
    );
    exports
}

/// Compares what two versions of a module export. Returns the names to point at the new version,
/// which are the ones still showing the old one, and the ids of the exports the new one dropped,
/// apart from any in `keep`.
fn compare_exports<Id: Copy + Eq + std::hash::Hash>(
    old: &[(Vec<u8>, Id)],
    new: &[(Vec<u8>, Id)],
    keep: &[(Vec<u8>, Id)],
    find: impl Fn(&[u8]) -> Option<Id>,
) -> (Vec<(Vec<u8>, Id)>, Vec<Id>) {
    // Built in reverse so a name listed twice keeps its first id, as `Iterator::find` did.
    let new_by_name: std::collections::HashMap<&[u8], Id> = new
        .iter()
        .rev()
        .map(|(name, id)| (name.as_slice(), *id))
        .collect();
    let keep_ids: HashSet<Id> = keep.iter().map(|(_, id)| *id).collect();

    let mut kept = vec![];
    let mut dropped = vec![];

    for (name, old_id) in old {
        match new_by_name.get(name.as_slice()) {
            Some(&new_id) => {
                if new_id != *old_id && find(name) == Some(*old_id) {
                    kept.push((name.clone(), new_id));
                }
            }
            None => {
                if !keep_ids.contains(old_id) {
                    dropped.push(*old_id);
                }
            }
        }
    }

    (kept, dropped)
}

/// Brings what was imported from `old` up to date with `new`, the version of the module that was
/// just read from the same file, however it was imported and whichever names this `use` asked for.
///
/// A name still showing the old version moves to the new one, and an export the new version
/// dropped is hidden, so a command deleted from the file goes away. Both go by the old definitions'
/// ids, so a command you've since defined with the same name stays.
fn refresh_imports(working_set: &mut StateWorkingSet, old: ModuleId, new: ModuleId, span: Span) {
    // `use <module> *` names everything except the prefixed names `use <module>` brings in.
    let all_decls = |module_id: ModuleId, exports: &ResolvedImportPattern| {
        let module = working_set.get_module(module_id);
        let mut decls = module.decls_with_head(&module.name);
        decls.extend_from_slice(&exports.decls);
        decls
    };

    let old_exports = glob_exports(working_set, old, span);
    let new_exports = glob_exports(working_set, new, span);

    // A re-export this module dropped can also be what you imported straight from its own module,
    // which is still there. A module counts if you can name it, unless it's only in scope because
    // `use <module> *` bound it as a submodule.
    let mut direct = ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]);
    for id in reachable_modules(working_set, old) {
        if let Some(id) = working_set.find_module(&working_set.get_module(id).name)
            && id != old
            && !old_exports.modules.iter().any(|(_, bound)| *bound == id)
        {
            let exports = glob_exports(working_set, id, span);
            direct.decls.extend(exports.decls);
            direct.constants.extend(exports.constants);
            direct.type_aliases.extend(exports.type_aliases);
        }
    }

    let (decls, dropped_decls) = compare_exports(
        &all_decls(old, &old_exports),
        &all_decls(new, &new_exports),
        &direct.decls,
        |name| working_set.find_decl(name),
    );
    let (type_aliases, dropped_type_aliases) = compare_exports(
        &old_exports.type_aliases,
        &new_exports.type_aliases,
        &direct.type_aliases,
        |name| working_set.find_type_alias(name),
    );
    let (constants, dropped_constants) = compare_exports(
        &old_exports.constants,
        &new_exports.constants,
        &direct.constants,
        |name| working_set.find_variable(name),
    );
    let (modules, dropped_modules) =
        compare_exports(&old_exports.modules, &new_exports.modules, &[], |name| {
            working_set.find_module(name)
        });

    working_set.use_decls(decls);
    working_set.use_type_aliases(type_aliases);
    working_set.use_variables(constants);
    working_set.use_modules(modules);

    for id in dropped_constants {
        working_set.hide_variable(id);
    }
    for id in dropped_modules {
        working_set.hide_module(id);
    }
    let visibility = &mut working_set.last_overlay_mut().visibility;
    for id in dropped_decls {
        visibility.hide_decl_id(&id);
    }
    for id in dropped_type_aliases {
        visibility.hide_type_alias_id(&id);
    }
}

fn find_in_dirs(
    filename: &str,
    working_set: &StateWorkingSet,
    cwd: &str,
    dirs_var_name: Option<&str>,
) -> Option<ParserPath> {
    crate::parse_source::find_in_dirs(filename, working_set, cwd, dirs_var_name)
}

pub fn parse_module_file_or_dir(
    working_set: &mut StateWorkingSet,
    path: &[u8],
    path_span: Span,
    name_override: Option<String>,
) -> Option<ModuleId> {
    let (module_path_str, err) = unescape_unquote_string(path, path_span);
    if let Some(err) = err {
        working_set.error(err);
        return None;
    }

    if working_set.skip_module_load {
        working_set.skipped_module_load = true;
        return None;
    }

    let cwd = working_set
        .permanent()
        .cwd_as_string(None)
        .unwrap_or_default();

    let module_path = if let Some(path) = find_in_dirs(
        &module_path_str,
        working_set,
        &cwd,
        Some(crate::parse_source::LIB_DIRS_VAR),
    ) {
        path
    } else {
        working_set.error(ParseError::ModuleNotFound(path_span, module_path_str));
        return None;
    };

    if module_path.is_dir() {
        if module_path.read_dir().is_none() {
            working_set.error(ParseError::ModuleNotFound(
                path_span,
                module_path.path().to_string_lossy().to_string(),
            ));
            return None;
        };

        // A directory has no extension, so use its whole name. Otherwise
        // `a.b` would become a module called `a`.
        let module_name = if let Some(name) = module_path.path().file_name() {
            name.to_string_lossy().to_string()
        } else {
            working_set.error(ParseError::ModuleNotFound(
                path_span,
                module_path.path().to_string_lossy().to_string(),
            ));
            return None;
        };

        // Keep a real path as written: the directory branch is the only place that
        // synthesises a spelling, and rewriting a user's path here would make the
        // same file reachable under two names again.
        let mod_nu_path = match module_path.clone().join("mod.nu") {
            real @ ParserPath::RealPath(_) => real,
            virtual_path => virtual_path.normalize_slashes_forward(),
        };

        if !(mod_nu_path.exists() && mod_nu_path.is_file()) {
            working_set.error(ParseError::ModuleMissingModNuFile(
                module_path.path().to_string_lossy().to_string(),
                path_span,
            ));
            return None;
        }

        if let Some(module_id) = parse_module_file(
            working_set,
            mod_nu_path,
            path_span,
            name_override.or(Some(module_name)),
        ) {
            let module = working_set.get_module(module_id).clone();

            let module_name = String::from_utf8_lossy(&module.name).to_string();

            let module_comments = if let Some(comments) = working_set.get_module_comments(module_id)
            {
                comments.to_vec()
            } else {
                vec![]
            };

            let new_module_id = working_set.add_module(&module_name, module, module_comments);

            Some(new_module_id)
        } else {
            None
        }
    } else if module_path.is_file() {
        parse_module_file(working_set, module_path, path_span, name_override)
    } else {
        working_set.error(ParseError::ModuleNotFound(
            path_span,
            module_path.path().to_string_lossy().to_string(),
        ));
        None
    }
}

pub fn parse_module(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    module_name: Option<&[u8]>,
) -> (Pipeline, Option<ModuleId>) {
    let spans = &lite_command.parts;

    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("module", redirection));
        return (garbage_pipeline(working_set, spans), None);
    }

    let mut module_comments = lite_command.comments.clone();

    let split_id = if spans.len() > 1 && working_set.get_span_contents(spans[0]) == b"export" {
        2
    } else {
        1
    };

    let (mut call, call_span) = match working_set.find_decl(b"module") {
        Some(decl_id) => {
            let (command_spans, rest_spans) = spans.split_at(split_id);

            let ParsedInternalCall {
                call,
                output,
                call_kind,
            } = parse_internal_call(
                working_set,
                Span::concat(command_spans),
                rest_spans,
                decl_id,
                ArgumentParsingLevel::FirstK { k: 1 },
                None,
            );

            let call_span = Span::concat(spans);
            if call_kind != CallKind::Valid {
                return (
                    Pipeline::from_vec(vec![Expression::new(
                        working_set,
                        Expr::Call(call),
                        call_span,
                        output,
                    )]),
                    None,
                );
            }

            (call, call_span)
        }
        None => {
            working_set.error(ParseError::UnknownState(
                "internal error: 'module' or 'export module' declaration not found".into(),
                Span::concat(spans),
            ));
            return (garbage_pipeline(working_set, spans), None);
        }
    };

    let Some(name_expr) = call.positional_iter().next() else {
        working_set.error(ParseError::UnknownState(
            "internal error: missing positional".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), None);
    };
    let Some(name) = name_expr.as_string() else {
        working_set.error(ParseError::UnknownState(
            "internal error: name not a string".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), None);
    };

    if module_name.is_some_and(|mod_name| mod_name == name.as_bytes()) {
        working_set.error(ParseError::NamedAsModule(
            "module".to_string(),
            name,
            "mod".to_string(),
            name_expr.span,
        ));
        return (
            Pipeline::from_vec(vec![Expression::new(
                working_set,
                Expr::Call(call),
                call_span,
                Type::Any,
            )]),
            None,
        );
    }
    let (module_name_or_path, module_name_or_path_span) = (name, name_expr.span);

    if spans.len() == split_id + 1 {
        let pipeline = Pipeline::from_vec(vec![Expression::new(
            working_set,
            Expr::Call(call),
            call_span,
            Type::Any,
        )]);

        // Reports its own error when it returns `None`, unless the load was skipped.
        let module_id = parse_module_file_or_dir(
            working_set,
            module_name_or_path.as_bytes(),
            module_name_or_path_span,
            None,
        );
        return (pipeline, module_id);
    }

    if spans.len() < split_id + 2 {
        working_set.error(ParseError::UnknownState(
            "Expected structure: module <name> or module <name> <block>".into(),
            Span::concat(spans),
        ));

        return (garbage_pipeline(working_set, spans), None);
    }

    let module_name = module_name_or_path;

    let block_expr_span = spans[split_id + 1];
    let block_bytes = working_set.get_span_contents(block_expr_span);
    let mut start = block_expr_span.start;
    let mut end = block_expr_span.end;

    if block_bytes.starts_with(b"{") {
        start += 1;
    } else {
        working_set.error(ParseError::Expected("block", block_expr_span));
        return (garbage_pipeline(working_set, spans), None);
    }

    if block_bytes.ends_with(b"}") {
        end -= 1;
    } else {
        let open = Span::new(
            block_expr_span.start,
            block_expr_span
                .start
                .saturating_add(1)
                .min(block_expr_span.end),
        );
        working_set.error(ParseError::unclosed("}", open, Span::new(end, end)));
    }

    let block_content_span = Span::new(start, end);

    let (block, module, inner_comments) =
        parse_module_block(working_set, block_content_span, module_name.as_bytes());

    let block_id = working_set.add_block(Arc::new(block));

    module_comments.extend(inner_comments);
    let module_id = working_set.add_module(&module_name, module, module_comments);

    let block_expr = Expression::new(
        working_set,
        Expr::Block(block_id),
        block_expr_span,
        Type::Block,
    );

    if !call.set_kth_argument(1, Argument::Positional(block_expr)) {
        working_set.error(ParseError::InternalError(
            "Failed to set the block argument".into(),
            block_expr_span,
        ));
    }

    (
        Pipeline::from_vec(vec![Expression::new(
            working_set,
            Expr::Call(call),
            Span::concat(spans),
            Type::Any,
        )]),
        Some(module_id),
    )
}

/// A module named after a parser keyword cannot have its `main` command invoked,
/// because `main` is the module's default entry point (called as `module_name`),
/// and parser keywords are intercepted by the parser before any command lookup.
///
/// Emits a `KeywordShadowModuleMain` error and returns `true` when this conflict is detected.
fn check_main_keyword_shadow(
    working_set: &mut StateWorkingSet,
    has_main: bool,
    name: &[u8],
    span: Span,
) -> bool {
    if has_main && crate::parse_keywords::is_parser_keyword(name) {
        working_set.error(ParseError::KeywordShadowModuleMain(
            String::from_utf8_lossy(name).to_string(),
            span,
        ));
        true
    } else {
        false
    }
}

pub fn parse_use(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
    parent_module: Option<&mut Module>,
) -> (Pipeline, Vec<Exportable>) {
    let spans = &lite_command.parts;

    let (name_span, split_id) =
        if spans.len() > 1 && working_set.get_span_contents(spans[0]) == b"export" {
            (spans[1], 2)
        } else {
            (spans[0], 1)
        };

    let use_call = working_set.get_span_contents(name_span).to_vec();
    if use_call != b"use" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for 'use' command".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), vec![]);
    }

    if working_set.get_span_contents(name_span) != b"use" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for 'use' command".into(),
            Span::concat(spans),
        ));
        return (garbage_pipeline(working_set, spans), vec![]);
    }

    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("use", redirection));
        return (garbage_pipeline(working_set, spans), vec![]);
    }

    let (call, call_span, args_spans) = match working_set.find_decl(b"use") {
        Some(decl_id) => {
            let (command_spans, rest_spans) = spans.split_at(split_id);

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

            let call_span = Span::concat(spans);
            if call_kind != CallKind::Valid {
                return (
                    Pipeline::from_vec(vec![Expression::new(
                        working_set,
                        Expr::Call(call),
                        call_span,
                        output,
                    )]),
                    vec![],
                );
            }

            (call, call_span, rest_spans)
        }
        None => {
            working_set.error(ParseError::UnknownState(
                "internal error: 'use' declaration not found".into(),
                Span::concat(spans),
            ));
            return (garbage_pipeline(working_set, spans), vec![]);
        }
    };

    // The `members` rest parameter accepts a spread (`use m ...$names`), but import patterns are
    // resolved at parse time and `positional_iter` stops at the first spread, so its names would
    // be dropped without an error. Reject it like a spread inside a member list (`use m [...$x]`).
    let mut has_spread = false;
    for arg in &call.arguments {
        if let Argument::Spread(expr) = arg {
            working_set.error(ParseError::WrongImportPattern(
                "cannot spread in an import pattern".into(),
                expr.span,
            ));
            has_spread = true;
        }
    }
    if has_spread {
        return (
            Pipeline::from_vec(vec![Expression::new(
                working_set,
                Expr::Call(call),
                call_span,
                Type::Any,
            )]),
            vec![],
        );
    }

    let import_pattern_expr = parse_import_pattern(working_set, call.positional_iter(), args_spans);

    let import_pattern = match &import_pattern_expr {
        Expression {
            expr: Expr::Nothing,
            ..
        } => {
            let mut call = call;
            call.set_parser_info(
                "noop".to_string(),
                Expression::new_unknown(Expr::Nothing, Span::unknown(), Type::Nothing),
            );
            return (
                Pipeline::from_vec(vec![Expression::new(
                    working_set,
                    Expr::Call(call),
                    Span::concat(spans),
                    Type::Any,
                )]),
                vec![],
            );
        }
        Expression {
            expr: Expr::ImportPattern(import_pattern),
            ..
        } => import_pattern.clone(),
        _ => {
            working_set.error(ParseError::UnknownState(
                "internal error: Import pattern positional is not import pattern".into(),
                import_pattern_expr.span,
            ));
            return (garbage_pipeline(working_set, spans), vec![]);
        }
    };

    let (mut import_pattern, module, module_id) = if let Some(module_id) = import_pattern.head.id {
        let module_id = reload_changed_module(working_set, module_id, import_pattern.head.span);
        let module = working_set.get_module(module_id).clone();
        (
            ImportPattern {
                head: ImportPatternHead {
                    name: module.name.clone(),
                    id: Some(module_id),
                    span: import_pattern.head.span,
                },
                members: import_pattern.members,
                hidden: HashSet::new(),
                constants: vec![],
            },
            module,
            module_id,
        )
    } else if let Some(module_id) = parse_module_file_or_dir(
        working_set,
        &import_pattern.head.name,
        import_pattern.head.span,
        None,
    ) {
        let module = working_set.get_module(module_id).clone();
        (
            ImportPattern {
                head: ImportPatternHead {
                    name: module.name.clone(),
                    id: Some(module_id),
                    span: import_pattern.head.span,
                },
                members: import_pattern.members,
                hidden: HashSet::new(),
                constants: vec![],
            },
            module,
            module_id,
        )
    } else {
        // `parse_module_file_or_dir` already reported the error, or the load was skipped.
        return (
            Pipeline::from_vec(vec![Expression::new(
                working_set,
                Expr::Call(call),
                call_span,
                Type::Any,
            )]),
            vec![],
        );
    };

    if check_main_keyword_shadow(
        working_set,
        module.main.is_some(),
        &module.name,
        import_pattern.head.span,
    ) {
        return (garbage_pipeline(working_set, &[call_span]), vec![]);
    }

    let mut imported_modules = vec![];
    let (definitions, errors) = module.resolve_import_pattern(
        working_set,
        module_id,
        &import_pattern.members,
        None,
        name_span,
        &mut imported_modules,
    );

    working_set.parse_errors.extend(errors);

    let mut constants = vec![];

    for (name, const_vid) in definitions.constants {
        constants.push((name, const_vid));
    }

    for (name, const_val) in definitions.constant_values {
        let const_var_id =
            working_set.add_variable(name.clone(), name_span, const_val.get_type(), false);
        working_set.set_variable_const_val(const_var_id, const_val);
        constants.push((name, const_var_id));
    }

    let exportables = definitions
        .decls
        .iter()
        .map(|(name, decl_id)| Exportable::Decl {
            name: name.clone(),
            id: *decl_id,
        })
        .chain(
            definitions
                .modules
                .iter()
                .map(|(name, module_id)| Exportable::Module {
                    name: name.clone(),
                    id: *module_id,
                }),
        )
        .chain(
            constants
                .iter()
                .map(|(name, variable_id)| Exportable::VarDecl {
                    name: name.clone(),
                    id: *variable_id,
                }),
        )
        .chain(
            definitions
                .type_aliases
                .iter()
                .map(|(name, type_alias_id)| Exportable::TypeAlias {
                    name: name.clone(),
                    id: *type_alias_id,
                }),
        )
        .collect();

    import_pattern.constants = constants.iter().map(|(_, id)| *id).collect();

    if let Some(parent) = parent_module {
        parent
            .bare_imports
            .extend(definitions.decls.iter().filter_map(|(name, id)| {
                (name == working_set.get_decl(*id).name().as_bytes()).then_some(*id)
            }));
    }
    if let Some(imports) = working_set.module_imports_stack.last_mut() {
        imports.extend(imported_modules);
    }
    working_set.use_decls(definitions.decls);
    working_set.use_modules(definitions.modules);
    working_set.use_type_aliases(definitions.type_aliases);
    working_set.use_variables(constants);

    let import_pattern_expr = Expression::new(
        working_set,
        Expr::ImportPattern(Box::new(import_pattern)),
        Span::concat(args_spans),
        Type::Any,
    );

    let mut call = call;
    call.set_parser_info("import_pattern".to_string(), import_pattern_expr);

    (
        Pipeline::from_vec(vec![Expression::new(
            working_set,
            Expr::Call(call),
            Span::concat(spans),
            Type::Any,
        )]),
        exportables,
    )
}

/// Returns true when hiding `name` would target a built-in parser keyword rather than a
/// non-keyword declaration (such as a prefixed module export like `overlay new`).
fn would_hide_parser_keyword(working_set: &StateWorkingSet, name: &[u8]) -> bool {
    crate::parse_keywords::is_parser_keyword(name)
        && working_set
            .find_decl(name)
            .or_else(|| working_set.find_importer_decl(name))
            .is_none_or(|id| working_set.get_decl(id).is_keyword())
}

pub fn parse_hide(working_set: &mut StateWorkingSet, lite_command: &LiteCommand) -> Pipeline {
    let spans = &lite_command.parts;

    if working_set.get_span_contents(spans[0]) != b"hide" {
        working_set.error(ParseError::UnknownState(
            "internal error: Wrong call name for 'hide' command".into(),
            Span::concat(spans),
        ));
        return garbage_pipeline(working_set, spans);
    }
    if let Some(redirection) = lite_command.redirection.as_ref() {
        working_set.error(redirecting_builtin_error("hide", redirection));
        return garbage_pipeline(working_set, spans);
    }

    let (call, args_spans) = match working_set.find_decl(b"hide") {
        Some(decl_id) => {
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

            if call_kind != CallKind::Valid {
                return Pipeline::from_vec(vec![Expression::new(
                    working_set,
                    Expr::Call(call),
                    Span::concat(spans),
                    output,
                )]);
            }

            (call, &spans[1..])
        }
        None => {
            working_set.error(ParseError::UnknownState(
                "internal error: 'hide' declaration not found".into(),
                Span::concat(spans),
            ));
            return garbage_pipeline(working_set, spans);
        }
    };

    let import_pattern_expr = parse_import_pattern(working_set, call.positional_iter(), args_spans);

    let import_pattern = if let Expression {
        expr: Expr::ImportPattern(import_pattern),
        ..
    } = &import_pattern_expr
    {
        import_pattern.clone()
    } else {
        working_set.error(ParseError::UnknownState(
            "internal error: Import pattern positional is not import pattern".into(),
            import_pattern_expr.span,
        ));
        return garbage_pipeline(working_set, spans);
    };

    let bytes = working_set.get_span_contents(spans[0]);

    if bytes == b"hide" && spans.len() >= 2 {
        for span in spans[1..].iter() {
            parse_string(working_set, *span);
        }

        let (module_id, module) =
            if let Some(module_id) = working_set.find_module(&import_pattern.head.name) {
                (Some(module_id), working_set.get_module(module_id).clone())
            } else if import_pattern.members.is_empty() {
                if would_hide_parser_keyword(working_set, &import_pattern.head.name) {
                    working_set.error(ParseError::CantHideKeyword(
                        String::from_utf8_lossy(&import_pattern.head.name).into_owned(),
                        import_pattern.head.span,
                    ));
                    return garbage_pipeline(working_set, spans);
                }

                if let Some(id) = working_set
                    .find_decl(&import_pattern.head.name)
                    .or_else(|| working_set.find_importer_decl(&import_pattern.head.name))
                {
                    let mut module = Module::new(b"tmp".to_vec());
                    module.add_decl(import_pattern.head.name.clone(), id);

                    (None, module)
                } else {
                    (None, Module::new(b"tmp".to_vec()))
                }
            } else {
                working_set.error(ParseError::ModuleNotFound(
                    spans[1],
                    String::from_utf8_lossy(&import_pattern.head.name).to_string(),
                ));
                return garbage_pipeline(working_set, spans);
            };

        // A type alias comes after aliases and commands in `hide`'s priority: a bare name hides
        // the type alias of that name only when it doesn't name an alias or a command.
        let (decls_to_hide, type_aliases_to_hide) = if import_pattern.members.is_empty() {
            if let Some(module_id) = module_id {
                // `use <module>` brings in `<module> cmd` and `use <module> *` brings in `cmd`, so
                // hide whichever happened. A bare name counts only while it's still the module's:
                // a command of your own with that name stays. Only the glob form imports type
                // aliases.
                let mut decls = module.decl_names_with_head(&import_pattern.head.name);
                let exports = glob_exports(working_set, module_id, spans[1]);
                for (name, id) in exports.decls {
                    if working_set.find_decl(&name) == Some(id) && !decls.contains(&name) {
                        decls.push(name);
                    }
                }
                let type_aliases = exports
                    .type_aliases
                    .into_iter()
                    .filter(|(name, id)| working_set.find_type_alias(name) == Some(*id))
                    .map(|(name, _)| name)
                    .collect();
                (decls, type_aliases)
            } else {
                let decls = module.decl_names();
                let type_aliases = if decls.is_empty() {
                    vec![import_pattern.head.name.clone()]
                } else {
                    vec![]
                };
                (decls, type_aliases)
            }
        } else {
            match &import_pattern.members[0] {
                ImportPatternMember::Glob { .. } => (
                    module.decl_names(),
                    module.type_aliases.keys().cloned().collect(),
                ),
                ImportPatternMember::Name { name, span } => {
                    let mut decls = vec![];
                    let mut type_aliases = vec![];

                    if name == b"main" {
                        if module.main.is_some() {
                            decls.push(import_pattern.head.name.clone());
                        } else {
                            working_set.error(ParseError::ExportNotFound(*span));
                        }
                    } else if let Some(item) =
                        module.decl_name_with_head(name, &import_pattern.head.name)
                    {
                        decls.push(item);
                    } else if module.type_aliases.contains_key(name) {
                        type_aliases.push(name.clone());
                    } else {
                        working_set.error(ParseError::ExportNotFound(*span));
                    }

                    (decls, type_aliases)
                }
                ImportPatternMember::List { names } => {
                    let mut decls = vec![];
                    let mut type_aliases = vec![];

                    for (name, span) in names {
                        if name == b"main" {
                            if module.main.is_some() {
                                decls.push(import_pattern.head.name.clone());
                            } else {
                                working_set.error(ParseError::ExportNotFound(*span));
                                break;
                            }
                        } else if let Some(item) =
                            module.decl_name_with_head(name, &import_pattern.head.name)
                        {
                            decls.push(item);
                        } else if module.type_aliases.contains_key(name) {
                            type_aliases.push(name.clone());
                        } else {
                            working_set.error(ParseError::ExportNotFound(*span));
                            break;
                        }
                    }

                    (decls, type_aliases)
                }
            }
        };

        // Never let a module hide (e.g. `module overlay { export def new [] {} }; hide overlay`)
        // hide an underlying parser keyword once the module's own export is gone.
        let decls_to_hide: Vec<Vec<u8>> = decls_to_hide
            .into_iter()
            .filter(|name| !would_hide_parser_keyword(working_set, name))
            .collect();

        let import_pattern = {
            let decls: HashSet<Vec<u8>> = decls_to_hide.iter().cloned().collect();

            import_pattern.with_hidden(decls)
        };

        working_set.hide_decls(&decls_to_hide);
        working_set.hide_type_aliases(&type_aliases_to_hide);

        let import_pattern_expr = Expression::new(
            working_set,
            Expr::ImportPattern(Box::new(import_pattern)),
            Span::concat(args_spans),
            Type::Any,
        );

        let mut call = call;
        call.set_parser_info("import_pattern".to_string(), import_pattern_expr);

        Pipeline::from_vec(vec![Expression::new(
            working_set,
            Expr::Call(call),
            Span::concat(spans),
            Type::Any,
        )])
    } else {
        working_set.error(ParseError::UnknownState(
            "Expected structure: hide <name>".into(),
            Span::concat(spans),
        ));
        garbage_pipeline(working_set, spans)
    }
}

pub fn parse_overlay_new(working_set: &mut StateWorkingSet, call: Box<Call>) -> Pipeline {
    let call_span = call.span();

    let Some(expr) = call.positional_iter().next() else {
        working_set.error(ParseError::UnknownState(
            "internal error: Missing required positional after call parsing".into(),
            call_span,
        ));
        return garbage_pipeline(working_set, &[call_span]);
    };

    let (overlay_name, _) =
        match eval_constant(working_set, expr).and_then(|v| v.coerce_into_string()) {
            Ok(s) => (s, expr.span),
            Err(err) => {
                working_set.error(err.wrap(working_set, call_span));
                return garbage_pipeline(working_set, &[call_span]);
            }
        };

    let pipeline = Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(call),
        call_span,
        Type::Any,
    )]);

    let module_id = working_set.add_module(
        &overlay_name,
        Module::new(overlay_name.as_bytes().to_vec()),
        vec![],
    );

    working_set.add_overlay(
        overlay_name.as_bytes().to_vec(),
        module_id,
        nu_protocol::ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]),
        false,
    );

    pipeline
}

pub fn parse_overlay_use(working_set: &mut StateWorkingSet, call: Box<Call>) -> Pipeline {
    let call_span = call.span();

    let (overlay_name_expr, as_name_expr) = {
        let mut iter = call.positional_iter();
        (iter.next(), iter.next())
    };

    let Some(overlay_name_expr) = overlay_name_expr else {
        working_set.error(ParseError::UnknownState(
            "internal error: Missing required positional after call parsing".into(),
            call_span,
        ));
        return garbage_pipeline(working_set, &[call_span]);
    };

    let (overlay_name, overlay_name_span) = match eval_constant(working_set, overlay_name_expr) {
        Ok(nu_protocol::Value::Nothing { .. }) => {
            let mut call = call;
            call.set_parser_info(
                "noop".to_string(),
                Expression::new_unknown(Expr::Bool(true), Span::unknown(), Type::Bool),
            );
            return Pipeline::from_vec(vec![Expression::new(
                working_set,
                Expr::Call(call),
                call_span,
                Type::Any,
            )]);
        }
        result => match result.and_then(|v| v.coerce_into_string()) {
            Ok(s) => (s, overlay_name_expr.span),
            Err(err) => {
                working_set.error(err.wrap(working_set, call_span));
                return garbage_pipeline(working_set, &[call_span]);
            }
        },
    };

    let new_name = if let Some(as_name_expr) = as_name_expr {
        let Some((b"as", new_name_expression)) = as_name_expr.as_keyword_with_name() else {
            working_set.error(ParseError::ExpectedKeyword(
                "as keyword".to_string(),
                as_name_expr.span,
            ));
            return garbage_pipeline(working_set, &[call_span]);
        };

        match eval_constant(working_set, new_name_expression).and_then(|v| v.coerce_into_string()) {
            Ok(s) => Some(nu_protocol::Spanned {
                item: s,
                span: new_name_expression.span,
            }),
            Err(err) => {
                working_set.error(err.wrap(working_set, call_span));
                return garbage_pipeline(working_set, &[call_span]);
            }
        }
    } else {
        None
    };

    let Ok(has_prefix) = has_flag_const(working_set, &call, "prefix") else {
        return garbage_pipeline(working_set, &[call_span]);
    };
    let Ok(do_reload) = has_flag_const(working_set, &call, "reload") else {
        return garbage_pipeline(working_set, &[call_span]);
    };

    let pipeline = Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(call.clone()),
        call_span,
        Type::Any,
    )]);

    let (final_overlay_name, origin_module, origin_module_id, is_module_updated) =
        if let Some(overlay_frame) = working_set.find_overlay(overlay_name.as_bytes()) {
            if has_prefix && !overlay_frame.prefixed {
                working_set.error(ParseError::OverlayPrefixMismatch(
                    overlay_name,
                    "without".to_string(),
                    overlay_name_span,
                ));
                return pipeline;
            }

            if !has_prefix && overlay_frame.prefixed {
                working_set.error(ParseError::OverlayPrefixMismatch(
                    overlay_name,
                    "with".to_string(),
                    overlay_name_span,
                ));
                return pipeline;
            }

            if let Some(new_name) = new_name
                && new_name.item != overlay_name
            {
                working_set.error(ParseError::CantAddOverlayHelp(
                    format!(
                        "Cannot add overlay as '{}' because it already exists under the name '{}'",
                        new_name.item, overlay_name
                    ),
                    new_name.span,
                ));
                return pipeline;
            }

            let module_id = overlay_frame.origin;

            if let Some(new_module_id) = working_set.find_module(overlay_name.as_bytes()) {
                let new_module_id =
                    reload_changed_module(working_set, new_module_id, overlay_name_span);
                if !do_reload && (module_id == new_module_id) {
                    (
                        overlay_name,
                        Module::new(working_set.get_module(module_id).name.clone()),
                        module_id,
                        false,
                    )
                } else {
                    (
                        overlay_name,
                        working_set.get_module(new_module_id).clone(),
                        new_module_id,
                        true,
                    )
                }
            } else {
                // The overlay's name isn't bound to a module here, as when the overlay was renamed
                // or its module was imported in another overlay. Its origin still knows the file.
                let new_module_id =
                    reload_changed_module(working_set, module_id, overlay_name_span);
                let module = if new_module_id == module_id {
                    Module::new(overlay_name.as_bytes().to_vec())
                } else {
                    working_set.get_module(new_module_id).clone()
                };
                (overlay_name, module, new_module_id, true)
            }
        } else {
            if let Some(module_id) = working_set.find_module(overlay_name.as_bytes()) {
                let module_id = reload_changed_module(working_set, module_id, overlay_name_span);
                (
                    new_name.map(|spanned| spanned.item).unwrap_or(overlay_name),
                    working_set.get_module(module_id).clone(),
                    module_id,
                    true,
                )
            } else if let Some(module_id) = parse_module_file_or_dir(
                working_set,
                overlay_name.as_bytes(),
                overlay_name_span,
                new_name.as_ref().map(|spanned| spanned.item.clone()),
            ) {
                let new_module = working_set.get_module(module_id).clone();
                (
                    new_name
                        .map(|spanned| spanned.item)
                        .unwrap_or_else(|| String::from_utf8_lossy(&new_module.name).to_string()),
                    new_module,
                    module_id,
                    true,
                )
            } else {
                // `parse_module_file_or_dir` already reported the error, or the load was skipped.
                return pipeline;
            }
        };

    if check_main_keyword_shadow(
        working_set,
        origin_module.main.is_some(),
        final_overlay_name.as_bytes(),
        overlay_name_span,
    ) {
        return pipeline;
    }

    let (definitions, errors) = if is_module_updated {
        if has_prefix {
            origin_module.resolve_import_pattern(
                working_set,
                origin_module_id,
                &[],
                Some(final_overlay_name.as_bytes()),
                call.head,
                &mut vec![],
            )
        } else {
            origin_module.resolve_import_pattern(
                working_set,
                origin_module_id,
                &[ImportPatternMember::Glob {
                    span: overlay_name_span,
                }],
                Some(final_overlay_name.as_bytes()),
                call.head,
                &mut vec![],
            )
        }
    } else {
        (
            nu_protocol::ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]),
            vec![],
        )
    };

    if errors.is_empty() {
        let previous_origin = working_set
            .find_overlay(final_overlay_name.as_bytes())
            .map(|overlay| overlay.origin);

        working_set.add_overlay(
            final_overlay_name.as_bytes().to_vec(),
            origin_module_id,
            definitions,
            has_prefix,
        );

        // The overlay keeps its old definitions, including while it was hidden. Now that it's on
        // top, hiding the ones its module dropped takes effect.
        if let Some(previous_origin) = previous_origin
            && previous_origin != origin_module_id
            && same_module_file(working_set, previous_origin, origin_module_id)
        {
            refresh_imports(working_set, previous_origin, origin_module_id, call.head);
        }
    } else {
        working_set.parse_errors.extend(errors);
    }

    let mut call = call;
    call.set_parser_info(
        "overlay_expr".to_string(),
        Expression::new(
            working_set,
            Expr::Overlay(if is_module_updated {
                Some(origin_module_id)
            } else {
                None
            }),
            overlay_name_span,
            Type::Any,
        ),
    );

    Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(call),
        call_span,
        Type::Any,
    )])
}

pub fn parse_overlay_hide(working_set: &mut StateWorkingSet, call: Box<Call>) -> Pipeline {
    let call_span = call.span();

    let (overlay_name, overlay_name_span) = if let Some(expr) = call.positional_iter().next() {
        match eval_constant(working_set, expr) {
            Ok(val) => match val.coerce_into_string() {
                Ok(s) => (s, expr.span),
                Err(err) => {
                    working_set.error(err.wrap(working_set, call_span));
                    return garbage_pipeline(working_set, &[call_span]);
                }
            },
            Err(err) => {
                working_set.error(err.wrap(working_set, call_span));
                return garbage_pipeline(working_set, &[call_span]);
            }
        }
    } else {
        (
            String::from_utf8_lossy(working_set.last_overlay_name()).to_string(),
            call_span,
        )
    };

    let Ok(keep_custom) = has_flag_const(working_set, &call, "keep-custom") else {
        return garbage_pipeline(working_set, &[call_span]);
    };

    let pipeline = Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(call),
        call_span,
        Type::Any,
    )]);

    if overlay_name == nu_protocol::engine::DEFAULT_OVERLAY_NAME {
        working_set.error(ParseError::CantHideDefaultOverlay(
            overlay_name,
            overlay_name_span,
        ));

        return pipeline;
    }

    if !working_set
        .unique_overlay_names()
        .contains(&overlay_name.as_bytes())
    {
        if !working_set.hide_importer_overlay(overlay_name.as_bytes()) {
            working_set.error(ParseError::ActiveOverlayNotFound(overlay_name_span));
        }
        return pipeline;
    }

    if working_set.num_overlays() < 2 {
        working_set.error(ParseError::CantRemoveLastOverlay(overlay_name_span));
        return pipeline;
    }

    working_set.remove_overlay(overlay_name.as_bytes(), keep_custom);

    pipeline
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_exports_wide_keeps_first_match_and_respects_keep_set() {
        let old: Vec<(Vec<u8>, usize)> =
            (0..40).map(|i| (format!("e{i}").into_bytes(), i)).collect();
        let mut new: Vec<(Vec<u8>, usize)> = (0..35)
            .map(|i| (format!("e{i}").into_bytes(), i + 100))
            .collect();
        // Duplicate `e0`: first match (100) must win, matching `Iterator::find`.
        new.push((b"e0".to_vec(), 999));
        // Keep ids 35..38 alive across the large `keep` path; 38 and 39 should drop.
        let keep: Vec<(Vec<u8>, usize)> =
            (0..38).map(|i| (format!("k{i}").into_bytes(), i)).collect();

        let (kept, dropped) = compare_exports(&old, &new, &keep, |name| {
            std::str::from_utf8(name)
                .ok()
                .and_then(|s| s.strip_prefix('e'))
                .and_then(|n| n.parse().ok())
        });

        assert_eq!(kept.len(), 35);
        assert_eq!(kept[0], (b"e0".to_vec(), 100));
        assert_eq!(kept[34], (b"e34".to_vec(), 134));
        assert_eq!(dropped, vec![38, 39]);
    }
}
