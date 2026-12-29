use crate::repl::tests::{TestResult, fail_test, run_test, run_test_contains};
use rstest::rstest;
use std::process::Command;

// cargo version prints a string of the form:
// cargo 1.60.0 (d1fd9fe2c 2022-03-01)

#[test]
fn known_external_runs() -> TestResult {
    run_test_contains(r#"extern "cargo version" []; cargo version"#, "cargo")
}

#[test]
fn known_external_unknown_flag() -> TestResult {
    run_test_contains(r#"extern "cargo" []; cargo --version"#, "cargo")
}

/// GitHub issues #5179, #4618
#[test]
fn known_external_alias() -> TestResult {
    run_test_contains(
        r#"extern "cargo version" []; alias cv = cargo version; cv"#,
        "cargo",
    )
}

/// GitHub issues #5179, #4618
#[test]
fn known_external_subcommand_alias() -> TestResult {
    run_test_contains(
        r#"extern "cargo version" []; alias c = cargo; c version"#,
        "cargo",
    )
}

/// GitHub issue #17854
#[test]
fn known_external_alias_shadows_decl_name() -> TestResult {
    run_test_contains(
        "extern echo []; alias old-echo = echo; alias echo = old-echo hello; echo",
        "hello",
    )
}

/// GitHub issue #17854
#[test]
fn known_external_self_referential_alias() -> TestResult {
    run_test_contains("extern echo []; alias echo = echo hello; echo", "hello")
}

#[test]
fn known_external_complex_unknown_args() -> TestResult {
    run_test_contains(
        "extern echo []; echo foo -b -as -9 --abc -- -Dxmy=AKOO - bar",
        "foo -b -as -9 --abc -- -Dxmy=AKOO - bar",
    )
}

#[test]
fn known_external_from_module() -> TestResult {
    run_test_contains(
        "module spam {
            export extern echo []
        }

        use spam echo
        echo foo -b -as -9 --abc -- -Dxmy=AKOO - bar
        ",
        "foo -b -as -9 --abc -- -Dxmy=AKOO - bar",
    )
}

#[test]
fn known_external_short_flag_batch_arg_allowed() -> TestResult {
    run_test_contains("extern echo [-a, -b: int]; echo -ab 10", "-b 10")
}

/// The program reads `b` as the value of `-a`, as `git commit -amf` does (#5923, #19639).
#[test]
fn known_external_short_flag_batch_attached_value() -> TestResult {
    run_test_contains("extern echo [-a: string, -b]; echo -ab 10", "-ab 10")
}

#[test]
fn known_external_short_flag_batch_attached_value_with_positionals() -> TestResult {
    run_test_contains(
        "extern echo [-a: string, -b: int]; echo -ab 10 20",
        "-ab 10 20",
    )
}

/// `b` is the value of `-a`, so it must be an int, as in `echo -a b 10`.
#[test]
fn known_external_short_flag_batch_attached_value_wrong_type() -> TestResult {
    fail_test("extern echo [-a: int, -b]; echo -ab 10", "expected int")
}

#[test]
fn known_external_missing_positional() -> TestResult {
    fail_test("extern echo [a]; echo", "missing_positional")
}

#[test]
fn known_external_type_mismatch() -> TestResult {
    fail_test("extern echo [a: int]; echo 1.234", "mismatch")
}

#[test]
fn known_external_missing_flag_param() -> TestResult {
    fail_test(
        "extern echo [--foo: string]; echo --foo",
        "missing_flag_param",
    )
}

#[test]
fn known_external_misc_values() -> TestResult {
    run_test(
        "
            let x = 'abc'
            extern echo [...args]
            echo $x ...[ a b c ]
        ",
        "abc a b c",
    )
}

/// GitHub issue #7822
#[test]
fn known_external_subcommand_from_module() -> TestResult {
    let output = Command::new("cargo").arg("add").arg("-h").output()?;
    run_test(
        "
            module cargo {
                export extern add []
            };
            use cargo;
            cargo add -h
        ",
        String::from_utf8(output.stdout)?.trim(),
    )
}

/// GitHub issue #7822
#[test]
fn known_external_aliased_subcommand_from_module() -> TestResult {
    let output = Command::new("cargo").arg("add").arg("-h").output()?;
    run_test(
        "
            module cargo {
                export extern add []
            };
            use cargo;
            alias cc = cargo add;
            cc -h
        ",
        String::from_utf8(output.stdout)?.trim(),
    )
}

#[test]
fn known_external_arg_expansion() -> TestResult {
    run_test(
        "
            extern echo [];
            echo ~/foo
        ",
        &dirs::home_dir()
            .expect("can't find home dir")
            .join("foo")
            .to_string_lossy(),
    )
}

#[test]
fn known_external_arg_quoted_no_expand() -> TestResult {
    run_test(
        r#"
            extern echo [];
            echo "~/foo"
        "#,
        "~/foo",
    )
}

#[test]
fn known_external_arg_internally_quoted_options() -> TestResult {
    run_test(
        r#"
            extern echo [];
            echo --option="test"
        "#,
        "--option=test",
    )
}

/// The program gets the arguments as they were typed, as it does after `^`.
#[rstest]
// #14574
#[case::short_flag("-o 1 x -f")]
#[case::short_flag_of_another_command("run python -m build")]
#[case::long_flag("--option 1 --flag")]
#[case::version("3.10 1.0 --value 1.10 --value=1.10 --unknown 1.10")]
#[case::int("007 0x10 1_000 --option 0x10")]
#[case::float("1e3 --value nan")]
#[case::unit("10kb 1.5GB 5min --value 10kb")]
#[case::date("2024-01-01 --value 2024-01-01")]
#[case::range("1..3")]
#[case::null("null")]
#[case::bool("true --help=false")]
fn known_external_gets_arguments_as_typed(#[case] args: &str) -> TestResult {
    run_test(
        &format!(
            "extern echo [--help(-h), --option(-o): int, --flag(-f), --module(-m), --value: any, ...rest]
            echo {args}"
        ),
        args,
    )
}

#[test]
fn known_external_gets_values_of_variables() -> TestResult {
    run_test(
        "extern echo [--option(-o): int, ...rest]; let x = 1.10; echo -o (1 + 1) $x",
        "-o 2 1.1",
    )
}
