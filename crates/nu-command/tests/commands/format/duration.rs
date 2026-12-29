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

#[test]
fn format_duration_wrong_input_type_expects_duration() -> Result {
    let code = "[[elapsed]; [1]] | format duration sec elapsed";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(
        err,
        ShellError::OnlySupportsThisInputType { exp_input_type, .. } if exp_input_type == "duration"
    ));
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

#[rstest]
#[case::zero("0sec", "PT0S")]
#[case::hours_and_seconds("1hr + 59sec", "PT1H59S")]
#[case::negative("-3day", "-PT72H")]
#[case::fractional("1.5sec", "PT1.5S")]
#[case::nanosecond("1ns", "PT0.000000001S")]
#[case::compound("2day + 3hr + 4min + 5006ms", "PT51H4M5.006S")]
#[case::max_nanoseconds("9223372036854775807ns", "PT2562047H47M16.854775807S")]
#[case::min_nanoseconds("(-9223372036854775807ns - 1ns)", "-PT2562047H47M16.854775808S")]
#[case::negative_nanosecond("-1ns", "-PT0.000000001S")]
fn format_duration_iso8601(#[case] duration: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("({duration}) | format duration --iso8601"))
        .expect_value_eq(expected)
}

#[test]
fn format_duration_iso8601_ignores_float_precision() -> Result {
    let code = "$env.config.float_precision = 1; 1.234567sec | format duration --iso8601";
    test().run(code).expect_value_eq("PT1.234567S")
}

#[test]
fn format_duration_iso8601_const() -> Result {
    let code = "const D = (1hr + 59sec | format duration --iso8601); $D";
    test().run(code).expect_value_eq("PT1H59S")
}

#[test]
fn format_duration_iso8601_table_column() -> Result {
    let code = "[[elapsed]; [1hr]] | update elapsed { format duration --iso8601 } | get elapsed.0";
    test().run(code).expect_value_eq("PT1H")
}

#[test]
fn format_duration_cell_paths() -> Result {
    let code = "[[elapsed]; [1hr]] | format duration sec elapsed | get elapsed.0";
    test().run(code).expect_value_eq("3600 sec")
}

#[test]
fn format_duration_requires_unit() -> Result {
    let err = test().run("1hr | format duration").expect_error()?;
    assert!(matches!(err, ShellError::MissingParameter { .. }));
    Ok(())
}

#[rstest]
#[case::column_name("[[elapsed]; [1hr]] | format duration --iso8601 elapsed")]
#[case::unit("1hr | format duration --iso8601 sec")]
#[case::unit_and_cell_path("[[elapsed]; [1hr]] | format duration --iso8601 sec elapsed")]
#[case::spread("[[elapsed]; [1hr]] | format duration --iso8601 ...[elapsed]")]
#[case::spread_list("let cols = [a]; [1hr 2min] | format duration --iso8601 ...$cols")]
fn format_duration_iso8601_rejects_positional(#[case] code: &str) -> Result {
    let ShellError::Generic(err) = test().run(code).expect_error()? else {
        panic!("expected a generic error");
    };
    assert_eq!(err.error, "Incompatible parameters");
    assert_eq!(err.msg, "cannot pass positional arguments with `--iso8601`");
    assert_eq!(
        err.help.as_deref(),
        Some("For tables, use `update <column> { format duration --iso8601 }`")
    );
    Ok(())
}

#[test]
fn format_duration_iso8601_const_rejects_positional() -> Result {
    let err = test()
        .run("const D = (1hr | format duration --iso8601 sec); $D")
        .expect_parse_error()?;
    let msg = err.to_string();
    assert!(
        msg.contains("Incompatible parameters"),
        "unexpected parse error: {msg}"
    );
    Ok(())
}

#[test]
fn format_duration_iso8601_allows_omitted_optional_variable() -> Result {
    let code = "def fmt [--iso8601, unit?: string] { format duration --iso8601=$iso8601 $unit }; 1hr | fmt --iso8601";
    test().run(code).expect_value_eq("PT1H")?;
    test()
        .run("1hr | format duration --iso8601 ...[]")
        .expect_value_eq("PT1H")
}
