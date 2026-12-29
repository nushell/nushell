use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use nu_utils::consts::LINE_SEPARATOR_STR;
use rstest::rstest;
use std::fs;

#[test]
fn tee_save_values_to_file(playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run("1..5 | tee { save copy.txt }")
        .expect_value_eq([1, 2, 3, 4, 5])?;
    assert_eq!(
        ["1", "2", "3", "4", "5", ""].join(LINE_SEPARATOR_STR),
        fs::read_to_string(playground.path().join("copy.txt"))?
    );

    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV)]
fn tee_save_stdout_to_file(playground: Playground) -> Result {
    let code = r#"
        $env.FOO = "teststring"
        echo_env FOO | tee { save copy.txt }
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("teststring")?;

    assert_eq!(
        "teststring\n",
        fs::read_to_string(playground.path().join("copy.txt"))?
    );

    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_STDERR)]
fn tee_save_stderr_to_file(playground: Playground) -> Result {
    let code = r#"
        $env.FOO = "teststring"
        do { echo_env_stderr FOO }
        | tee --stderr { save copy.txt }
        | complete
        | get stderr
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("teststring\n")?;

    assert_eq!(
        "teststring\n",
        fs::read_to_string(playground.path().join("copy.txt"))?
    );

    Ok(())
}

#[test]
#[deps(NU)]
fn tee_single_value_streamable() -> Result {
    let code = "'Hello, world!' | tee { print -e } | print";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;

    assert_eq!(result.exit_code, 0);
    // String streams now get a trailing newline like string values (#14179).
    assert_eq!("Hello, world!\n", result.stdout);
    assert_eq!("Hello, world!\n", result.stderr);

    Ok(())
}

#[test]
#[deps(NU)]
fn tee_single_value_non_streamable() -> Result {
    // Non-streamable values don't have any synchronization point, so we have to wait.
    let code = "
        500 | tee { print -e } | print
        sleep 0.1sec
    ";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;

    assert_eq!(result.exit_code, 0);
    assert_eq!("500\n", result.stdout);
    assert_eq!("500\n", result.stderr);

    Ok(())
}

#[test]
fn tee_closure_error_on_streamable_value_is_returned() -> Result {
    let err = test()
        .run(r#"'ho' | tee { error make {msg: "boom"} }"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    Ok(())
}

#[test]
fn tee_closure_division_by_zero_on_streamable_value_is_returned() -> Result {
    let err = test().run("'ho' | tee { 5 / 0 }").expect_shell_error()?;
    assert!(
        matches!(err, ShellError::DivisionByZero { .. }),
        "expected a division by zero error, got {err:?}"
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV)]
fn tee_closure_error_on_external_output_is_returned() -> Result {
    let code = r#"
        $env.FOO = "teststring"
        echo_env FOO | tee { error make {msg: "boom"} } | collect
    "#;
    let err = test().run(code).expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    Ok(())
}

#[test]
fn tee_closure_error_reaches_lines() -> Result {
    let err = test()
        .run(r#"'ho' | tee { error make {msg: "boom"} } | lines"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    Ok(())
}

#[test]
fn tee_closure_error_on_binary_reaches_each() -> Result {
    let err = test()
        .run(r#"0x[0102] | tee { error make {msg: "boom"} } | each { $in }"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    Ok(())
}

#[test]
fn tee_closure_error_reaches_commands_that_read_the_stream() -> Result {
    for code in [
        r#"0x[0102] | tee { error make {msg: "boom"} } | last"#,
        r#"0x[0102] | tee { error make {msg: "boom"} } | chunks 1 | collect"#,
        r#"0x[0102] | tee { error make {msg: "boom"} } | bytes ends-with 0x[01]"#,
    ] {
        let err = test().run(code).expect_shell_error()?;
        assert_eq!(err.to_string(), "boom", "{code}");
    }
    Ok(())
}

#[rstest]
#[case::list("[1] | tee { fail | relay }; 'continued'")]
#[case::string("'a' | tee { fail | relay }; 'continued'")]
#[case::external_stdout("'a' | relay | tee { fail | relay } | collect; 'continued'")]
#[case::external_stderr(
    "$env.FOO = 'a'; echo_env_stderr FOO | tee --stderr { fail | relay }; 'continued'"
)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_ECHO_ENV_STDERR, TESTBIN_FAIL, TESTBIN_RELAY)]
fn failed_external_in_closure_stops_the_next_statement(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn tee_ignores_earlier_failure_without_pipefail() -> Result {
    test()
        .run("[1] | tee { fail | relay }; 'continued'")
        .expect_value_eq("continued")
}

/// An external whose output doesn't fit in the pipe buffer only exits once the output is read.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEAT_BYTES)]
fn tee_reads_large_closure_output_before_waiting_for_the_external() -> Result {
    test()
        .run("[1] | tee { repeat_bytes 610a 100000 | lines }")
        .expect_value_eq([1])
}
