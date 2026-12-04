use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_to_json() -> Result {
    test()
        .run("[42] | example call-decl 'to json' {indent: 4}")
        .expect_value_eq("[\n    42\n]")
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_reduce() -> Result {
    test()
        .run("[1 2 3] | example call-decl 'reduce' {fold: 10} {|it, acc| $it + $acc}")
        .expect_value_eq(16)
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_scope_variables() -> Result {
    let code = "
        let test_var = 10
        example call-decl 'scope variables' 
        | where name == '$test_var' 
        | length
    ";

    test().run(code).expect_value_eq(1)
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_custom_command() -> Result {
    let code = "
        def double [x: int, --plus: int = 0] { $x * 2 + $plus }
        example call-decl double {plus: 1} 21
    ";

    test().run(code).expect_value_eq(43)
}

// These keywords compile into instructions, so only an indirect call like `call_decl` reaches
// their `run`.
#[rstest]
#[case::break_("break")]
#[case::collect("collect")]
#[case::const_("const")]
#[case::continue_("continue")]
#[case::for_("for")]
#[case::if_("if")]
#[case::let_("let")]
#[case::loop_("loop")]
#[case::match_("match")]
#[case::mut_("mut")]
#[case::return_("return")]
#[case::try_("try")]
#[case::while_("while")]
#[nu_test_support::test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_compiled_keyword_is_an_error(#[case] keyword: &str) -> Result {
    let err = test()
        .run_with_data("example call-decl $in", keyword)
        .expect_shell_error()?;
    assert_eq!(
        err.into_labeled()?.msg,
        format!("Can't call `{keyword}` indirectly")
    );
    Ok(())
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_keyword_that_runs_from_values() -> Result {
    test()
        .run("[1 2 3] | example call-decl where {} {|x| $x > 1}")
        .expect_value_eq([2, 3])
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn call_overlay_hide_keeps_the_default_overlay() -> Result {
    let err = test()
        .run("example call-decl 'overlay hide'")
        .expect_shell_error()?;
    assert_eq!(err.into_labeled()?.msg, "Cannot hide default overlay.");
    Ok(())
}
