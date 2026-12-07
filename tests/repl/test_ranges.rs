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

// `in` reads a range as the interval between its ends, and "on a step" would give a different
// answer, so a range with a step is an error. Spreading it into a list asks about its items.
#[rstest]
#[case::int("7 in 1..3..15")]
#[case::int_equals("7 in 1..3..=15")]
#[case::int_unbounded("1000001 in 1..3..")]
#[case::float("5.5 in 1..1.5..10")]
#[case::float_unbounded("100.5 in 1..1.5..")]
#[case::not_in("2 not-in 1..3..")]
#[case::has("(1.2..3..) has 2.1")]
fn in_stepped_range_is_an_error(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::range_with_step")
}

#[rstest]
#[case::item("7 in [...(1..3..15)]", true)]
#[case::between_items("6 in [...(1..3..15)]", false)]
fn in_spread_stepped_range(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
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

// A range counts up, so a step that counts down is an error, even a computed one.
#[rstest]
#[case::step_down("5..4..1 | each { $in }")]
#[case::unbounded_step_down("5..4.. | first 2")]
#[case::float_step_down("1.0..0.5..0.0 | each { $in }")]
#[case::computed_step_down("let a = 5; let b = 4; $a..$b..1 | each { $in }")]
#[case::step_down_past_the_end("1..0..5 | each { $in }")]
fn range_stepping_down_is_an_error(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::range_counts_up")
}

// A range whose end is below its start counts nothing. Outside a slice, a negative end is a plain
// number, so `0..-1` is such a range too.
#[rstest]
#[case::descending("5..1 | each { $in }", Value::test_list(vec![]))]
#[case::descending_exclusive("2..<1 | each { $in }", Value::test_list(vec![]))]
#[case::descending_negative("(-1)..(-3) | each { $in }", Value::test_list(vec![]))]
#[case::descending_stepped("5..6..1 | each { $in }", Value::test_list(vec![]))]
#[case::float_descending("2.0..1.0 | each { $in }", Value::test_list(vec![]))]
#[case::float_to_a_negative_end("1.0..-1.0 | each { $in }", Value::test_list(vec![]))]
#[case::variables("let a = 5; let b = 1; $a..$b | each { $in }", Value::test_list(vec![]))]
#[case::each_negative_end("0..-1 | each { $in }", Value::test_list(vec![]))]
#[case::variable_negative_end("let n = -1; 0..$n | each { $in }", Value::test_list(vec![]))]
#[case::for_negative_end("mut n = 0; for i in 0..-1 { $n += 1 }; $n", Value::test_int(0))]
#[case::length_negative_end("0..-1 | length", Value::test_int(0))]
#[case::concat_negative_end("(0..-1) ++ [0]", Value::test_list(vec![Value::test_int(0)]))]
#[case::spread_negative_end("[...(0..-1)]", Value::test_list(vec![]))]
#[case::cell_path_negative_end("(0..-1).0?", Value::test_nothing())]
#[case::int_in_float_descending("1 in 9..-4.42", Value::test_bool(false))]
#[case::float_in_descending("1.42 in 9.42..-4.42", Value::test_bool(false))]
#[case::in_negative_end("0 in 1..-1", Value::test_bool(false))]
#[case::not_in_negative_end("0 not-in 1..-1", Value::test_bool(true))]
#[case::float_single("2.0..2.0 | each { $in }", Value::test_list(vec![Value::test_float(2.0)]))]
fn range_ending_below_its_start_counts_nothing(
    #[case] code: &str,
    #[case] expected: Value,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

// A range with a negative end is still a value, which can be described, printed and compared,
// and a slice counts that end back from the end of its input.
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

// A range isn't a `list<int>`, so a parameter, flag or variable typed as one doesn't take it,
// at any depth. Spreading it into a list makes the list.
#[rstest]
#[case::parameter(
    "def f [x: list<int>] {}; f 1..3",
    "nu::parser::parse_mismatch_with_full_string_msg"
)]
#[case::flag(
    "def f [--x: list<number>] {}; f --x 1..3",
    "nu::parser::parse_mismatch_with_full_string_msg"
)]
#[case::default(
    "def f [x: list<int> = 1..3] {}; f",
    "nu::parser::parse_mismatch_with_full_string_msg"
)]
#[case::variable("let x: list<int> = 1..3; $x", "nu::parser::type_mismatch")]
#[case::unbounded_variable("let x: list<int> = 1..; $x", "nu::parser::type_mismatch")]
#[case::constant("const x: list<int> = 1..3; $x", "nu::parser::type_mismatch")]
#[case::reassignment(
    "mut x: list<int> = []; $x = 2..4; $x",
    "nu::parser::operator_incompatible_types"
)]
#[case::pipeline_let("1..3 | let x: list<int>", "nu::shell::type_mismatch")]
#[case::spread_flag(
    "def f [--x: list<int>] {}; f ...{x: (1..3)}",
    "nu::shell::cant_convert"
)]
#[case::closure("do {|x: list<int>| $x } 1..3", "nu::shell::cant_convert")]
#[case::closure_rest("do {|...x: list<int>| $x } 1..2 3..4", "nu::shell::cant_convert")]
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
fn range_for_typed_list_is_an_error(#[case] code: &str, #[case] error: &str) -> Result {
    test().run(code).expect_error_code_eq(error)
}

#[rstest]
#[case::spread_parameter("def f [x: list<int>] { $x | describe }; f [...(1..3)]", "list<int>")]
#[case::spread_variable("let x: list<int> = [...(1..3)]; $x | describe", "list<int>")]
#[case::untyped_default("def f [x = 1..3] { $x | describe }; f", "range")]
#[case::takes_range_itself(
    "def f [x: oneof<range, list<int>>] { $x | describe }; f 1..3",
    "range"
)]
#[case::untyped("def f [x] { $x | describe }; f 1..3", "range")]
fn range_for_untyped_or_spread(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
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
// A range whose end is below its start counts nothing, so it is the empty list.
#[case::negative_end_is_empty("(0..-1) == []", true)]
#[case::negative_end_is_an_empty_range("(0..-1) == (0..<0)", true)]
#[case::descending_is_empty("(5..1) == []", true)]
#[case::float_descending_is_empty("(2.0..1.0) == []", true)]
fn range_equals_its_list(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

// `uniq` and the set commands key a range as the list it counts through, without expanding a
// long range.
#[rstest]
#[case::range_and_list("[(1..3) [1 2 3] (1..<4) [3 2 1]] | uniq | length", 2)]
#[case::negative_end("[(0..-1) [] (0..-1) (0..<0) (5..1)] | uniq | length", 1)]
#[case::near_misses("[(1..3) [1 2 4] [1 1] [1 2 3.0]] | uniq | length", 4)]
#[case::float("[(1.0..3.0) [1.0 2.0 3.0] (1..3)] | uniq | length", 2)]
#[case::empty("[(1..<1) [] (5..<5)] | uniq | length", 1)]
#[case::nested("[{a: [1 2 3]} {a: (1..3)}] | uniq | length", 1)]
#[case::long("[(1..1000000000000) (1..<1000000000001)] | uniq | length", 1)]
#[case::long_and_short("[(1..1000000000000) [1 2 3]] | uniq | length", 2)]
#[case::union("[(1..1000000000000)] | union [(1..1000000000000)] | length", 1)]
#[case::intersect("[(1..3)] | intersect [[1 2 3]] | length", 1)]
#[case::float_long("[(0.0..1e12) (0.0..<1000000000001.0)] | uniq | length", 1)]
#[case::float_long_union("[(0.0..1e12)] | union [(0.0..1e12)] | length", 1)]
#[case::float_step(
    "[(0.0..0.1..0.3) [0.0 0.1 0.2 0.3] (0.0..0.1..0.35)] | uniq | length",
    1
)]
#[case::float_drift(
    "[(0.0..0.1..0.3) [0.0 0.1 0.2 0.30000000000000004]] | uniq | length",
    2
)]
// Float iteration snaps this range's items to multiples of its step, starting at 0.0.
#[case::float_snapped(
    "[(1.0..(1.0 + 2.0 ** 34)..(2.0 ** 36)) [0.0 17179869184.0 34359738368.0 51539607552.0 68719476736.0]] | uniq | length",
    1
)]
fn uniq_treats_range_as_its_list(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Comparing long ranges counts their items without iterating them.
#[rstest]
#[case::float("(0.0..1e12) == (0.0..1e12)", true)]
#[case::float_shorter("(0.0..1e12) == (0.0..<1e12)", false)]
#[case::int_and_float("(1..1000000000000) == (1.0..1000000000000.0)", true)]
#[case::int_and_float_past_2_52("(0..(2 ** 53 - 1)) == (0.0..(2.0 ** 53 - 1.0))", true)]
#[case::endless_int_and_float("(0..) == (0.0..(2.0 ** 60))", false)]
#[case::in_record("{a: (0.0..1e12)} == {a: (0.0..1e12)}", true)]
#[case::sort("[(1..1000000000000) (1..<1000000000001)] | sort | length", 2)]
fn long_range_comparison(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Ranges read from text or kept in a constant carry signals, as range literals do, so counting
// through or comparing them stops on Ctrl-C. Each sits in a list, which gets no signals for it.
#[rstest]
#[case::literal("[(0.0..0.5..2.0)]")]
#[case::constant("const r = [(0.0..0.5..2.0)]; $r")]
#[case::nuon("'[0.0..0.5..2.0]' | from nuon")]
#[case::yaml("'- !range 0.0..0.5..2.0' | from yaml")]
#[case::kdl(r#"'- a=(range)"0.0..0.5..2.0"' | from kdl | get 0.props | values"#)]
fn ranges_from_text_or_constants_carry_signals(#[case] code: &str) -> Result {
    let Value::List { vals, .. } = test().run::<Value>(code)? else {
        panic!("{code} gives no list");
    };
    assert!(
        matches!(
            vals[..],
            [Value::Range {
                signals: Some(_),
                ..
            }]
        ),
        "{vals:?}"
    );
    Ok(())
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
#[case::descending("5..1", "5..1")]
#[case::float_descending("2.0..1.0", "2.0..1.0")]
#[case::float_single("2.0..2.0", "2.0..2.0")]
fn range_prints_as_written(#[case] range: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{range} | to nuon"))
        .expect_value_eq(expected)
}

#[test]
fn printed_range_reads_back_the_same() -> Result {
    test()
        .run("[(1..-1) (0..<-1) (1..3..9) (0.0..0.5..2.0) (5..1)] | to nuon | from nuon | to nuon")
        .expect_value_eq("[1..-1, 0..<-1, 1..3..9, 0.0..0.5..2.0, 5..1]")
}

// A range is an interval first: `in` asks whether a number lies between its ends, not whether
// counting the range gives it.
#[rstest]
#[case::fractional_step_item("0.3 in 0.1..0.5", true)]
#[case::fractional_step_between("0.25 in 0.1..0.5", true)]
#[case::computed_float_item("(0.1 + 0.2) in 0.1..0.5", true)]
#[case::float_in_int_range("2.0 in 1..3", true)]
#[case::float_between_int_items("2.5 in 1..3", true)]
#[case::float_past_end("0.6 in 0.1..0.5", false)]
#[case::list_is_its_items("2.5 in [1 2 3]", false)]
#[case::no_start_is_zero("-1 in ..3", false)]
#[case::no_end("1000000000000.5 in 1..", true)]
fn in_range_is_an_interval(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn every_float_range_item_is_in_the_range() -> Result {
    test()
        .run(
            "[(0.1..0.9) (1.0..3.0) (2.0..<4.0) (-1.5..1.5)] | all {|r| $r | all {|x| $x in $r } }",
        )
        .expect_value_eq(true)
}

// Each example in the range rules agreed on #19734, as written there. A8's warning is checked in
// the parser's tests, and A12 in `match`'s.
#[rstest]
#[case::a1_count_down_with_reverse("1..3 | reverse", Value::test_list([3, 2, 1].map(Value::test_int).to_vec()))]
#[case::a2_step_counts_on_from_the_start("1..3..9", Value::test_list([1, 3, 5, 7, 9].map(Value::test_int).to_vec()))]
#[case::a3_missing_start_is_zero("..3", Value::test_list([0, 1, 2, 3].map(Value::test_int).to_vec()))]
#[case::a4_bare_dots("1..3", Value::test_list([1, 2, 3].map(Value::test_int).to_vec()))]
#[case::a6_start_above_end_is_empty("5..1", Value::test_list(vec![]))]
#[case::a7_negative_end_is_a_number("1..-1", Value::test_list(vec![]))]
#[case::a8_always_empty_literal("10..1", Value::test_list(vec![]))]
#[case::a9_range_equals_its_list("1..3 == [1 2 3]", Value::test_bool(true))]
#[case::a10_spread_is_the_explicit_form("[...(1..3)]", Value::test_list([1, 2, 3].map(Value::test_int).to_vec()))]
#[case::a13_in_is_an_interval("2.5 in 1..3", Value::test_bool(true))]
#[case::a13_a_list_is_its_items("2.5 in [1 2 3]", Value::test_bool(false))]
#[case::b2_negative_end_counts_from_the_end("[a b c d e] | slice 1..-1", Value::test_list(["b", "c", "d", "e"].map(Value::test_string).to_vec()))]
#[case::b3_negative_start_without_parentheses("[a b c d e] | slice -2..", Value::test_list(["d", "e"].map(Value::test_string).to_vec()))]
#[case::b4_slices_use_the_step("[a b c d e] | slice 0..2..4", Value::test_list(["a", "c", "e"].map(Value::test_string).to_vec()))]
#[case::b5_crossed_slice_is_empty("[a] | slice 1..-1", Value::test_list(vec![]))]
#[case::c1_list_commands_count("1..3 | math sum", Value::test_int(6))]
#[case::c2_position_commands_slice("'abcde' | str substring 1..-2", Value::test_string("bcd"))]
#[case::c2_drop_nth_slices("[a b c d e] | drop nth 1..-2", Value::test_list(["a", "e"].map(Value::test_string).to_vec()))]
#[case::c6_seq_agrees("seq 5 1", Value::test_list(vec![]))]
fn range_rules(#[case] code: &str, #[case] expected: Value) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::a5_negative_step("5..4..1", "nu::shell::range_counts_up")]
#[case::a11_list_parameter(
    "def f [x: list<int>] {}; f 1..3",
    "nu::parser::parse_mismatch_with_full_string_msg"
)]
#[case::a14_step_in_in("4 in 1..3..9", "nu::shell::range_with_step")]
#[case::b1_slice_takes_a_range(
    "[a b c] | slice [0 2]",
    "nu::parser::parse_mismatch_with_full_string_msg"
)]
#[case::c3_random_int_from_nothing("random int 5..1", "nu::shell::empty_range")]
fn range_rule_errors(#[case] code: &str, #[case] error: &str) -> Result {
    test().run(code).expect_error_code_eq(error)
}

// A14 for `match`: a range pattern with a step is a parse error.
#[test]
fn range_rule_a14_step_in_match() -> Result {
    test()
        .run("match 4 { 1..3..9 => true, _ => false }")
        .expect_parse_error()?;
    Ok(())
}

// A12: `in` and `match` agree for every value, which `match`'s own tests check over a grid.
#[test]
fn range_rule_a12_in_and_match_agree() -> Result {
    test()
        .run("[0.5 1 2.5 3 4 'a'] | all {|x| ($x in 1..3) == (match $x { 1..3 => true, _ => false }) }")
        .expect_value_eq(true)
}

// C4: `random float` picks any float between the two ends.
#[test]
fn range_rule_c4_random_float_between_the_ends() -> Result {
    test()
        .run("0..100 | each { random float 1.0..2.0 } | all {|x| $x >= 1.0 and $x <= 2.0 }")
        .expect_value_eq(true)
}
