use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn can_get_reverse_first() -> Result {
    let code = "
        ls
        | sort-by name
        | where type == file
        | reverse
        | first
        | get name
        | path basename
        | str trim
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("utf16.ini")
}

#[test]
fn fail_on_non_iterator() -> Result {
    test()
        .run("1 | reverse")
        .expect_error_code_eq("nu::parser::input_type_mismatch")
}

#[rstest]
#[case::ascending("1..5 | reverse", [5, 4, 3, 2, 1])]
#[case::exclusive("1..<5 | reverse", [4, 3, 2, 1])]
#[case::stepped("0..3..10 | reverse", [9, 6, 3, 0])]
#[case::empty("1..<1 | reverse", [(); 0])]
#[case::without_collecting("1..1000000000000 | reverse | first 3", [1000000000000_i64, 999999999999, 999999999998])]
#[case::float("1.0..1.5..3.0 | reverse", [3.0, 2.5, 2.0, 1.5, 1.0])]
fn reverse_range(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn reverse_range_with_a_negative_end_errors() -> Result {
    test()
        .run("1..-1 | reverse")
        .expect_error_code_eq("nu::shell::range_counts_up")
}

#[test]
fn reverse_unbounded_range_errors() -> Result {
    test()
        .run("1.. | reverse")
        .expect_error_code_eq("nu::shell::incorrect_value")
}
