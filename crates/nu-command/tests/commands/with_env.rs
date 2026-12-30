use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn with_env_extends_environment() -> Result {
    test()
        .run("with-env { FOO: BARRRR } {echo $env} | get FOO")
        .expect_value_eq("BARRRR")
}

#[test]
fn with_env_shorthand() -> Result {
    test()
        .run("FOO=BARRRR echo $env | get FOO")
        .expect_value_eq("BARRRR")
}

#[rstest]
#[case::shorthand("CONFIG=Release echo_env CONFIG")]
#[case::with_env("with-env {CONFIG: Release} { echo_env CONFIG }")]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV)]
fn string_config_reaches_external(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("Release")
}

#[rstest]
#[case::shorthand(
    "let cfg = { show_banner: false }; CONFIG=$cfg config=Release do { $env.config }"
)]
#[case::with_env(
    "let cfg = { show_banner: false }; with-env {CONFIG: $cfg, config: Release} { $env.config }"
)]
#[nu_test_support::test]
fn last_config_value_wins(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("Release")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn shorthand_doesnt_reorder_arguments() -> Result {
    test()
        .run("FOO=BARRRR cococo first second")
        .expect_value_eq("first second")
}

#[test]
fn with_env_shorthand_trims_quotes() -> Result {
    test()
        .run("FOO='BARRRR' echo $env | get FOO")
        .expect_value_eq("BARRRR")
}

#[test]
fn with_env_and_shorthand_same_result() -> Result {
    let actual_shorthand: String = test().run("FOO='BARRRR' echo $env | get FOO")?;
    let actual_normal: String = test().run("with-env { FOO: BARRRR } {echo $env} | get FOO")?;

    assert_eq!(actual_shorthand, actual_normal);
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn test_redirection2() -> Result {
    test()
        .run("let x = (FOO=BAR cococo niceenvvar); $x | str trim | str length")
        .expect_value_eq(10)
}

#[test]
fn with_env_hides_variables_in_parent_scope() -> Result {
    let code = r#"
        $env.FOO = "1"
        let before = $env.FOO
        let during = (with-env { FOO: null } { $env.FOO })
        let after = $env.FOO
        [$before $during $after]
    "#;

    test().run(code).expect_value_eq(("1", (), "1"))
}

#[test]
fn with_env_shorthand_can_not_hide_variables() -> Result {
    let code = r#"
        $env.FOO = "1"
        let before = $env.FOO
        let during = (FOO=null do { $env.FOO })
        let after = $env.FOO
        [$before $during $after]
    "#;

    test().run(code).expect_value_eq(("1", "null", "1"))
}

#[test]
fn with_env_converts_like_load_env() -> Result {
    let code = r#"
        $env.ENV_CONVERSIONS = { TESTENVVAR: { from_string: { split row "," } } }
        with-env { TESTENVVAR: "x,y", pAtH: "a" } { [$env.TESTENVVAR $env.PATH] }
    "#;

    test()
        .run(code)
        .expect_value_eq(test_value!([["x", "y"], ["a"]]))
}

#[test]
fn with_env_of_env_conversions_converts_every_variable() -> Result {
    let code = r#"
        $env.OTHER = "a,b"
        with-env { ENV_CONVERSIONS: { OTHER: { from_string: { split row "," } } } } { $env.OTHER }
    "#;

    test().run(code).expect_value_eq(["a", "b"])
}

#[test]
fn no_convert_sets_values_as_given() -> Result {
    let code = r#"
        $env.ENV_CONVERSIONS = { TESTENVVAR: { from_string: { split row "," } } }
        let inside = with-env --no-convert { TESTENVVAR: "x,y", pAtH: "a" } {
            [$env.TESTENVVAR $env.PATH]
        }
        load-env --no-convert { TESTENVVAR: "x,y", pAtH: "a" }
        [$inside [$env.TESTENVVAR $env.PATH]]
    "#;

    test()
        .run(code)
        .expect_value_eq(test_value!([["x,y", "a"], ["x,y", "a"]]))
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn with_env_checks_pipefail_on_earlier_externals() -> Result {
    test()
        .run("with-env {FOO: bar} { fail | relay }; 'continued'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

// A `return` in the closure ends only the closure, so a script that ends with the call still
// runs `main`.
#[test]
#[deps(NU)]
fn with_env_return_at_end_of_script_runs_main(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "def main [] { print 'main ran' }\nwith-env {FOO: bar} { return 1 }\n",
    )?;

    let actual: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n script.nu | complete")?;
    assert_contains("main ran", &actual.stdout);
    Ok(())
}
