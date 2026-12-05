use crate::repl::tests::{TestResult, fail_test, run_test};
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn int_in_inc_range() -> TestResult {
    run_test("1 in -4..9.42", "true")
}

#[test]
fn int_in_exclusive_range() -> TestResult {
    run_test("3 in 0..<3", "false")
}

#[test]
fn float_in_inc_range() -> TestResult {
    run_test("1.58 in -4.42..9", "true")
}

#[test]
fn non_number_in_range() -> TestResult {
    fail_test("'a' in 1..3", "nu::parser::operator_incompatible_types")
}

#[test]
fn float_not_in_inc_range() -> TestResult {
    run_test("1.4 not-in 2..9.42", "true")
}

#[test]
fn range_and_reduction() -> TestResult {
    run_test("1..6..36 | math sum", "148")
}

#[test]
fn zip_ranges() -> TestResult {
    run_test("1..3 | zip 4..6 | get 2.1", "6")
}

#[test]
fn int_in_stepped_range() -> TestResult {
    run_test("7 in 1..3..15", "true")?;
    run_test("7 in 1..3..=15", "true")
}

#[test]
fn int_in_unbounded_stepped_range() -> TestResult {
    run_test("1000001 in 1..3..", "true")
}

#[test]
fn int_not_in_unbounded_stepped_range() -> TestResult {
    run_test("2 in 1..3..", "false")
}

#[test]
fn float_in_stepped_range() -> TestResult {
    run_test("5.5 in 1..1.5..10", "true")
}

#[test]
fn float_in_unbounded_stepped_range() -> TestResult {
    run_test("100.5 in 1..1.5..", "true")
}

#[test]
fn float_not_in_unbounded_stepped_range() -> TestResult {
    run_test("2.1 in 1.2..3..", "false")
}

/// A float range includes its end with `..` and excludes it with `..<`, like an int range.
#[rstest]
#[case::inclusive_end("2.0 in 1.0..2.0", true)]
#[case::exclusive_end("2.0 in 1.0..<2.0", false)]
#[case::int_in_float_range("2 in 1.0..2.0", true)]
#[case::float_in_int_range("2.0 in 1..2", true)]
#[case::float_past_end("2.5 in 1.0..2.0", false)]
#[case::match_pattern("match 2.0 { 1..2 => true, _ => false }", true)]
fn float_range_end_bound(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

// A range counts up. One that would count down can't be made, and one that ends below its start
// only counts back from the end in a slice, so counting it is an error too.
#[rstest]
#[case::descending("5..1 | each { $in }")]
#[case::descending_exclusive("2..<1 | each { $in }")]
#[case::descending_negative("(-1)..(-3) | each { $in }")]
#[case::step_down("5..4..1 | each { $in }")]
#[case::unbounded_step_down("5..4.. | first 2")]
#[case::float_descending("2.0..1.0 | each { $in }")]
#[case::float_to_a_negative_end("1.0..-1.0 | each { $in }")]
#[case::int_in_float_descending("1 in 9..-4.42")]
#[case::float_in_descending("1.42 in 9.42..-4.42")]
#[case::variables("let a = 5; let b = 1; $a..$b | each { $in }")]
#[case::each_negative_end("0..-1 | each { $in }")]
#[case::for_negative_end("for i in 0..-1 { }")]
#[case::in_negative_end("1 in 0..-1")]
#[case::not_in_negative_end("1 not-in 0..-1")]
#[case::length_negative_end("0..-1 | length")]
#[case::concat_negative_end("(0..-1) ++ [0]")]
#[case::cell_path_negative_end("(0..-1).0")]
#[case::typed_list_negative_end("def f [x: list<int>] { $x }; f 0..-1")]
#[case::variable_negative_end("let n = -1; 0..$n | each { $in }")]
fn range_counting_down_is_an_error(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::range_counts_up")
}

// A range that ends below its start is still a value, which can be described, printed and
// compared.
#[rstest]
#[case::describe("0..-1 | describe", "range")]
#[case::to_nuon("0..2..-1 | to nuon", "0..2..-1")]
#[case::slice("[a b c d e] | slice 1..-1 | str join", "bcde")]
#[case::stepped_slice("[a b c d e] | slice 0..2..-1 | str join", "ace")]
#[case::ends_cross("[a b c d e] | slice (-1)..0 | length", 0)]
#[case::reverse_counts_down("1..5 | reverse | str join ','", "5,4,3,2,1")]
fn range_with_a_negative_end_is_a_value(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case("1..=3..", "expected number")]
#[case("..=3..=15", "expected number")]
#[case("..=(..", "expected `)`")]
#[case("..=()..", "expected at least one range bound")]
#[case("..=..", "expected at least one range bound")]
#[test]
fn bad_range_syntax(#[case] input: &str, #[case] expect: &str) -> TestResult {
    fail_test(&format!("def foo [r: range] {{}}; foo {input}"), expect)
}

// A range goes where a list of numbers goes, as the numbers it counts through.
#[rstest]
#[case::skip("1..5 | skip 1", [2, 3, 4, 5])]
#[case::sort("1..5 | sort --reverse", [5, 4, 3, 2, 1])]
#[case::str_join("1..5 | str join ','", "1,2,3,4,5")]
#[case::custom_command("def f []: list<int> -> int { $in | math sum }; 1..4 | f", 10)]
#[case::const_call("const c = (1..5 | str join ','); $c", "1,2,3,4,5")]
#[case::stays_lazy("1.. | skip 2 | first 2", [3, 4])]
#[case::concat("(1..5) ++ [0]", [1, 2, 3, 4, 5, 0])]
#[case::concat_list_first("[0] ++ (1..2)", [0, 1, 2])]
#[case::concat_ranges("(1..2) ++ (4..5)", [1, 2, 4, 5])]
#[case::concat_assign("mut x = [0]; $x ++= 1..2; $x", [0, 1, 2])]
fn range_as_list(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn range_is_not_a_list_of_strings() -> Result {
    test()
        .run("1..3 | str trim")
        .expect_error_code_eq("nu::parser::input_type_mismatch")
}

#[test]
fn concat_unbounded_range_errors() -> Result {
    test()
        .run("(1..) ++ [0]")
        .expect_error_code_eq("nu::shell::incorrect_value")
}

// A bounded range given for a parameter, flag or variable typed as a list of numbers becomes that
// list. `describe` tells the list apart from the range, which `==` doesn't.
#[rstest]
#[case::parameter("def f [x: list<int>] { $x | describe }; f 1..3", "list<int>")]
#[case::stepped("def f [x: list<int>] { $x | str join ',' }; f 0..2..6", "0,2,4,6")]
#[case::flag("def f [--x: list<number>] { $x | describe }; f --x 1..3", "list<int>")]
#[case::spread_flag(
    "def f [--x: list<int>] { $x | describe }; f ...{x: (1..3)}",
    "list<int>"
)]
#[case::oneof(
    "def f [x: oneof<list<int>, string>] { $x | describe }; f 1..3",
    "list<int>"
)]
#[case::variable("let x: list<int> = 1..3; $x | describe", "list<int>")]
#[case::reassignment("mut x: list<int> = []; $x = 2..4; $x | describe", "list<int>")]
#[case::constant("const x: list<int> = 1..3; $x | describe", "list<int>")]
#[case::default("def f [x: list<int> = 1..3] { $x | describe }; f", "list<int>")]
#[case::flag_default("def f [--x: list<int> = 1..3] { $x | describe }; f", "list<int>")]
#[case::closure("do {|x: list<int>| $x | describe } 1..3", "list<int>")]
#[case::closure_rest("do {|...x: list<int>| $x | describe } 1..2 3..4", "list<list<int>>")]
#[case::untyped_default("def f [x = 1..3] { $x | describe }; f", "range")]
#[case::takes_range_itself(
    "def f [x: oneof<range, list<int>>] { $x | describe }; f 1..3",
    "range"
)]
#[case::untyped("def f [x] { $x | describe }; f 1..3", "range")]
fn range_for_typed_list(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::parameter("def f [x: list<int>] { $x }; f 1..")]
#[case::variable("let x: list<int> = 1..; $x")]
#[case::spread_flag("def f [--x: list<int>] { $x }; f ...{x: (1..)}")]
#[case::closure("do {|x: list<int>| $x } 1..")]
fn unbounded_range_for_typed_list_errors(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::incorrect_value")
}

// Only a whole value is turned into a list, so a range inside a list or record, or one a command
// returns, keeps its type.
#[rstest]
#[case::in_list("let x: list<list<int>> = [(1..3)]; $x", "nu::parser::type_mismatch")]
#[case::in_record(
    "let x: record<a: list<int>> = {a: (1..3)}; $x",
    "nu::parser::type_mismatch"
)]
#[case::in_list_parameter(
    "def f [x: list<list<int>>] { $x }; f [(1..3)]",
    "nu::parser::type_mismatch"
)]
#[case::output(
    "def f []: nothing -> list<int> { 1..3 }; f",
    "nu::parser::output_type_mismatch"
)]
fn range_stays_a_range_below_the_top(#[case] code: &str, #[case] error: &str) -> Result {
    test().run(code).expect_error_code_eq(error)
}

#[rstest]
#[case::constant("const x: list<int> = 1..; $x")]
#[case::default("def f [x: list<int> = 1..] { $x }; f")]
fn unbounded_range_for_typed_list_is_a_parse_error(#[case] code: &str) -> Result {
    let _ = test().run(code).expect_parse_error()?;
    Ok(())
}

#[test]
fn range_is_not_a_list_of_strings_parameter() -> Result {
    test()
        .run("def f [x: list<string>] { $x }; f 1..3")
        .expect_error_code_eq("nu::parser::parse_mismatch_with_full_string_msg")
}

// A bounded range equals the list it counts through.
#[rstest]
#[case::range_list("(1..3) == [1 2 3]", true)]
#[case::list_range("[1 2 3] == (1..3)", true)]
#[case::different_order("(1..3) == [3 2 1]", false)]
#[case::shorter("(1..3) == [1 2]", false)]
#[case::same_items("(1..3) == (1..<4)", true)]
#[case::stepped_same_items("(1..3..5) == (1..3..6)", true)]
#[case::empty("(1..<1) == (5..<5)", true)]
#[case::empty_list("(1..<1) == []", true)]
#[case::unbounded("(0..) == (0..)", true)]
#[case::long("(1..1000000000000) == (1..1000000000000)", true)]
#[case::not_equal("(1..3) != [1 2 3]", false)]
#[case::negative_end_same_range("(0..-1) == (0..-1)", true)]
#[case::negative_end_is_not_empty("(0..-1) == []", false)]
#[case::negative_end_is_not_an_empty_range("(0..-1) == (0..<0)", false)]
fn range_equals_its_list(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

// `uniq` and the set commands key a range as the list it counts through, without expanding a
// long int range.
#[rstest]
#[case::range_and_list("[(1..3) [1 2 3] (1..<4) [3 2 1]] | uniq | length", 2)]
#[case::negative_end("[(0..-1) [] (0..-1) (0..<0)] | uniq | length", 2)]
#[case::near_misses("[(1..3) [1 2 4] [1 1] [1 2 3.0]] | uniq | length", 4)]
#[case::float("[(1.0..3.0) [1.0 2.0 3.0] (1..3)] | uniq | length", 2)]
#[case::empty("[(1..<1) [] (5..<5)] | uniq | length", 1)]
#[case::nested("[{a: [1 2 3]} {a: (1..3)}] | uniq | length", 1)]
#[case::long("[(1..1000000000000) (1..<1000000000001)] | uniq | length", 1)]
#[case::long_and_short("[(1..1000000000000) [1 2 3]] | uniq | length", 2)]
#[case::union("[(1..1000000000000)] | union [(1..1000000000000)] | length", 1)]
#[case::intersect("[(1..3)] | intersect [[1 2 3]] | length", 1)]
fn uniq_treats_range_as_its_list(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Comparing long ranges counts their items without iterating them.
#[rstest]
#[case::float("(0.0..1e12) == (0.0..1e12)", true)]
#[case::float_shorter("(0.0..1e12) == (0.0..<1e12)", false)]
#[case::int_and_float("(1..1000000000000) == (1.0..1000000000000.0)", true)]
#[case::in_record("{a: (0.0..1e12)} == {a: (0.0..1e12)}", true)]
#[case::sort("[(1..1000000000000) (1..<1000000000001)] | sort | length", 2)]
fn long_range_comparison(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn range_sorts_as_a_list() -> Result {
    test()
        .run("[[1 2 3] {a: 1} (0..1)] | sort | each { describe }")
        .expect_value_eq(["record<a: int>", "range", "list<int>"])
}

// A range prints without the step it would get if written without one, so it reads back the same.
#[rstest]
#[case::plain("1..5", "1..5")]
#[case::exclusive("1..<5", "1..<5")]
#[case::stepped("1..3..9", "1..3..9")]
#[case::unbounded_stepped("1..3..", "1..3..")]
#[case::negative_end("1..-1", "1..-1")]
#[case::stepped_negative_end("0..2..-1", "0..2..-1")]
#[case::float_fraction("0.1..0.5", "0.1..0.5")]
#[case::float_stepped("0.0..0.5..2.0", "0.0..0.5..2.0")]
fn range_prints_as_written(#[case] range: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{range} | to nuon"))
        .expect_value_eq(expected)
}

#[test]
fn printed_range_reads_back_the_same() -> Result {
    test()
        .run("[(1..-1) (0..<-1) (1..3..9) (0.0..0.5..2.0)] | to nuon | from nuon | to nuon")
        .expect_value_eq("[1..-1, 0..<-1, 1..3..9, 0.0..0.5..2.0]")
}

// `in` agrees with iterating the range.
#[rstest]
#[case::fractional_step_item("0.3 in 0.1..0.5", true)]
#[case::fractional_step_between("0.25 in 0.1..0.5", false)]
#[case::computed_float_item("(0.1 + 0.2) in 0.1..0.5", true)]
#[case::float_in_int_range("2.0 in 1..3", true)]
#[case::float_between_int_items("2.5 in 1..3", false)]
#[case::float_past_end("0.6 in 0.1..0.5", false)]
fn in_range_agrees_with_iteration(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn every_float_range_item_is_in_the_range() -> Result {
    test()
        .run("[(0.1..0.9) (0.0..0.3..2.0) (2.0..2.5..<4.0)] | all {|r| $r | all {|x| $x in $r } }")
        .expect_value_eq(true)
}
