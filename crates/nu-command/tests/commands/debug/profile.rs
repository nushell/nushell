use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

// The first row's source is the whole `debug profile` call, which spans two lines here.
#[rstest]
#[case::first_line_only("debug profile {\n1 } | first | get source", "debug profile { ...")]
#[case::every_line(
    "debug profile --expand-source {\n1 } | first | get source",
    "debug profile --expand-source {\n1 }"
)]
fn source_of_a_multiline_call(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

// A profiler left running would slow down everything evaluated after the failure.
#[test]
fn failing_closure_stops_the_profiler() -> Result {
    let mut tester = test();
    tester
        .run("debug profile { error make { msg: boom } }")
        .expect_shell_error()?;

    assert!(!tester.engine_state.is_debugging());
    Ok(())
}

// Pipefail is off, because its check would also report the failed external.
#[rstest]
#[case::external("debug profile { fail }", "nu::shell::non_zero_exit_code")]
#[case::list_stream(
    "debug profile { [1] | each { error make { msg: boom, code: 'my::code' } } }",
    "my::code"
)]
#[case::error_value(
    "debug profile { [1] | each { error make { msg: boom, code: 'my::code' } } | reduce {|a b| 1} }",
    "my::code"
)]
#[nu_test_support::test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL)]
fn error_in_closure_output_is_reported(#[case] code: &str, #[case] error_code: &str) -> Result {
    test().run(code).expect_error_code_eq(error_code)
}

/// `into string` marks its output as text without checking that it is valid UTF-8, so collecting it
/// into a value would fail.
#[test]
#[deps(TESTBIN_REPEAT_BYTES)]
fn closure_output_with_invalid_utf8_is_not_an_error() -> Result {
    test()
        .run("debug profile { repeat_bytes ff 1 | into string }; 'continued'")
        .expect_value_eq("continued")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn earlier_external_in_last_pipeline_is_checked_with_pipefail() -> Result {
    test()
        .run("debug profile { fail | relay }")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn earlier_external_in_last_pipeline_is_ignored_without_pipefail() -> Result {
    test()
        .run("debug profile { fail | relay }; 'continued'")
        .expect_value_eq("continued")
}

/// An external whose output doesn't fit in the pipe buffer only exits once the output is read.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEAT_BYTES)]
fn large_closure_output_is_read_before_waiting_for_the_external() -> Result {
    test()
        .run("debug profile { repeat_bytes 610a 100000 | lines }; 'continued'")
        .expect_value_eq("continued")
}
