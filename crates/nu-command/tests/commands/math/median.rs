use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn median_numbers_with_even_rows() -> Result {
    let code = "
         echo [10 6 19 21 4]
         | math median
     ";
    test().run(code).expect_value_eq(10)
}

#[test]
fn median_numbers_with_odd_rows() -> Result {
    let code = "
         echo [3 8 9 12 12 15]
         | math median
     ";
    test().run(code).expect_value_eq(10.5)
}

#[test]
fn median_mixed_numbers() -> Result {
    let code = "
         echo [-11.5 -13.5 10]
         | math median
     ";
    test().run(code).expect_value_eq(-11.5)
}

#[test]
fn const_median() -> Result {
    test()
        .run("const MEDIAN = [1 3 5] | math median; $MEDIAN")
        .expect_value_eq(3)
}

#[test]
fn cannot_median_infinite_range() -> Result {
    let outcome = test().run("0.. | math median").expect_shell_error()?;

    assert!(matches!(outcome, ShellError::IncorrectValue { .. }));
    Ok(())
}

#[test]
fn median_table_cell_path_takes_the_column_median() -> Result {
    test()
        .run("[[a]; [9] [1] [5]] | math median a")
        .expect_value_eq(test_value!({ a: 5 }))
}

#[rstest]
#[case::float("[1e308 1.2e308]", "1.1e308")]
#[case::negative_float("[-1e308 -1.2e308]", "-1.1e308")]
#[case::int("[9223372036854775807 9223372036854775807]", "9223372036854775807.0")]
#[case::duration(
    "[9223372036854775805ns 9223372036854775807ns]",
    "9223372036854775806ns"
)]
#[case::filesize("[9223372036854775805b 9223372036854775807b]", "9223372036854775806b")]
fn median_when_the_middle_values_overflow_added(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    let expected: Value = test().run(expected)?;
    test()
        .run(format!("{input} | math median"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::duration("[1ns 2ns]", "1ns")]
#[case::negative_duration("[(-2ns) (-1ns)]", "-1ns")]
#[case::filesize("[1b 2b]", "1b")]
#[case::int_and_float("[1 2.5]", "1.75")]
fn median_of_two_values(#[case] input: &str, #[case] expected: &str) -> Result {
    let expected: Value = test().run(expected)?;
    test()
        .run(format!("{input} | math median"))
        .expect_value_eq(expected)
}
