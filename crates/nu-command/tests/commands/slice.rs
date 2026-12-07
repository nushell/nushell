use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::one_row("slice 0..0", [0])]
#[case::some_rows("slice 1..2", [1, 2])]
#[case::negative_indices("slice (-1..)", [3])]
#[case::zero_to_zero_exclusive("slice 0..<0", [(); 0])]
#[case::to_negative_one_inclusive("slice 2..-1", [2, 3])]
fn test_slice(#[case] code: &str, #[case] expect: impl IntoValue) -> Result {
    test()
        .run_with_data(code, [0, 1, 2, 3])
        .expect_value_eq(expect)
}

#[rstest]
#[case::forward("slice 1..3", ["b", "c", "d"])]
#[case::past_end("slice 3..10", ["d", "e"])]
#[case::forward_negative("slice (-3)..(-1)", ["c", "d", "e"])]
#[case::negative_end("slice 1..-1", ["b", "c", "d", "e"])]
#[case::negative_end_exclusive("slice 1..<-1", ["b", "c", "d"])]
#[case::negative_start("slice (-3)..4", ["c", "d", "e"])]
#[case::ends_cross("slice (-1)..0", [] as [&str; 0])]
#[case::ends_cross_exclusive("slice (-1)..<0", [] as [&str; 0])]
#[case::stepped("slice 0..2..4", ["a", "c", "e"])]
#[case::stepped_past_end("slice 1..3..9", ["b", "d"])]
#[case::stepped_negative("slice (-5)..(-3)..(-1)", ["a", "c", "e"])]
#[case::stepped_to_a_negative_end("slice 0..2..-1", ["a", "c", "e"])]
#[case::stream_input("each { $in } | slice 1..3", ["b", "c", "d"])]
#[case::stream_stepped("each { $in } | slice 0..2..", ["a", "c", "e"])]
#[case::stream_stepped_past_end("each { $in } | slice 1..3..9", ["b", "d"])]
#[case::bare_negative_start("slice -2..", ["d", "e"])]
#[case::bare_negative_ends("slice -3..-1", ["c", "d", "e"])]
#[case::bare_negative_exclusive("slice -2..<4", ["d"])]
#[case::count_down_with_reverse("slice 1..3 | reverse", ["d", "c", "b"])]
fn slice_takes_the_positions_of_the_range(
    #[case] code: &str,
    #[case] expect: impl IntoValue,
) -> Result {
    test()
        .run_with_data(code, ["a", "b", "c", "d", "e"])
        .expect_value_eq(expect)
}

/// A slice whose start comes after its end is empty, as Python's `xs[3:1]` is.
#[rstest]
#[case::descending("slice 3..1")]
#[case::descending_exclusive("slice 3..<1")]
#[case::descending_negative("slice (-1)..(-3)")]
#[case::bare_descending_negative("slice -1..-3")]
fn slice_range_ending_before_its_start_is_empty(#[case] code: &str) -> Result {
    test()
        .run_with_data(code, ["a", "b", "c", "d", "e"])
        .expect_value_eq(Value::test_list(vec![]))
}

#[rstest]
#[case::stepped_down("slice 4..2..0")]
#[case::unbounded_stepped_down("slice 4..3..")]
fn slice_range_stepping_down_is_an_error(#[case] code: &str) -> Result {
    test()
        .run_with_data(code, ["a", "b", "c", "d", "e"])
        .expect_error_code_eq("nu::shell::range_counts_up")
}

/// A negative end counts back from the end, so on short input the ends can cross, and the slice
/// is empty.
#[rstest]
#[case::two_items(vec!["a", "b"], "slice 1..-2", vec![])]
#[case::one_item(vec!["a"], "slice 1..-1", vec![])]
#[case::exclusive(vec!["a", "b"], "slice 1..<-1", vec![])]
#[case::empty(vec![], "slice 0..-1", vec![])]
fn slice_negative_end_on_short_input(
    #[case] input: Vec<&str>,
    #[case] code: &str,
    #[case] expect: Vec<&str>,
) -> Result {
    test().run_with_data(code, input).expect_value_eq(expect)
}

#[test]
fn slice_steps_through_an_endless_stream() -> Result {
    test()
        .run("1.. | slice 0..2.. | first 3")
        .expect_value_eq([1, 3, 5])
}

#[rstest]
#[case("1..3")]
#[case("3..10")]
#[case("7..9")]
#[case("2..2")]
#[case("0..<0")]
#[case("0..2..4")]
#[case("1..3..9")]
fn slice_agrees_with_iterating_the_range(#[case] range: &str) -> Result {
    let code = format!(
        "
        let list = [a b c d e]
        let range = {range}
        ($list | slice $range) == ($range | each {{|i| $list | get -o $i }} | compact)
        "
    );
    test().run(code).expect_value_eq(true)
}
