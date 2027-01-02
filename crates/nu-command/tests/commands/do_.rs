use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn capture_errors_works() -> Result {
    test()
        .run("do -c {$env.use}")
        .expect_error_code_eq("nu::shell::env_variable_not_found")
}

#[test]
#[deps(TESTBIN_FAIL)]
fn capture_errors_works_for_external() -> Result {
    let err = test().run("do -c {fail}").expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 1
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn capture_errors_returns_external_stderr_on_failure() -> Result {
    let err = test()
        .run("$env.FOO = 'diagnostic-on-stderr'; do -c { echo_env_stderr_fail FOO } | complete")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::NonZeroExitCode {
            exit_code,
            help: Some(help),
            ..
        } if exit_code.get() == 1 && help.contains("diagnostic-on-stderr")
    );

    test()
        .run("$env.FOO = 'diagnostic-on-stderr'; try { do -c { echo_env_stderr_fail FOO } | complete } catch {|e| $e.exit_code }")
        .expect_value_eq(1)?;

    test()
        .run("$env.FOO = 'diagnostic-on-stderr'; try { do -c { echo_env_stderr_fail FOO } | complete } catch {}; $env.LAST_EXIT_CODE")
        .expect_value_eq(1)?;

    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn capture_errors_returns_external_stderr_on_err_pipe() -> Result {
    for pipeline in [
        "$env.FOO = 'diagnostic-on-stderr'; do -c { echo_env_stderr_fail FOO } e>| str length",
        "$env.FOO = 'diagnostic-on-stderr'; do -c { echo_env_stderr_fail FOO } e>| complete",
    ] {
        let err = test().run(pipeline).expect_shell_error()?;
        assert_matches!(
            err,
            ShellError::NonZeroExitCode {
                exit_code,
                help: Some(help),
                ..
            } if exit_code.get() == 1 && help.contains("diagnostic-on-stderr")
        );
    }
    Ok(())
}

#[test]
#[deps(TESTBIN_FAIL)]
fn capture_errors_stdout_pipe_does_not_attach_stdout_as_stderr_help() -> Result {
    let err = test()
        .run("do -c { fail 42 } | str length")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::NonZeroExitCode {
            exit_code,
            help: None,
            ..
        } if exit_code.get() == 42
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_FAIL)]
fn capture_errors_works_for_external_with_pipeline() -> Result {
    let err = test()
        .run("do -c {fail} | echo `text`")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 1
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_FAIL)]
fn capture_errors_works_for_external_with_semicolon() -> Result {
    let err = test()
        .run("do -c {fail}; echo `text`")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 1
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_FAIL)]
fn do_with_semicolon_break_on_failed_external() -> Result {
    test()
        .run("do { fail }; `text`")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[deps(TESTBIN_FAIL)]
fn ignore_error_should_work_for_external_command() -> Result {
    test()
        .run("do -i { fail 1 }; echo post")
        .expect_value_eq("post")
}

#[test]
#[deps(TESTBIN_FAIL)]
fn ignore_error_updates_last_exit_code_for_external() -> Result {
    test()
        .run("try { fail }; do -i { fail 0 }; $env.LAST_EXIT_CODE")
        .expect_value_eq(0)
}

#[test]
fn ignore_error_works_with_list_stream() -> Result {
    let _: Value = test().run(r#"do -i { ["a", null, "b"] | ansi strip }"#)?;
    Ok(())
}

// Regression test for #18732: `do -i` must suppress a non-zero exit code even
// when the external command's output is piped downstream (the exit code is only
// checked once the byte stream is drained, which happens inside `collect` here).
#[test]
#[deps(TESTBIN_FAIL)]
fn ignore_error_works_for_external_piped_downstream() -> Result {
    test().run("do -i { fail 1 } | collect").expect_value_eq("")
}

// Regression test for #18732: the same must hold when the external command's
// output is collected into a value (`let` puts the pipeline in value position).
#[test]
#[deps(TESTBIN_FAIL)]
fn ignore_error_works_for_external_collected_into_value() -> Result {
    test()
        .run("let x = do -i { fail 1 }; $x")
        .expect_value_eq("")
}

// `do -i` also ignores an external command terminated by a signal (other than a
// core dump), the same way it does when its output isn't piped or collected.
#[cfg(unix)]
#[rstest]
#[case::piped_downstream("do -i { ^sh -c 'kill -TERM $$' } | collect")]
#[case::collected_into_value("let x = do -i { ^sh -c 'kill -TERM $$' }; $x")]
fn ignore_error_works_for_external_terminated_by_signal(#[case] code: &str) -> Result {
    test().inherit_path().run(code).expect_value_eq("")
}

// Control for the test above: without `-i` the same external reports the signal, so the
// test above can't pass just because `sh` failed to start.
#[cfg(unix)]
#[test]
fn external_terminated_by_signal_errors_without_ignore() -> Result {
    test()
        .inherit_path()
        .run("^sh -c 'kill -TERM $$' | collect")
        .expect_error_code_eq("nu::shell::terminated_by_signal")
}

#[test]
fn run_closure_with_do_using() -> Result {
    test()
        .run("let x = {let var = 3; $var}; do $x")
        .expect_value_eq(3)
}

#[test]
fn required_argument_type_checked() -> Result {
    test()
        .run("do {|x: string| $x} 4")
        .expect_error_code_eq("nu::shell::cant_convert")
}

#[test]
fn optional_argument_type_checked() -> Result {
    test()
        .run("do {|x?: string| $x} 4")
        .expect_error_code_eq("nu::shell::cant_convert")
}

#[rstest]
#[case::record("do {|{$a, b: $c}| [$a $c] } {a: 1, b: 2}", test_value!([1, 2]))]
#[case::list("do {|[$x, ..$rest]| [$x $rest] } [1 2 3]", test_value!([1, [2, 3]]))]
#[case::after_plain_param("do {|n, {$a}| $n + $a } 1 {a: 2}", test_value!(3))]
#[case::each_row("[[a]; [1] [2]] | each {|{$a}| $a * 10 }", test_value!([10, 20]))]
#[case::zip_pairs("[1 2] | zip [3 4] | each {|[$x, $y]| $x * $y }", test_value!([3, 8]))]
#[case::reduce("[[a]; [1] [2]] | reduce --fold 0 {|{$a}, acc| $acc + $a }", test_value!(3))]
#[case::annotated("do {|{$a}: record<a: int>| $a } {a: 1, b: 2}", test_value!(1))]
#[case::annotated_glob(
    "do {|{$p}: record<p: glob>| $p | describe } {p: '*.md'}",
    test_value!("glob")
)]
#[case::default_value("do {|{$a} = {a: 3}| $a }", test_value!(3))]
#[case::optional_param("do {|{$a}?| $a }", test_value!(()))]
#[case::captured("let c = 10; do {|{$a}| $a + $c } {a: 1}", test_value!(11))]
#[case::nested_closure("do (do {|[$p, $q]| {|| $p + $q } } [1 2])", test_value!(3))]
fn closure_pattern_parameter(#[case] code: &str, #[case] expected: Value) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn closure_pattern_parameter_mismatch() -> Result {
    let err = test().run("do {|{$a}| $a } 5").expect_shell_error()?;
    assert_matches!(err, ShellError::PatternMismatch { msg, .. } if msg == "expected a record, got int");
    Ok(())
}

#[test]
fn closure_pattern_parameter_annotation_mismatch() -> Result {
    test()
        .run("do {|{$a}: int| $a } 5")
        .expect_error_code_eq("nu::parser::type_mismatch")
}

#[rstest]
#[case::into_external("do { fail | relay }; 'continued'")]
#[case::into_internal("do { fail | lines }; 'continued'")]
#[case::stored_closure("let c = {|| fail | relay }; do $c; 'continued'")]
#[case::output_piped_on("do { fail | relay } | relay; 'continued'")]
#[case::capture_errors("do -c { fail | relay }; 'continued'")]
#[case::keep_env("do --env { fail | relay }; 'continued'")]
#[case::collect_closure("1 | collect {|x| fail | relay }; 'continued'")]
#[case::stored_catch_closure(
    "let c = {|| fail | relay }; try { error make {msg: x} } catch $c; 'continued'"
)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn checks_pipefail_on_earlier_externals(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[rstest]
#[case::into_external("do { fail | relay } o> out.txt; 'continued'")]
#[case::into_internal("do { fail | lines } o> out.txt; 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn checks_pipefail_on_earlier_externals_redirected_to_file(
    #[ignore] playground: Playground,
    #[case] code: &str,
) -> Result {
    test()
        .cwd(playground.path())
        .run(code)
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[rstest]
#[case::ignore_errors("do -i { fail | relay }; 'continued'")]
#[case::inside_let("let x = do { fail | relay }; 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn ignores_pipefail_on_earlier_externals(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("continued")
}

// Regression tests for #12028: `do -i` must reset the interrupt signal when it swallows
// a Ctrl-C interrupt so commands after `do -i` are not interrupted by the same signal.
#[cfg(unix)]
#[rstest]
#[case::builtin("do -i { kill --signal 2 $nu.pid; sleep 5sec }; print hello")]
#[case::collected("let x = (do -i { kill --signal 2 $nu.pid; sleep 5sec }); print hello")]
#[case::collected_list_stream(
    "let x = (do -i { 1..1000 | each {|x| if $x == 2 { kill --signal 2 $nu.pid }; sleep 50ms; $x } }); print hello"
)]
#[case::collected_byte_stream(
    "let x = (do -i { 1..1000 | each {|x| if $x == 2 { kill --signal 2 $nu.pid }; sleep 50ms; $x } | to text }); print hello"
)]
#[case::list_stream(
    "do -i { 1..1000 | each {|x| if $x == 2 { kill --signal 2 $nu.pid }; sleep 50ms } }; print hello"
)]
#[case::list_stream_interrupt_iter(
    "do -i { 1..1000 | each {|x| if $x == 2 { ^sh -c 'kill -INT $PPID; sleep 0.1' }; $x } }; print hello"
)]
#[case::byte_stream(
    "do -i { 1..1000 | each {|x| if $x == 2 { kill --signal 2 $nu.pid }; sleep 50ms; $x } | to text }; print hello"
)]
#[case::byte_stream_between_chunks(
    "do -i { 1..1000 | each {|x| if $x == 1 { ^sh -c 'kill -INT $PPID; sleep 0.1' }; $x } | to text }; print hello"
)]
// SIGTERM stands in for SIGINT killing the child because macOS CI runs with SIGINT ignored in
// child shells while Nu still installs its own SIGINT handler. The brief initial sleep lets
// `do -i` hand the child stream to the drain before the signal arrives.
#[case::external_signaled(
    "do -i { ^sh -c 'sleep 0.1; kill -INT $PPID; sleep 0.1; kill -TERM $$' }; print hello"
)]
#[case::external_stdin_interrupt(
    "do -i { 1..1000 | each {|x| if $x == 2 { kill --signal 2 $nu.pid }; sleep 50ms; $x } | to text | ^cat o> /dev/null }; print hello"
)]
#[case::open_file_redirected(
    "do -i { job spawn { sleep 50ms; kill --signal 2 $nu.pid }; open --raw /dev/zero } o> /dev/null; print hello"
)]
#[nu_test_support::test]
#[deps(NU)]
fn ignore_error_resets_interrupt_signal(
    #[ignore] playground: Playground,
    #[case] code: &str,
) -> Result {
    let result: CompleteResult = test()
        .cwd(playground.path())
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "hello", "{}", result.stderr);
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, 0);
    Ok(())
}

// When a stream from `do -i` is piped to a downstream command, Ctrl-C while that command reads
// the stream must still stop the downstream command and the script (matching `try`).
#[cfg(unix)]
#[rstest]
#[case::byte_stream_save(
    "do -i { 1..40 | each {|x| if $x == 5 { kill --signal 2 $nu.pid }; sleep 20ms; $x } | to text } | save -f out.txt; print after"
)]
#[case::file_stream_bytes_length(
    "do -i { job spawn { sleep 50ms; kill --signal 2 $nu.pid }; open --raw /dev/zero } | bytes length; print after"
)]
#[case::list_stream_length(
    "do -i { 1..40 | each {|x| if $x == 5 { kill --signal 2 $nu.pid }; sleep 20ms; $x } } | length; print after"
)]
#[case::list_stream_interrupt_iter_length(
    "do -i { 1..40 | each {|x| if $x == 5 { ^sh -c 'kill -INT $PPID; sleep 0.1' }; $x } } | length; print after"
)]
#[case::external_signaled_from_ssv(
    "do -i { ^sh -c 'sleep 0.1; kill -INT $PPID; sleep 0.1; kill -TERM $$' } | from ssv; print after"
)]
#[case::external_stdin_piped(
    "do -i { 1..40 | each {|x| if $x == 5 { kill --signal 2 $nu.pid }; sleep 20ms; $x } | to text | ^cat } | collect; print after"
)]
#[nu_test_support::test]
#[deps(NU)]
fn ignore_error_piped_stream_stops_on_interrupt(
    #[ignore] playground: Playground,
    #[case] code: &str,
) -> Result {
    let result: CompleteResult = test()
        .cwd(playground.path())
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_contains_not("after", &result.stdout);
    assert_contains("Operation interrupted", result.stderr);
    assert_ne!(result.exit_code, 0);
    Ok(())
}

// An external killed by a non-Ctrl-C signal (e.g. SIGKILL/SIGSEGV) inside a `do -i` list stream
// turns that item into `null` and lets the stream continue, rather than ending it like Ctrl-C.
#[cfg(unix)]
#[rstest]
#[case::piped(
    "do -i { [1 2 3 4] | each {|x| if $x == 2 { ^sh -c 'kill -KILL $$' } else { $x } } } | to nuon"
)]
#[case::collected(
    "let x = (do -i { [1 2 3 4] | each {|x| if $x == 2 { ^sh -c 'kill -KILL $$' } else { $x } } }); $x | to nuon"
)]
fn ignore_error_list_stream_continues_after_non_ctrl_c_signal(#[case] code: &str) -> Result {
    test()
        .inherit_path()
        .run(code)
        .expect_value_eq("[1, null, 3, 4]")
}

// Control for the test above: without `-i`, an interrupt stops evaluation before the next command.
#[cfg(unix)]
#[test]
#[deps(NU)]
fn do_without_ignore_errors_stops_on_interrupt() -> Result {
    let code = "do { kill --signal 2 $nu.pid; sleep 5sec }; print hello";
    let result: CompleteResult = test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout, "");
    assert_contains("Operation interrupted", result.stderr);
    assert_ne!(result.exit_code, 0);
    Ok(())
}

// A pending termination signal (SIGTERM with a waiting `finally` block) ends the script like
// `exit`, so `do -i` must neither swallow its interrupt nor clear the interrupt flag.
#[cfg(unix)]
#[rstest]
#[case::builtin("do -i { kill --signal 15 $nu.pid; sleep 5sec }")]
#[case::list_stream(
    "do -i { 1.. | each {|x| if $x == 2 { kill --signal 15 $nu.pid }; sleep 10ms } }"
)]
#[case::list_stream_interrupt_iter(
    "do -i { 1.. | each {|x| if $x == 2 { ^sh -c 'kill -TERM $PPID; sleep 0.1' }; $x } }"
)]
#[case::byte_stream(
    "do -i { 1.. | each {|x| if $x == 2 { kill --signal 15 $nu.pid }; sleep 10ms; $x } | to text }"
)]
#[case::external_signaled(
    "do -i { ^sh -c 'sleep 0.1; kill -TERM $PPID; sleep 0.1; kill -TERM $$' }"
)]
#[case::external_stdin(
    "do -i { 1.. | each {|x| if $x == 2 { kill --signal 15 $nu.pid }; sleep 10ms; $x } | to text | ^cat o> /dev/null }"
)]
#[case::par_each(
    "1.. | par-each {|x| if $x == 2 { kill --signal 15 $nu.pid }; do -i { sleep 10ms } } | ignore"
)]
#[nu_test_support::test]
#[deps(NU)]
fn ignore_error_does_not_swallow_sigterm(#[case] body: &str) -> Result {
    let code = format!("try {{ {body}; print after }} finally {{ print cleanup }}");
    let result: CompleteResult = test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "cleanup", "{}", result.stderr);
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, 128 + 15);
    Ok(())
}
