use nu_experimental::COMMAND_CHAINING;
use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::and("^cococo a | ignore && 'b'", "b")]
#[case::or("^fail || 'b'", "b")]
#[case::or_without_a_failure("(^cococo a) || 'b'", "a")]
#[case::left_to_right("^fail && 'b' || 'c'", "c")]
#[case::and_after_or("^fail || null && 'c'", "c")]
#[case::looser_than_a_pipe("^cococo a | ignore && 'b' | str uppercase", "B")]
#[case::looser_than_a_semicolon("^fail || 'b'; 'c'", "c")]
#[case::next_line("^fail ||\n  # comment\n  'b'", "b")]
#[case::error("error make {msg: oops} || 'b'", "b")]
#[case::value_of_let("let x = ^fail || 'b'; $x", "b")]
#[case::value_of_an_assignment("mut x = 'a'; $x = ^fail || 'b'; $x", "b")]
#[case::assignment_on_the_right("mut x = 'a'; ^fail || $x = 'b'; $x", "b")]
#[case::return_("def f [] { ^fail || return 'b'; 'c' }; f", "b")]
#[case::continue_("for x in [a b] { if $x == a { ^fail || continue }; return $x }", "b")]
#[case::in_variable("def f [] { ^fail || $in }; 'b' | f", "b")]
#[case::input_goes_to_the_left("def f [] { str uppercase || 'c' }; 'b' | f", "B")]
#[case::closure("do {|| 'b' }", "b")]
#[nu_test_support::test]
#[exp(COMMAND_CHAINING)]
#[deps(TESTBIN_FAIL, TESTBIN_COCOCO)]
fn connects_commands(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// In a `catch` block, the first command gets the error as its input.
#[test]
#[exp(COMMAND_CHAINING)]
#[deps(TESTBIN_FAIL)]
fn right_side_of_or_gets_no_input() -> Result {
    test().run("^fail || describe").expect_value_eq("nothing")
}

#[test]
#[exp(COMMAND_CHAINING)]
#[deps(TESTBIN_FAIL)]
fn and_fails_like_a_semicolon() -> Result {
    test()
        .run("^fail && 'b'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

/// Values like `false` are no failures, so these would silently give the wrong result.
#[rstest]
#[case::variables("let a = true; let b = false; $a && $b", "and")]
#[case::comparison("1 == 1 || 2 == 2", "or")]
#[case::command_that_returns_a_bool("'a' | str contains a && 'b'", "and")]
#[case::comparison_on_the_right("ignore && 1 == 2", "and")]
#[case::if_("if true && false { 1 }", "and")]
#[case::while_("while true || false { }", "or")]
#[case::where_("[[a]; [1]] | where a == 1 && a == 2", "and")]
#[case::where_with_a_variable("let b = false; [[a]; [1]] | where a == 1 && $b", "and")]
#[case::where_with_an_untyped_parameter("def f [b] { [[a]; [1]] | where a == 1 && $b }", "and")]
#[case::where_with_a_word("[[a]; [x]] | where a == x || a not-like y", "or")]
#[case::list("[a || b]", "or")]
#[nu_test_support::test]
#[exp(COMMAND_CHAINING)]
fn conditions_need_and_or_or(#[case] code: &str, #[case] word: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_contains(word, format!("{err:?}").to_lowercase());
    Ok(())
}

#[rstest]
#[case::nothing_before("&& 'b'")]
#[case::nothing_after("ignore &&")]
#[case::nothing_between("ignore && || 'b'")]
#[case::semicolon("ignore && ; 'b'")]
#[nu_test_support::test]
#[exp(COMMAND_CHAINING)]
fn both_sides_are_needed(#[case] code: &str) -> Result {
    test().run(code).expect_parse_error()?;
    Ok(())
}

#[rstest]
#[case::and("ignore && 'b'", "nu::parser::shell_andand")]
#[case::or("ignore || 'b'", "nu::parser::shell_oror")]
#[nu_test_support::test]
#[exp(COMMAND_CHAINING = false)]
fn are_errors_without_the_option(#[case] code: &str, #[case] error: &str) -> Result {
    test().run(code).expect_error_code_eq(error)
}

#[rstest]
#[case::in_a_block("if true { $undefined } && 'b'")]
#[case::after_where("[[a]; [1]] | where a == 1 && print $undefined")]
#[nu_test_support::test]
#[exp(COMMAND_CHAINING)]
fn other_errors_are_kept(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::parser::variable_not_found")
}

#[test]
#[exp(COMMAND_CHAINING)]
fn operators_are_highlighted() -> Result {
    test()
        .run("ast --flatten 'ls && ls || ls' | where shape == shape_operator | get content")
        .expect_value_eq(["&&", "||"])
}
