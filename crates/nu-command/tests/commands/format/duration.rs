use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn format_duration() -> Result {
    let code = "1hr | format duration sec";
    test().run(code).expect_value_eq("3600 sec")
}

#[test]
fn format_duration_with_invalid_unit() -> Result {
    let code = "1hr | format duration MB";
    let err = test().run(code).expect_error()?;
    assert!(matches!(err, ShellError::InvalidUnit { .. }));
    Ok(())
}

#[rstest]
#[case::runtime_value(5, "1.23457 ms")]
#[case::negative_clamps_to_zero(-1, "1 ms")]
fn format_duration_respects_float_precision(
    #[case] precision: i64,
    #[case] expected: &str,
) -> Result {
    let code = format!("$env.config.float_precision = {precision}; 1234567ns | format duration ms");
    test().run(code).expect_value_eq(expected)
}

#[test]
fn format_duration_caps_float_precision() -> Result {
    let code = "$env.config.float_precision = 70000; 1234567ns | format duration ms | str length";
    test().run(code).expect_value_eq(65540)
}
