use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn early_return_if_true() -> Result {
    test()
        .run("def foo [x] { if true { return 2 }; $x }; foo 100")
        .expect_value_eq(2)
}

#[test]
fn early_return_if_false() -> Result {
    test()
        .run("def foo [x] { if false { return 2 }; $x }; foo 100")
        .expect_value_eq(100)
}

#[test]
#[deps(NU)]
fn return_works_in_script_without_def_main() -> Result {
    let actual: CompleteResult = test()
        .cwd("tests/fixtures/formats")
        .run("nu -n early_return.nu | complete")?;
    assert_eq!(actual.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn return_works_in_script_with_def_main() -> Result {
    let actual: CompleteResult = test()
        .cwd("tests/fixtures/formats")
        .run("nu -n early_return_outside_main.nu | complete")?;
    assert_eq!(actual.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn return_does_not_set_last_exit_code() -> Result {
    let code = "nu -n -c '
        hide-env LAST_EXIT_CODE;
        do --env { return 42 };
        $env.LAST_EXIT_CODE?
    ' | complete";

    let actual: CompleteResult = test().run(code)?;
    assert_eq!(actual.stdout.trim(), "");
    Ok(())
}

// #13648
#[rstest]
#[case::text("def f [] { return ' a ' | str trim }; f", "a")]
#[case::many("def f [] { return [3 1 2] | sort | first }; f", 1)]
#[case::command("def f [] { return ls | describe | str starts-with table }; f", true)]
#[case::math("def f [] { return 1 + 2 | $in * 2 }; f", 6)]
#[case::negative_number("def f [] { return -5 | math abs }; f", 5)]
#[case::if_expression("def f [] { return if true { 5 } | $in + 1 }; f", 6)]
#[case::parentheses_inside("def f [] { return ([1 2] | length) | $in + 1 }; f", 3)]
#[case::pipeline_input("def f [] { return $in | str length }; 'abc' | f", 3)]
#[case::after_a_pipe("def f [] { 'abc' | return $in | str length }; f", 3)]
#[case::code_after("def f [] { if true { return [1 2] | length }; 9 }; f", 2)]
#[case::finally("def f [] { try { return [1] | first } finally { 2 } }; f", 1)]
#[case::closure("do { return 1 | $in + 1 }", 2)]
#[case::output_type("def f []: nothing -> int { return '5' | into int }; f", 5)]
#[case::outer_parentheses("def f [] { (return 5) | $in + 1 }; f", 5)]
#[case::multiline(
    "def f [] {
        return [3 1 2] # why
            # more
            | sort # x
            | last
        9
    }; f",
    3
)]
#[case::pipe_at_the_end_of_the_line(
    "def f [] {
        return [3 1 2] |
            math sum
        9
    }; f",
    6
)]
fn return_takes_the_whole_pipeline(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn return_takes_a_redirection_at_the_end_of_its_pipeline(playground: Playground) -> Result {
    let code = "def f [] { return 'ab' | str reverse o> out.txt }; f; open out.txt";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("ba")
}

#[test]
fn return_help_is_piped_on() -> Result {
    test()
        .run("return --help | str contains 'Return early'")
        .expect_value_eq(true)
}

#[test]
fn return_needs_a_caret_to_pipe_an_external() -> Result {
    let error = test()
        .run("def f [] { return some-external | str trim }")
        .expect_parse_error()?;
    assert_contains("must be explicit after `return`", error.to_string());
    Ok(())
}
