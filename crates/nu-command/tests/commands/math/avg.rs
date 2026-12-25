use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn can_average_numbers() -> Result {
    let code = "
        open sgml_description.json
        | get glossary.GlossDiv.GlossList.GlossEntry.Sections
        | math avg
     ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(101.5)
}

#[test]
fn can_average_bytes() -> Result {
    test()
        .run("[100kb, 10b, 100mib] | math avg | to json -r")
        .expect_value_eq("34985870")
}

#[test]
fn can_average_range() -> Result {
    test().run("0..5 | math avg").expect_value_eq(2.5)
}

#[test]
fn cannot_average_infinite_range() -> Result {
    let outcome = test().run("0.. | math avg").expect_shell_error()?;

    assert!(matches!(outcome, ShellError::IncorrectValue { .. }));
    Ok(())
}

#[test]
fn const_avg() -> Result {
    test()
        .run("const AVG = [1 3 5] | math avg; $AVG")
        .expect_value_eq(3.0)
}

#[rstest]
#[case::int("[9223372036854775807 9223372036854775807]", "9223372036854775807.0")]
#[case::negative_int(
    "[-9223372036854775807 -9223372036854775807]",
    "-9223372036854775807.0"
)]
#[case::float("[1e308 1.2e308]", "1.1e308")]
#[case::largest_floats(
    "[1.7976931348623157e308 1.7976931348623157e308 1.7976931348623157e308]",
    "1.7976931348623157e308"
)]
#[case::int_and_float(
    "[9223372036854775807 9223372036854775807 0.0 0.0]",
    "4611686018427387904.0"
)]
#[case::infinity("[9223372036854775807 9223372036854775807 inf]", "inf")]
#[case::duration(
    "[9223372036854775801ns 9223372036854775803ns 9223372036854775805ns]",
    "9223372036854775803ns"
)]
#[case::filesize(
    "[9223372036854775801b 9223372036854775803b 9223372036854775805b]",
    "9223372036854775803b"
)]
fn average_when_the_sum_overflows(#[case] input: &str, #[case] expected: &str) -> Result {
    let expected: Value = test().run(expected)?;
    test()
        .run(format!("{input} | math avg"))
        .expect_value_eq(expected.clone())?;
    test()
        .run(format!("{input} | wrap a | math avg | get a"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::nan("[9223372036854775807 9223372036854775807 NaN]")]
#[case::opposite_infinities("[9223372036854775807 9223372036854775807 inf -inf]")]
fn average_stays_nan_when_the_sum_overflows(#[case] input: &str) -> Result {
    test()
        .run(format!("{input} | math avg | into string"))
        .expect_value_eq("NaN")
}

#[test]
fn mixed_units_are_rejected_when_the_sum_overflows() -> Result {
    // `each` hides the item types, which would be rejected before the values are added up.
    let input = "[9223372036854775807ns 9223372036854775807ns 1kb] | each {}";
    let error = test()
        .run(format!("{input} | math avg"))
        .expect_shell_error()?;

    assert!(matches!(error, ShellError::OperatorOverflow { .. }));
    Ok(())
}

#[rstest]
#[case::infinity("[inf 1e308 1e308]", "inf")]
#[case::negative_infinity("[-inf -1e308]", "-inf")]
fn average_with_an_infinity_is_infinite(#[case] input: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{input} | math avg | into string"))
        .expect_value_eq(expected)
}

#[test]
fn avg_table_cell_path_averages_the_column() -> Result {
    test()
        .run("[[name score]; [a 1] [b 3] [c 5]] | math avg score")
        .expect_value_eq(test_value!({ score: 3.0 }))
}

#[test]
fn avg_record_cell_path_only_touches_named_column() -> Result {
    test()
        .run("{alice: [1 2 3], bob: [4 5 6]} | math avg alice")
        .expect_value_eq(test_value!({
            alice: 2.0,
            bob: [4, 5, 6],
        }))
}
