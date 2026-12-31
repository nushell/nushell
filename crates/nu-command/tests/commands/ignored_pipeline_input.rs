use nu_test_support::prelude::*;
use rstest::rstest;

const WARNING: &str = "nu::parser::ignored_pipeline_input";

fn stderr_of(code: &str) -> Result<String> {
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    Ok(result.stderr)
}

#[rstest]
#[case::int("5 | 3")]
#[case::string("ls | 'where'")]
#[case::list("[1 2] | [4]")]
#[case::variable("let x = 5; 3 | $x")]
#[case::field("3 | $env.PWD")]
#[case::math("3 | 3 + 4")]
#[case::interpolation("3 | $'x'")]
#[case::closure("3 | {|| 1 }")]
#[case::not("'a.txt' | not str ends-with '.zzz'")]
#[case::builtin("[1 2] | each {|e| $e } | ls")]
#[case::custom("def f []: nothing -> int { 5 }; def g [] { [1] }; g | f")]
#[case::in_block("if true { 5 | 3 }")]
#[nu_test_support::test]
#[deps(NU)]
fn warns_if_input_is_dropped(#[case] code: &str) -> Result {
    assert_contains(WARNING, stderr_of(code)?);
    Ok(())
}

#[rstest]
#[case::in_variable("3 | $in + 1")]
#[case::in_variable_in_list("3 | [$in]")]
#[case::subexpression("'abc' | (str length)")]
#[case::null("3 | null")]
#[case::if_("'abc' | if true { str length }")]
#[case::untyped_command("def f [] { 5 }; 3 | f")]
#[case::nothing_is_lost("print x | 5")]
#[case::first_element("3 + 4")]
#[case::closure_body("[a] | each { 5 }")]
#[case::let_("3 | let x")]
#[case::percent_dispatch("let c = 'length'; [1 2] | %$c")]
#[nu_test_support::test]
#[deps(NU)]
fn no_warning_if_input_is_used(#[case] code: &str) -> Result {
    assert_eq!(stderr_of(code)?, "");
    Ok(())
}

/// If the type of the input is known, the command already gives an error.
#[test]
#[deps(NU)]
fn no_warning_on_top_of_a_type_error() -> Result {
    let stderr = stderr_of("[1 2] | ls")?;
    assert_contains("nu::parser::input_type_mismatch", &stderr);
    assert!(!stderr.contains(WARNING), "{stderr}");
    Ok(())
}
