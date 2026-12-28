use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
#[deps(NU)]
fn interleave_external_commands() -> Result {
    let code = r#"
        (
            interleave
            {
                nu -n -c 'print hello; print world'
                | lines
                | each { "greeter: " ++ $in }
            }
            {
                nu -n -c 'print nushell; print rocks'
                | lines
                | each { "evangelist: " ++ $in }
            }
        )
    "#;
    let out: Vec<String> = test().run(code)?;
    let out = out.iter().map(|s| s.as_str()).collect::<Vec<_>>();
    let out = &out;
    assert_contains("greeter: hello", out);
    assert_contains("greeter: world", out);
    assert_contains("evangelist: nushell", out);
    assert_contains("evangelist: rocks", out);

    Ok(())
}

#[rstest]
#[case::with_input("[1] | interleave { fail }; 'continued'")]
#[case::without_input("interleave { fail }; 'continued'")]
#[case::second_closure("interleave { [1] } { fail }; 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn failed_external_in_closure_stops_the_next_statement(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL)]
fn last_external_in_closure_is_checked_without_pipefail() -> Result {
    test()
        .run("[1] | interleave { fail }; 'continued'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

/// `do -i` ignores the failure. A failed external before the last command of the closure's last
/// pipeline is ignored too, as in `let`.
#[rstest]
#[case::do_ignore_errors("[1] | interleave { do -i { fail } }; 'continued'")]
#[case::before_the_last_command("[1] | interleave { fail | relay }; 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn ignored_failure_in_closure(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("continued")
}

#[cfg(unix)]
#[test]
fn yields_output_before_the_failure() -> Result {
    let code = "
        interleave { ^sh -c 'echo a; exit 3' }
        | each {|item| try { $item | ignore; $item | str trim } catch {|e| $e.exit_code } }
    ";
    test().inherit_path().run(code).expect_value_eq(("a", 3))
}
