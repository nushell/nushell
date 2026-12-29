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
    let code = "500 | tee { print -e } | print";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;

    assert_eq!(result.exit_code, 0);
    assert_eq!("500\n", result.stdout);
    assert_eq!("500\n", result.stderr);

    Ok(())
}

#[test]
#[deps(NU)]
fn tee_single_value_help_example_prints_before_result() -> Result {
    let code = "100 | tee { 1..$in | print } | $in * 5 | print";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;

    assert_eq!(result.exit_code, 0);
    assert!(result.stderr.is_empty());
    let lines: Vec<&str> = result.stdout.lines().collect();
    assert_eq!(lines.last(), Some(&"500"));
    let table_lines = &lines[..lines.len() - 1];
    assert!(table_lines.len() >= 100);
    assert!(table_lines.iter().any(|line| line.contains("100")));

    Ok(())
}

#[test]
fn tee_single_value_completes_before_downstream(playground: Playground) -> Result {
    let code = "
        500 | tee { 1..$in | to text | save out.txt } | do {
            let passed = $in
            let count = (open out.txt | lines | length)
            [$passed, $count]
        }
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([500, 500])
}

#[test]
fn tee_single_value_preserves_metadata(playground: Playground) -> Result {
    let code = r#"
        let downstream = (
            42
            | metadata set --content-type "application/x-test"
            | tee { metadata | get content_type | save meta.txt }
            | metadata
            | get content_type
        )
        let in_closure = (open meta.txt)
        [$downstream, $in_closure]
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["application/x-test", "application/x-test"])
}

#[test]
fn tee_empty_input_runs_closure_synchronously(playground: Playground) -> Result {
    let code = "
        def nothing-out [] {}
        let downstream = (
            nothing-out
            | tee { peek | metadata | get peek.type | save out.txt }
            | peek
            | metadata
            | get peek.type
        )
        let in_closure = (open out.txt)
        [$downstream, $in_closure]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["empty", "empty"])
}

#[test]
fn tee_null_input_preserves_nothing_value(playground: Playground) -> Result {
    let code = "
        let downstream_type = (
            null
            | tee { peek | metadata | get peek.type | save out.txt }
            | peek
            | metadata
            | get peek.type
        )
        let in_closure_type = (open out.txt)
        let value = (null | tee { ignore })
        [$value, $downstream_type, $in_closure_type]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(Value::test_list(vec![
            Value::test_nothing(),
            Value::test_string("nothing"),
            Value::test_string("nothing"),
        ]))
}

#[test]
fn tee_propagates_upstream_error_without_running_closure(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run(r#"error make {msg: "upstream"} | tee { "ran" | save out.txt }"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "upstream");
    assert!(!playground.path().join("out.txt").exists());
    Ok(())
}

#[test]
fn tee_stderr_propagates_upstream_error() -> Result {
    let err = test()
        .run(r#"error make {msg: "upstream"} | tee --stderr { ignore }"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "upstream");
    Ok(())
}

#[test]
fn tee_closure_error_on_non_streamable_value_is_returned() -> Result {
    let err = test()
        .run(r#"42 | tee { error make {msg: "boom"} }; 'continued'"#)
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    Ok(())
}

#[test]
fn tee_closure_division_by_zero_on_non_streamable_value_is_returned() -> Result {
    let err = test().run("42 | tee { 5 / 0 }").expect_shell_error()?;
    assert!(
        matches!(err, ShellError::DivisionByZero { .. }),
        "expected a division by zero error, got {err:?}"
    );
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
#[case::int("1 | tee { fail | relay }; 'continued'")]
#[case::record("{a: 1} | tee { fail | relay }; 'continued'")]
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

#[test]
fn tee_list_stream_early_drop_waits_for_closure(playground: Playground) -> Result {
    let code = "
        let first = (1..2000 | tee { save out.txt } | first 1)
        let lines = (open out.txt | lines | length)
        [($first | first), $lines]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([1, 2000])
}

#[test]
fn tee_byte_stream_early_drop_waits_for_closure(playground: Playground) -> Result {
    let code = r#"
        let first = ("a\nb\nc\n" | tee { 1..500 | to text | save out.txt } | lines | first 1)
        let count = (open out.txt | lines | length)
        [($first | first), $count]
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(Value::test_list(vec![
            Value::test_string("a"),
            Value::test_int(500),
        ]))
}

#[test]
fn tee_closure_early_exit_does_not_block_or_drop_downstream(playground: Playground) -> Result {
    let code = "
        let total = (1..3000 | tee { first 1 | save out.txt } | math sum)
        let saved = (open out.txt | str trim | into int)
        [$total, $saved]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([4_501_500, 1])
}

#[test]
fn tee_infinite_stream_early_exit_both_sides(playground: Playground) -> Result {
    let code = "
        let out = (0.. | tee { first 1 | save out.txt } | first 1)
        let saved = (open out.txt | str trim | into int)
        [($out | first), $saved]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([0, 0])
}
