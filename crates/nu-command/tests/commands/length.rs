use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn length_columns_in_cal_table() -> Result {
    test()
        .run("cal --as-table | columns | length")
        .expect_value_eq(7)
}

#[test]
fn length_columns_no_rows() -> Result {
    test().run("echo [] | length").expect_value_eq(0)
}

#[test]
fn length_fails_on_echo_record() -> Result {
    test()
        .run("echo {a:1 b:2} | length")
        .expect_error_code_eq("nu::shell::only_supports_this_input_type")
}

#[test]
fn length_byte_stream(playground: Playground) -> Result {
    playground.dir("length_bytes")?;
    playground.file("data.txt", "😀")?;

    test()
        .cwd(playground.path())
        .run("open data.txt | length")
        .expect_value_eq(4)
}

#[test]
fn length_propagates_error_values_in_stream() -> Result {
    test()
        .run("[[name size]; [a 100b] [b 200b]] | where size <= 150 | length")
        .expect_error_code_eq("nu::shell::operator_incompatible_types")
}

#[test]
fn length_propagates_explicit_closures_errors_in_stream() -> Result {
    let err = test()
        .run("1..10 | each {|n| error make { msg: 'boom' } } | length")
        .expect_shell_error()?;
    assert_matches!(err, ShellError::EvalBlockWithInput(..));
    assert_eq!(err.into_inner()?.into_labeled()?.msg, "boom");
    Ok(())
}

#[rstest]
#[case::ascending("1..10 | length", 10)]
#[case::exclusive_empty("1..<1 | length", 0)]
#[case::stepped("0..2..9 | length", 5)]
#[case::float("0.0..0.1..1.0 | length", 11)]
fn length_of_range(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Outside a slice, a negative end is a plain number, so `0..-1` counts nothing.
#[rstest]
#[case::negative_end("0..-1 | length")]
#[case::descending("5..1 | length")]
#[case::float_descending("2.0..1.0 | length")]
fn length_of_range_ending_below_its_start_is_zero(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(0)
}

#[test]
fn length_of_unbounded_range_errors() -> Result {
    test()
        .run("1.. | length")
        .expect_error_code_eq("nu::shell::incorrect_value")
}

#[test]
fn length_of_range_too_long_for_an_int_errors() -> Result {
    test()
        .run("0..9223372036854775807 | length")
        .expect_error_code_eq("nu::shell::operator_overflow")
}
