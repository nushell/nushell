use std::fmt::Display;

use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

fn echo_stdout(msg: impl Display) -> impl Display {
    #[cfg(windows)]
    return format!(r#"cmd.exe /c "echo {msg}""#);

    #[cfg(not(windows))]
    return format!(r#"sh "-c" "echo {msg}""#);
}

fn echo_env_stdout(key: impl Display) -> impl Display {
    #[cfg(windows)]
    return format!(r#"cmd.exe /c "echo %{key}%""#);

    #[cfg(not(windows))]
    return format!(r#"sh "-c" "echo ${key}""#);
}

fn echo_env_stderr(key: impl Display) -> impl Display {
    #[cfg(windows)]
    return format!(r#"cmd.exe /c "echo %{key}% 1>&2""#);

    #[cfg(not(windows))]
    return format!(r#"sh "-c" "echo ${key} 1>&2""#);
}

#[test]
fn timeit_show_stdout() -> Result {
    let code = format!(
        "
        timeit --output {{ do {{ run-external {} }} | complete }}
        | get output.stdout
        | str trim
    ",
        echo_stdout("abcdefg")
    );
    test().inherit_path().run(code).expect_value_eq("abcdefg")
}

#[test]
fn timeit_show_stderr() -> Result {
    let stdout_code = format!(
        "
        with-env {{FOO: bar, FOO2: baz}} {{
            timeit --output {{ do {{ run-external {} }} | complete }}
            | get output.stdout
        }}
    ",
        echo_env_stdout("FOO")
    );
    let stdout: String = test().inherit_path().run(stdout_code)?;
    assert_contains("bar", stdout);

    let stderr_code = format!(
        "
        with-env {{FOO: bar, FOO2: baz}} {{
            timeit --output {{ do {{ run-external {} }} | complete }}
            | get output.stderr
        }}
    ",
        echo_env_stderr("FOO2")
    );
    let stderr: String = test().inherit_path().run(stderr_code)?;
    assert_contains("baz", stderr);
    Ok(())
}

#[test]
fn timeit_show_output() -> Result {
    let code = "timeit --output { 'this is a test' } | get output";
    test().run(code).expect_value_eq("this is a test")
}

#[rstest]
#[case::discarded("timeit")]
#[case::kept("timeit --output")]
#[nu_test_support::test]
fn error_value_from_closure_is_reported(#[case] timeit: &str) -> Result {
    let code = format!(
        "{timeit} {{ [1] | each {{ error make {{ msg: boom, code: 'my::code' }} }} | reduce {{|a b| 1}} }}; 'continued'"
    );
    test().run(code).expect_error_code_eq("my::code")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn earlier_external_in_last_pipeline_is_checked_with_pipefail() -> Result {
    test()
        .run("timeit { fail | relay }; 'continued'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn earlier_external_in_last_pipeline_is_ignored_without_pipefail() -> Result {
    test()
        .run("timeit { fail | relay }; 'continued'")
        .expect_value_eq("continued")
}

/// `let` ignores the failure of an earlier external too.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn earlier_external_in_last_pipeline_is_ignored_when_output_is_kept() -> Result {
    test()
        .run("timeit --output { fail | relay }; 'continued'")
        .expect_value_eq("continued")
}

/// An external whose output doesn't fit in the pipe buffer only exits once the output is read.
#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_REPEAT_BYTES)]
fn large_closure_output_is_read_before_waiting_for_the_external() -> Result {
    test()
        .run("timeit { repeat_bytes 610a 100000 | lines }; 'continued'")
        .expect_value_eq("continued")
}
