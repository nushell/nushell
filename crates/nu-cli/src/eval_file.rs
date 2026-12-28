use crate::util::{eval_parsed_block_source, eval_source, print_pipeline, report_parse_warnings};
use log::{info, trace};
use nu_engine::{eval_block, exit::kill_jobs_and_exit};
use nu_parser::{is_parser_keyword, parse};
use nu_path::absolute_with;
use nu_protocol::{
    PipelineData, ShellError, Span, Value,
    ast::{Block, Expr, Traverse},
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
    report_error::report_compile_error,
    report_parse_error,
    shell_error::{generic::GenericError, io::*},
};
use std::{path::PathBuf, sync::Arc};

/// Entry point for evaluating a file.
///
/// If the file contains a main command, it is invoked with `args` and the pipeline data from `input`;
/// otherwise, the pipeline data is forwarded to the first command in the file, and `args` are ignored.
pub fn evaluate_file(
    path: String,
    args: &[String],
    engine_state: &mut EngineState,
    stack: &mut Stack,
    input: PipelineData,
) -> Result<(), ShellError> {
    let cwd = engine_state.cwd_as_string(Some(stack))?;

    let file_path = {
        match absolute_with(&path, cwd) {
            Ok(t) => Ok(t),
            Err(err) => Err(IoError::new_internal_with_path(
                err,
                "Invalid path",
                PathBuf::from(&path),
            )),
        }
    }?;

    let file_path_str = file_path
        .to_str()
        .ok_or_else(|| ShellError::NonUtf8Custom {
            msg: format!(
                "Input file name '{}' is not valid UTF8",
                file_path.to_string_lossy()
            ),
            // No call span available during file evaluation startup
            span: Span::unknown(),
        })?;

    let file = std::fs::read(&file_path).map_err(|err| {
        let cmdline = format!("nu {path} {}", args.join(" "));
        let mut working_set = StateWorkingSet::new(engine_state);
        let file_id = working_set.add_file("<commandline>", cmdline.as_bytes());
        let span = working_set
            .get_span_for_file(file_id)
            .subspan(3, path.len() + 3)
            .expect("<commandline> to contain script path");
        if let Err(err) = engine_state.merge_delta(working_set.render()) {
            err
        } else {
            IoError::new(err.not_found_as(NotFound::File), span, PathBuf::from(&path)).into()
        }
    })?;
    engine_state.file = Some(file_path.clone());

    let parent = file_path.parent().ok_or_else(|| {
        IoError::new_internal_with_path(
            ErrorKind::DirectoryNotFound,
            "The file path does not have a parent",
            file_path.clone(),
        )
    })?;

    // These env vars are set before parsing, so no source span is available
    stack.add_env_var(
        "FILE_PWD".to_string(),
        Value::string(parent.to_string_lossy(), Span::unknown()),
    );
    stack.add_env_var(
        "CURRENT_FILE".to_string(),
        Value::string(file_path.to_string_lossy(), Span::unknown()),
    );
    stack.add_env_var(
        "PROCESS_PATH".to_string(),
        Value::string(path, Span::unknown()),
    );

    let source_filename = file_path
        .file_name()
        .expect("internal error: missing filename");

    evaluate_script(
        &source_filename.to_string_lossy(),
        file_path_str,
        &file,
        args,
        engine_state,
        stack,
        input,
    )
}

/// Entry point for evaluating a script that was read from stdin.
///
/// It runs like a file without arguments, but there is no file that `FILE_PWD` or `CURRENT_FILE`
/// could name.
pub fn evaluate_stdin_script(
    script: &[u8],
    engine_state: &mut EngineState,
    stack: &mut Stack,
) -> Result<(), ShellError> {
    evaluate_script(
        "stdin",
        "<stdin>",
        script,
        &[],
        engine_state,
        stack,
        PipelineData::empty(),
    )
}

/// Evaluate the `contents` of a script, and its `main` command if there is one.
///
/// `script_name` replaces `main` in help and error messages. `source_name` is where the script
/// comes from, normally the path of the file.
fn evaluate_script(
    script_name: &str,
    source_name: &str,
    contents: &[u8],
    args: &[String],
    engine_state: &mut EngineState,
    stack: &mut Stack,
    input: PipelineData,
) -> Result<(), ShellError> {
    // we'll need the script name repeatedly; keep both String and bytes
    let script_name = script_name.to_string();
    let script_name_bytes = script_name.as_bytes().to_vec();

    let mut working_set = StateWorkingSet::new(engine_state);
    trace!("parsing file: {source_name}");
    let block = parse(&mut working_set, Some(source_name), contents, false);

    report_parse_warnings(None, &working_set);

    // If any parse errors were found, report the first error and exit.
    if let Some(err) = working_set.parse_errors.first() {
        report_parse_error(None, &working_set, err);
        kill_jobs_and_exit(engine_state, 1);
    }

    if let Some(err) = working_set.compile_errors.first() {
        report_compile_error(None, &working_set, err);
        kill_jobs_and_exit(engine_state, 1);
    }

    // Without `--stdin`, the script entry point receives no pipeline input. `$in` at the
    // top level (including in `main`) would otherwise silently evaluate to `nothing`.
    let in_without_stdin_span = if matches!(input, PipelineData::Empty) {
        let main_in_span = working_set
            .delta
            .blocks
            .iter()
            .filter(|block| {
                block.signature.name == "main" || block.signature.name.starts_with("main ")
            })
            .find_map(|block| top_level_in_span(&working_set, block));
        top_level_in_span(&working_set, &block).or(main_in_span)
    } else {
        None
    };

    // Look for blocks whose name is `main` or begins with `main `; if any are
    // found we:
    // 1. rewrite the signature to use the script's filename,
    // 2. remember that the file contained a `main` command, and
    // 3. later add an alias in the overlay so users can still call `main`.
    let mut file_has_main = false;
    for block in working_set.delta.blocks.iter_mut().map(Arc::make_mut) {
        if block.signature.name == "main" {
            file_has_main = true;
            block.signature.name = script_name.clone();
        } else if block.signature.name.starts_with("main ") {
            file_has_main = true;
            block.signature.name = script_name.clone() + " " + &block.signature.name[5..];
        }
    }

    // If we found a main declaration, alias the overlay entries so that
    // `script.nu` (and `script.nu foo`) resolve just like `main`.
    if file_has_main && let Some(overlay) = working_set.delta.last_overlay_mut() {
        // Collect new entries to avoid mutating while iterating.
        // For "main" → new_name is just the script filename.
        // For "main foo" → name[4..] is " foo" (space included), giving "script.nu foo".
        let mut new_decls = Vec::new();
        for (name, &decl_id) in &overlay.decls {
            if name == b"main" || name.starts_with(b"main ") {
                let mut new_name = script_name_bytes.clone();
                if name.len() > 4 {
                    new_name.extend_from_slice(&name[4..]);
                }
                new_decls.push((new_name, decl_id));
            }
        }
        for (n, id) in new_decls {
            overlay.decls.insert(n, id);
        }

        let mut new_predecls = Vec::new();
        for (name, &decl_id) in &overlay.predecls {
            if name == b"main" || name.starts_with(b"main ") {
                let mut new_name = script_name_bytes.clone();
                if name.len() > 4 {
                    new_name.extend_from_slice(&name[4..]);
                }
                new_predecls.push((new_name, decl_id));
            }
        }
        for (n, id) in new_predecls {
            overlay.predecls.insert(n, id);
        }
    }

    // Merge the changes into the engine state.
    engine_state.merge_delta(working_set.delta)?;

    // Report after merging so the diagnostic can resolve spans in the script's source file.
    if let Some(span) = in_without_stdin_span {
        return Err(ShellError::Generic(
            GenericError::new(
                "`$in` requires input",
                "The script uses `$in`, but no input was provided.",
                span,
            )
            .with_code("nu::shell::in_without_stdin")
            .with_help(
                "Pass `--stdin` to read pipeline input into the script, for example \
                 `... | nu --stdin script.nu`. For shebang scripts, use \
                 `#!/usr/bin/env -S nu --stdin`.",
            ),
        ));
    }

    // Check if the file contains a main command.  We use the script name instead
    // of the literal `main` because the delta (above) may have rewritten the
    // declaration and added an alias.
    let exit_code = if file_has_main && engine_state.find_decl(&script_name_bytes, &[]).is_some() {
        // Evaluate the file, but don't run main yet.
        let pipeline =
            match eval_block::<WithoutDebug>(engine_state, stack, &block, PipelineData::empty()) {
                Ok(data) if data.early_return => {
                    // Allow early return before main is run.
                    return Ok(());
                }
                Ok(data) => data.body,
                Err(err) => return Err(err),
            };

        // Print the pipeline output of the last command of the file.
        print_pipeline(engine_state, stack, pipeline, true)?;

        // Invoke the main command with arguments. The block's signature was already rewritten to
        // the script filename above, so help messages show the `script.nu`-qualified name.
        // The CLI parser has already escaped script arguments via `args_to_script`, so we must not
        // escape them again here or we would double-quote values like `"arg 2"`.
        let command_line = main_command_line(engine_state, &script_name, args);
        eval_source(
            engine_state,
            stack,
            command_line.as_bytes(),
            "<commandline>",
            input,
            true,
        )
    } else {
        // Evaluate the already-parsed block instead of re-parsing through
        // eval_source. Re-parsing can return stale `source` blocks whose
        // VarIds no longer match re-declared `let`/`mut` variables.
        // See https://github.com/nushell/nushell/issues/18515
        eval_parsed_block_source(engine_state, stack, &block, source_name, input, true)
    };

    if exit_code != 0 {
        kill_jobs_and_exit(engine_state, exit_code);
    }

    info!("evaluate {}:{}:{}", file!(), line!(), column!());

    Ok(())
}

/// Returns the command line that calls the script's `main` with `args`.
///
/// `main` is called by the script's name when that resolves to the script's own commands, so
/// errors about the arguments (like a missing positional) show `script.nu` instead of `main`.
/// Otherwise (a parser keyword such as `for`, a name the parser doesn't read as a command, such
/// as `10kb` or `it's`, a name that stops the call early, such as `main;x`, or a helper named
/// after the script) the call keeps using `main`.
fn main_command_line(engine_state: &EngineState, script_name: &str, args: &[String]) -> String {
    let args = args.join(" ");
    let main_call = format!("main {args}");

    // Parsing a call to a parser keyword runs its keyword parser, which can panic or report
    // errors for arguments that were meant for `main`.
    if is_parser_keyword(script_name.as_bytes()) {
        return main_call;
    }

    let script_call = format!("{script_name} {args}");
    let mut working_set = StateWorkingSet::new(engine_state);
    let block = parse(&mut working_set, None, script_call.as_bytes(), false);
    let calls_script = match block.pipelines.first().and_then(|p| p.elements.first()) {
        Some(element) => match &element.expr.expr {
            // The call has to name the whole script (plus any subcommand words) and resolve to
            // `main` with the same subcommand words. A helper named after the script keeps its own
            // decl name, and a name like `main;...` stops the call at `main`, so neither passes.
            Expr::Call(call) => {
                let head = working_set.get_span_contents(call.head);
                let decl_name = working_set.get_decl(call.decl_id).name().as_bytes();
                head.strip_prefix(script_name.as_bytes())
                    .is_some_and(|sub| decl_name.strip_prefix(b"main") == Some(sub))
            }
            _ => false,
        },
        None => false,
    };

    if calls_script { script_call } else { main_call }
}

/// Returns the span of `$in` when `block` reads the input it was called with at the top level.
///
/// When a block uses `$in` as its own input, the parser wraps the whole block in a single
/// `Collect` expression around a subexpression. A `$in` fed by an earlier command in the same
/// pipeline is wrapped per pipeline element instead, so it is not matched here.
fn top_level_in_span(working_set: &StateWorkingSet, block: &Block) -> Option<Span> {
    let [pipeline] = block.pipelines.as_slice() else {
        return None;
    };
    let [element] = pipeline.elements.as_slice() else {
        return None;
    };
    let Expr::Collect(var_id, inner) = &element.expr.expr else {
        return None;
    };
    if !matches!(&inner.expr, Expr::Subexpression(_)) {
        return None;
    }

    // `$in` in an alias definition is evaluated when the alias is invoked, not as the
    // script's entry input, so ignore variables inside `alias` call arguments.
    let mut alias_spans = Vec::new();
    inner.flat_map(
        working_set,
        &|expr| match &expr.expr {
            Expr::Call(call) if working_set.get_decl(call.decl_id).name() == "alias" => {
                vec![expr.span]
            }
            _ => vec![],
        },
        &mut alias_spans,
    );
    let mut var_spans = Vec::new();
    inner.flat_map(
        working_set,
        &|expr| match &expr.expr {
            Expr::Var(id) if id == var_id => vec![expr.span],
            _ => vec![],
        },
        &mut var_spans,
    );
    if var_spans.is_empty() {
        Some(element.expr.span)
    } else {
        var_spans
            .into_iter()
            .find(|span| !alias_spans.iter().any(|alias| alias.contains_span(*span)))
    }
}

#[cfg(test)]
mod tests {

    use nu_test_support::playground::Playground;
    use nu_test_support::prelude::*;
    use rstest::rstest;

    #[test]
    #[deps(NU)]
    fn evaluate_file_writes_binary_output_as_raw_bytes(playground: Playground) -> Result {
        playground.file(
            "main.nu",
            r#"def main []: nothing -> binary { "hello" | into binary }"#,
        )?;
        playground.file("top_level.nu", r#""hello" | into binary"#)?;
        playground.file(
            "stream.nu",
            "def main [] { [0x[68 65] 0x[6c 6c 6f]] | bytes collect }",
        )?;

        test()
            .cwd(playground.path())
            .run("nu main.nu | decode")
            .expect_value_eq("hello")?;
        test()
            .cwd(playground.path())
            .run("nu top_level.nu | decode")
            .expect_value_eq("hello")?;
        test()
            .cwd(playground.path())
            .run("nu stream.nu | decode")
            .expect_value_eq("hello")
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_arg_with_various_characters_escape_properly(playground: Playground) -> Result {
        playground.file("test.nu", "def main [...args: string] { $args | to json }")?;

        let args = r#"a "" b "c\nd" "e f" ] "[" "}" "{" "\"" '"'"#;
        let expected = ["a", "", "b", "c\nd", "e f", "]", "[", "}", "{", "\"", "\""];

        test()
            .cwd(playground.path())
            .run(format!("nu test.nu {args} | from json"))
            .expect_value_eq(expected)
    }

    #[test]
    #[deps(NU)]
    fn script_in_without_stdin_reports_helpful_error(playground: Playground) -> Result {
        playground.file("top_level.nu", "let eml = $in\nprint $eml")?;
        playground.file("with_main.nu", "def main [] { $in | print }")?;
        playground.file("piped.nu", "'hello' | print $in")?;
        playground.file(
            "alias.nu",
            r#"alias e = if ($in == 1) { "one" }; 2 | e else { 1 | e }"#,
        )?;

        for script in ["top_level.nu", "with_main.nu"] {
            test()
                .cwd(playground.path())
                .run(format!("nu {script} | complete | get exit_code"))
                .expect_value_eq(1)?;

            let stderr: String = test()
                .cwd(playground.path())
                .run(format!("nu {script} | complete | get stderr"))?;
            assert!(stderr.contains("`$in` requires input"), "{stderr}");
            assert!(stderr.contains("--stdin"), "{stderr}");
            assert!(!stderr.contains("Failed to read contents"), "{stderr}");
        }

        // `$in` reading from a pipeline inside the script does not need `--stdin`.
        test()
            .cwd(playground.path())
            .run("nu piped.nu | str trim")
            .expect_value_eq("hello")?;

        // `$in` inside an alias body takes the alias's pipeline input, not the script's.
        test()
            .cwd(playground.path())
            .run("nu alias.nu | str trim")
            .expect_value_eq("one")
    }

    #[test]
    #[deps(NU)]
    fn script_in_with_stdin_reads_input(playground: Playground) -> Result {
        playground.file("top_level.nu", "let eml = $in\nprint $eml")?;
        playground.file("with_main.nu", "def main [] { $in | print }")?;

        for script in ["top_level.nu", "with_main.nu"] {
            test()
                .cwd(playground.path())
                .run(format!("'hello' | nu --stdin {script} | str trim"))
                .expect_value_eq("hello")?;
        }

        Ok(())
    }

    #[rstest]
    #[case::validate_main("", Some("main"))]
    #[case::validate_arg("arg", Some("arg-arg"))]
    #[case::validate_module("entrypoint")]
    #[case::validate_shadowed("shadowed")]
    #[case::validate_submodule("submodule")]
    #[case::validate_export_use("version")]
    #[nu_test_support::test]
    #[deps(NU)]
    fn evaluate_file_with_main_module(
        #[case] command: &str,
        #[case(default)] result: Option<&str>,
        #[ignore] playground: Playground,
    ) -> Result {
        playground.file(
            "test.nu",
            indoc::indoc! {r#"
                def main [arg?: string] {
                    if ($arg | is-empty) { "main" } else { $"arg-($arg)" }
                }

                module main {
                    module submodule {
                        export def main [] {
                            "submodule"
                        }
                    }
                    export use submodule
                    export def entrypoint [] {
                        "entrypoint"
                    }
                    export def shadowed [] {
                        "not shadowed"
                    }
                    export use version.nu
                }

                def "main entrypoint" [] {
                    "not entrypoint"
                }

                def "main version" [] {
                    "not version"
                }

                use main
                def "main shadowed" [] {
                    "shadowed"
                }
            "#},
        )?;

        playground.file("version.nu", r#"export def main [] { "version" }"#)?;

        test()
            .cwd(playground.path())
            .run(format!("nu test.nu {command}"))
            .expect_value_eq(result.unwrap_or(command))
    }
}
