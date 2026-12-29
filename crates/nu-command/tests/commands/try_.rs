use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;
use std::fs;

#[test]
fn try_succeed() -> Result {
    test()
        .run("try { 345 } catch { 'hello' }")
        .expect_value_eq(345)
}

#[test]
fn try_catch() -> Result {
    test()
        .run("try { foobarbaz } catch { 'hello' }")
        .expect_value_eq("hello")
}

#[test]
fn catch_can_access_error() -> Result {
    test()
        .run("try { foobarbaz } catch { |err| $err | get raw }")
        .expect_error_code_eq("nu::shell::external_command")
}

#[test]
fn catch_can_access_error_as_dollar_in() -> Result {
    test()
        .run("try { foobarbaz } catch { $in | get raw }")
        .expect_error_code_eq("nu::shell::external_command")
}

#[test]
#[deps(TESTBIN_FAIL)]
fn external_failed_should_be_caught() -> Result {
    test()
        .run("try { fail; 'success' } catch { 'fail' }")
        .expect_value_eq("fail")
}

#[test]
fn loop_try_break_should_be_successful() -> Result {
    test()
        .run("loop { try { break } catch { 'failed'; continue } }; 'successful'")
        .expect_value_eq("successful")
}

#[test]
fn loop_try_break_should_pop_error_handlers() -> Result {
    let code = r#"
        do {
            loop {
                try {
                    break
                } catch {
                    return 'jumped to catch block'
                }
            }
            error make -u {msg: "success"}
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("success", err.to_string());
    Ok(())
}

#[test]
fn loop_nested_try_break_should_pop_error_handlers() -> Result {
    let code = r#"
        do {
            loop {
                try {
                    try {
                        break
                    } catch {
                        return 'jumped to inner catch block'
                    }
                } catch {
                    return 'jumped to outer catch block'
                }
            }
            error make -u {msg: "success"}
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("success", err.to_string());
    Ok(())
}

#[test]
fn loop_try_continue_should_pop_error_handlers() -> Result {
    let code = r#"
        do {
            mut error = false

            loop {
                if $error {
                    error make -u {msg: "success"}
                }

                try {
                    $error = true
                    continue
                } catch {
                    return 'jumped to catch block'
                }
            }
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("success", err.to_string());
    Ok(())
}

#[test]
fn loop_catch_break_should_show_failed() -> Result {
    let code = "
        loop {
            try { invalid 1; continue } catch { break }
        }
        'failed'
    ";

    test().run(code).expect_value_eq("failed")
}

#[test]
fn loop_try_ignores_continue() -> Result {
    let code = "
        mut total = 0
        for i in 0..10 {
            try {
                if ($i mod 2) == 0 { continue }
                $total += 1
            } catch {
                break
            }
        }
        $total
    ";

    test().run(code).expect_value_eq(5)
}

#[test]
fn loop_try_break_on_command_should_show_successful() -> Result {
    test()
        .run("loop { try { ls; break } catch { 'failed'; continue } }")
        .expect_value_eq(())
}

#[test]
fn catch_block_can_use_error_object() -> Result {
    test()
        .run("try {1 / 0} catch {|err| $err | get msg}")
        .expect_value_eq("Division by zero.")
}

#[test]
fn catch_input_type_mismatch_and_rethrow() -> Result {
    let err = test()
        .run("let x: any = 1; try { $x | get 1 } catch {|err| error make { msg: ($err | get msg) } }")
        .expect_error()?;
    assert_contains("Input type not supported", err.to_string());
    Ok(())
}

#[test]
#[deps(NU)]
fn can_catch_infinite_recursion() -> Result {
    let runner = "let commands = $in; nu -n -c $commands";
    let code = r#"def bang [] { try { bang } catch { "Caught infinite recursion" } }; bang"#;
    test()
        .run_with_data(runner, code)
        .expect_value_eq("Caught infinite recursion")
}

#[test]
#[deps(NU)]
fn exit_code_available_in_catch_env() -> Result {
    test()
        .run("try { nu -c 'exit 42' } catch { $env.LAST_EXIT_CODE }")
        .expect_value_eq(42)
}

#[test]
#[deps(NU)]
fn exit_code_available_in_catch() -> Result {
    test()
        .run("try { nu -c 'exit 42' } catch { |e| $e.exit_code }")
        .expect_value_eq(42)
}

#[test]
#[deps(NU)]
fn catches_exit_code_in_assignment() -> Result {
    test()
        .run("let x = try { nu -c 'exit 42' } catch { |e| $e.exit_code }; $x")
        .expect_value_eq(42)
}

#[test]
#[deps(NU)]
fn catches_exit_code_in_expr() -> Result {
    test()
        .run("try { nu -c 'exit 42' } catch { |e| $e.exit_code }")
        .expect_value_eq(42)
}

/// An external failing inside a closure keeps its exit code through the input-value wrapper.
#[rstest]
#[case::error_record("$e.exit_code")]
#[case::last_exit_code("$env.LAST_EXIT_CODE")]
#[nu_test_support::test]
#[deps(TESTBIN_FAIL)]
fn exit_code_of_external_failing_in_each(#[case] expr: &str) -> Result {
    test()
        .run(format!(
            "try {{ [1] | each {{ fail 42 }} }} catch {{|e| {expr} }}"
        ))
        .expect_value_eq(42)
}

/// A failure that `try` handles sets `$env.LAST_EXIT_CODE` to its exit code (1 when it has none),
/// with or without `catch`. `catch` can keep it or reset it, and a `try` that doesn't fail leaves
/// it alone.
#[rstest]
#[case::without_catch_external("try { fail 42 }", 42)]
#[case::without_catch_internal("try { error make {msg: x} }", 1)]
#[case::catch_keeps_it("try { fail 42 } catch { }", 42)]
#[case::catch_resets_it("try { fail 42 } catch { $env.LAST_EXIT_CODE = 0 }", 0)]
#[case::no_failure("try { 'fine' }", 5)]
#[nu_test_support::test]
#[deps(TESTBIN_FAIL)]
fn try_sets_last_exit_code(#[case] code: &str, #[case] expected: i64) -> Result {
    test()
        .run(format!(
            "$env.LAST_EXIT_CODE = 5; {code}; $env.LAST_EXIT_CODE"
        ))
        .expect_value_eq(expected)
}

/// `finally` sees the code of the failure that led to it, and the failure carries on afterwards.
#[test]
#[deps(TESTBIN_FAIL)]
fn finally_sees_last_exit_code() -> Result {
    let code = "
        $env.LAST_EXIT_CODE = 5
        let caught = try {
            try { fail 42 } finally { $env.SEEN = $env.LAST_EXIT_CODE }
            false
        } catch { true }
        [$env.SEEN $caught]
    ";
    test().run(code).expect_value_eq(test_value!([42, true]))
}

#[test]
#[deps(NU)]
fn exit_in_each_is_not_caught() -> Result {
    let code = "try { [1] | each { exit 4 } } catch { print 'caught' }";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_contains_not("caught", &result.stdout);
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, 4);
    Ok(())
}

#[test]
fn prints_only_if_last_pipeline() -> Result {
    test()
        .run("try { 'should not print' }; 'last value'")
        .expect_value_eq("last value")?;

    test()
        .run("try { ['should not print'] | every 1 }; 'last value'")
        .expect_value_eq("last value")
}

#[test]
#[deps(NU, TESTBIN_COCOCO, TESTBIN_FAIL)]
fn try_does_not_leak_output_redirection() -> Result {
    let code = "
        cococo a
        let e = (try { 'ok' })
        cococo b
        let f = (try { 'ok' } catch { 'caught' })
        cococo c
        cococo d
        let g = (try { fail })
        cococo e
        cococo f
    ";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout, "a\nb\nc\nd\ne\nf\n");
    Ok(())
}

#[test]
fn get_error_columns() -> Result {
    test()
        .run(" try { non_existent_command } catch { columns }")
        .expect_value_eq(["msg", "debug", "raw", "rendered", "details"])
}

#[test]
fn get_json_error() -> Result {
    let empty_list = [(); 0];
    test()
        .run("try { non_existent_command } catch { get details | reject labels.span }")
        .expect_value_eq(test_record! {
            "msg" => "External command failed",
            "labels" => [
                test_record! {
                    "text" => "Command `non_existent_command` not found",
                    "location" => test_record! {
                        "file" => "nu-tester-0",
                        "start" => 6,
                        "end" => 26,
                    },
                }
            ],
            "code" => "nu::shell::external_command",
            "url" => (),
            "help" => "`non_existent_command` is neither a Nushell built-in or a known external command",
            "inner" => empty_list,
        })
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn pipefail_works() -> Result {
    test()
        .run("fail | lines | length; 'bbb'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn let_ignores_pipefail() -> Result {
    test()
        .run("try { let x = fail | lines | length; $x } catch {|e| $e.exit_code}")
        .expect_value_eq(0)
}

#[test]
fn try_catch_finally() -> Result {
    test()
        .run("try { 1 / 0 } catch { 'inside catch' } finally { 'this finally' }")
        .expect_value_eq("inside catch")?;

    test()
        .run("try { 'inside try' } catch { 'inside catch' } finally { 'this finally' }")
        .expect_value_eq("inside try")?;

    let err = test()
        .run("try { 1 / 0 } catch { 1 / 0; 'inside catch' } finally { 'this finally' }")
        .expect_error()?;
    assert_contains("division by zero", err.to_string().to_lowercase());
    Ok(())
}

#[test]
fn try_finally() -> Result {
    test().run("try { 0 } finally { 3 }").expect_value_eq(0)?;

    let err = test()
        .run("try { 1 / 0 } finally { 'this finally' }")
        .expect_error()?;
    assert_contains("division by zero", err.to_string().to_lowercase());

    test()
        .run("try { 'inside try' } finally { 'this finally' }")
        .expect_value_eq("inside try")
}

#[test]
fn finally_should_run_before_return() -> Result {
    test()
        .run("def aa [] { try { return 3 } finally { 'this finally' } }; let x = aa; $x == 3")
        .expect_value_eq(true)?;

    test()
        .run("def aa [] { try { 1 / 0 } catch { return 44 } finally { 'this finally' } }; let x = aa; $x == 44")
        .expect_value_eq(true)
}

#[test]
fn return_statement_in_finally_should_be_used() -> Result {
    test()
        .run("def aa [] { try { return 3 } finally { return 4 } }; let x = aa; $x == 4")
        .expect_value_eq(true)
}

#[test]
fn try_finally_with_variable() -> Result {
    test()
        .run("try { 1 / 0 } finally {|x| $x.msg }")
        .expect_error_code_eq("nu::shell::division_by_zero")?;

    test()
        .run("let x = try { 3 } finally {|x| $x == 3 }; $x")
        .expect_value_eq(3)
}

#[test]
#[deps(NU)]
fn try_exit_runs_finally() -> Result {
    let code = "try { exit 3 } finally { print 'this finally' }";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "this finally");
    assert_eq!(result.exit_code, 3);

    let code = "
        try {
            try {
                exit 3
            } finally {
                print 'inner finally'
            }
        } finally {
            print 'outer finally'
        }
    ";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_contains("inner finally", &result.stdout);
    assert_contains("outer finally", &result.stdout);
    assert_eq!(result.exit_code, 3);
    Ok(())
}

#[test]
#[deps(NU)]
fn try_abort_not_run_finally() -> Result {
    let code = "try { exit 3 --abort} finally { print 'this finally' }";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_contains_not("this finally", &result.stdout);
    assert_eq!(result.exit_code, 3);
    Ok(())
}

#[test]
fn catch_finally_with_variable() -> Result {
    test()
        .run("try { 1 / 0 } catch { 33 } finally {|x| $x == 33 }")
        .expect_value_eq(33)?;

    test()
        .run("try { 1 / 0 } catch { 33; error make 'err in catch' } finally {|x| $x.msg == 'err in catch'}")
        .expect_error_code_eq("nu::shell::error")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_ECHO_ENV)]
fn finally_should_not_run_before_try_finished() -> Result {
    let code = "
        with-env { FOO: 'bar' } {
            try { echo_env FOO } finally { 'bb' }
        }
    ";

    test().run(code).expect_value_eq("bar")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_ECHO_ENV)]
fn finally_should_not_run_before_catch_finished() -> Result {
    let code = "
        with-env { FOO: 'bar' } {
            try { 1 / 0 } catch { echo_env FOO } finally { 'bb' }
        }
    ";

    test().run(code).expect_value_eq("bar")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn finally_should_not_run_twice_when_error_in_finally() -> Result {
    let code = r#"
        try {
            fail 0
        } finally {
            error make -u "oh no"
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("oh no", err.to_string());
    Ok(())
}

#[rstest]
#[case::external("fail")]
#[case::pipefail("fail | lines")]
#[case::stream("[1] | each { error make { msg: 'oh no' } }")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn error_in_last_pipeline_of_finally_leaves_the_try(#[case] pipeline: &str) -> Result {
    let code = format!("try {{ try {{ 1 }} finally {{ {pipeline} }} }} catch {{ 'caught' }}");
    test().run(code).expect_value_eq("caught")
}

#[test]
#[deps(TESTBIN_FAIL)]
fn failed_external_in_finally_replaces_the_original_error() -> Result {
    test()
        .run("try { try { fail 3 } finally { fail 4 } } catch {|err| $err.exit_code }")
        .expect_value_eq(4)
}

#[test]
#[deps(NU, TESTBIN_FAIL)]
fn failed_external_in_finally_replaces_the_exit_code() -> Result {
    let code = "try { exit 3 } finally { fail }";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.exit_code, 1);
    Ok(())
}

#[test]
fn try_with_finally_can_be_redirected_to_a_file(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("try { 1 } finally { 2 } o> out.txt")?;
    assert_eq!(fs::read_to_string(playground.path().join("out.txt"))?, "1");
    Ok(())
}

#[test]
fn stream_at_the_end_of_finally_runs(playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run("try { 1 } finally { [a b] | each {|x| $x | save --append log.txt } }")
        .expect_value_eq(1)?;
    assert_eq!(fs::read_to_string(playground.path().join("log.txt"))?, "ab");
    Ok(())
}

/// The output of `finally` never reaches the next command, so it is shown, like that of the earlier
/// pipelines in the block.
#[rstest]
#[case::stdout("let x = try { 1 } finally { cococo hi }; print $x", "hi\n1\n", "")]
#[case::stderr(
    "$env.ERR = 'hi'; try { 1 } finally { echo_env_stderr ERR } | ignore",
    "",
    "hi\n"
)]
#[nu_test_support::test]
#[deps(NU, TESTBIN_COCOCO, TESTBIN_ECHO_ENV_STDERR)]
fn external_at_the_end_of_finally_shows_its_output(
    #[case] child_code: &str,
    #[case] stdout: &str,
    #[case] stderr: &str,
) -> Result {
    let result: CompleteResult = test().run_with_data(
        "let child_code; nu -n -c $child_code | complete",
        child_code,
    )?;
    assert_eq!(result.stdout, stdout);
    assert_eq!(result.stderr, stderr);
    assert_eq!(result.exit_code, 0);
    Ok(())
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn try_wont_generate_extra_output() -> Result {
    test()
        .run("try { fail | is-empty } catch { 'here' }")
        .expect_value_eq("here")
}

#[test]
#[exp(PIPE_FAIL)]
fn try_wont_run_twice_when_no_catch_and_finally_block() -> Result {
    let code = r#"
        do {
            try {}
            let _ = "aa"
            not_real_cmd
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("External command failed", err.to_string());
    Ok(())
}

#[test]
#[exp(PIPE_FAIL)]
fn try_with_just_finally_wont_pop_enclosing_error_handler() -> Result {
    let code = r#"
        try {
            try { let _ = "inner" } finally { let _ = "finally" }
            error make { msg: "error" }
        }
        "outer"
    "#;

    test().run(code).expect_value_eq("outer")
}

// The cases below record the order in which `try`, `catch` and `finally` blocks run in
// `$env.LOG`, so that the handler order (and not just the final value) is asserted. `finally`
// blocks are closures, so a `mut` variable can't be updated there, but the environment can.
#[rstest]
#[case::nested_finally_runs_before_outer_catch(
    r#"
        try {
            try {
                $env.LOG ++= ["try"]
                error make { msg: "bad" }
            } finally {
                $env.LOG ++= ["inner finally"]
            }
        } catch {
            $env.LOG ++= ["outer catch"]
        }
    "#,
    vec!["try", "inner finally", "outer catch"]
)]
#[case::error_after_finally_does_not_continue_the_block(
    r#"
        try {
            try { error make { msg: "bad" } } finally { $env.LOG ++= ["finally"] }
            $env.LOG ++= ["after"]
        } catch {
            $env.LOG ++= ["caught"]
        }
    "#,
    vec!["finally", "caught"]
)]
#[case::error_in_catch_runs_finally_before_outer_catch(
    r#"
        try {
            try {
                error make { msg: "a" }
            } catch {
                error make { msg: "b" }
            } finally {
                $env.LOG ++= ["finally"]
            }
        } catch {|err|
            $env.LOG ++= [$"caught ($err.msg)"]
        }
    "#,
    vec!["finally", "caught b"]
)]
#[case::rethrow_in_catch_runs_finally_before_outer_catch(
    r#"
        try {
            try {
                error make { msg: "a" }
            } catch {|err|
                error make { msg: $"re-($err.msg)" }
            } finally {
                $env.LOG ++= ["finally"]
            }
        } catch {|err|
            $env.LOG ++= [$err.msg]
        }
    "#,
    vec!["finally", "re-a"]
)]
#[case::error_in_finally_replaces_the_original_error(
    r#"
        try {
            try { error make { msg: "a" } } finally { error make { msg: "b" } }
        } catch {|err|
            $env.LOG ++= [$"caught ($err.msg)"]
        }
    "#,
    vec!["caught b"]
)]
#[case::finally_parameter_sees_the_error_when_nested(
    r#"
        try {
            try { error make { msg: "a" } } finally {|err| $env.LOG ++= [$"finally ($err.msg)"] }
        } catch {|err|
            $env.LOG ++= [$"caught ($err.msg)"]
        }
    "#,
    vec!["finally a", "caught a"]
)]
#[case::finally_parameter_is_nothing_on_return(
    "
        def --env foo [] {
            try { return 1 } finally {|value| $env.LOG ++= [($value | describe)] }
        }
        foo
    ",
    vec!["nothing"]
)]
#[case::every_nested_finally_runs_in_order(
    r#"
        try {
            try {
                try { error make { msg: "a" } } finally { $env.LOG ++= ["1"] }
            } finally {
                $env.LOG ++= ["2"]
            }
        } catch {
            $env.LOG ++= ["3"]
        }
    "#,
    vec!["1", "2", "3"]
)]
#[case::error_in_finally_with_nested_catch_does_not_continue_the_block(
    r#"
        try {
            try {
                error make { msg: "a" }
            } finally {
                try { error make { msg: "b" } } catch { $env.LOG ++= ["inner caught"] }
            }
            $env.LOG ++= ["after"]
        } catch {|err|
            $env.LOG ++= [$"caught ($err.msg)"]
        }
    "#,
    vec!["inner caught", "caught a"]
)]
#[case::finally_inside_finally_on_error(
    r#"
        try {
            try {
                error make { msg: "a" }
            } finally {
                try { $env.LOG ++= ["inner try"] } finally { $env.LOG ++= ["inner finally"] }
                $env.LOG ++= ["outer finally"]
            }
            $env.LOG ++= ["after"]
        } catch {
            $env.LOG ++= ["caught"]
        }
    "#,
    vec!["inner try", "inner finally", "outer finally", "caught"]
)]
#[case::return_through_nested_finally_skips_the_rest_of_the_block(
    r#"
        def --env foo [] {
            try {
                try { return 1 } finally { $env.LOG ++= ["inner"] }
                $env.LOG ++= ["after"]
            } finally {
                $env.LOG ++= ["outer"]
            }
            2
        }
        let value = foo
        $env.LOG ++= [$value]
    "#,
    vec![Value::test_string("inner"), Value::test_string("outer"), Value::test_int(1)]
)]
#[case::return_in_try_skips_catch_but_runs_finally(
    r#"
        def --env foo [] {
            try { return 7 } catch { $env.LOG ++= ["catch"] } finally { $env.LOG ++= ["finally"] }
        }
        let value = foo
        $env.LOG ++= [$value]
    "#,
    vec![Value::test_string("finally"), Value::test_int(7)]
)]
#[case::return_in_nested_finally_wins_over_the_error(
    r#"
        def --env foo [] {
            try {
                try { error make { msg: "a" } } finally { return 5 }
            } finally {
                $env.LOG ++= ["outer"]
            }
        }
        let value = foo
        $env.LOG ++= [$value]
    "#,
    vec![Value::test_string("outer"), Value::test_int(5)]
)]
#[case::return_value_stream_is_collected_before_nested_finally(
    r#"
        def --env foo [] {
            try {
                try { return (1..3 | each { $in * 10 }) } finally { $env.LOG ++= ["inner"] }
            } finally {
                $env.LOG ++= ["outer"]
            }
        }
        let value = foo
        $env.LOG ++= [$value]
    "#,
    vec![
        Value::test_string("inner"),
        Value::test_string("outer"),
        Value::test_list(vec![Value::test_int(10), Value::test_int(20), Value::test_int(30)]),
    ]
)]
#[case::handlers_of_a_called_command_run_before_the_callers(
    r#"
        def --env boom [] {
            try { error make { msg: "a" } } finally { $env.LOG ++= ["def finally"] }
        }
        try {
            boom
        } catch {|err|
            $env.LOG ++= [$"caught ($err.msg)"]
        } finally {
            $env.LOG ++= ["caller finally"]
        }
    "#,
    vec!["def finally", "caught a", "caller finally"]
)]
#[case::break_in_try_runs_finally(
    r#"
        for x in [1 2] {
            try { $env.LOG ++= [$"try ($x)"]; break } finally { $env.LOG ++= ["finally"] }
        }
    "#,
    vec!["try 1", "finally"]
)]
#[case::continue_in_try_runs_finally(
    r#"
        for x in [1 2] {
            try { continue } finally { $env.LOG ++= [$"finally ($x)"] }
            $env.LOG ++= ["after"]
        }
    "#,
    vec!["finally 1", "finally 2"]
)]
#[case::break_in_try_skips_catch_but_runs_finally(
    r#"
        for x in [1 2] {
            try { break } catch { $env.LOG ++= ["catch"] } finally { $env.LOG ++= ["finally"] }
        }
    "#,
    vec!["finally"]
)]
#[case::break_in_catch_runs_finally(
    r#"
        for x in [1 2] {
            try { error make { msg: "a" } } catch { break } finally { $env.LOG ++= ["finally"] }
        }
    "#,
    vec!["finally"]
)]
#[case::break_in_finally_abandons_the_error(
    r#"
        for x in [1 2] {
            try { error make { msg: "a" } } finally { $env.LOG ++= [$"finally ($x)"]; break }
        }
        $env.LOG ++= ["done"]
    "#,
    vec!["finally 1", "done"]
)]
#[case::break_through_nested_try_finally(
    r#"
        for x in [1 2] {
            try {
                try { break } finally { $env.LOG ++= ["inner"] }
            } finally {
                $env.LOG ++= ["outer"]
            }
        }
    "#,
    vec!["inner", "outer"]
)]
#[case::break_in_try_finally_leaves_no_stale_finally_behind(
    r#"
        for x in [1 2] {
            try { break } finally { $env.LOG ++= ["finally"] }
        }
        try { error make { msg: "boom" } } catch { $env.LOG ++= ["caught"] }
    "#,
    vec!["finally", "caught"]
)]
#[case::break_in_try_finally_keeps_the_enclosing_catch(
    r#"
        try {
            for x in [1] {
                try { break } finally { $env.LOG ++= ["finally"] }
            }
            error make { msg: "boom" }
        } catch {
            $env.LOG ++= ["caught"]
        }
    "#,
    vec!["finally", "caught"]
)]
#[case::break_unwinds_every_handler_between_the_loop_and_the_break(
    r#"
        for x in [1] {
            try {
                try {
                    try { break } catch {} finally { $env.LOG ++= ["a"] }
                } finally {
                    $env.LOG ++= ["b"]
                }
            } catch {} finally {
                $env.LOG ++= ["c"]
            }
        }
        try { error make { msg: "boom" } } catch { $env.LOG ++= ["caught"] }
    "#,
    vec!["a", "b", "c", "caught"]
)]
fn try_handlers_run_in_order(#[case] code: &str, #[case] expected: Vec<impl IntoValue>) -> Result {
    test()
        .run_multiple(["$env.LOG = []", code, "$env.LOG"])
        .expect_value_eq(expected)
}

#[test]
fn error_in_try_with_only_finally_still_propagates_after_nested_finally() -> Result {
    let code = r#"
        try {
            try { error make { msg: "bad" } } finally { "inner" }
        } finally {
            "outer"
        }
    "#;

    let err = test().run(code).expect_error()?;
    assert_contains("bad", err.to_string());
    Ok(())
}

#[test]
fn nested_try_finally_value_is_seen_by_outer_catch() -> Result {
    test()
        .run("try { try { error make { msg: 'a' } } finally { 'ignored' } } catch { 'caught' }")
        .expect_value_eq("caught")?;

    test()
        .run("try { try { 5 } finally { 'ignored' } } finally { 'ignored too' }")
        .expect_value_eq(5)
}

#[test]
#[deps(NU)]
fn exit_in_nested_try_skips_catch_but_runs_finally() -> Result {
    let code = "
        try {
            try {
                exit 5
            } finally {
                print 'inner finally'
            }
        } catch {
            print 'catch'
        }
        print 'after'
    ";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "inner finally");
    assert_eq!(result.exit_code, 5);

    let code = "
        try { error make { msg: 'a' } } catch { exit 2 } finally { print 'finally' }
        print 'after'
    ";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "finally");
    assert_eq!(result.exit_code, 2);
    Ok(())
}

/// Ctrl-C reaches Nu while the `try` body runs an external that handles SIGINT itself and exits,
/// so the interrupt is still pending when the body ends, returns or fails. `finally` runs to
/// completion and the interrupt is raised after it, without running `catch`, returning a value
/// or reporting the external's failure (#19661). The external sends SIGINT to Nu, then waits so
/// that Nu's handler has set the interrupt flag before the body ends.
#[cfg(unix)]
#[rstest]
#[case::finally("try { ^sh -c 'kill -INT $PPID; sleep 0.5' } finally { print cleanup }")]
#[case::failed_external(
    "try { ^sh -c 'kill -INT $PPID; sleep 0.5; exit 255' } finally { print cleanup }"
)]
#[case::catch_finally(
    "try { ^sh -c 'kill -INT $PPID; sleep 0.5' } catch { print caught } finally { print cleanup }"
)]
#[case::return_(
    "def f [] { try { ^sh -c 'kill -INT $PPID; sleep 0.5'; return 1 } finally { print cleanup } }; f"
)]
#[nu_test_support::test]
#[deps(NU)]
fn finally_runs_when_interrupted_during_try_body(#[case] code: &str) -> Result {
    let result: CompleteResult = test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stdout.trim_end(), "cleanup");
    assert_contains("Operation interrupted", result.stderr);
    assert_ne!(result.exit_code, 0);
    Ok(())
}

/// Ctrl-C while Nushell feeds an external command's stdin inside `try` is caught by `catch`,
/// matching other commands inside `try`.
#[cfg(unix)]
#[test]
#[deps(NU)]
fn catch_runs_when_interrupted_feeding_external_stdin() -> Result {
    let code = "try { 1..100 | each {|x| if $x == 3 { kill --signal 2 $nu.pid }; sleep 20ms; $x } | to text | ^cat o> /dev/null } catch {|e| print $'caught ($e.msg)' }; print after";
    let result: CompleteResult = test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(
        result.stdout.trim_end(),
        "caught Operation interrupted\nafter",
        "{}",
        result.stderr
    );
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, 0);
    Ok(())
}

// `complete`, `ignore`, `save` and `tee` read an external's stdout and stderr on separate pipes.
// A `try` with a handler sits between the two and must hand the external through untouched
// (#19335). `ignore` swallows the `catch` output as well, so `$env.LOG` records whether the
// handlers ran.
#[rstest]
#[case::direct("try { cococo hi } catch { $env.LOG ++= ['catch'] } | ignore", Vec::<&str>::new())]
#[case::closure(
    "do --env { try { cococo hi } catch { $env.LOG ++= ['catch'] } } | ignore",
    Vec::<&str>::new()
)]
#[case::custom_command(
    "def --env f [] { try { cococo hi } catch { $env.LOG ++= ['catch'] } }; f | ignore",
    Vec::<&str>::new()
)]
#[case::finally("try { cococo hi } finally { $env.LOG ++= ['finally'] } | ignore", vec!["finally"])]
#[case::catch_and_finally(
    "try { cococo hi } catch { $env.LOG ++= ['catch'] } finally { $env.LOG ++= ['finally'] } | ignore",
    vec!["finally"]
)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn try_with_handler_passes_succeeding_external_to_ignore(
    #[case] code: &str,
    #[case] expected: Vec<&str>,
) -> Result {
    test()
        .run_multiple(["$env.LOG = []", code, "$env.LOG"])
        .expect_value_eq(expected)
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn rethrowing_catch_in_custom_command_piped_to_ignore() -> Result {
    let code = "
        def run-checked [...cmd] {
            try { run-external ...$cmd } catch { error make {msg: 'command failed'} }
        }
        run-checked cococo hi | ignore
    ";

    test().run(code).expect_value_eq(())
}

#[rstest]
#[case::direct("try { echo_env_mixed out-err OUT ERR } catch { 'catch' } | complete")]
#[case::closure("do { try { echo_env_mixed out-err OUT ERR } catch { 'catch' } } | complete")]
#[case::custom_command(
    "def f [] { try { echo_env_mixed out-err OUT ERR } catch { 'catch' } }; f | complete"
)]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn try_with_catch_passes_external_to_complete(#[case] code: &str) -> Result {
    let result: CompleteResult =
        test().run_multiple(["$env.OUT = 'out'; $env.ERR = 'err'", code])?;
    assert_eq!(result.stdout, "out\n");
    assert_eq!(result.stderr, "err\n");
    assert_eq!(result.exit_code, 0);
    Ok(())
}

#[test]
#[deps(TESTBIN_FAIL)]
fn failing_external_piped_to_ignore_still_runs_catch() -> Result {
    test()
        .run_multiple([
            "$env.LOG = []",
            "try { fail 3 } catch {|err| $env.LOG ++= [$err.exit_code] } | ignore",
            "$env.LOG",
        ])
        .expect_value_eq([3])
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn try_with_catch_passes_external_to_save_stderr(playground: Playground) -> Result {
    let code = "
        $env.OUT = 'out'
        $env.ERR = 'err'
        try { echo_env_mixed out-err OUT ERR } catch { 'catch' } | save -r out.txt --stderr err.txt
    ";

    let () = test().cwd(playground.path()).run(code)?;
    assert_eq!(
        fs::read_to_string(playground.path().join("out.txt"))?,
        "out\n"
    );
    assert_eq!(
        fs::read_to_string(playground.path().join("err.txt"))?,
        "err\n"
    );
    Ok(())
}

/// `finally` gets what the stdout collects to, while the stream goes on with stdout and stderr.
#[rstest]
#[case::parameter(
    "try { echo_env_mixed out-err OUT ERR } finally {|value| $env.LOG ++= [$value] } | complete"
)]
#[case::input("try { echo_env_mixed out-err OUT ERR } finally { $env.LOG ++= [$in] } | complete")]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn try_with_finally_passes_external_to_complete(#[case] code: &str) -> Result {
    let mut tester = test();
    let () = tester.run("$env.LOG = []; $env.OUT = 'out'; $env.ERR = 'err'")?;
    let result: CompleteResult = tester.run(code)?;
    assert_eq!(result.stdout, "out\n");
    assert_eq!(result.stderr, "err\n");
    tester.run("$env.LOG").expect_value_eq(["out"])
}

/// With pipefail on, `try` reads the output before it waits for the exit status: a child that
/// fills a pipe nobody reads never exits. If that breaks, this test hangs instead of failing.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEATER)]
fn try_with_catch_waits_for_big_output_without_hanging() -> Result {
    let result: CompleteResult =
        test().run("try { repeater x 300000 } catch { 'catch' } | complete")?;
    assert_eq!(result.stdout.len(), 300000);
    assert_eq!(result.exit_code, 0);
    Ok(())
}

/// A plain `try` hands a stream on without waiting for its externals to exit, and `try` with
/// `catch` reads the output before it waits, so neither hangs on more output than a pipe holds.
/// If that breaks, the big-output cases hang.
#[rstest]
#[case::plain("try { repeater x 300000 } | str length", 300000)]
#[case::catch("try { repeater x 300000 } catch { 'catch' } | str length", 300000)]
#[case::lines("try { repeater x 300000 | lines } | length", 1)]
#[case::keeps_byte_stream("try { repeater x 300000 } | describe", "byte stream")]
#[case::still_catches_failure("try { fail 3 | lines } catch { 'caught' }", "caught")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEATER, TESTBIN_FAIL)]
fn try_pipefail_does_not_hang_on_big_output(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// A plain `try` hands the stream on, so the steps after the external stay lazy: `first 1` runs
/// `each` once. `try` with `catch` reads its output first, like `collect`, so the steps run before
/// the failure reaches `catch`. `log.txt` records each run.
#[rstest]
#[case::lazy(
    "try { cococo a b c | split row ' ' | each {|x| $x | save -a log.txt; $x } } | first 1",
    "a"
)]
#[case::catch_reads_first(
    "$env.ERR = 'boom'; try { echo_env_stderr_fail ERR o+e>| lines | each {|x| $x | save -a log.txt; $x } } catch { '' }",
    "boom"
)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_COCOCO, TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn try_runs_later_steps_as_their_output_is_read(
    #[ignore] playground: Playground,
    #[case] code: &str,
    #[case] runs: &str,
) -> Result {
    let _: Value = test().cwd(playground.path()).run(code)?;
    let log = fs::read_to_string(playground.path().join("log.txt")).unwrap_or_default();
    assert_eq!(log, runs);
    Ok(())
}

/// A plain `try` doesn't wait for the externals of a stream it hands on: they may only exit once
/// the next command reads them. A failure after that is ignored, as without pipefail. A stream
/// that `try` drains itself (here, into a value) is still waited for, so its failure is caught.
#[rstest]
#[case::output_goes_on("try { nu -n -c 'print hi; exit 3' | lines } | length", 1)]
// More output than a pipe holds, but finite, so a child that outlives the closed pipe still ends.
#[case::big_producer(
    "try { nu -n -c 'for _ in 1..200000 { print y }' } | lines | first 3",
    vec!["y", "y", "y"]
)]
#[case::complete_gets_exit_code("try { fail 3 } | complete | get exit_code", 3)]
#[case::drained_failure_is_caught("try { fail 3 }", ())]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(NU, TESTBIN_FAIL)]
fn plain_try_hands_a_stream_on_without_waiting(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// When the external fails, the error takes the place of its output and nothing is left to read
/// its captured stderr, so it goes to the shell's stderr, as an uncaptured stderr would. That
/// includes `ignore --stderr`, which only gets the `catch` output.
#[rstest]
#[case::catch("$env.ERR = 'boom'; try { echo_env_stderr_fail ERR } catch { 'catch' } | ignore")]
#[case::plain_try("$env.ERR = 'boom'; try { echo_env_stderr_fail ERR } | ignore")]
#[case::ignore_stderr(
    "$env.ERR = 'boom'; try { echo_env_stderr_fail ERR } catch { 'catch' } | ignore --stderr | ignore"
)]
#[nu_test_support::test]
#[deps(NU, TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn failing_external_stderr_is_shown_when_try_takes_over(#[case] child_code: &str) -> Result {
    let result: CompleteResult = test().run_with_data(
        "let child_code; nu -n --experimental-options '[pipefail=true]' -c $child_code | complete",
        child_code,
    )?;
    assert_eq!(result.stdout, "");
    assert_eq!(result.stderr, "boom\n");
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn failing_external_stderr_follows_stderr_redirection(playground: Playground) -> Result {
    let code = "
        $env.ERR = 'boom'
        do { try { echo_env_stderr_fail ERR } catch { 'catch' } | ignore } e> err.txt
    ";

    let () = test().cwd(playground.path()).run(code)?;
    assert_eq!(
        fs::read_to_string(playground.path().join("err.txt"))?,
        "boom\n"
    );
    Ok(())
}

#[rstest]
#[case::inline("try { error make {msg: boom} } catch {|{$msg}| $msg }")]
#[case::closure_value(
    "let handler = {|{$msg}| $msg }; try { error make {msg: boom} } catch $handler"
)]
fn catch_destructures_error(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("boom")
}

// The last call in a `try` block runs with the stderr mode of the command after the `try`. When
// that command is `complete`, `ignore`, `save` or `tee`, a failing internal call returns its error
// as a value for it to handle. `try` raises that value, so `catch` and `finally` still run.
#[rstest]
#[case::direct("try { error make {msg: 'boom'} } catch { $env.LOG ++= ['catch'] } | ignore", vec!["catch"])]
#[case::custom_command_in_body(
    "def boom [] { error make {msg: 'boom'} }; try { boom } catch { $env.LOG ++= ['catch'] } | ignore",
    vec!["catch"]
)]
#[case::closure(
    "do --env { try { error make {msg: 'boom'} } catch { $env.LOG ++= ['catch'] } } | ignore",
    vec!["catch"]
)]
#[case::custom_command(
    "def --env f [] { try { error make {msg: 'boom'} } catch { $env.LOG ++= ['catch'] } }; f | ignore",
    vec!["catch"]
)]
#[case::finally(
    "try { error make {msg: 'boom'} } catch { $env.LOG ++= ['catch'] } finally { $env.LOG ++= ['finally'] } | ignore",
    vec!["catch", "finally"]
)]
fn internal_error_piped_to_ignore_runs_handlers(
    #[case] code: &str,
    #[case] expected: Vec<&str>,
) -> Result {
    test()
        .run_multiple(["$env.LOG = []", code, "$env.LOG"])
        .expect_value_eq(expected)
}

#[rstest]
#[case::plain_try("try { error make {msg: 'boom'} } | ignore", ())]
#[case::tee(
    "try { error make {msg: 'boom'} } catch { 'caught' } | tee { ignore }",
    "caught"
)]
#[case::ignore_stderr(
    "try { error make {msg: 'boom'} } catch { 'caught' } | ignore --stderr",
    "caught"
)]
fn internal_error_piped_on_gives_the_catch_output(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn internal_error_piped_to_save_saves_the_catch_output(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("try { error make {msg: 'boom'} } catch { 'caught' } | save out.txt")?;
    assert_eq!(
        fs::read_to_string(playground.path().join("out.txt"))?,
        "caught"
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn internal_error_piped_to_complete_completes_the_catch_external() -> Result {
    let result: CompleteResult =
        test().run("try { error make {msg: 'boom'} } catch { cococo caught } | complete")?;
    assert_eq!(result.stdout, "caught\n");
    assert_eq!(result.exit_code, 0);
    Ok(())
}

/// Without `catch`, `finally` gets the error as a record, as it does without the pipe, and the error
/// still leaves the `try`.
#[test]
fn finally_gets_the_internal_error_piped_to_ignore(playground: Playground) -> Result {
    let code = "try { error make {msg: 'boom'} } finally {|err| $err.msg | save msg.txt } | ignore";

    let err = test()
        .cwd(playground.path())
        .run(code)
        .expect_labeled_error()?;
    assert_eq!(err.msg, "boom");
    assert_eq!(
        fs::read_to_string(playground.path().join("msg.txt"))?,
        "boom"
    );
    Ok(())
}

/// An error raised in `catch` gets the same treatment before `finally` runs: it is the one that
/// leaves the `try`, not the error the `try` block raised.
#[test]
fn error_raised_in_catch_piped_to_ignore_leaves_the_try() -> Result {
    let code = "
        try { error make {msg: 'from try'} } catch { error make {msg: 'from catch'} } finally { null }
        | ignore
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "from catch");
    Ok(())
}

/// When only `finally` handles an error that the `try` got as a value, `finally` gets it as a
/// record, and then it goes on to the next command as that value, as it would without `finally`:
/// `ignore --stderr` swallows it.
#[rstest]
#[case::try_block(
    "try { error make {msg: 'boom'} } finally {|err| $env.LOG ++= [$err.msg] } | ignore --stderr",
    vec!["boom"]
)]
#[case::catch_block(
    "try { error make {msg: 'boom'} } catch { error make {msg: 'from catch'} } finally {|err| $env.LOG ++= [$err.msg] } | ignore --stderr",
    vec!["from catch"]
)]
fn internal_error_through_finally_reaches_ignore_stderr(
    #[case] code: &str,
    #[case] expected: Vec<&str>,
) -> Result {
    test()
        .run_multiple(["$env.LOG = []", code, "$env.LOG"])
        .expect_value_eq(expected)
}

/// `each` yields 1, then an error, which only comes up once the stream is read.
const FAILING_STREAM: &str =
    "1..3 | each {|x| if $x == 2 { error make {msg: 'boom'} } else { $x } }";

// #16083
#[rstest]
#[case::next_command("try { STREAM } | where true", vec![1])]
#[case::parentheses("(try { STREAM }) | where true", vec![1])]
#[case::custom_command("def f [] { try { STREAM } }; f | where true", vec![1])]
#[case::early_return("def f [] { try { return (STREAM) } }; f | where true", vec![1])]
#[case::byte_stream("try { STREAM | to text } | lines | into int", vec![1])]
#[case::error_comes_first("try { STREAM | skip 1 } | where true", Vec::<i64>::new())]
#[case::nested("try { try { STREAM } | where true } catch { [9] }", vec![1])]
#[case::nested_return("def f [] { try { try { return (STREAM) } } catch { [9] } }; f", vec![1])]
fn plain_try_ends_a_stream_at_its_error(#[case] code: &str, #[case] expected: Vec<i64>) -> Result {
    test()
        .run(code.replace("STREAM", FAILING_STREAM))
        .expect_value_eq(expected)
}

#[test]
fn plain_try_still_streams() -> Result {
    test()
        .run("try { 1.. | each {|x| $x * 2 } } | first 3")
        .expect_value_eq([2, 4, 6])
}

#[test]
#[deps(NU)]
fn plain_try_does_not_hold_back_exit_in_a_stream() -> Result {
    let code = "try { 1..3 | each {|x| if $x == 2 { exit 4 } else { $x } } } | where true";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.exit_code, 4);
    Ok(())
}

/// At the prompt, Ctrl-C reaches only the external, which then fails with its signal.
/// SIGTERM stands in for it here, because the macOS CI runs with SIGINT ignored.
#[cfg(unix)]
#[test]
fn plain_try_does_not_hold_back_ctrl_c_on_an_external_in_a_stream() -> Result {
    let code = "
        try { 1..3 | each {|x| if $x == 2 { ^sh -c 'kill -TERM $$' } else { $x } } } | where true
    ";
    test()
        .inherit_path()
        .run(code)
        .expect_error_code_eq("nu::shell::terminated_by_signal")
}

#[rstest]
#[case::list_stream("def f [] { try { return (STREAM) } catch {|err| $err.msg } }; f")]
#[case::byte_stream("def f [] { try { return (STREAM | to text) } catch {|err| $err.msg } }; f")]
#[case::outer_catch(
    "def f [] { try { try { return (STREAM) } finally { } } catch {|err| $err.msg } }; f"
)]
fn catch_gets_the_error_of_a_returned_stream(#[case] code: &str) -> Result {
    let message: String = test().run(code.replace("STREAM", FAILING_STREAM))?;
    assert_contains("boom", message);
    Ok(())
}

#[test]
fn return_in_try_with_catch_returns_the_values() -> Result {
    test()
        .run("def f [] { try { return (1..3 | each {|x| $x * 2 }) } catch { 9 }; 7 }; f")
        .expect_value_eq([2, 4, 6])
}

#[rstest]
#[case::plain_stream("def f [] { try { return (fail 3 | lines) }; 7 }; f | length", 0)]
#[case::catch("def f [] { try { return (fail 3 | lines) } catch { 8 } }; f", 8)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn failing_external_in_a_returned_pipeline_stays_in_the_try(
    #[case] code: &str,
    #[case] expected: i64,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// SIGTERM and SIGHUP end a script only after its `finally` blocks have run.
#[cfg(unix)]
const SIGTERM_EXIT_CODE: i64 = 128 + 15;

#[cfg(unix)]
fn run_script(code: &str) -> Result<CompleteResult> {
    test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)
}

#[cfg(unix)]
#[rstest]
#[case::builtin("sleep 5sec")]
#[case::loop_("loop { sleep 10ms }")]
#[case::stream("1.. | each { sleep 10ms } | ignore")]
#[case::par_each("1..1000 | par-each { sleep 10ms } | ignore")]
#[case::catch_in_par_each("1.. | par-each { try { sleep 10ms } catch { } } | ignore")]
#[case::external_that_ends("^sh -c 'sleep 0.3'")]
#[case::return_("return (1.. | each { sleep 10ms })")]
#[nu_test_support::test]
#[deps(NU)]
fn sigterm_runs_finally_and_ends_the_script(#[case] body: &str) -> Result {
    let result = run_script(&format!(
        "def f [] {{
            try {{ kill --signal 15 $nu.pid; {body} }} catch {{ print caught }} finally {{ print cleanup }}
            print after
        }}
        f"
    ))?;
    assert_eq!(result.stdout.trim_end(), "cleanup", "{}", result.stderr);
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[cfg(unix)]
#[test]
#[deps(NU)]
fn sigterm_runs_all_nested_finally_blocks_to_the_end() -> Result {
    let result = run_script(
        "try {
            try { kill --signal 15 $nu.pid; sleep 5sec } finally {
                try { error make {msg: oops} } catch { print handled }
                for i in 1..2 { sleep 1ms; print $i }
            }
        } finally { print outer }",
    )?;
    assert_eq!(result.stdout.trim_end(), "handled\n1\n2\nouter");
    assert_eq!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[cfg(unix)]
#[test]
#[deps(NU)]
fn sigterm_ends_the_script_even_if_finally_fails() -> Result {
    let result = run_script(
        "try {
            try { kill --signal 15 $nu.pid; sleep 5sec } finally { error make {msg: oops} }
        } catch { print caught }
        print after",
    )?;
    assert_eq!(result.stdout, "");
    assert_eq!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::no_finally("try { kill --signal 15 $nu.pid; sleep 5sec } catch { print caught }")]
#[case::finally_is_over("try { } finally { }; kill --signal 15 $nu.pid; sleep 5sec")]
#[case::finally_is_over_but_a_job_has_the_stack(
    "try { job spawn { sleep 1hr } | ignore } finally { }
    kill --signal 15 $nu.pid; ^sh -c 'sleep 1' o+e> /dev/null"
)]
#[case::second_signal(
    "try { kill --signal 15 $nu.pid; sleep 5sec } finally {
        kill --signal 15 $nu.pid; sleep 5sec; print cleanup
    }"
)]
#[nu_test_support::test]
#[deps(NU)]
fn sigterm_ends_the_script_at_once_if_no_finally_waits(#[case] code: &str) -> Result {
    let result = run_script(code)?;
    assert_eq!(result.stdout, "");
    assert_ne!(result.exit_code, 0);
    assert_ne!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::default("", "cleanup", 128 + 1)]
#[case::ignored_as_with_nohup("trap '' HUP;", "done\ncleanup", 0)]
#[nu_test_support::test]
#[deps(NU)]
fn sighup_runs_finally_unless_it_is_ignored(
    #[case] setup: &str,
    #[case] stdout: &str,
    #[case] exit_code: i64,
) -> Result {
    let code = "try { kill --signal 1 $nu.pid; sleep 200ms; print done } finally { print cleanup }";
    let result: CompleteResult = test().inherit_path().run_with_data(
        format!(r#"let code; ^sh -c "{setup} exec nu -n -c \"$1\"" sh $code | complete"#),
        code,
    )?;
    assert_eq!(result.stdout.trim_end(), stdout, "{}", result.stderr);
    assert_eq!(result.exit_code, exit_code);
    Ok(())
}
