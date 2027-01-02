use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn can_round_very_large_numbers() -> Result {
    test()
        .run("18.1372544780074142289927665486772012345 | math round")
        .expect_value_eq(18)
}

#[test]
fn can_round_very_large_numbers_with_precision() -> Result {
    test()
        .run("18.13725447800741422899276654867720121457878988 | math round --precision 10")
        .expect_value_eq(18.137254478)
}

#[test]
fn can_round_integer_with_negative_precision() -> Result {
    test()
        .run("123 | math round --precision -1")
        .expect_value_eq(120.0)
}

#[test]
fn can_round_float_with_negative_precision() -> Result {
    test()
        .run("123.3 | math round --precision -1")
        .expect_value_eq(120.0)
}

#[test]
fn fails_with_wrong_input_type() -> Result {
    let outcome = test()
        .run("\"not_a_number\" | math round")
        .expect_parse_error()?;

    assert!(matches!(outcome, ParseError::InputMismatch { .. }));
    Ok(())
}

#[test]
fn const_round() -> Result {
    test()
        .run("const ROUND = 18.345 | math round; $ROUND")
        .expect_value_eq(18)
}

#[rstest]
#[case::above_max("1e19")]
#[case::below_min("-1e19")]
#[case::two_pow_63("9223372036854775808.0")]
fn round_rejects_out_of_range_floats(#[case] input: &str) -> Result {
    let err = test()
        .run(format!("{input} | math round"))
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::UnsupportedInput { .. }));
    Ok(())
}

#[test]
fn round_keeps_i64_min() -> Result {
    // -2^63 is the smallest int, so it still rounds.
    test()
        .run("-9223372036854775808.0 | math round")
        .expect_value_eq(i64::MIN)
}

#[test]
fn can_round_range_into_list() -> Result {
    let expected: Value = test().run("[1 1 1 2 2 2]")?;
    test()
        .run("(1.0)..(1.2)..(2.0) | math round")
        .expect_value_eq(expected)
}

#[test]
fn cannot_round_infinite_range() -> Result {
    let outcome = test().run("0.. | math round").expect_shell_error()?;

    assert!(matches!(outcome, ShellError::IncorrectValue { .. }));
    Ok(())
}

#[test]
fn filesize_round_is_noop_on_base_units() -> Result {
    // 2.1KB is stored as 2100 bytes; rounding cannot use the display unit (KB).
    let expected: Value = test().run("2.1KB")?;
    test().run("2.1KB | math round").expect_value_eq(expected)
}

#[test]
fn duration_round_is_noop_on_base_units() -> Result {
    // 2.1min is stored as whole nanoseconds; rounding cannot use minutes.
    let expected: Value = test().run("2.1min")?;
    test().run("2.1min | math round").expect_value_eq(expected)
}

#[test]
fn filesize_round_rejects_precision() -> Result {
    let err = test()
        .run("2.1KB | math round --precision 0")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::UnsupportedInput { .. }));
    Ok(())
}

#[test]
fn integers_above_2_pow_53_are_unchanged() -> Result {
    test()
        .run("9007199254740993 | math round | to nuon")
        .expect_value_eq("9007199254740993")
}

#[rstest]
#[case::scaled_value_overflows("1e300", 10, 1e300)]
#[case::factor_overflows("1.5", 400, 1.5)]
#[case::tiny_value_with_overflowing_factor("4e-310", 309, 0.0)]
#[case::tiny_value_keeps_requested_digits("1.23456789012345e-300", 310, 1.2345678901e-300)]
#[case::zero_with_overflowing_factor("0.0", 400, 0.0)]
#[case::factor_underflows("12345", -400, 0.0)]
#[case::above_i32_max("1.5", 3_000_000_000, 1.5)]
#[case::below_i32_min("1.5", -3_000_000_000, 0.0)]
fn extreme_precision_stays_finite(
    #[case] input: &str,
    #[case] precision: i64,
    #[case] expected: f64,
) -> Result {
    test()
        .run(format!("{input} | math round --precision {precision}"))
        .expect_value_eq(expected)
}
