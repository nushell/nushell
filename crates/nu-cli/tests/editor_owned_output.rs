use std::{
    io::Write,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use miette::Diagnostic;
use nu_cli::NuCompleter;
use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    Config, OutDest, PipelineData, ShellError, Signature, Span, UseAnsiColoring, Value,
    debugger::WithoutDebug,
    engine::{Call, Command, EngineState, Redirection, Stack, StateWorkingSet},
};
use nu_utils::time::Instant;
use reedline::{Completer, CompletionStatus};
use tempfile::TempDir;

fn base_engine() -> (EngineState, Stack, TempDir) {
    let dir = TempDir::new().expect("create tempdir");
    let mut engine_state = nu_cli::add_cli_context(nu_command::add_shell_command_context(
        nu_cmd_lang::create_default_context(),
    ));
    nu_cli::gather_parent_env_vars(&mut engine_state, dir.path());
    engine_state.add_env_var(
        "PWD".into(),
        Value::string(dir.path().to_string_lossy().into_owned(), Span::test_data()),
    );
    (engine_state, Stack::new(), dir)
}

fn eval_code(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    code: &str,
) -> Result<PipelineData, ShellError> {
    let mut working_set = StateWorkingSet::new(engine_state);
    let block = parse(&mut working_set, None, code.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "parse errors for `{code}`: {:?}",
        working_set.parse_errors
    );
    engine_state.merge_delta(working_set.render())?;
    eval_block::<WithoutDebug>(engine_state, stack, &block, PipelineData::empty()).map(|p| p.body)
}

fn add_decl(engine_state: &mut EngineState, cmd: impl Command + 'static) {
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.add_decl(Box::new(cmd));
    engine_state
        .merge_delta(working_set.render())
        .expect("merge test decl");
}

fn await_ready(completer: &mut NuCompleter, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match completer.poll_completion() {
            CompletionStatus::Ready | CompletionStatus::Idle => return,
            CompletionStatus::Pending | CompletionStatus::WillWake => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for completion worker to become Ready"
                );
                std::thread::yield_now();
            }
        }
    }
}

#[derive(Clone)]
struct SplitUtf8BarrierCmd {
    entered_tx: mpsc::Sender<()>,
    release_rx: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl Command for SplitUtf8BarrierCmd {
    fn name(&self) -> &str {
        "test-split-utf8-barrier"
    }

    fn description(&self) -> &str {
        "Writes an incomplete UTF-8 sequence, signals the test, and finishes after release."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let mut prefix = vec![b'a'; 8191];
        // Leading byte of 'é' (UTF-8: 0xC3 0xA9).
        prefix.push(0xC3);
        let mut writer = engine_state.job_output_writer(std::io::stdout());
        writer.write_all(&prefix).expect("write split UTF-8 prefix");
        writer.flush().expect("flush split UTF-8 prefix");

        let _ = self.entered_tx.send(());
        let _ = self
            .release_rx
            .lock()
            .expect("release barrier mutex")
            .recv();

        writer
            .write_all(&[0xA9, b'\n'])
            .expect("write UTF-8 continuation");
        writer.flush().expect("flush UTF-8 continuation");
        Ok(PipelineData::value(Value::nothing(call.head), None))
    }
}

#[derive(Clone)]
struct BarrierPrintCmd {
    entered_tx: mpsc::Sender<()>,
    release_rx: Arc<Mutex<mpsc::Receiver<()>>>,
    marker: String,
}

impl Command for BarrierPrintCmd {
    fn name(&self) -> &str {
        "test-barrier-print"
    }

    fn description(&self) -> &str {
        "Signals the test, waits for release, then writes a marker via job_output_writer."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let _ = self.entered_tx.send(());
        let _ = self
            .release_rx
            .lock()
            .expect("release barrier mutex")
            .recv();

        let mut writer = engine_state.job_output_writer(std::io::stdout());
        writer
            .write_all(self.marker.as_bytes())
            .expect("write marker");
        writer.flush().expect("flush marker");
        Ok(PipelineData::value(Value::nothing(call.head), None))
    }
}

#[test]
fn completion_worker_routes_print_inspect_par_each_and_ls_colors() {
    let (mut engine_state, mut stack, dir) = base_engine();
    std::fs::write(dir.path().join("sample.txt"), "hello").expect("write sample file");

    let mut config = Config::default();
    config.completions.use_ls_colors = true;
    config.use_ansi_coloring = UseAnsiColoring::True;
    engine_state.set_config(config);

    eval_code(
        &mut engine_state,
        &mut stack,
        r#"
            def noisy-comp [token: record] {
                print "out"
                print -e "err"
                {k: 1} | inspect | ignore
                ["p1", "p2"] | par-each { print $in } | ignore
                ["alpha"]
            }
            def my-cmd [arg: string@noisy-comp] {}
            $env.LS_COLORS = "di=34"
            $env.ENV_CONVERSIONS = {
                LS_COLORS: {
                    from_string: {|v| $v }
                    to_string: {|v| print "ls-colors-conv"; $v }
                }
            }
        "#,
    )
    .expect("setup definitions");

    let engine_state = Arc::new(engine_state);
    engine_state.job_output.hold_for_test();
    let mut completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack));

    let suggestions = completer.complete_blocking("my-cmd ", 7);
    assert_eq!(
        suggestions
            .iter()
            .map(|s| s.value.as_str())
            .collect::<Vec<_>>(),
        ["alpha"]
    );

    let drained = engine_state
        .job_output
        .drain()
        .expect("completion worker output must be queued in job_output");
    assert!(
        drained.contains("out\n"),
        "missing stdout print: {drained:?}"
    );
    assert!(
        drained.contains("err\n"),
        "missing stderr print: {drained:?}"
    );
    assert!(
        drained.contains("record"),
        "missing inspect table output: {drained:?}"
    );
    assert!(
        drained.contains("p1\n") && drained.contains("p2\n"),
        "missing par-each cross-thread print: {drained:?}"
    );

    // Built-in file completion evaluates LS_COLORS ENV_CONVERSIONS.to_string on the worker.
    let file_suggestions = completer.complete_blocking("ls ", 3);
    assert!(
        file_suggestions
            .iter()
            .any(|s| s.value.contains("sample.txt")),
        "expected sample.txt in file completions: {file_suggestions:?}"
    );
    let ls_drained = engine_state
        .job_output
        .drain()
        .expect("LS_COLORS converter output must be queued in job_output");
    assert!(
        ls_drained.contains("ls-colors-conv\n"),
        "missing LS_COLORS print: {ls_drained:?}"
    );
}

#[test]
fn completion_worker_running_job_preserves_polling_and_split_utf8() {
    let (mut engine_state, mut stack, _dir) = base_engine();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    add_decl(
        &mut engine_state,
        SplitUtf8BarrierCmd {
            entered_tx,
            release_rx: Arc::new(Mutex::new(release_rx)),
        },
    );

    eval_code(
        &mut engine_state,
        &mut stack,
        r#"
            def split-comp [token: record] {
                test-split-utf8-barrier
                ["ok"]
            }
            def split-cmd [arg: string@split-comp] {}
        "#,
    )
    .expect("setup split-utf8 completer");

    let engine_state = Arc::new(engine_state);
    engine_state.job_output.hold_for_test();
    let mut completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack));

    let _ = completer.complete("split-cmd ", 10);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("completion worker should enter split-UTF-8 barrier");

    assert!(
        engine_state.job_output.needs_polling(),
        "needs_polling() must stay true while completion worker holds RunningJob"
    );

    let mut collected = String::new();
    if let Some(chunk) = engine_state.job_output.drain() {
        assert!(
            !chunk.contains('\u{FFFD}'),
            "split UTF-8 byte must not flush as replacement char while RunningJob is active: {chunk:?}"
        );
        collected.push_str(&chunk);
    }

    release_tx.send(()).expect("release split-UTF-8 barrier");
    await_ready(&mut completer, Duration::from_secs(5));

    if let Some(rest) = engine_state.job_output.drain() {
        collected.push_str(&rest);
    }

    let expected = format!("{}é\n", "a".repeat(8191));
    assert_eq!(collected, expected);
    assert!(!collected.contains('\u{FFFD}'));
    assert!(
        !engine_state.job_output.needs_polling(),
        "needs_polling() must be false after Ready and drain"
    );
}

#[test]
fn detached_helper_threads_hold_running_job_until_exit() {
    let immediate_exit_cmd = if cfg!(windows) {
        r#"^cmd /c """#
    } else {
        "^true"
    };

    let cases = [
        (
            "tee_once",
            "{a: 1} | tee { test-barrier-print } | ignore",
            "tee-once-done\n",
        ),
        (
            "par_each_early_stop",
            "[1, 2] | par-each --threads 2 {|x| if $x == 1 { $x } else { test-barrier-print; $x } } | first 1 | ignore",
            "par-each-done\n",
        ),
        (
            "external_stdin_worker",
            &format!("[1] | each {{ test-barrier-print; $in }} | {immediate_exit_cmd} | ignore"),
            "stdin-worker-done\n",
        ),
    ];

    for (label, body, marker) in cases {
        let (mut engine_state, mut stack, _dir) = base_engine();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        add_decl(
            &mut engine_state,
            BarrierPrintCmd {
                entered_tx,
                release_rx: Arc::new(Mutex::new(release_rx)),
                marker: marker.to_string(),
            },
        );

        let setup = format!(
            r#"
                def helper-comp [token: record] {{
                    {body}
                    ["ok"]
                }}
                def helper-cmd [arg: string@helper-comp] {{}}
            "#
        );
        eval_code(&mut engine_state, &mut stack, &setup).expect("setup helper completer");

        let engine_state = Arc::new(engine_state);
        engine_state.job_output.hold_for_test();
        let mut completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack));

        let _ = completer.complete("helper-cmd ", 11);
        await_ready(&mut completer, Duration::from_secs(5));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("[{label}] detached helper never reached barrier: {e}"));

        assert!(
            engine_state.job_output.needs_polling(),
            "[{label}] needs_polling() must stay true while detached helper thread runs after Ready"
        );

        release_tx
            .send(())
            .unwrap_or_else(|e| panic!("[{label}] release failed: {e}"));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut collected = String::new();
        loop {
            if let Some(chunk) = engine_state.job_output.drain() {
                collected.push_str(&chunk);
            }
            if !engine_state.job_output.needs_polling() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "[{label}] timed out waiting for detached helper RunningJob to drop"
            );
            std::thread::yield_now();
        }
        if let Some(chunk) = engine_state.job_output.drain() {
            collected.push_str(&chunk);
        }

        assert_eq!(
            collected, marker,
            "[{label}] detached helper output should arrive cleanly"
        );
    }
}

#[test]
fn completion_worker_does_not_queue_after_hold_release() {
    let (mut engine_state, mut stack, _dir) = base_engine();
    eval_code(
        &mut engine_state,
        &mut stack,
        r#"
            def quiet-after-release [token: record] {
                print "after-release"
                ["ok"]
            }
            def rel-cmd [arg: string@quiet-after-release] {}
        "#,
    )
    .expect("setup release completer");

    let engine_state = Arc::new(engine_state);
    engine_state.job_output.hold_for_test();
    engine_state.job_output.release(|_| ());

    let mut completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack));
    let suggestions = completer.complete_blocking("rel-cmd ", 8);
    assert_eq!(suggestions.len(), 1);
    assert_eq!(engine_state.job_output.drain(), None);
}

#[test]
fn interactive_completer_is_not_routed_to_job_output() {
    let (mut engine_state, mut stack, _dir) = base_engine();
    eval_code(
        &mut engine_state,
        &mut stack,
        r#"
            @interactive
            def direct-comp [token: record] {
                print "direct"
                ["picked"]
            }
            def pick-cmd [arg: string@direct-comp] {}
        "#,
    )
    .expect("setup interactive completer");

    let engine_state = Arc::new(engine_state);
    engine_state.job_output.hold_for_test();
    let mut completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack));

    let suggestions = completer.complete_blocking("pick-cmd ", 9);
    assert_eq!(
        suggestions
            .iter()
            .map(|s| s.value.as_str())
            .collect::<Vec<_>>(),
        ["picked"]
    );
    assert_eq!(engine_state.job_output.drain(), None);
}

#[test]
fn commandline_complete_rejects_interactive_completer_on_detached_stack() {
    let (mut engine_state, mut stack, _dir) = base_engine();
    engine_state.is_interactive = true;

    eval_code(
        &mut engine_state,
        &mut stack,
        r#"
            @interactive
            def picker [token: record] { ["picked"] }
            def cmd [arg: string@picker] {}
        "#,
    )
    .expect("setup interactive command");

    let mut detached_stack = stack.suppress_stdin();
    let err = eval_code(
        &mut engine_state,
        &mut detached_stack,
        "'cmd ' | commandline complete",
    )
    .expect_err("commandline complete must reject @interactive completer on suppress_stdin stack");

    assert_eq!(
        err.code().map(|c| c.to_string()).as_deref(),
        Some("nu::shell::interactive_completer_needs_a_terminal")
    );
}

#[test]
fn foreground_print_is_unaffected_while_job_output_is_held() {
    let (mut engine_state, mut stack, _dir) = base_engine();
    engine_state.job_output.hold_for_test();

    eval_code(&mut engine_state, &mut stack, r#"print "normal""#)
        .expect("normal foreground print succeeds");
    assert_eq!(engine_state.job_output.drain(), None);
}

#[test]
fn terminal_control_commands_reject_suppressed_stdin_stack() {
    let (mut engine_state, stack, dir) = base_engine();
    let rm_file = dir.path().join("rm_target.txt");
    let cp_src = dir.path().join("cp_src.txt");
    let cp_dst = dir.path().join("cp_dst.txt");
    let mv_src = dir.path().join("mv_src.txt");
    let mv_dst = dir.path().join("mv_dst.txt");
    for p in [&rm_file, &cp_src, &cp_dst, &mv_src, &mv_dst] {
        std::fs::write(p, "data").expect("create temp file");
    }

    let require_stdin_cases = vec![
        "keybindings listen".to_string(),
        format!("rm -i '{}'", rm_file.display()),
        format!("rm -I '{}'", rm_file.display()),
        format!("cp -i '{}' '{}'", cp_src.display(), cp_dst.display()),
        format!("mv -i '{}' '{}'", mv_src.display(), mv_dst.display()),
        "exec foo".to_string(),
        #[cfg(unix)]
        "job unfreeze".to_string(),
    ];

    for code in require_stdin_cases {
        let mut detached_stack = stack.clone().suppress_stdin();
        let err = eval_code(&mut engine_state, &mut detached_stack, &code)
            .expect_err(&format!("`{code}` must fail on suppress_stdin stack"));
        let msg = err.to_string();
        assert!(
            msg.contains("Interactive input is unavailable in this context"),
            "expected require_stdin error for `{code}`, got: {msg}"
        );
    }

    let mut detached_stack = stack.suppress_stdin();
    let clear_err = eval_code(&mut engine_state, &mut detached_stack, "clear")
        .expect_err("`clear` must fail on suppress_stdin stack");
    let clear_msg = clear_err.to_string();
    assert!(
        clear_msg.contains("Cannot clear the terminal in this context"),
        "expected clear terminal-control error, got: {clear_msg}"
    );
}

#[test]
fn save_uncaptured_child_stderr_routes_or_discards_according_to_out_dest() {
    let (mut engine_state, stack, dir) = base_engine();
    engine_state.set_editor_owned_output(true);
    engine_state.job_output.hold_for_test();

    let out_a = dir.path().join("out_a.txt");
    let out_b = dir.path().join("out_b.txt");
    let out_c = dir.path().join("out_c.txt");
    let emit_cmd = if cfg!(windows) {
        r#"^cmd /c "echo save-out & echo save-err 1>&2""#
    } else {
        r#"^sh -c "printf 'save-out\n'; printf 'save-err\n' >&2""#
    };

    // (a) Without suppress_output() (OutDest::Inherit): child stderr routes into job_output.
    let mut inherit_stack = stack.clone().reset_pipes();
    assert!(matches!(inherit_stack.stderr(), OutDest::Inherit));
    eval_code(
        &mut engine_state,
        &mut inherit_stack,
        &format!("{emit_cmd} | save -f '{}'", out_a.display()),
    )
    .expect("save with OutDest::Inherit should succeed");
    let drained = engine_state
        .job_output
        .drain()
        .expect("uncaptured child stderr should route through job_output");
    assert!(
        drained.contains("save-err"),
        "expected save-err in drained job_output, got: {drained:?}"
    );

    // (b) With suppress_output() (OutDest::Null): child stderr is discarded to io::sink().
    let mut null_stack = stack.clone().reset_pipes().suppress_output();
    assert!(matches!(null_stack.stderr(), OutDest::Null));
    assert!(null_stack.is_stderr_suppressed());
    eval_code(
        &mut engine_state,
        &mut null_stack,
        &format!("{emit_cmd} | save -f '{}'", out_b.display()),
    )
    .expect("save with OutDest::Null should succeed");
    assert_eq!(
        engine_state.job_output.drain(),
        None,
        "OutDest::Null must discard child stderr instead of queueing it"
    );

    // (c) With OutDest::Inherit wrapped in Pipe(OutDest::Null) (mirroring `job spawn`'s
    // return-value drain): child stderr still routes through job_output instead of being discarded.
    let mut job_like_stack = stack.reset_pipes();
    let mut job_like_guard = job_like_stack.push_redirection(
        Some(Redirection::Pipe(OutDest::Null)),
        Some(Redirection::Pipe(OutDest::Null)),
    );
    assert!(matches!(job_like_guard.stderr(), OutDest::Null));
    assert!(!job_like_guard.is_stderr_suppressed());
    eval_code(
        &mut engine_state,
        &mut job_like_guard,
        &format!("{emit_cmd} | save -f '{}'", out_c.display()),
    )
    .expect("save with Pipe(OutDest::Null) drain should succeed");
    let drained = engine_state
        .job_output
        .drain()
        .expect("Pipe(OutDest::Null) drain must not discard uncaptured child stderr");
    assert!(
        drained.contains("save-err"),
        "expected save-err in drained job_output, got: {drained:?}"
    );
}
