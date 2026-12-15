use nu_protocol::SUPPORTED_DURATION_UNITS;
use nu_protocol::shell_error::generic::GenericError;
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

// Tests happy paths

#[test]
fn into_duration_float() -> Result {
    test()
        .run("1.07min | into duration | into string")
        .expect_value_eq("1min 4sec 200ms")
}

#[rstest]
#[case::nanoseconds("'9007199254740993' | into duration", 9_007_199_254_740_993)]
#[case::negative("' -9007199254740993 ' | into duration", -9_007_199_254_740_993)]
#[case::microseconds(
    "'+9007199254740993' | into duration --unit us",
    9_007_199_254_740_993_000
)]
#[case::minimum("'-9223372036854775808' | into duration", i64::MIN)]
#[case::maximum("'9223372036854775807' | into duration", i64::MAX)]
fn into_duration_integer_string(#[case] code: &str, #[case] expected: i64) -> Result {
    test()
        .run(format!("{code} | into int"))
        .expect_value_eq(expected)
}

#[test]
fn into_duration_from_record_cell_path() -> Result {
    test()
        .run("{d: '1hr'} | into duration d | get d | into string")
        .expect_value_eq("1hr")
}

#[test]
fn into_duration_from_record() -> Result {
    let code = "
        {week: 10, day: 1, hour: 2, minute: 3, second: 4, millisecond: 5, microsecond: 6, nanosecond: 7, sign: '+'}
        | into duration
        | into record
    ";

    test().run(code).expect_value_eq(test_value!({
        week: 10,
        day: 1,
        hour: 2,
        minute: 3,
        second: 4,
        millisecond: 5,
        microsecond: 6,
        nanosecond: 7,
        sign: "+",
    }))
}

#[test]
fn into_duration_from_record_negative() -> Result {
    let code = "
        {week: 10, day: 1, hour: 2, minute: 3, second: 4, millisecond: 5, microsecond: 6, nanosecond: 7, sign: '-'}
        | into duration
        | into record
    ";

    test().run(code).expect_value_eq(test_value!({
        week: 10,
        day: 1,
        hour: 2,
        minute: 3,
        second: 4,
        millisecond: 5,
        microsecond: 6,
        nanosecond: 7,
        sign: "-",
    }))
}

#[test]
fn into_duration_from_record_defaults() -> Result {
    test()
        .run("{} | into duration | into int")
        .expect_value_eq(0)
}

#[test]
fn into_duration_from_record_round_trip() -> Result {
    test()
        .run("'10wk 1day 2hr 3min 4sec 5ms 6µs 7ns' | into duration | into record | into duration | into string")
        .expect_value_eq("10wk 1day 2hr 3min 4sec 5ms 6µs 7ns")
}

#[test]
fn minimum_duration_round_trips_through_record() -> Result {
    test()
        .run("-9223372036854775808ns | into record | into duration | into int")
        .expect_value_eq(i64::MIN)
}

#[test]
fn into_duration_table_column() -> Result {
    let code = "
        [[value]; ['1sec'] ['2min'] ['3hr'] ['4day'] ['5wk']]
        | into duration value
        | update value {|row| $row.value | into string }
    ";

    test().run(code).expect_value_eq(test_table![
        ["value"];
        ["1sec"],
        ["2min"],
        ["3hr"],
        ["4day"],
        ["5wk"],
    ])
}

#[rstest]
#[case::hours_and_minutes("'3:34:00' | into duration", "3hr 34min")]
#[case::millis("'16:59:58.235' | into duration", "16hr 59min 58sec 235ms")]
#[case::tenths("'2:45:31.2' | into duration", "2hr 45min 31sec 200ms")]
#[case::hundredths("'2:45:31.23' | into duration", "2hr 45min 31sec 230ms")]
#[case::four_fraction_digits("'2:45:31.2345' | into duration", "2hr 45min 31sec 234ms 500µs")]
#[case::micros("'16:59:58.235123' | into duration", "16hr 59min 58sec 235ms 123µs")]
#[case::nanos(
    "'16:59:58.235123456' | into duration",
    "16hr 59min 58sec 235ms 123µs 456ns"
)]
fn into_duration_colon_string(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | into string"))
        .expect_value_eq(expected)
}

#[rstest]
#[case("11:1113:34")]
#[case("3:34")]
#[case("11:0:34")]
#[case("11:0:340.000")]
fn into_duration_clock_format_error(#[case] value: &str) -> Result {
    let err = test()
        .run(format!("'{value}' | into duration"))
        .expect_shell_error()?;

    match err {
        ShellError::IncorrectValue { msg, .. } => {
            assert_contains("hh:mm:ss", msg);
            Ok(())
        }
        err => Err(err.into()),
    }
}

// Tests error paths

#[test]
fn into_duration_from_record_fails_with_wrong_type() -> Result {
    let err = test()
        .run("{week: '10'} | into duration")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::OnlySupportsThisInputType {
            exp_input_type,
            wrong_type,
            ..
        } if exp_input_type == "int" && wrong_type == "string"
    );
    Ok(())
}

#[test]
fn into_duration_from_record_fails_with_invalid_date_time_values() -> Result {
    let err = test()
        .run("{week: -10} | into duration")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::IncorrectValue { msg, .. } if msg == "number should be positive"
    );
    Ok(())
}

#[test]
fn into_duration_from_record_fails_with_invalid_sign() -> Result {
    let err = test()
        .run("{week: 10, sign: 'x'} | into duration")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::IncorrectValue { msg, .. } if msg == "Invalid sign 'x'. Allowed signs are +, -"
    );
    Ok(())
}

// Tests invalid usage

#[rstest]
#[case::invalid_unit("1 | into duration --unit xx")]
#[case::filesize_unit("1 | into duration --unit MB")]
fn into_duration_invalid_unit(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::InvalidUnit { supported_units, .. }
            if supported_units == SUPPORTED_DURATION_UNITS.join(", ")
    );
    Ok(())
}

#[test]
fn into_duration_from_record_fails_with_unknown_key() -> Result {
    let err = test()
        .run("{week: 10, unknown: 1} | into duration")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::UnsupportedInput { msg, .. }
            if msg == "Column 'unknown' is not valid for a structured duration. Allowed columns are: week, day, hour, minute, second, millisecond, microsecond, nanosecond, sign"
    );
    Ok(())
}

#[test]
fn into_duration_from_record_incompatible_with_unit_flag() -> Result {
    let code = "
        {week: 10, day: 1, hour: 2, minute: 3, second: 4, sign: '-'}
        | into duration --unit sec
    ";

    let err = test().run(code).expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::IncompatibleParameters {
            left_message,
            right_message,
            ..
        } if left_message == "got a record as input"
            && right_message == "the units should be included in the record"
    );
    Ok(())
}

#[rstest]
#[case::with_suffix("'11111111111111wk' | into duration")]
#[case::with_unit("'10000000000' | into duration --unit sec")]
#[case::above_maximum("'9223372036854775808' | into duration")]
#[case::below_minimum("'-9223372036854775809' | into duration")]
#[case::float_with_unit("200000.0 | into duration --unit day")]
#[case::float_string("'1e20' | into duration")]
fn into_duration_too_large_single(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::Generic(GenericError{
            msg,
            ..
        }) if msg.contains("duration too large")
    );

    Ok(())
}

#[test]
fn into_duration_too_large_composite() -> Result {
    let code = "
      '11111wk 11111wk' | into duration
    ";

    let err = test().run(code).expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::OperatorOverflow {
            msg, ..
        } if msg.contains("operation overflowed")
    );

    Ok(())
}

#[rstest]
#[case("")]
#[case("   ")]
fn into_duration_empty_string(#[case] value: &str) -> Result {
    let err = test()
        .run(format!("'{value}' | into duration --unit sec"))
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::IncorrectValue {
            msg, ..
        } if msg == "empty duration string"
    );

    Ok(())
}

#[rstest]
#[case::negative("-119sec", -119_000_000_000)]
#[case::minimum("-9223372036854775808 | into duration", i64::MIN)]
fn negative_duration_string_round_trip(#[case] input: &str, #[case] expected: i64) -> Result {
    test()
        .run(format!("{input} | into string | into duration | into int"))
        .expect_value_eq(expected)
}

#[test]
fn negative_duration_string_respects_max_unit() -> Result {
    test()
        .run("$env.config.duration_max_unit = 'sec'; -119123ms | into string")
        .expect_value_eq("-119sec -123ms")
}

#[test]
fn handwritten_duration_still_adds_components() -> Result {
    test()
        .run("'-1hr 30min' | into duration | into int")
        .expect_value_eq(-1_800_000_000_000i64)
}

#[test]
fn into_duration_i64_min() -> Result {
    test()
        .run("-9223372036854775808 | into duration | into string")
        .expect_value_eq("-15250wk -1day -23hr -47min -16sec -854ms -775µs -808ns")
}
