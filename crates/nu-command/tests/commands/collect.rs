use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::last("fail | lines | length | collect")]
#[case::stops_next_statement("fail | lines | length | collect; 'continued'")]
#[case::closure_does_not_run("fail | lines | collect { error make -u {msg: 'closure ran'} }")]
#[case::inside_let("let x = (fail | lines | collect); 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn collect_checks_pipefail(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[rstest]
#[case::piped_let("fail | lines | let x; 'continued'")]
#[case::match_subject("match (fail | lines) { _ => 'continued' }")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn implicit_collect_ignores_pipefail(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("continued")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn collect_pipefail_is_caught_by_try() -> Result {
    test()
        .run("try { fail 3 | lines | collect } catch {|e| $e.exit_code }")
        .expect_value_eq(3)
}

// The output must be read before the exit statuses are waited on. Otherwise an external whose
// output doesn't fit in the pipe buffer never exits.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEAT_BYTES)]
fn collect_reads_large_output_before_checking_pipefail() -> Result {
    test()
        .run("repeat_bytes 610a 100000 | lines | collect | length")
        .expect_value_eq(100_000)
}
