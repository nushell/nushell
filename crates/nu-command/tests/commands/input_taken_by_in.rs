use nu_test_support::prelude::*;
use rstest::rstest;

const WARNING: &str = "nu::parser::input_taken_by_in";

fn warnings(body: &str) -> Result<String> {
    let code = format!("def g [] {{ 1 }}; def f [] {{ {body} }}");
    let result: CompleteResult =
        test().run_with_data("let code; nu -n --no-std-lib -c $code | complete", code)?;
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    Ok(result.stderr)
}

#[rstest]
#[case::statement("str uppercase; $in")]
#[case::let_("let x = str uppercase; $in")]
#[case::pipeline("let x = str uppercase | str length; $in")]
#[case::parentheses("(first).a; $in")]
#[case::in_a_nested_block("let x = str uppercase; if true { print $in }; $x")]
#[case::filter("each {|x| $x }; $in")]
#[case::keyword("where $it > 1; $in")]
#[nu_test_support::test]
#[deps(NU)]
fn warns_if_a_later_in_takes_the_input(#[case] body: &str) -> Result {
    assert_contains(WARNING, warnings(body)?);
    Ok(())
}

#[rstest]
#[case::uses_in_too("$in | str uppercase; $in")]
#[case::no_later_in("let x = str uppercase; $x")]
#[case::in_of_a_closure("let x = str uppercase; [1] | each { $in }")]
#[case::in_of_a_later_element("let x = str uppercase; 1 | $in + 1")]
#[case::works_without_input("print x; $in")]
#[case::takes_no_input("ls; $in")]
#[case::own_input("'x' | str length; $in")]
#[case::custom_command("g; $in")]
#[case::no_input("def h []: nothing -> any { let x = each {|| 1 }; $in }")]
#[case::loop_body("for x in [a] { let y = str uppercase; print $in }")]
#[case::later_if("let z = 1; if true { let y = str uppercase; $in }")]
#[case::loop_in_parentheses("(print a; for x in [a] { let y = str uppercase; print $in })")]
#[nu_test_support::test]
#[deps(NU)]
fn does_not_warn_otherwise(#[case] body: &str) -> Result {
    assert_eq!(warnings(body)?, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn names_the_alias() -> Result {
    let code = "alias j = to json -r; def f [] { let x = j; $in }";
    let result: CompleteResult =
        test().run_with_data("let code; nu -n --no-std-lib -c $code | complete", code)?;
    assert_contains("Write `$in | j`", result.stderr);
    Ok(())
}
