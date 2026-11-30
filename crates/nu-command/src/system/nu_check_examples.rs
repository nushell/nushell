use nu_engine::{command_prelude::*, eval_block, find_in_dirs_env, is_automatic_env_var};
use nu_protocol::{
    Config, DeclId, ModuleId, ast::Expr, debugger::WithoutDebug, engine::StateWorkingSet,
    format_cli_error, shell_error::generic::GenericError,
};
use nu_utils::escape_quote_string;
use std::{collections::HashSet, convert::Infallible, sync::Arc};

/// `nu-check examples`: runs a module's `@example`s that have a `--result` and reports whether
/// each output matches it.
#[derive(Clone)]
pub struct NuCheckExamples;

impl Command for NuCheckExamples {
    fn name(&self) -> &str {
        "nu-check examples"
    }

    fn signature(&self) -> Signature {
        Signature::build("nu-check examples")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .required(
                "module",
                SyntaxShape::String,
                "The module to check: a file, a directory or a module name, as `use` takes it.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Run a module's `@example`s that have a `--result` and compare each output with it."
    }

    fn extra_description(&self) -> &str {
        "Each example runs on its own copy of the engine, with the module imported both as `use module` and `use module *`, the default config settings and ANSI coloring off. Examples without a `--result` don't run.

Because of `use module *`, a command the module exports takes the place of any other command with the same name: if the module exports `length`, `length` in its examples runs the module's command.

Your config settings don't change the results, and the commands and environment changes an example makes don't reach your session. Examples still see the commands, aliases and environment variables you have defined, and they run in the current directory, so files they write and external commands they start are real.

Returns one row per example. The status is `pass` when the output equals the `--result`, `fail` when it doesn't, and `error` when the example fails to parse or run; `actual` then holds the error report. Line endings don't count: `\\r\\n` in a string compares equal to `\\n`, so a multi-line `--result` in a file with CRLF line endings still matches."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["test", "doctest", "example", "attribute"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let module: Spanned<String> = call.req(engine_state, stack, 0)?;
        let cwd = engine_state.cwd_as_string(Some(stack))?;

        // An existing path resolves against $env.FILE_PWD inside a script and against $env.PWD
        // otherwise. Anything else, such as `std/iter`, goes to `use` as written.
        let module_arg = match find_in_dirs_env(&module.item, engine_state, stack, None)? {
            Some(path) => path.to_string_lossy().into_owned(),
            None => module.item.clone(),
        };

        let mut engine = engine_state.clone();
        let config = Config {
            use_ansi_coloring: false.into(),
            ..Default::default()
        };
        // `$env.config` reads this variable, which goes on the examples' stack below.
        let config_value = config.clone().into_value(head);
        engine.set_config(config);
        // `use` resolves relative paths against the engine's PWD, which can lag behind the stack's.
        engine.add_env_var("PWD".into(), Value::string(cwd, head));

        // Both imports are parsed, but only `use module` runs: running `use module *` too would
        // run the module's `export-env` a second time. The glob import's constants don't need
        // it to run, since a constant that isn't on the stack is read from the engine.
        let quoted = escape_quote_string(&module_arg);
        let (import_block, module_id) = {
            let mut working_set = StateWorkingSet::new(&engine);
            let import = format!("use {quoted}");
            let block = nu_parser::parse(&mut working_set, None, import.as_bytes(), false);
            let module_id = imported_module_id(&block);
            let glob_import = format!("use {quoted} *");
            nu_parser::parse(&mut working_set, None, glob_import.as_bytes(), false);
            match (working_set.parse_errors.first(), module_id) {
                (None, Some(module_id)) => {
                    let delta = working_set.render();
                    engine.merge_delta(delta)?;
                    (block, module_id)
                }
                (Some(err), _) => {
                    let report =
                        format_cli_error(None, &working_set, err.one_line_diagnostic(), None);
                    let msg = err.one_line_diagnostic().to_string();
                    return Err(load_error(msg, Some(report), module.span));
                }
                (None, None) => return Err(load_error("not a module", None, module.span)),
            }
        };

        // Examples see the caller's environment, as the caller's next command would, except
        // for `$env.config` and the automatic variables: FILE_PWD and CURRENT_FILE describe the
        // caller's file, not the module, and the engine copy already has PWD. Running the import
        // applies the module's `export-env` on top.
        let mut module_stack = Stack::new().collect_value();
        module_stack.env_vars = stack.env_vars.clone();
        module_stack.env_hidden = stack.env_hidden.clone();
        module_stack.env_hide_history = stack.env_hide_history.clone();
        module_stack.active_overlays = stack.active_overlays.clone();
        for scope in &mut module_stack.env_vars {
            for env_vars in Arc::make_mut(scope).values_mut() {
                env_vars.retain(|name, _| !is_automatic_env_var(name.as_ref()));
            }
        }
        module_stack.add_env_var("config".into(), config_value);
        eval_block::<WithoutDebug>(
            &engine,
            &mut module_stack,
            &import_block,
            PipelineData::empty(),
        )
        .and_then(|data| data.body.drain())
        .map_err(|err| {
            let report = format_cli_error(
                Some(&module_stack),
                &StateWorkingSet::new(&engine),
                &err,
                None,
            );
            load_error(err.to_string(), Some(report), module.span)
        })?;

        let mut rows = Vec::new();
        for (command, decl_id) in module_commands(&engine, module_id) {
            for example in engine.get_decl(decl_id).examples() {
                let Some(expected) = example.result else {
                    continue;
                };
                engine_state.signals().check(&head)?;

                let (example_engine, outcome) =
                    run_example(&engine, &module_stack, example.example, head);
                let (status, actual) = match outcome {
                    Ok(actual)
                        if without_crlf(actual.clone()) == without_crlf(expected.clone()) =>
                    {
                        ("pass", actual)
                    }
                    Ok(actual) => ("fail", actual),
                    Err(report) => ("error", Value::string(report, head)),
                };
                rows.push(Value::record(
                    record! {
                        "command" => Value::string(&command, head),
                        "description" => Value::string(example.description, head),
                        "example" => Value::string(example.example, head),
                        "status" => Value::string(status, head),
                        "expected" => detach(expected, &example_engine, head),
                        "actual" => detach(actual, &example_engine, head),
                    },
                    head,
                ));
            }
        }

        Ok(Value::list(rows, head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Check the examples of a standard library module.",
                example: "nu-check examples std/iter",
                result: None,
            },
            Example {
                description: "Show only the examples of a module file that don't pass.",
                example: "nu-check examples mymodule.nu | where status != pass",
                result: None,
            },
        ]
    }
}

/// The error for a module that can't be loaded. The `report` of the underlying error goes into the
/// help: it was rendered against the engine copy, which holds the module's source, so it shows
/// where in the module the error is. The caller's engine doesn't have that source.
fn load_error(msg: impl Into<String>, report: Option<String>, span: Span) -> ShellError {
    let error = GenericError::new("Failed to load module", msg.into(), span);
    ShellError::Generic(match report {
        Some(report) => error.with_help(report),
        None => error,
    })
}

/// The module that the first `use` in `block` imports.
fn imported_module_id(block: &nu_protocol::ast::Block) -> Option<ModuleId> {
    let element = block.pipelines.first()?.elements.first()?;
    let Expr::Call(call) = &element.expr.expr else {
        return None;
    };
    match &call.get_parser_info("import_pattern")?.expr {
        Expr::ImportPattern(pattern) => pattern.head.id,
        _ => None,
    }
}

/// The commands a module exports, with the names `use module` gives them, including those of
/// its submodules. A command exported under several names is listed once.
fn module_commands(engine: &EngineState, module_id: ModuleId) -> Vec<(String, DeclId)> {
    let mut commands = Vec::new();
    let mut seen_decls = HashSet::new();
    let mut seen_modules = HashSet::new();
    let mut pending = vec![(module_id, String::new())];

    while let Some((module_id, prefix)) = pending.pop() {
        if !seen_modules.insert(module_id) {
            continue;
        }
        let module = engine.get_module(module_id);
        let name = format!("{prefix}{}", String::from_utf8_lossy(&module.name));

        let main = module.main.map(|decl_id| (name.clone(), decl_id));
        let decls = module.decls.iter().map(|(decl_name, decl_id)| {
            (
                format!("{name} {}", String::from_utf8_lossy(decl_name)),
                *decl_id,
            )
        });
        for (command, decl_id) in main.into_iter().chain(decls) {
            if seen_decls.insert(decl_id) {
                commands.push((command, decl_id));
            }
        }

        // Pushed in reverse so that submodules are visited in the order they were exported.
        for submodule_id in module.submodules.values().rev() {
            pending.push((*submodule_id, format!("{name} ")));
        }
    }

    commands
}

/// Parses and runs `source` on a copy of `engine`. Returns that copy, which holds the blocks the
/// output may refer to, and the output, or the rendered error report when parsing or running fails.
fn run_example(
    engine: &EngineState,
    module_stack: &Stack,
    source: &str,
    head: Span,
) -> (EngineState, Result<Value, String>) {
    let mut engine = engine.clone();
    let block = {
        let mut working_set = StateWorkingSet::new(&engine);
        let block = nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
        if let Some(err) = working_set.parse_errors.first() {
            let report = format_cli_error(None, &working_set, err.one_line_diagnostic(), None);
            return (engine, Err(report));
        }
        if let Some(err) = working_set.compile_errors.first() {
            let report = format_cli_error(None, &working_set, err, None);
            return (engine, Err(report));
        }
        let delta = working_set.render();
        if let Err(err) = engine.merge_delta(delta) {
            let report = format_cli_error(None, &StateWorkingSet::new(&engine), &err, None);
            return (engine, Err(report));
        }
        block
    };

    let mut stack = module_stack.clone();
    let output = eval_block::<WithoutDebug>(&engine, &mut stack, &block, PipelineData::empty())
        .and_then(|data| data.body.into_value(head))
        .and_then(|value| match value {
            Value::Error { error, .. } => Err(*error),
            value => Ok(value),
        })
        .map_err(|err| format_cli_error(Some(&stack), &StateWorkingSet::new(&engine), &err, None));
    (engine, output)
}

/// `value` with every `\r\n` in its strings replaced by `\n`. A `--result` string written across
/// several lines of a file with CRLF line endings holds `\r\n`, while commands print `\n`.
fn without_crlf(mut value: Value) -> Value {
    let Ok(()) = value.recurse_mut(&mut |value| -> Result<(), Infallible> {
        if let Value::String { val, .. } = value
            && val.contains("\r\n")
        {
            *val = val.replace("\r\n", "\n");
        }
        Ok(())
    });
    value
}

/// Makes a value from an example's engine copy safe to return: every span points at the call,
/// and closures, whose blocks exist only in that copy, become their source text.
fn detach(mut value: Value, engine: &EngineState, head: Span) -> Value {
    let Ok(()) = value.recurse_mut(&mut |value| -> Result<(), Infallible> {
        if let Value::Closure { val, .. } = value {
            let source = engine
                .get_block(val.block_id)
                .span
                .map(|span| String::from_utf8_lossy(engine.get_span_contents(span)).into_owned())
                .unwrap_or_default();
            *value = Value::string(source, head);
        }
        value.set_span(head);
        Ok(())
    });
    value
}
