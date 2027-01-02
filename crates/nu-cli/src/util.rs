#![allow(clippy::byte_char_slices)]

use crate::last_result::maybe_store_last_result;
use nu_cmd_base::hook::eval_hook;
use nu_color_config::StyleComputer;
use nu_engine::{eval_block, eval_block_with_early_return, exit::kill_jobs_and_exit};
use nu_parser::{Token, TokenContents, lex, parse, unescape_unquote_string};
use nu_protocol::{
    Hooks, PipelineData, ShellError, Span, Type, Value,
    ast::Block,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet, env_var_eq},
    process::check_exit_status_future,
    report_error::report_compile_error,
    report_parse_error, report_parse_warning, report_shell_error,
    shell_error::generic::GenericError,
};
#[cfg(windows)]
use nu_utils::enable_vt_processing;
use nu_utils::time::Instant;
use nu_utils::{consts::NATIVE_PATH_ENV_VAR, escape_quote_string, perf};
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    io::IsTerminal,
    path::Path,
    sync::Arc,
};

// This will collect environment variables from std::env and adds them to a stack.
//
// In order to ensure the values have spans, it first creates a dummy file, writes the collected
// env vars into it (in a "NAME"="value" format, quite similar to the output of the Unix 'env'
// tool), then uses the file to get the spans. The file stays in memory, no filesystem IO is done.
//
// The "PWD" env value will be forced to `init_cwd`.
// The reason to use `init_cwd`:
//
// While gathering parent env vars, the parent `PWD` may not be the same as `current working directory`.
// Consider to the following command as the case (assume we execute command inside `/tmp`):
//
//     tmux split-window -v -c "#{pane_current_path}"
//
// Here nu execute external command `tmux`, and tmux starts a new `nushell`, with `init_cwd` value "#{pane_current_path}".
// But at the same time `PWD` still remains to be `/tmp`.
//
// In this scenario, the new `nushell`'s PWD should be "#{pane_current_path}" rather init_cwd.
pub fn gather_parent_env_vars(engine_state: &mut EngineState, init_cwd: &Path) {
    gather_env_vars(std::env::vars_os(), engine_state, init_cwd);
}

fn gather_env_vars(
    vars: impl Iterator<Item = (OsString, OsString)>,
    engine_state: &mut EngineState,
    init_cwd: &Path,
) {
    fn report_capture_error(engine_state: &EngineState, env_str: &str, msg: &str) {
        report_shell_error(
            None,
            engine_state,
            &ShellError::Generic(
                GenericError::new_internal(
                    format!("Environment variable was not captured: {env_str}"),
                    "",
                )
                .with_help(msg.to_string()),
            ),
        );
    }

    fn put_env_to_fake_file(name: &str, val: &str, fake_env_file: &mut String) {
        fake_env_file.push_str(&escape_quote_string(name));
        fake_env_file.push('=');
        fake_env_file.push_str(&escape_quote_string(val));
        fake_env_file.push('\n');
    }

    // Keep the original search order without changing any directory names. Joining
    // an empty iterator would introduce an empty PATH entry (the current directory).
    fn unicode_path_entries(path: &OsStr) -> Option<String> {
        let mut paths = std::env::split_paths(path)
            .filter(|p| p.to_str().is_some())
            .peekable();
        paths.peek()?;
        std::env::join_paths(paths).ok()?.into_string().ok()
    }

    let vars: Vec<_> = vars.collect();
    // Another spelling of PATH can still be used if the native one is dropped entirely.
    let has_native_path = vars.iter().any(|(name, val)| {
        name == NATIVE_PATH_ENV_VAR
            && (val.to_str().is_some() || unicode_path_entries(val).is_some())
    });

    let mut fake_env_file = String::new();
    // Only use lossy conversion to display a name. Never print the variable's value.
    for (name, val) in vars {
        let Some(name) = name.to_str() else {
            report_capture_error(
                engine_state,
                &format!("{:?}", name.to_string_lossy()),
                "The name is not valid Unicode.",
            );
            continue;
        };
        // Preserve Nu's own records and prefer the native spelling of PATH.
        let is_own = env_var_eq("config", name) || env_var_eq("ENV_CONVERSIONS", name);
        let is_path = env_var_eq(name, NATIVE_PATH_ENV_VAR);
        if is_own || (has_native_path && is_path && name != NATIVE_PATH_ENV_VAR) {
            continue;
        }
        if let Some(val) = val.to_str() {
            put_env_to_fake_file(name, val, &mut fake_env_file);
        } else if is_path && let Some(path) = unicode_path_entries(&val) {
            report_shell_error(
                None,
                engine_state,
                &ShellError::Generic(GenericError::new_internal(
                    "Skipped non-Unicode directories in PATH",
                    "",
                )),
            );
            put_env_to_fake_file(name, &path, &mut fake_env_file);
        } else {
            report_capture_error(
                engine_state,
                &format!("{name:?}"),
                "The value is not valid Unicode.",
            );
        }
    }

    match init_cwd.to_str() {
        Some(cwd) => {
            put_env_to_fake_file("PWD", cwd, &mut fake_env_file);
        }
        None => {
            // Could not capture current working directory
            report_shell_error(
                None,
                engine_state,
                &ShellError::Generic(
                    GenericError::new_internal("Current directory is not a valid utf-8 path", "")
                        .with_help(format!(
                            "Retrieving current directory failed: {init_cwd:?} not a valid utf-8 path"
                        )),
                ),
            );
        }
    }

    // Lex the fake file, assign spans to all environment variables and add them
    // to stack
    let span_offset = engine_state.next_span_start();

    engine_state.add_file(
        "Host Environment Variables".into(),
        fake_env_file.as_bytes().into(),
    );

    let (tokens, _) = lex(fake_env_file.as_bytes(), span_offset, &[], &[], true);

    for token in tokens {
        if let Token {
            contents: TokenContents::Item,
            span: full_span,
        } = token
        {
            let contents = engine_state.get_span_contents(full_span);
            let (parts, _) = lex(contents, full_span.start, &[], &[b'='], true);

            let name = if let Some(Token {
                contents: TokenContents::Item,
                span,
            }) = parts.first()
            {
                let mut working_set = StateWorkingSet::new(engine_state);
                let bytes = working_set.get_span_contents(*span);

                if bytes.len() < 2 {
                    report_capture_error(
                        engine_state,
                        &String::from_utf8_lossy(contents),
                        "Got empty name.",
                    );

                    continue;
                }

                let (bytes, err) = unescape_unquote_string(bytes, *span);
                if let Some(err) = err {
                    working_set.error(err);
                }

                if !working_set.parse_errors.is_empty() {
                    report_capture_error(
                        engine_state,
                        &String::from_utf8_lossy(contents),
                        "Got unparsable name.",
                    );

                    continue;
                }

                bytes
            } else {
                report_capture_error(
                    engine_state,
                    &String::from_utf8_lossy(contents),
                    "Got empty name.",
                );

                continue;
            };

            let value = if let Some(Token {
                contents: TokenContents::Item,
                span,
            }) = parts.get(2)
            {
                let mut working_set = StateWorkingSet::new(engine_state);
                let bytes = working_set.get_span_contents(*span);

                if bytes.len() < 2 {
                    report_capture_error(
                        engine_state,
                        &String::from_utf8_lossy(contents),
                        "Got empty value.",
                    );

                    continue;
                }

                let (bytes, err) = unescape_unquote_string(bytes, *span);
                if let Some(err) = err {
                    working_set.error(err);
                }

                if !working_set.parse_errors.is_empty() {
                    report_capture_error(
                        engine_state,
                        &String::from_utf8_lossy(contents),
                        "Got unparsable value.",
                    );

                    continue;
                }

                Value::string(bytes, *span)
            } else {
                report_capture_error(
                    engine_state,
                    &String::from_utf8_lossy(contents),
                    "Got empty value.",
                );

                continue;
            };

            // stack.add_env_var(name, value);
            engine_state.add_env_var(name, value);
        }
    }
}

/// Print a pipeline with formatting applied based on display_output hook.
///
/// This function should be preferred when printing values resulting from a completed evaluation.
/// For values printed as part of a command's execution, such as values printed by the `print` command,
/// the `PipelineData::print_table` function should be preferred instead as it is not config-dependent.
///
/// `no_newline` controls if we need to attach newline character to output.
pub fn print_pipeline(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    pipeline: PipelineData,
    no_newline: bool,
) -> Result<(), ShellError> {
    let to_stderr = engine_state.is_mcp || engine_state.is_lsp || engine_state.is_dap;

    // A script's binary output goes to stdout as raw bytes instead of a hexdump table.
    if engine_state.file.is_some()
        && !std::io::stdout().is_terminal()
        && pipeline.get_type() == Type::Binary
    {
        return pipeline.print_raw(engine_state, no_newline, to_stderr);
    }

    let config = stack.get_config(engine_state);
    let hook = config.hooks.display_output.as_ref();
    let default_hook =
        matches!(hook, Some(Value::String { val, .. }) if val == Hooks::DEFAULT_DISPLAY_OUTPUT);
    let empty_hook = match hook {
        Some(Value::String { val, .. }) => val.trim().is_empty(),
        Some(Value::Closure { val, .. }) => engine_state
            .try_get_block(val.block_id)
            .is_some_and(|block| block.is_empty()),
        _ => false,
    };
    // Only the current value and its metadata determine whether to color it.
    // Leave filename escaping and search highlights to the table renderer.
    let is_bare_scalar = |data: &PipelineData| match data {
        PipelineData::Value(Value::String { val, .. }, metadata) => {
            metadata.as_ref().is_none_or(|m| {
                m.content_type.is_none()
                    && m.search_highlight().is_none()
                    && !m
                        .filenames
                        .as_ref()
                        .is_some_and(|names| names.contains(val))
            })
        }
        PipelineData::Value(
            Value::Bool { .. }
            | Value::Int { .. }
            | Value::Float { .. }
            | Value::Filesize { .. }
            | Value::Duration { .. }
            | Value::Date { .. }
            | Value::Glob { .. }
            | Value::CellPath { .. }
            | Value::Closure { .. },
            metadata,
        ) => metadata.as_ref().is_none_or(|m| m.content_type.is_none()),
        _ => false,
    };
    let bare_scalar = (hook.is_none() || default_hook || empty_hook) && is_bare_scalar(&pipeline);

    // Either table command in the default hook can be shadowed. Calls
    // inside a user-defined renderer run on a different stack.
    stack.table_called = false;
    let mut pipeline = if let Some(hook) = hook {
        eval_hook(
            engine_state,
            stack,
            Some(pipeline),
            &[],
            hook,
            "display_output",
        )?
    } else {
        // Like eval_hook, pick up pending changes to FORCE_COLOR and NO_COLOR
        // before deciding how to display a scalar.
        if bare_scalar {
            engine_state.merge_env(stack)?;
        }
        pipeline
    };

    // An empty hook returns its input unchanged to the raw printer, bypassing table.
    if empty_hook {
        pipeline = nu_command::escape_filenames_for_display(pipeline, engine_state.get_config());
    }

    let color_scalar = bare_scalar
        && (!default_hook || (stack.table_called && is_bare_scalar(&pipeline)))
        && engine_state
            .get_config()
            .use_ansi_coloring
            .get_for_with_stack(
                engine_state,
                Some(stack),
                if to_stderr {
                    std::io::stderr().is_terminal()
                } else {
                    std::io::stdout().is_terminal()
                },
            );
    if color_scalar && let PipelineData::Value(value, _) = &mut pipeline {
        // Match the raw printer's date and float formats. A custom format can
        // already include ANSI, in which case no color closure should run.
        let text = match &*value {
            Value::String { val, .. } => Cow::Borrowed(val.as_str()),
            _ => Cow::Owned(value.to_expanded_string("\n", engine_state.get_config())),
        };
        if !text.is_empty() && !text.contains('\x1b') {
            let style = StyleComputer::from_config(engine_state, stack)
                .compute(&value.get_type_shallow().get_non_specified_string(), value);
            if !style.is_plain() && style != nu_ansi_term::Color::Default.normal() {
                *value = Value::string(style.paint(text).to_string(), value.span());
            }
        }
    }

    // A styled scalar is ready to print. Sending it through table again would
    // apply any remaining search metadata to the ANSI string.
    if hook.is_some() || color_scalar {
        pipeline.print_raw(engine_state, no_newline, to_stderr)
    } else {
        // if display_output isn't set, we should still prefer to print with some formatting
        pipeline.print_table(engine_state, stack, no_newline, to_stderr)
    }
}

pub fn eval_source(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    source: &[u8],
    fname: &str,
    input: PipelineData,
    allow_return: bool,
) -> i32 {
    let start_time = Instant::now();

    let exit_code = match evaluate_source(engine_state, stack, source, fname, input, allow_return) {
        Ok(failed) => {
            set_last_exit_code_after_source(stack, failed);
            failed.into()
        }
        Err(err) => map_eval_error_to_exit_code(engine_state, stack, err),
    };

    finish_eval_source(engine_state, fname, start_time, exit_code)
}

/// Evaluate an already-parsed block with the same print / exit-code behavior as [`eval_source`].
///
/// Used by file evaluation so the file is not re-parsed (re-parsing can reuse stale sourced
/// blocks with old VarIds; see https://github.com/nushell/nushell/issues/18515).
pub fn eval_parsed_block_source(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    block: &Block,
    fname: &str,
    input: PipelineData,
    allow_return: bool,
) -> i32 {
    let start_time = Instant::now();

    let exit_code = match evaluate_parsed_block(engine_state, stack, block, input, allow_return) {
        Ok(failed) => {
            set_last_exit_code_after_source(stack, failed);
            failed.into()
        }
        Err(err) => map_eval_error_to_exit_code(engine_state, stack, err),
    };

    finish_eval_source(engine_state, fname, start_time, exit_code)
}

/// Set `$env.LAST_EXIT_CODE` after a source ran without an error: 1 when it failed to parse or
/// compile, otherwise the code the source set, such as the code of a failure `try` handled, or 0
/// when it set none. The process exit status doesn't follow this; a handled failure still exits 0.
pub(crate) fn set_last_exit_code_after_source(stack: &mut Stack, failed: bool) {
    if failed {
        stack.set_last_exit_code(1, Span::unknown());
    } else if !stack.last_exit_code_written {
        stack.set_last_exit_code(0, Span::unknown());
    }
}

/// End Nu without an error message if `err` comes from writing to a stdout that nobody reads
/// anymore, as in `nu script.nu | head -1`. Most programs end that way, by SIGPIPE.
pub fn end_if_stdout_is_closed(engine_state: &EngineState, err: &ShellError) {
    #[cfg(unix)]
    // An interactive Nu has to give the terminal back first.
    if !engine_state.is_interactive && err.is_broken_pipe() && nu_system::stdout_is_closed_pipe() {
        nu_engine::exit::kill_all_jobs(&engine_state.jobs);
        engine_state.temp_files.delete_all();
        nu_system::end_by_sigpipe();
    }
    #[cfg(not(unix))]
    let _ = (engine_state, err);
}

fn map_eval_error_to_exit_code(
    engine_state: &EngineState,
    stack: &mut Stack,
    err: ShellError,
) -> i32 {
    if let ShellError::Exit { code, .. } = &err {
        kill_jobs_and_exit(engine_state, *code)
    }
    end_if_stdout_is_closed(engine_state, &err);
    report_shell_error(Some(stack), engine_state, &err);
    let code = err.exit_code();
    stack.set_last_error(&err);
    code.unwrap_or(0)
}

fn finish_eval_source(
    engine_state: &EngineState,
    fname: &str,
    start_time: Instant,
    exit_code: i32,
) -> i32 {
    // reset vt processing, aka ansi because illbehaved externals can break it
    #[cfg(windows)]
    {
        let _ = enable_vt_processing();
    }

    perf!(
        &format!("eval_source {}", fname),
        start_time,
        engine_state
            .get_config()
            .use_ansi_coloring
            .get(engine_state)
    );

    exit_code
}

/// Report every parse warning in `working_set`, each once. The parser can try a piece of code more
/// than once and leave the same warning behind each time, so a repeat at the same place is
/// skipped. [`report_parse_warning`] itself drops repeats of `--report first` warnings.
pub(crate) fn report_parse_warnings(stack: Option<&Stack>, working_set: &StateWorkingSet) {
    let mut reported = std::collections::HashSet::with_capacity(working_set.parse_warnings.len());
    for warning in &working_set.parse_warnings {
        let span = warning.span();
        let key = (span.start, span.end, warning.to_string());
        if reported.insert(key) {
            report_parse_warning(stack, working_set, warning);
        }
    }
}

pub(crate) fn evaluate_source(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    source: &[u8],
    fname: &str,
    input: PipelineData,
    allow_return: bool,
) -> Result<bool, ShellError> {
    let (block, delta) = {
        let mut working_set = StateWorkingSet::new(engine_state);
        let output = parse(
            &mut working_set,
            Some(fname), // format!("repl_entry #{}", entry_num)
            source,
            false,
        );
        report_parse_warnings(Some(stack), &working_set);

        if let Some(err) = working_set.parse_errors.first() {
            report_parse_error(Some(stack), &working_set, err);
            return Ok(true);
        }

        if let Some(err) = working_set.compile_errors.first() {
            report_compile_error(Some(stack), &working_set, err);
            return Ok(true);
        }

        (output, working_set.render())
    };

    // Names this source binds to new variables, with the variables they had before in the same
    // overlay, if any. The new bindings become visible when the delta is merged, before the
    // source runs.
    let current: &EngineState = engine_state;
    let rebound: Vec<_> = delta.scope[0]
        .overlays
        .iter()
        .flat_map(|(overlay_name, frame)| {
            frame.vars.iter().filter_map(move |(name, &new_id)| {
                let old_id = current
                    .scope
                    .overlays
                    .iter()
                    .find(|(name, _)| name == overlay_name)
                    .and_then(|(_, overlay)| overlay.vars.get(name).copied());
                (old_id != Some(new_id))
                    .then(|| (overlay_name.clone(), name.clone(), new_id, old_id))
            })
        })
        .collect();

    engine_state.merge_delta(delta)?;

    let result = evaluate_parsed_block(engine_state, stack, &block, input, allow_return);

    // A failed source can leave a name bound to a variable that never got a value, as when
    // `let x = <fails>` runs after an earlier `let x`. Point such a name back to the variable
    // it had, or drop it so lookup falls through to lower overlays, so the earlier value stays
    // reachable (#11799). Constants keep their value in the engine state, not on the stack.
    if result.is_err() {
        for (overlay_name, name, new_id, old_id) in rebound {
            if stack.get_var(new_id, Span::unknown()).is_ok()
                || engine_state.get_constant(new_id).is_some()
            {
                continue;
            }
            let scope = Arc::make_mut(&mut engine_state.scope);
            if let Some((_, overlay)) = scope.overlays.iter_mut().find(|(n, _)| *n == overlay_name)
                && overlay.vars.get(&name) == Some(&new_id)
            {
                match old_id {
                    Some(old_id) => overlay.vars.insert(name, old_id),
                    None => overlay.vars.remove(&name),
                };
            }
        }
    }

    result
}

/// Evaluate a parsed block: run it, apply variable deletions, optionally store interactive
/// last-result (`$ans.last`), print output, flush last-result truncation warnings, and handle
/// optional pipefail.
pub(crate) fn evaluate_parsed_block(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    block: &Block,
    input: PipelineData,
    allow_return: bool,
) -> Result<bool, ShellError> {
    // Track what this block sets, for `set_last_exit_code_after_source`.
    stack.last_exit_code_written = false;
    let pipeline = if allow_return {
        eval_block_with_early_return::<WithoutDebug>(engine_state, stack, block, input)
    } else {
        eval_block::<WithoutDebug>(engine_state, stack, block, input)
    }?;
    let mut pipeline_data = pipeline.body;
    // Read before `maybe_store_last_result`, which wraps a stream it copies.
    let ends_in_external = matches!(&pipeline_data, PipelineData::ByteStream(stream, _) if stream.source().is_external());

    // Update engine_state with deleted variables
    engine_state.merge_deletions(stack);

    // Set up interactive last-result before display_output transforms/prints the result. A value
    // is stored here. A stream is copied as display reads it and stored when it is dropped, after
    // display_output. Only for true REPL user lines (`capture_repl_last_result`), not config/env/banner.
    if engine_state.is_interactive && engine_state.capture_repl_last_result {
        pipeline_data = maybe_store_last_result(engine_state, stack, block, pipeline_data);
    }

    let no_newline = matches!(&pipeline_data, &PipelineData::ByteStream(..));
    print_pipeline(engine_state, stack, pipeline_data, no_newline)?;
    // Printing waited for the external that ends the block, and it didn't fail.
    if ends_in_external {
        stack.set_last_exit_code(0, Span::unknown());
    }

    // Truncation warning for `$ans` is deferred until after display so the data
    // is not scrolled off the screen by the warning.
    stack.flush_last_result_truncation_warning(engine_state, Span::unknown());

    let pipefail = nu_experimental::PIPE_FAIL.get();
    if !pipefail {
        return Ok(false);
    }
    // After print pipeline, need to check exit status to implement pipeline feature.
    check_exit_status_future(pipeline.exit).map(|_| false)
}

#[cfg(test)]
mod test {
    use super::*;
    use std::env;

    #[test]
    fn test_gather_env_vars() {
        let mut engine_state = EngineState::new();
        let symbols = r##" !"#$%&'()*+,-./:;<=>?@[\]^_`{|}~"##;

        gather_env_vars(
            [
                ("FOO".into(), "foo".into()),
                ("SYMBOLS".into(), symbols.into()),
                (symbols.into(), "symbols".into()),
            ]
            .into_iter(),
            &mut engine_state,
            Path::new("t"),
        );

        let env = engine_state.render_env_vars();

        assert!(matches!(env.get("FOO"), Some(&Value::String { val, .. }) if val == "foo"));
        assert!(matches!(env.get("SYMBOLS"), Some(&Value::String { val, .. }) if val == symbols));
        assert!(matches!(env.get(symbols), Some(&Value::String { val, .. }) if val == "symbols"));
        assert!(env.contains_key("PWD"));
        assert_eq!(env.len(), 4);
    }

    /// A parent's `config` or `ENV_CONVERSIONS` can't replace nushell's own records, and another
    /// spelling of `PATH` can't replace the real one, whichever comes first.
    #[rstest::rstest]
    #[case::native_first([NATIVE_PATH_ENV_VAR, "pAtH"])]
    #[case::native_last(["pAtH", NATIVE_PATH_ENV_VAR])]
    fn gather_env_vars_leaves_out_what_nushell_cant_take(#[case] path_names: [&str; 2]) {
        let mut engine_state = EngineState::new();
        engine_state.add_env_var("config".into(), Value::test_int(1));

        let value = |name: &str| format!("value of {name}");
        let names = ["config", "ENV_CONVERSIONS", "CONFIGS"];
        gather_env_vars(
            names
                .into_iter()
                .chain(path_names)
                .map(|name| (name.into(), value(name).into())),
            &mut engine_state,
            Path::new("t"),
        );

        let env = engine_state.render_env_vars();
        assert_eq!(env.get("config"), Some(&&Value::test_int(1)));
        assert_eq!(env.get("ENV_CONVERSIONS"), None);
        assert!(env.contains_key("CONFIGS"));
        let path = env
            .get(NATIVE_PATH_ENV_VAR)
            .and_then(|path| path.as_str().ok());
        assert_eq!(path, Some(value(NATIVE_PATH_ENV_VAR).as_str()));
        assert!(!env.contains_key("pAtH"));
    }

    #[cfg(any(unix, windows))]
    #[rstest::rstest]
    fn gather_env_vars_prefers_the_native_path_only_if_usable(
        #[values(true, false)] native_first: bool,
    ) {
        #[cfg(unix)]
        let invalid = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff])
        };
        #[cfg(windows)]
        let invalid = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xd800])
        };

        let mixed = env::join_paths([OsStr::new("native"), &invalid]).unwrap();
        for (native, expected) in [(invalid, "fallback"), (mixed, "native")] {
            let mut vars = [
                (NATIVE_PATH_ENV_VAR.into(), native),
                ("pAtH".into(), "fallback".into()),
            ];
            if !native_first {
                vars.reverse();
            }
            let mut engine_state = EngineState::new();
            gather_env_vars(vars.into_iter(), &mut engine_state, Path::new("t"));
            let path = engine_state
                .get_env_var("PATH")
                .and_then(|v| v.as_str().ok());
            assert_eq!(path, Some(expected));
        }
    }

    /// `unlet` on a constant in a nested block hides it only in that block, so the next source
    /// unit (like the next REPL line) still has it, though the block ran on the same stack.
    #[test]
    fn unlet_constant_in_nested_block_keeps_it_for_later_source() -> Result<(), ShellError> {
        let mut stack = Stack::new();
        let mut engine_state = {
            let default_context = nu_cmd_lang::create_default_context();
            let mut state = nu_command::add_shell_command_context(default_context);
            let cwd = env::current_dir().unwrap().into_string().unwrap();
            state.add_env_var("PWD".into(), Value::test_string(cwd));
            state
        };

        for source in ["const x = 1", "if true { unlet $x }"] {
            let failed = evaluate_source(
                &mut engine_state,
                &mut stack,
                source.as_bytes(),
                "test",
                PipelineData::empty(),
                false,
            )?;
            assert!(!failed, "`{source}` failed");
        }

        assert!(
            StateWorkingSet::new(&engine_state)
                .find_variable(b"$x")
                .is_some()
        );
        Ok(())
    }

    /// A `let` whose value fails must not hide an earlier binding of the same name on the
    /// next REPL line (issue #11799).
    #[test]
    fn failed_let_keeps_previous_binding() -> Result<(), ShellError> {
        let mut stack = Stack::new();
        let mut engine_state = {
            let default_context = nu_cmd_lang::create_default_context();
            let mut state = nu_command::add_shell_command_context(default_context);
            let cwd = env::current_dir().unwrap().into_string().unwrap();
            state.add_env_var("PWD".into(), Value::test_string(cwd));
            state
        };
        let mut check = |setup: &str, failing: &str, expected: &str| -> Result<(), ShellError> {
            let mut run = |source: &str| {
                evaluate_source(
                    &mut engine_state,
                    &mut stack,
                    source.as_bytes(),
                    "test",
                    PipelineData::empty(),
                    false,
                )
            };
            run(setup)?;
            assert!(run(failing).is_err(), "{failing} should fail");
            run("$env.SEEN = $foo")?;
            let seen = stack.get_env_var(&engine_state, "SEEN").cloned();
            assert_eq!(seen.as_ref().and_then(|v| v.as_str().ok()), Some(expected));
            Ok(())
        };

        check(
            r#"let foo = "valid string""#,
            r#"let foo = (error make {msg: "boom"})"#,
            "valid string",
        )?;
        // A `const` that succeeded keeps its value when the line fails later.
        check(
            r#"let foo = "let""#,
            r#"const foo = "const"; error make {msg: "boom"}"#,
            "const",
        )?;
        // An earlier binding in a lower overlay stays reachable.
        check(
            r#"let foo = "zero"; overlay new spam"#,
            r#"let foo = (error make {msg: "boom"})"#,
            "zero",
        )?;
        Ok(())
    }
}
