use crate::util::{eval_parsed_block_source, eval_source, print_pipeline, report_parse_warnings};
use log::{info, trace};
use nu_engine::{eval_block, exit::kill_jobs_and_exit, get_full_help};
use nu_parser::{is_parser_keyword, parse, unquote_data};
use nu_path::absolute_with;
use nu_protocol::{
    IntoPipelineData, LabeledError, PipelineData, ShellError, Signature, Span, Value,
    ast::{Block, Expr},
    debugger::WithoutDebug,
    did_you_mean,
    engine::{Call, Command, CommandType, EngineState, Stack, StateWorkingSet},
    report_error::report_compile_error,
    report_parse_error,
    shell_error::io::*,
};
use std::{fmt::Write, path::PathBuf, sync::Arc};

/// Entry point for evaluating a file.
///
/// If the file contains a `main` command (or `main <subcommand>` commands), it is invoked with
/// `args` and the pipeline data from `input`; otherwise, the pipeline data is forwarded to the
/// first command in the file, and `args` are ignored.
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

    // Look for top-level `main` and `main <subcommand>` declarations in the script's delta
    // overlays; for any found we:
    // 1. alias them under the script's filename so `script.nu` / `script.nu <subcommand>` resolve
    //    just like `main`,
    // 2. rewrite their block signatures to use the script's filename in help and error messages,
    //    and
    // 3. check which ones remain visible after merging the delta.
    let mut aliased_main_decls = Vec::new();
    if let Some(scope_frame) = working_set.delta.scope.last_mut() {
        for (_, overlay) in &mut scope_frame.overlays {
            // Collect new entries to avoid mutating while iterating.
            let mut new_decls = Vec::new();
            for (name, &decl_id) in &overlay.decls {
                if let Some(new_name) = alias_main_name(name, &script_name_bytes) {
                    aliased_main_decls.push((name.clone(), new_name.clone(), decl_id));
                    new_decls.push((new_name, decl_id));
                }
            }
            for (n, id) in new_decls {
                overlay.decls.insert(n, id);
            }

            let mut new_predecls = Vec::new();
            for (name, &decl_id) in &overlay.predecls {
                if let Some(new_name) = alias_main_name(name, &script_name_bytes) {
                    new_predecls.push((new_name, decl_id));
                }
            }
            for (n, id) in new_predecls {
                overlay.predecls.insert(n, id);
            }
        }
    }

    let num_permanent_blocks = working_set.permanent_state.num_blocks();
    let block_renames: Vec<_> = aliased_main_decls
        .iter()
        .filter_map(|(_, new_name, decl_id)| {
            let block_id = working_set.get_decl(*decl_id).block_id()?;
            let delta_idx = block_id.get().checked_sub(num_permanent_blocks)?;
            Some((delta_idx, String::from_utf8_lossy(new_name).into_owned()))
        })
        .collect();
    for (delta_idx, new_name) in block_renames {
        if let Some(block) = working_set.delta.blocks.get_mut(delta_idx) {
            Arc::make_mut(block).signature.name = new_name;
        }
    }

    // Merge the changes into the engine state.
    engine_state.merge_delta(working_set.delta)?;

    // Determine which `main` and `main <subcommand>` declarations from this file remain active
    // and visible in the merged engine state (excluding hidden decls or inactive overlays).
    let mut has_bare_main = false;
    let mut main_subcommands = Vec::new();
    for (orig_name, _, decl_id) in &aliased_main_decls {
        if engine_state.find_decl(orig_name, &[]) != Some(*decl_id) {
            continue;
        }
        if orig_name.as_slice() == b"main" {
            has_bare_main = true;
        } else if let Some(sub) = orig_name.strip_prefix(b"main ")
            && let Ok(sub) = std::str::from_utf8(sub)
            && !sub.trim().is_empty()
        {
            main_subcommands.push(sub.to_string());
        }
    }
    main_subcommands.sort();
    main_subcommands.dedup();

    enum MainAction {
        InvokeMain,
        ShowHelp(String),
    }

    let main_action = if has_bare_main {
        Some(MainAction::InvokeMain)
    } else if !main_subcommands.is_empty() {
        if matches_main_subcommand(&main_subcommands, args) {
            Some(MainAction::InvokeMain)
        } else if let Some(help_target) =
            main_subcommand_help_target(&script_name, &main_subcommands, args)
        {
            Some(MainAction::ShowHelp(help_target))
        } else if args.is_empty() {
            if block_is_declarations_only(&block, engine_state) {
                return Err(missing_subcommand_error(
                    engine_state,
                    &script_name,
                    None,
                    &main_subcommands,
                ));
            }
            None
        } else {
            let group = args.join(" ");
            let group_prefix = format!("{group} ");
            let group_subcommands: Vec<String> = main_subcommands
                .iter()
                .filter(|sub| sub.starts_with(&group_prefix))
                .cloned()
                .collect();
            if !group_subcommands.is_empty() {
                return Err(missing_subcommand_error(
                    engine_state,
                    &script_name,
                    Some(&group),
                    &group_subcommands,
                ));
            }
            return Err(unknown_subcommand_error(
                engine_state,
                &script_name,
                args,
                &main_subcommands,
            ));
        }
    } else {
        None
    };

    let exit_code = if let Some(action) = main_action {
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

        match action {
            MainAction::InvokeMain => {
                // Invoke the main command with arguments. The block's signature was already
                // rewritten to the script filename above, so help messages show the
                // `script.nu`-qualified name.
                // The CLI parser has already escaped script arguments via `args_to_script`, so we
                // must not escape them again here or we would double-quote values like `"arg 2"`.
                let command_line = main_command_line(engine_state, &script_name, args);
                eval_source(
                    engine_state,
                    stack,
                    command_line.as_bytes(),
                    "<commandline>",
                    input,
                    true,
                )
            }
            MainAction::ShowHelp(help_target) => {
                let help_cmd = ScriptMainHelp { name: help_target };
                let help = get_full_help(&help_cmd, engine_state, stack, Span::unknown());
                print_pipeline(
                    engine_state,
                    stack,
                    Value::string(help, Span::unknown()).into_pipeline_data(),
                    false,
                )?;
                0
            }
        }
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

/// Maps `main` to `script_name` and `main <subcommand>` to `<script_name> <subcommand>`.
fn alias_main_name(name: &[u8], script_name_bytes: &[u8]) -> Option<Vec<u8>> {
    let suffix = name.strip_prefix(b"main")?;
    if !suffix.is_empty() && !suffix.starts_with(b" ") {
        return None;
    }
    let mut new_name = Vec::with_capacity(script_name_bytes.len() + suffix.len());
    new_name.extend_from_slice(script_name_bytes);
    new_name.extend_from_slice(suffix);
    Some(new_name)
}

/// Returns whether `args` starts with one of the script's visible `main` subcommands
/// (`main_subcommands` must be sorted).
fn matches_main_subcommand(main_subcommands: &[String], args: &[String]) -> bool {
    let Some(max_len) = main_subcommands.iter().map(String::len).max() else {
        return false;
    };

    let mut candidate = String::new();
    for arg in args {
        if !candidate.is_empty() {
            candidate.push(' ');
        }
        candidate.push_str(arg);
        if candidate.len() > max_len {
            break;
        }
        if main_subcommands.binary_search(&candidate).is_ok() {
            return true;
        }
    }
    false
}

/// Returns the help target (`script.nu` or `script.nu <group>`) when `args` asks for `--help`/`-h`
/// on a script (or subcommand group) that defines only `main <subcommand>` commands.
fn main_subcommand_help_target(
    script_name: &str,
    main_subcommands: &[String],
    args: &[String],
) -> Option<String> {
    let is_help_flag = |arg: &str| arg == "--help" || arg == "-h";
    if args.first().map(String::as_str).is_some_and(is_help_flag) {
        return Some(script_name.to_string());
    }
    if let Some((last, prefix_args)) = args.split_last()
        && is_help_flag(last)
        && !prefix_args.is_empty()
    {
        let group = prefix_args.join(" ");
        let group_prefix = format!("{group} ");
        if main_subcommands
            .iter()
            .any(|sub| sub.starts_with(&group_prefix))
        {
            return Some(format!("{script_name} {group}"));
        }
    }
    None
}

/// Returns whether `block` contains only declarations/imports (such as `def`, `alias`, `const`,
/// `extern`, `module`, `type`, `use`) and no top-level executable code.
fn block_is_declarations_only(block: &Block, engine_state: &EngineState) -> bool {
    block.pipelines.iter().all(|pipeline| {
        if pipeline.elements.is_empty() {
            return true;
        }
        let [element] = pipeline.elements.as_slice() else {
            return false;
        };
        if element.redirection.is_some() {
            return false;
        }
        let mut expr = &element.expr;
        while let Expr::AttributeBlock(attr_block) = &expr.expr {
            expr = attr_block.item.as_ref();
        }
        match &expr.expr {
            Expr::Nothing => true,
            Expr::Call(call) => {
                if call.named_iter().any(|(name, _, _)| name.item == "help") {
                    return false;
                }
                let decl = engine_state.get_decl(call.decl_id);
                decl.is_keyword()
                    && matches!(
                        decl.name(),
                        "def"
                            | "export def"
                            | "extern"
                            | "export extern"
                            | "alias"
                            | "export alias"
                            | "const"
                            | "export const"
                            | "type"
                            | "export type"
                            | "module"
                            | "export module"
                            | "use"
                            | "export use"
                    )
            }
            _ => false,
        }
    })
}

fn format_available_subcommands(
    script_name: &str,
    help_target: &str,
    subcommands: &[String],
    suggestion: Option<&str>,
) -> String {
    let mut help = String::new();
    if let Some(suggestion) = suggestion {
        let _ = writeln!(help, "Did you mean `{script_name} {suggestion}`?");
    }
    help.push_str("Available subcommands:\n");
    for sub in subcommands {
        let _ = writeln!(help, "  {script_name} {sub}");
    }
    let _ = write!(help, "Run `{help_target} --help` for more information.");
    help
}

fn missing_subcommand_error(
    engine_state: &mut EngineState,
    script_name: &str,
    group: Option<&str>,
    subcommands: &[String],
) -> ShellError {
    let target = match group {
        Some(group) => format!("{script_name} {group}"),
        None => script_name.to_string(),
    };
    let mut working_set = StateWorkingSet::new(engine_state);
    let file_id = working_set.add_file("<commandline>", target.as_bytes());
    let span = working_set.get_span_for_file(file_id);
    let merged = engine_state.merge_delta(working_set.render()).is_ok();

    let mut err = LabeledError::new(format!("Missing subcommand for `{target}`")).with_help(
        format_available_subcommands(script_name, &target, subcommands, None),
    );
    if merged {
        err = err.with_label("requires a subcommand", span);
    }
    err.into()
}

fn unknown_subcommand_error(
    engine_state: &mut EngineState,
    script_name: &str,
    args: &[String],
    subcommands: &[String],
) -> ShellError {
    // Walk valid subcommand group prefixes so `nu script.nu db nope` points at `db nope`
    // while `nu script.nu nope --flag` points at `nope`.
    let mut bad_end_idx = 0;
    let mut prefix = String::new();
    for (idx, arg) in args.iter().enumerate() {
        bad_end_idx = idx;
        if !prefix.is_empty() {
            prefix.push(' ');
        }
        prefix.push_str(arg);
        let group_prefix = format!("{prefix} ");
        if !subcommands.iter().any(|sub| sub.starts_with(&group_prefix)) {
            break;
        }
    }
    let unknown_sub = args.get(..=bad_end_idx).unwrap_or_default().join(" ");
    let cmdline = format!("{script_name} {}", args.join(" "));
    let mut working_set = StateWorkingSet::new(engine_state);
    let file_id = working_set.add_file("<commandline>", cmdline.as_bytes());
    let arg_start = script_name.len() + 1;
    let span = working_set
        .get_span_for_file(file_id)
        .subspan(arg_start, arg_start + unknown_sub.len());
    let merged = engine_state.merge_delta(working_set.render()).is_ok();

    let suggestion = did_you_mean(subcommands, &unknown_sub);
    let mut err = LabeledError::new(format!(
        "Unknown subcommand `{unknown_sub}` for `{script_name}`"
    ))
    .with_help(format_available_subcommands(
        script_name,
        script_name,
        subcommands,
        suggestion.as_deref(),
    ));
    if merged && let Some(span) = span {
        err = err.with_label("unknown subcommand", span);
    }
    err.into()
}

/// Synthetic parent command used to render `--help` output for scripts that define
/// `main <subcommand>` commands without a bare `main` command.
#[derive(Clone)]
struct ScriptMainHelp {
    name: String,
}

impl Command for ScriptMainHelp {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> Signature {
        Signature::build(&self.name)
    }

    fn description(&self) -> &str {
        "You must use one of the following subcommands."
    }

    fn command_type(&self) -> CommandType {
        CommandType::Custom
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        _call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::empty())
    }
}

/// Returns whether `command_line` starts with a parser keyword (single-word like `for` or
/// two-word like `plugin use`), whose keyword parser would intercept a call starting with it.
fn starts_with_parser_keyword(command_line: &str) -> bool {
    let mut words = command_line.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if is_parser_keyword(first.as_bytes()) {
        return true;
    }
    words
        .next()
        .is_some_and(|second| is_parser_keyword(format!("{first} {second}").as_bytes()))
}

/// Returns the command line that calls the script's `main` (or `main <subcommand>`) with `args`.
///
/// `main` is called by the script's name when that resolves to the script's own commands, so
/// errors about the arguments (like a missing positional) show `script.nu` instead of `main`.
/// Otherwise (a parser keyword such as `for` or `plugin use`, a name the parser doesn't read as a
/// command, such as `10kb` or `it's`, a name that stops the call early, such as `main;x`, or a
/// helper named after the script) the call keeps using `main`.
fn main_command_line(engine_state: &EngineState, script_name: &str, args: &[String]) -> String {
    let args = args.join(" ");
    let main_call = format!("main {args}");
    let script_call = format!("{script_name} {args}");

    // Parsing a call to a parser keyword (including two-word keywords formed across script name
    // and subcommand, like `plugin` + `use`) runs its keyword parser, which can panic or report
    // errors for arguments that were meant for `main`. Names containing parser delimiters,
    // quotes, comments, or variables can never parse as a single unquoted command head either.
    if script_name.contains([
        ';', '|', '#', '\n', '\r', '\'', '"', '`', '$', '(', ')', '[', ']', '{', '}',
    ]) || starts_with_parser_keyword(&script_call)
    {
        return unquote_data(&mut StateWorkingSet::new(engine_state), main_call);
    }

    let mut working_set = StateWorkingSet::new(engine_state);
    let block = parse(&mut working_set, None, script_call.as_bytes(), false);
    let calls_script = match block.pipelines.as_slice() {
        [pipeline] => match pipeline.elements.as_slice() {
            [element] => match &element.expr.expr {
                // The call has to name the whole script (plus any subcommand words), resolve to a
                // non-keyword declaration, and match `main` with the same subcommand words. A
                // helper named after the script has no matching `main` declaration, and a name
                // like `main;...` stops the call at `main`, so neither passes.
                Expr::Call(call) if !working_set.get_decl(call.decl_id).is_keyword() => {
                    let head = working_set.get_span_contents(call.head);
                    head.strip_prefix(script_name.as_bytes())
                        .filter(|sub| sub.is_empty() || sub.starts_with(b" "))
                        .is_some_and(|sub| {
                            let mut main_name = Vec::with_capacity(4 + sub.len());
                            main_name.extend_from_slice(b"main");
                            main_name.extend_from_slice(sub);
                            working_set
                                .find_decl(head)
                                .is_some_and(|id| working_set.find_decl(&main_name) == Some(id))
                        })
                }
                _ => false,
            },
            _ => false,
        },
        _ => false,
    };

    let call = if calls_script { script_call } else { main_call };
    unquote_data(&mut working_set, call)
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

    #[test]
    #[deps(NU)]
    fn evaluate_file_main_subcommand_without_main(playground: Playground) -> Result {
        playground.file(
            "script.nu",
            indoc::indoc! {r#"
                def "main someSubcommand" [] {
                    print "Sub command ran"
                }

                def "main greet" [name: string, --loud, --tags: list<string>] {
                    let tag_str = ($tags | default [] | str join ",")
                    let msg = $"hello ($name) ($tag_str)" | str trim
                    if $loud { $msg | str uppercase } else { $msg }
                }

                def "main shout" [] {
                    $in | str uppercase
                }
            "#},
        )?;

        let result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu someSubcommand | complete")?;
        assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
        assert_eq!(result.stdout, "Sub command ran\n");
        assert!(result.stderr.is_empty());

        let result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu greet alice --loud --tags '[a, b]' | complete")?;
        assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
        assert_eq!(result.stdout.trim(), "HELLO ALICE A,B");
        assert!(result.stderr.is_empty());

        let result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu greet | complete")?;
        assert_eq!(result.exit_code, 1);
        assert_contains("script.nu greet", &result.stderr);
        assert_contains_not("main", &result.stderr);

        test()
            .cwd(playground.path())
            .run(r#""hello" | nu --stdin script.nu shout | str trim"#)
            .expect_value_eq("HELLO")
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_multi_word_main_subcommands_without_main(playground: Playground) -> Result {
        playground.file(
            "script.nu",
            indoc::indoc! {r#"
                def "main foo bar" [x: int] {
                    $x + 100
                }

                def "main foo baz" [] {
                    "baz"
                }
            "#},
        )?;

        test()
            .cwd(playground.path())
            .run("nu script.nu foo bar 5 | str trim")
            .expect_value_eq("105")?;
        test()
            .cwd(playground.path())
            .run("nu script.nu foo baz | str trim")
            .expect_value_eq("baz")?;

        let help_result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu foo --help | complete")?;
        assert_eq!(help_result.exit_code, 0, "stderr: {}", help_result.stderr);
        assert_contains("script.nu foo bar", &help_result.stdout);
        assert_contains("script.nu foo baz", &help_result.stdout);

        let missing_result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu foo | complete")?;
        assert_eq!(missing_result.exit_code, 1);
        assert_contains("Missing subcommand", &missing_result.stderr);
        assert_contains("script.nu foo bar", &missing_result.stderr);
        assert_contains("script.nu foo baz", &missing_result.stderr);

        let unknown_result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu foo nope | complete")?;
        assert_eq!(unknown_result.exit_code, 1);
        assert_contains("Unknown subcommand", &unknown_result.stderr);
        assert_contains("foo nope", &unknown_result.stderr);
        assert_contains("script.nu foo bar", &unknown_result.stderr);

        // When both a shorter and longer subcommand exist, longest match wins.
        playground.file(
            "nested.nu",
            indoc::indoc! {r#"
                def "main foo" [] { "foo" }
                def "main foo bar" [x: int] { $x + 1 }
            "#},
        )?;
        test()
            .cwd(playground.path())
            .run("nu nested.nu foo | str trim")
            .expect_value_eq("foo")?;
        test()
            .cwd(playground.path())
            .run("nu nested.nu foo bar 5 | str trim")
            .expect_value_eq("6")
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_module_exported_main_subcommands_without_main(
        playground: Playground,
    ) -> Result {
        playground.file(
            "script.nu",
            indoc::indoc! {r#"
                module main {
                    export def foo [x: int] {
                        $x * 2
                    }

                    export def "bar baz" [] {
                        "bar baz"
                    }
                }

                use main
            "#},
        )?;

        test()
            .cwd(playground.path())
            .run("nu script.nu foo 21 | str trim")
            .expect_value_eq("42")?;
        test()
            .cwd(playground.path())
            .run("nu script.nu bar baz | str trim")
            .expect_value_eq("bar baz")?;

        let missing_arg: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu foo | complete")?;
        assert_eq!(missing_arg.exit_code, 1);
        assert_contains("script.nu foo", &missing_arg.stderr);

        let help_result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu --help | complete")?;
        assert_eq!(help_result.exit_code, 0, "stderr: {}", help_result.stderr);
        assert_contains("script.nu foo", &help_result.stdout);
        assert_contains("script.nu bar baz", &help_result.stdout);

        let no_args: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu | complete")?;
        assert_eq!(no_args.exit_code, 1);
        assert_contains("Missing subcommand", &no_args.stderr);
        assert_contains("script.nu foo", &no_args.stderr);
        assert_contains("script.nu bar baz", &no_args.stderr);

        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_unimported_module_main_subcommand_does_not_dispatch(
        playground: Playground,
    ) -> Result {
        playground.file(
            "private.nu",
            indoc::indoc! {r#"
                module helper {
                    def "main foo" [] {
                        print "should not run"
                    }
                }
                print "top level"
            "#},
        )?;
        playground.file(
            "exported.nu",
            indoc::indoc! {r#"
                module helper {
                    export def "main foo" [] {
                        print "should not run"
                    }
                }
                print "top level"
            "#},
        )?;
        playground.file(
            "hidden.nu",
            indoc::indoc! {r#"
                def "main foo" [] {
                    print "should not run"
                }
                hide "main foo"
                print "top level"
            "#},
        )?;

        for script in ["private.nu", "exported.nu", "hidden.nu"] {
            let result: CompleteResult = test()
                .cwd(playground.path())
                .run(format!("nu {script} foo | complete"))?;
            assert_eq!(result.exit_code, 0, "{script} stderr: {}", result.stderr);
            assert_eq!(result.stdout, "top level\n", "{script} stdout");
            assert!(result.stderr.is_empty(), "{script} stderr");
        }

        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_main_subcommands_only_help(playground: Playground) -> Result {
        playground.file(
            "script.nu",
            indoc::indoc! {r#"
                # Build the project
                def "main build" [] {}

                # Run tests
                def "main test" [] {}
            "#},
        )?;

        for flag in ["--help", "-h"] {
            let result: CompleteResult = test()
                .cwd(playground.path())
                .run(format!("nu script.nu {flag} | complete"))?;
            assert_eq!(result.exit_code, 0, "{flag} stderr: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{flag} stderr");
            assert_contains("> script.nu", &result.stdout);
            assert_eq!(
                result.stdout.matches("script.nu build").count(),
                1,
                "{flag} stdout:\n{}",
                result.stdout
            );
            assert_contains("Build the project", &result.stdout);
            assert_contains("script.nu test", &result.stdout);
            assert_contains("Run tests", &result.stdout);
            assert_contains_not("main build", &result.stdout);
        }

        let sub_help: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu build --help | complete")?;
        assert_eq!(sub_help.exit_code, 0, "stderr: {}", sub_help.stderr);
        assert_contains("> script.nu build", &sub_help.stdout);
        assert_contains_not("> main build", &sub_help.stdout);

        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_main_subcommands_no_args_and_unknown_subcommand(
        playground: Playground,
    ) -> Result {
        playground.file(
            "script.nu",
            indoc::indoc! {r#"
                const MSG = "hi"
                def "main build" [] { print $MSG }
                def "main test" [] { print "ok" }
            "#},
        )?;

        let no_args: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu | complete")?;
        assert_eq!(no_args.exit_code, 1);
        assert_contains("Missing subcommand", &no_args.stderr);
        assert_contains("script.nu build", &no_args.stderr);
        assert_contains("script.nu test", &no_args.stderr);
        assert_contains_not(".rs", &no_args.stderr);

        let unknown: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu nonexistent | complete")?;
        assert_eq!(unknown.exit_code, 1);
        assert_contains("Unknown subcommand", &unknown.stderr);
        assert_contains("nonexistent", &unknown.stderr);
        assert_contains("script.nu build", &unknown.stderr);
        assert_contains("script.nu test", &unknown.stderr);
        assert_contains_not(".rs", &unknown.stderr);

        let typo: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu buildx | complete")?;
        assert_eq!(typo.exit_code, 1);
        assert_contains("Did you mean", &typo.stderr);
        assert_contains("script.nu build", &typo.stderr);

        let unknown_help: CompleteResult = test()
            .cwd(playground.path())
            .run("nu script.nu nonexistent --help | complete")?;
        assert_eq!(unknown_help.exit_code, 1);
        assert_contains("Unknown subcommand", &unknown_help.stderr);

        // Top-level executable code still runs when invoked with no arguments.
        playground.file(
            "top_level.nu",
            indoc::indoc! {r#"
                print "top level ran"
                def "main sub" [] {
                    print "sub ran"
                }
            "#},
        )?;

        let top_only: CompleteResult = test()
            .cwd(playground.path())
            .run("nu top_level.nu | complete")?;
        assert_eq!(top_only.exit_code, 0, "stderr: {}", top_only.stderr);
        assert_eq!(top_only.stdout, "top level ran\n");
        assert!(top_only.stderr.is_empty());

        let top_and_sub: CompleteResult = test()
            .cwd(playground.path())
            .run("nu top_level.nu sub | complete")?;
        assert_eq!(top_and_sub.exit_code, 0, "stderr: {}", top_and_sub.stderr);
        assert_eq!(top_and_sub.stdout, "top level ran\nsub ran\n");
        assert!(top_and_sub.stderr.is_empty());

        let top_unknown: CompleteResult = test()
            .cwd(playground.path())
            .run("nu top_level.nu unknown | complete")?;
        assert_eq!(top_unknown.exit_code, 1);
        assert_contains("Unknown subcommand", &top_unknown.stderr);

        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_main_subcommands_special_script_names(playground: Playground) -> Result {
        let body = r#"def "main greet" [name: string] { $"hi ($name)" }"#;

        // Script filename with space
        playground.file("my script.nu", body)?;
        test()
            .cwd(playground.path())
            .run("nu 'my script.nu' greet world | str trim")
            .expect_value_eq("hi world")?;
        let space_help: CompleteResult = test()
            .cwd(playground.path())
            .run("nu 'my script.nu' --help | complete")?;
        assert_eq!(space_help.exit_code, 0, "stderr: {}", space_help.stderr);
        assert_contains("my script.nu greet", &space_help.stdout);
        let space_err: CompleteResult = test()
            .cwd(playground.path())
            .run("nu 'my script.nu' greet | complete")?;
        assert_eq!(space_err.exit_code, 1);
        assert_contains("my script.nu greet", &space_err.stderr);

        // Script filename with hyphen
        playground.file("my-script.nu", body)?;
        test()
            .cwd(playground.path())
            .run("nu my-script.nu greet world | str trim")
            .expect_value_eq("hi world")?;
        let hyphen_help: CompleteResult = test()
            .cwd(playground.path())
            .run("nu my-script.nu --help | complete")?;
        assert_eq!(hyphen_help.exit_code, 0, "stderr: {}", hyphen_help.stderr);
        assert_contains("my-script.nu greet", &hyphen_help.stdout);

        // Script filename with quote
        playground.file("it's.nu", body)?;
        test()
            .cwd(playground.path())
            .run(r#"nu "it's.nu" greet world | str trim"#)
            .expect_value_eq("hi world")?;
        let quote_help: CompleteResult = test()
            .cwd(playground.path())
            .run(r#"nu "it's.nu" --help | complete"#)?;
        assert_eq!(quote_help.exit_code, 0, "stderr: {}", quote_help.stderr);
        assert_contains("it's.nu greet", &quote_help.stdout);
        let quote_missing: CompleteResult = test()
            .cwd(playground.path())
            .run(r#"nu "it's.nu" | complete"#)?;
        assert_eq!(quote_missing.exit_code, 1);
        assert_contains("it's.nu greet", &quote_missing.stderr);

        // Script named like a parser keyword
        playground.file(std::path::Path::new("for").join("for"), body)?;
        test()
            .cwd(playground.path().join("for"))
            .run("nu for greet world | str trim")
            .expect_value_eq("hi world")?;
        let kw_help: CompleteResult = test()
            .cwd(playground.path().join("for"))
            .run("nu for --help | complete")?;
        assert_eq!(kw_help.exit_code, 0, "stderr: {}", kw_help.stderr);
        assert_contains("for greet", &kw_help.stdout);

        // Script named `plugin` with subcommand `use` forms two-word parser keyword `plugin use`;
        // must fall back to `main use` instead of invoking `parse_plugin_use`.
        playground.file(
            std::path::Path::new("plugin").join("plugin"),
            r#"def "main use" [name: string] { $"used ($name)" }"#,
        )?;
        test()
            .cwd(playground.path().join("plugin"))
            .run("nu plugin use world | str trim")
            .expect_value_eq("used world")?;

        // Script named like a builtin command must not invoke the builtin on unknown subcommands.
        playground.file(std::path::Path::new("ls").join("ls"), body)?;
        test()
            .cwd(playground.path().join("ls"))
            .run("nu ls greet world | str trim")
            .expect_value_eq("hi world")?;
        let builtin_unknown: CompleteResult = test()
            .cwd(playground.path().join("ls"))
            .run("nu ls unknown | complete")?;
        assert_eq!(builtin_unknown.exit_code, 1);
        assert_contains("Unknown subcommand", &builtin_unknown.stderr);

        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn evaluate_file_main_subcommand_does_not_dispatch_script_named_helper(
        playground: Playground,
    ) -> Result {
        playground.file(
            "build.nu",
            indoc::indoc! {r#"
                def "main test" [] { "testing" }
                def "build.nu helper" [] { "helper" }
            "#},
        )?;

        let result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu build.nu helper | complete")?;
        assert_eq!(result.exit_code, 1);
        assert!(result.stdout.is_empty());
        assert_contains("Unknown subcommand", &result.stderr);

        test()
            .cwd(playground.path())
            .run("nu build.nu test | str trim")
            .expect_value_eq("testing")
    }
}
