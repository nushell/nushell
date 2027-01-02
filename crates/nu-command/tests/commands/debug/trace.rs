use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

fn trace(code: &str) -> Result<CompleteResult> {
    let code = format!("debug trace {{ {code} }} | ignore");
    test().run_with_data("let code; nu -n -c $code | complete", code)
}

#[rstest]
#[case::statements("let x = 'a b'; $x | str length", "+ let x = 'a b'\n+ $x | str length")]
#[case::external_with_values(
    "let x = 'a b'; ^cococo $x b (1 + 1)",
    "+ let x = 'a b'\n+ ^cococo $x b (1 + 1)\n+   => ^cococo \"a b\" b 2"
)]
#[case::external_with_streams(
    "^cococo a (^cococo b) ...(seq 1 2)",
    "+ ^cococo a (^cococo b) ...(seq 1 2)\n+   => ^cococo b\n+   => ^cococo a b 1 2"
)]
#[case::external_gets_other_text_than_the_table_shows(
    "let x = 1.0; ^cococo $x 2020-01-01 (\"~/x\")",
    "+ let x = 1.0\n+ ^cococo $x 2020-01-01 (\"~/x\")\n+   => ^cococo 1 2020-01-01 \"~/x\""
)]
#[case::let_with_braces(
    "let r = {a: 1}; let f = {|| 1 }",
    "+ let r = {a: 1}\n+ let f = {|| 1 }"
)]
#[case::with_env(
    "with-env {A: 1} { print a }",
    "+ with-env {A: 1} { print a }\n+   print a"
)]
#[case::after_a_profile(
    "debug profile { 1 } | ignore; print a",
    "+ debug profile { 1 } | ignore\n+ print a"
)]
#[case::external_without_values("^cococo a", "+ ^cococo a")]
#[case::loop_(
    "for i in 1..2 { print $i }",
    "+ for i in 1..2 { print $i }\n+   print $i\n+   print $i"
)]
#[case::only_the_branch_that_runs(
    "if false { print a } else { print b }",
    "+ if false { print a } else { print b }\n+   print b"
)]
#[case::catch(
    "try { ^fail 1 } catch { print c }",
    "+ try { ^fail 1 } catch { print c }\n+   ^fail 1\n+   print c"
)]
#[case::custom_command("def f [] { $in + 1 }; 5 | f", "+ 5 | f\n+   $in + 1")]
#[case::closure(
    "[1] | each {|x| $x } | length",
    "+ [1] | each {|x| $x } | length\n+   $x"
)]
#[case::first_line_only("do {\n  1\n}", "+ do { …\n+   1")]
#[case::not_the_standard_library("use std/assert; assert true", "+ assert true")]
#[nu_test_support::test]
#[deps(NU, TESTBIN_COCOCO, TESTBIN_FAIL)]
fn prints_statements(#[case] code: &str, #[case] expected: &str) -> Result {
    assert_eq!(trace(code)?.stderr.trim_end(), expected);
    Ok(())
}

#[test]
fn returns_the_result_and_keeps_debugging_off() -> Result {
    test()
        .run("let x = 5 | debug trace { $in | each {|x| $x + 1 } }; $x")
        .expect_value_eq(6)
}

/// The closures of a stream only run when it's read.
#[rstest]
#[case::list("[1] | each {|x| $x + 1 }")]
#[case::text("[1] | each {|x| $x + 1 } | to text")]
#[nu_test_support::test]
#[deps(NU)]
fn traces_the_closures_of_a_returned_stream(#[case] code: &str) -> Result {
    assert_contains("+ $x + 1", trace(code)?.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn shows_the_statements_before_an_error() -> Result {
    let result = trace("let x = 1; error make {msg: oops}; print never")?;
    assert_contains("+ let x = 1\n+ error make {msg: oops}\n", &result.stderr);
    assert_contains("oops", &result.stderr);
    assert_eq!(result.stdout, "");
    assert_eq!(result.exit_code, 1);
    Ok(())
}

#[test]
#[deps(NU)]
fn traces_a_sourced_script(playground: Playground) -> Result {
    playground.file("script.nu", "let x = 1\nprint $x")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'debug trace { source script.nu }; print end' | complete")?;
    assert_contains("+   let x = 1\n+   print $x", &result.stderr);
    assert!(!result.stderr.contains("print end"), "{}", result.stderr);
    Ok(())
}

#[test]
#[deps(NU, TESTBIN_COCOCO)]
fn prints_the_value_of_let_with_a_redirection_once(playground: Playground) -> Result {
    let code = "nu -n -c 'debug trace { let x = ^cococo a (1 + 1) e> err.txt }' | complete";
    let result: CompleteResult = test().cwd(playground.path()).run(code)?;
    assert_eq!(
        result.stderr.trim_end(),
        "+ let x = ^cococo a (1 + 1) e> err.txt\n+   => ^cococo a 2"
    );
    Ok(())
}

#[rstest]
#[case::external_stream("fail | relay")]
#[case::collected_list("fail | lines")]
#[case::collected_text("fail | lines | to text")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn checks_pipefail_on_earlier_externals(#[case] code: &str) -> Result {
    test()
        .run(format!("debug trace {{ {code} }}; 'continued'"))
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[deps(NU, TESTBIN_COCOCO)]
fn keeps_the_output_of_an_external_before_another_statement() -> Result {
    let code = "nu -n -c 'debug trace { ^cococo a }; print b' | complete";
    let result: CompleteResult = test().run(code)?;
    assert_eq!(result.stdout, "a\nb\n");
    Ok(())
}

#[rstest]
#[case::err("e>|", "err")]
#[case::out_err("o+e>|", "out\nerr")]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn pipes_the_stderr_of_an_external(#[case] pipe: &str, #[case] expected: &str) -> Result {
    let code = format!(
        "$env.FOO = 'out'; $env.BAR = 'err'
        debug trace {{ echo_env_mixed out-err FOO BAR }} {pipe} str trim"
    );
    test().run(code).expect_value_eq(expected)
}
