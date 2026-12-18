use nu_protocol::casing::Casing;
use nu_protocol::{ast::PathMember, record};

use nu_test_support::prelude::*;
use rstest::rstest;

// Tests happy paths

#[rstest]
#[case::string(
    "{
        name: 'foo',
        start_time: '2021-02-27T14:55:40+01:00',
        stop_time: '2021-02-27T15:55:40+01:00',
    }",
    _,
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T14:55:40+01:00",
        "stop_time" => "2021-02-27T15:55:40+01:00",
    },
)]
#[case::record(
    "{
        name: 'foo',
        start_time: {
            year: 2021,
            month: 2,
            day: 27,
            hour: 14,
            minute: 55,
            second: 40,
            timezone: '+01:00',
        },
        stop_time: {
            year: 2021,
            month: 2,
            day: 27,
            hour: 15,
            minute: 55,
            second: 40,
            timezone: '+01:00',
        },
    }",
    _,
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T14:55:40+01:00",
        "stop_time" => "2021-02-27T15:55:40+01:00",
    },
)]
#[case::duration(
    "{
        name: 'foo',
        start_time: 1_614_434_140_000ms,
        stop_time: 1_614_437_740sec,
    }",
    _,
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T13:55:40+00:00",
        "stop_time" => "2021-02-27T14:55:40+00:00",
    },
)]
#[case::duration_negative(
    "{
        name: 'foo',
        start_time: -2day,
        stop_time: -1day,
    }",
    _,
    test_record! {
        "name" => "foo",
        "start_time" => "1969-12-30T00:00:00+00:00",
        "stop_time" => "1969-12-31T00:00:00+00:00",
    },
)]
#[case::duration_with_timezone(
    "{
        name: 'foo',
        start_time: 1_614_434_140_000ms,
        stop_time: 1_614_437_740sec,
    }",
    "--timezone utc",
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T13:55:40+00:00",
        "stop_time" => "2021-02-27T14:55:40+00:00",
    },
)]
#[case::duration_with_timezone(
    "{
        name: 'foo',
        start_time: 1_614_434_140_000ms,
        stop_time: 1_614_437_740sec,
    }",
    "--timezone America/New_York",
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T08:55:40-05:00",
        "stop_time" => "2021-02-27T09:55:40-05:00",
    },
)]
#[case::duration_with_offset(
    "{
        name: 'foo',
        start_time: 1_614_434_140_000ms,
        stop_time: 1_614_437_740sec,
    }",
    "--offset -6",
    test_record! {
        "name" => "foo",
        "start_time" => "2021-02-27T07:55:40-06:00",
        "stop_time" => "2021-02-27T08:55:40-06:00",
    },
)]
fn into_datetime_cell_path(
    #[case] input: &str,
    #[case(opt)] args: Option<&str>,
    #[case] mut expected: Value,
) -> Result {
    for col in ["start_time", "stop_time"] {
        expected.update_cell_path(
            &[PathMember::test_string(col, false, Casing::Sensitive)],
            Box::new(|val| {
                Value::test_date(
                    val.as_str()
                        .unwrap()
                        .parse::<nu_protocol::DateTime>()
                        .unwrap(),
                )
            }),
        )?;
    }

    let code = format!(
        "$in | from nuon | into datetime start_time stop_time {}",
        args.unwrap_or("")
    );

    let actual = test().run_with_data(code, input);

    actual.clone().expect_value_eq(expected.clone())?;

    let actual = actual?;

    for col in ["start_time", "stop_time"] {
        let actual_date = actual.get_data_by_key(col).unwrap().as_date()?;
        let expected_date = expected.get_data_by_key(col).unwrap().as_date()?;

        assert_eq!(expected_date.offset(), actual_date.offset());
    }

    Ok(())
}

#[rstest]
#[case::seconds("1 | into datetime --unit sec", "1970-01-01T00:00:01+00:00")]
#[case::milliseconds("1614434140123 | into datetime -u ms", "2021-02-27T13:55:40.123+00:00")]
#[case::microseconds("-1 | into datetime -u us", "1969-12-31T23:59:59.999999+00:00")]
#[case::micro_sign("1 | into datetime -u µs", "1970-01-01T00:00:00.000001+00:00")]
#[case::nanoseconds("1 | into datetime -u ns", "1970-01-01T00:00:00.000000001+00:00")]
#[case::beyond_duration("16725225600000 | into datetime -u ms", "2500-01-01T00:00:00+00:00")]
#[case::offset(
    "-1 | into datetime -u ms --offset -5 --timezone UTC",
    "1969-12-31T18:59:59.999-05:00"
)]
#[case::timezone(
    "0 | into datetime -u ms --timezone Asia/Tokyo",
    "1970-01-01T09:00:00+09:00[Asia/Tokyo]"
)]
#[case::list(
    "[-1 0 1] | into datetime -u ms",
    "[1969-12-31T23:59:59.999+00:00, 1970-01-01T00:00:00+00:00, 1970-01-01T00:00:00.001+00:00]"
)]
#[case::cell_paths(
    "{a: 0 b: 1 id: 2} | into datetime a b --unit ms",
    "{a: 1970-01-01T00:00:00+00:00, b: 1970-01-01T00:00:00.001+00:00, id: 2}"
)]
#[case::date("1970-01-01 | into datetime -u ms", "1970-01-01T00:00:00+00:00")]
fn timestamp_unit(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | to nuon"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::unknown("[] | into datetime --unit bad", "invalid_unit")]
#[case::minutes("1 | into datetime -u min", "invalid_unit")]
#[case::filesize("1 | into datetime -u B", "invalid_unit")]
#[case::format(
    "[] | into datetime --unit sec --format '%s'",
    "incompatible_parameters"
)]
#[case::string("'123' | into datetime -u ms", "incompatible_parameters")]
#[case::duration("1ms | into datetime -u ms", "incompatible_parameters")]
#[case::record("{year: 1970} | into datetime -u ms", "incompatible_parameters")]
#[case::overflow("9223372036854775807 | into datetime -u sec", "incorrect_value")]
#[case::underflow("-9223372036854775808 | into datetime -u us", "incorrect_value")]
fn timestamp_unit_error(#[case] code: &str, #[case] error: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq(format!("nu::shell::{error}"))
}

#[test]
fn into_datetime_from_record() -> Result {
    test().run(
        "{year: 2023, month: 1, day: 2, hour: 3, minute: 4, second: 5, millisecond: 6, microsecond: 7, nanosecond: 8, timezone: '+01:00'} | into datetime | into record",
    )
    .expect_value_eq(
        record! {
            "year" => Value::test_int(2023),
            "month" => Value::test_int(1),
            "day" => Value::test_int(2),
            "hour" => Value::test_int(3),
            "minute" => Value::test_int(4),
            "second" => Value::test_int(5),
            "millisecond" => Value::test_int(6),
            "microsecond" => Value::test_int(7),
            "nanosecond" => Value::test_int(8),
            "timezone" => Value::test_string("+01:00"),
        },
    )
}

#[test]
fn into_datetime_from_record_very_old() -> Result {
    test()
        .run("{year: -100, timezone: '+02:00'} | into datetime | into record")
        .expect_value_eq(nu_protocol::record! {
            "year" => nu_protocol::Value::test_int(-100),
            "month" => nu_protocol::Value::test_int(1),
            "day" => nu_protocol::Value::test_int(1),
            "hour" => nu_protocol::Value::test_int(0),
            "minute" => nu_protocol::Value::test_int(0),
            "second" => nu_protocol::Value::test_int(0),
            "millisecond" => nu_protocol::Value::test_int(0),
            "microsecond" => nu_protocol::Value::test_int(0),
            "nanosecond" => nu_protocol::Value::test_int(0),
            "timezone" => nu_protocol::Value::test_string("+02:00"),
        })
}

#[test]
fn into_datetime_from_record_defaults() -> Result {
    test()
        .run("{year: 2025, timezone: '+02:00'} | into datetime | into record")
        .expect_value_eq(nu_protocol::record! {
            "year" => nu_protocol::Value::test_int(2025),
            "month" => nu_protocol::Value::test_int(1),
            "day" => nu_protocol::Value::test_int(1),
            "hour" => nu_protocol::Value::test_int(0),
            "minute" => nu_protocol::Value::test_int(0),
            "second" => nu_protocol::Value::test_int(0),
            "millisecond" => nu_protocol::Value::test_int(0),
            "microsecond" => nu_protocol::Value::test_int(0),
            "nanosecond" => nu_protocol::Value::test_int(0),
            "timezone" => nu_protocol::Value::test_string("+02:00"),
        })
}

#[test]
fn into_datetime_from_record_round_trip() -> Result {
    test()
        .run("(1743348798 | into datetime | into record | into datetime | into int) == 1743348798")
        .expect_value_eq(true)
}

// An offset with seconds, as old local mean times have, reads back from the record.
#[test]
fn into_datetime_from_record_keeps_offset_seconds() -> Result {
    test()
        .run(
            "let d = (1900-01-01T00:00:00Z | date to-timezone '+00:19:32')
            ($d | into record | into datetime) - $d | into int",
        )
        .expect_value_eq(0)
}

// Text with a zone in brackets reads in that zone, which the date keeps, and an offset that
// contradicts it is an error; an offset past a day is out of range.
#[test]
fn into_datetime_reads_bracketed_zones() -> Result {
    test()
        .run("'2025-04-18T04:04:32Z[America/Chicago]' | into datetime | to nuon")
        .expect_value_eq("2025-04-17T23:04:32-05:00[America/Chicago]")?;
    test()
        .run("'2025-04-18T04:04:32-07:00[America/Chicago]' | into datetime")
        .expect_shell_error()?;
    test()
        .run("'2024-01-15T10:00:00+25:00' | into datetime")
        .expect_shell_error()?;
    Ok(())
}

#[test]
fn into_datetime_table_column() -> Result {
    let dt: String =
        test().run(r#"[[date]; ["2022-01-01"] ["2023-01-01"]] | into datetime date | to text"#)?;
    assert_contains("ago", dt);
    Ok(())
}

// Tests error paths

#[test]
fn into_datetime_from_record_fails_with_wrong_type() -> Result {
    let err = test()
        .run("{year: '2023'} | into datetime")
        .expect_shell_error()?;

    match err {
        ShellError::OnlySupportsThisInputType {
            exp_input_type,
            wrong_type,
            ..
        } => {
            assert_eq!(exp_input_type, "int");
            assert_eq!(wrong_type, "string");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn into_datetime_from_record_fails_with_invalid_date_time_values() -> Result {
    let err = test()
        .run("{year: 2023, month: 13} | into datetime")
        .expect_shell_error()?;

    match err {
        ShellError::IncorrectValue { msg, .. } => {
            assert_eq!(
                msg,
                "one of more values are incorrect and do not represent valid date"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

// A year that doesn't fit is an error, not another year.
#[test]
fn into_datetime_from_record_fails_with_a_year_too_large() -> Result {
    let err = test()
        .run("{year: 4294969296, month: 1, day: 1} | into datetime")
        .expect_shell_error()?;

    match err {
        ShellError::IncorrectValue { msg, .. } => {
            assert_eq!(msg, "incorrect value for year");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn into_datetime_from_record_fails_with_invalid_timezone() -> Result {
    let err = test()
        .run("{year: 2023, timezone: '+100:00'} | into datetime")
        .expect_shell_error()?;

    match err {
        ShellError::IncorrectValue { msg, .. } => {
            assert_eq!(msg, "invalid timezone");
            Ok(())
        }
        err => Err(err.into()),
    }
}

// Tests invalid usage

#[test]
fn into_datetime_from_record_fails_with_unknown_key() -> Result {
    let err = test()
        .run("{year: 2023, unknown: 1} | into datetime")
        .expect_shell_error()?;

    match err {
        ShellError::UnsupportedInput { msg, .. } => {
            assert_eq!(
                msg,
                "Column 'unknown' is not valid for a structured datetime. Allowed columns are: year, month, day, hour, minute, second, millisecond, microsecond, nanosecond, timezone, offset"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn into_datetime_from_record_incompatible_with_format_flag() -> Result {
    let err = test()
        .run(
            "{year: 2023, month: 1, day: 2, hour: 3, minute: 4, second: 5} | into datetime --format ''",
        )
        .expect_shell_error()?;

    match err {
        ShellError::IncompatibleParameters {
            left_message,
            right_message,
            ..
        } => {
            assert_eq!(left_message, "got a record as input");
            assert_eq!(right_message, "cannot be used with records");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn into_datetime_from_record_incompatible_with_timezone_flag() -> Result {
    let err = test()
        .run(
            "{year: 2023, month: 1, day: 2, hour: 3, minute: 4, second: 5} | into datetime --timezone UTC",
        )
        .expect_shell_error()?;

    match err {
        ShellError::IncompatibleParameters {
            left_message,
            right_message,
            ..
        } => {
            assert_eq!(left_message, "got a record as input");
            assert_eq!(
                right_message,
                "the timezone should be included in the record"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn into_datetime_from_record_incompatible_with_offset_flag() -> Result {
    let err = test()
        .run(
            "{year: 2023, month: 1, day: 2, hour: 3, minute: 4, second: 5} | into datetime --offset 1",
        )
        .expect_shell_error()?;

    match err {
        ShellError::IncompatibleParameters {
            left_message,
            right_message,
            ..
        } => {
            assert_eq!(left_message, "got a record as input");
            assert_eq!(
                right_message,
                "the timezone should be included in the record"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn test_j_q_format_specifiers_into_datetime() -> Result {
    test()
        .run(r#""20211022_200012" | into datetime --format '%J_%Q' | format date '%J_%Q'"#)
        .expect_value_eq("20211022_200012")
}

#[test]
fn test_j_q_format_specifiers_round_trip() -> Result {
    test()
        .run(
            r#""2021-10-22 20:00:12 +01:00" | format date '%J_%Q' | into datetime --format '%J_%Q' | format date '%J_%Q'"#,
        )
        .expect_value_eq("20211022_200012")
}

#[test]
fn test_j_format_specifier_date_only() -> Result {
    test()
        .run(r#""20211022" | into datetime --format '%J' | format date '%J_%Q'"#)
        .expect_value_eq("20211022_000000")
}

#[test]
fn test_q_format_specifier_time_only() -> Result {
    // Check for the time components - should parse as time with default date
    let dt: String = test().run(r#""200012" | into datetime --format '%Q' | to nuon"#)?;
    assert_contains("20:00:12", dt);
    Ok(())
}

#[test]
fn formatted_input_applies_timezone_flag_as_wall_clock() -> Result {
    test()
        .run(r#""2026-03-21_00:25" | into datetime --format '%F_%R' --timezone utc | into record | get timezone"#)
        .expect_value_eq("+00:00")
}

#[test]
fn formatted_input_applies_short_timezone_flag_as_wall_clock() -> Result {
    test()
        .run(r#""2026-03-21_00:25" | into datetime -f '%F_%R' -z u | into record | get timezone"#)
        .expect_value_eq("+00:00")
}

#[test]
fn formatted_input_applies_offset_flag_as_wall_clock() -> Result {
    test()
        .run(r#""2026-03-21_00:25" | into datetime --format '%F_%R' --offset 2 | into record | get timezone"#)
        .expect_value_eq("+02:00")
}

#[test]
fn formatted_input_applies_short_offset_flag_as_wall_clock() -> Result {
    test()
        .run(r#""2026-03-21_00:25" | into datetime -f '%F_%R' -o 2 | into record | get timezone"#)
        .expect_value_eq("+02:00")
}

#[test]
fn formatted_input_offset_takes_precedence_over_timezone() -> Result {
    test()
        .run(r#""2026-03-21_00:25" | into datetime --format '%F_%R' --timezone utc --offset 3 | into record | get timezone"#)
        .expect_value_eq("+03:00")
}

#[test]
fn formatted_input_rejects_invalid_timezone_flag() -> Result {
    let err = test()
        .run(r#""2026-03-21_00:25" | into datetime --format '%F_%R' --timezone invalid"#)
        .expect_shell_error()?;

    match err {
        ShellError::TypeMismatch { err_message, .. } => {
            assert_eq!(err_message, "Invalid timezone or offset");
            Ok(())
        }
        err => Err(err.into()),
    }
}

// A zone flag that names no zone fails the command before any input is read, so a datetime, an
// empty list or a record gets the error too, and a list doesn't turn into error values.
#[rstest]
#[case::datetime("2021-01-01 | into datetime --timezone Nowhere/Town")]
#[case::empty_list("[] | into datetime --timezone Nowhere/Town")]
#[case::record("{year: 2025} | into datetime --timezone Nowhere/Town")]
#[case::list("['2021-01-01' 5] | into datetime --offset 13 | describe")]
fn invalid_zone_flag_fails_before_any_input(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;

    match err {
        ShellError::TypeMismatch { err_message, .. } => {
            assert_eq!(err_message, "Invalid timezone or offset");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn formatted_input_rejects_invalid_offset_flag() -> Result {
    let err = test()
        .run(r#""2026-03-21_00:25" | into datetime --format '%F_%R' --offset 15"#)
        .expect_shell_error()?;

    match err {
        ShellError::TypeMismatch { err_message, .. } => {
            assert_eq!(err_message, "Invalid timezone or offset");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[rstest]
#[case::winter(1_704_067_200_000_000_000, "2024-01-01 01:00 +01:00")]
#[case::summer(1_719_792_000_000_000_000, "2024-07-01 02:00 +02:00")]
fn named_timezone_converts_nanosecond_timestamp(
    #[case] timestamp: i64,
    #[case] expected: &str,
) -> Result {
    let code = "
        $in
        | into datetime --timezone Europe/Berlin
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test()
        .run_with_data(code, timestamp)
        .expect_value_eq(expected)
}

#[rstest]
#[case::winter("2024-01-01 00:00 +00:00", "2024-01-01 01:00 +01:00")]
#[case::summer("2024-07-01 00:00 +00:00", "2024-07-01 02:00 +02:00")]
fn named_timezone_converts_formatted_input_with_offset(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    let code = "
        $in
        | into datetime --format '%Y-%m-%d %H:%M %z' --timezone Europe/Berlin
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test().run_with_data(code, input).expect_value_eq(expected)
}

#[rstest]
#[case::winter("2024-01-01 12:00", "2024-01-01 12:00 +01:00")]
#[case::summer("2024-07-01 12:00", "2024-07-01 12:00 +02:00")]
fn named_timezone_interprets_formatted_wall_clock(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    let code = "
        $in
        | into datetime --format '%Y-%m-%d %H:%M' --timezone eUrOpE/bErLiN
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test().run_with_data(code, input).expect_value_eq(expected)
}

#[test]
fn named_timezone_interprets_formatted_date_only() -> Result {
    let code = "
        '2024-07-01'
        | into datetime --format '%Y-%m-%d' --timezone Europe/Berlin
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test().run(code).expect_value_eq("2024-07-01 00:00 +02:00")
}

#[test]
fn named_timezone_interprets_formatted_time_only() -> Result {
    let code = "
        '12:30'
        | into datetime --format '%H:%M' --timezone Asia/Kolkata
        | format date '%H:%M %:z'
    ";

    test().run(code).expect_value_eq("12:30 +05:30")
}

// A time the clock skips moves forward by the jump; a repeated one reads as the earlier, as
// `into datetime` reads them without `--format`.
#[rstest]
#[case::skipped("2024-03-31 02:30", "2024-03-31T03:30:00+02:00[Europe/Berlin]")]
#[case::repeated("2024-10-27 02:30", "2024-10-27T02:30:00+02:00[Europe/Berlin]")]
fn named_timezone_reads_dst_change_times(#[case] input: &str, #[case] expected: &str) -> Result {
    let code = "$in | into datetime --format '%Y-%m-%d %H:%M' --timezone Europe/Berlin | to nuon";
    test().run_with_data(code, input).expect_value_eq(expected)
}

// An offset in the text places a date without a time, or a time without a date.
#[rstest]
#[case::date(
    "'2021-03-04 +0530' | into datetime --format '%F %z' | to nuon",
    "2021-03-04T00:00:00+05:30"
)]
#[case::time(
    "'10:30 +0530' | into datetime --format '%H:%M %z' | format date '%H:%M %:z'",
    "10:30 +05:30"
)]
#[case::utc(
    "'2021-03-04 10:00 utc' | into datetime --format '%F %H:%M %Z' | to nuon",
    "2021-03-04T10:00:00+00:00"
)]
#[case::zone_round_trip(
    "2021-03-04T10:00:00+05:30 | format date '%F %T %Z' | into datetime --format '%F %T %Z' | to nuon",
    "2021-03-04T10:00:00+05:30"
)]
#[case::zone_name_after_offset(
    "'2021-03-04 10:00:00 +0900 JST' | into datetime --format '%F %T %z %Z' | to nuon",
    "2021-03-04T10:00:00+09:00"
)]
#[case::utc_any_case(
    "'2021-03-04 10:00 Utc' | into datetime --format '%F %H:%M %Z' | to nuon",
    "2021-03-04T10:00:00+00:00"
)]
#[case::negative_timestamp_under_a_second(
    "'-0.5' | into datetime --format '%s%.f' | to nuon",
    "1969-12-31T23:59:59.500+00:00"
)]
fn format_keeps_the_offset(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

// `%J` and `%Q` are nushell's joined date and time; `%%J` is the text `%J`.
#[rstest]
#[case::joined(
    "'20250418_160432' | into datetime --format '%J_%Q' -z UTC | to nuon",
    "2025-04-18T16:04:32+00:00"
)]
#[case::literal(
    "'%J 2021-03-04' | into datetime --format '%%J %F' -z UTC | to nuon",
    "2021-03-04T00:00:00+00:00"
)]
fn format_reads_joined_date_and_time(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Minutes left out after an hour are 0, and an hour without AM or PM is AM, as jiff reads them.
#[rstest]
#[case::hour(
    "'2021-03-04 10' | into datetime --format '%Y-%m-%d %H' -z UTC | to nuon",
    "2021-03-04T10:00:00+00:00"
)]
#[case::twelve_hour(
    "'2021-03-04 10 PM' | into datetime --format '%F %I %p' -z UTC | to nuon",
    "2021-03-04T22:00:00+00:00"
)]
fn format_reads_missing_minutes_as_zero(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

// Second 60, which UTC gives a leap second, reads as second 59 wherever it's read, as jiff reads
// it.
#[rstest]
#[case::literal("2016-12-31T23:59:60.5Z | to nuon")]
#[case::format("'2016-12-31 23:59:60.5 +0000' | into datetime --format '%F %T%.f %z' | to nuon")]
#[case::record(
    "{year: 2016 month: 12 day: 31 hour: 23 minute: 59 second: 59 millisecond: 1500 timezone: '+00:00'}
    | into datetime | to nuon"
)]
// A timestamp nushell wrote before, with chrono's leap second: second 59 and 1.5 billion
// nanoseconds.
#[case::msgpack("0x[c70cff59682f00000000005868467f] | from msgpack | to nuon")]
#[case::toml("'a = 2016-12-31T23:59:60.5Z' | from toml | get a | to nuon")]
fn second_60_reads_as_59(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_value_eq("2016-12-31T23:59:59.500+00:00")
}

#[test]
fn second_60_shows_as_59() -> Result {
    let code = "let date = 2016-12-31T23:59:60Z
        [($date | format date '%F %T %S') ($date | into record | get second)] | to nuon";
    test()
        .run(code)
        .expect_value_eq(r#"["2016-12-31 23:59:59 59", 59]"#)
}

#[test]
fn format_reads_an_hour_without_am_or_pm_as_am() -> Result {
    let code = "'2025-04-03 4:04' | into datetime --format '%F %l:%M' -z UTC | to nuon";
    test()
        .run(code)
        .expect_value_eq("2025-04-03T04:04:00+00:00")
}

// UTC beside another offset contradicts it, and offsets stop at a day. Which abbreviations `%Z`
// reads depends on the system time zone, so `date::now` tests those with `TZ` set.
#[rstest]
#[case::utc_beside_offset("'2021-03-04 10:00:00 -0800 GMT' | into datetime --format '%F %T %z %Z'")]
#[case::offset_past_a_day("'2024-01-15 10:00 +2500' | into datetime --format '%F %H:%M %z'")]
fn format_rejects_zones_it_cannot_place(#[case] code: &str) -> Result {
    test().run(code).expect_shell_error()?;
    Ok(())
}

#[test]
fn list_flag_produces_available_format_entries() -> Result {
    let len: i64 = test().run("into datetime --list | length")?;
    assert_ne!(len, 0);
    Ok(())
}

#[test]
fn formats_flag_columns() -> Result {
    test()
        .run("into datetime --formats | columns | to nuon")
        .expect_value_eq("[Recognized_Format, Format, Kind, Description]")
}

#[test]
fn formats_flag_examples_all_convert() -> Result {
    // every example, the standards, variants and relative forms included, reads as a date
    let code = "into datetime --formats | get Recognized_Format | each { into datetime | describe } | uniq";
    test().run(code).expect_value_eq(["datetime"])
}

#[test]
fn into_datetime_list_of_strings() -> Result {
    let code =
        r#"["2023-03-30 10:10:07 -05:00", "2023-05-05 13:43:49 -05:00"] | into datetime | length"#;
    let actual: i64 = test().run(code)?;
    assert_eq!(actual, 2);
    Ok(())
}

#[test]
fn into_datetime_list_of_dates_is_noop_keeps_length() -> Result {
    let code = r#"["2023-03-30 10:10:07 -05:00", "2023-05-05 13:43:49 -05:00"] | into datetime | into datetime | length"#;
    let actual: i64 = test().run(code)?;
    assert_eq!(actual, 2);
    Ok(())
}

#[test]
fn into_datetime_from_any_typed_pipeline_is_datetime() -> Result {
    // `http get` is typed `any`. A catch-all `(any, table)` pair on `into datetime`
    // (used for `--list`) must not make this infer as `table`.
    let code = r#"
        def f []: nothing -> any { "2020-01-01" }
        let d: datetime = (f | into datetime)
        $d | describe
    "#;
    test().run(code).expect_value_eq("datetime")
}

// Without --format, a date or time without an offset is read in the --timezone or --offset zone,
// and a date with an offset is converted to it, as with --format. These use zones that aren't
// UTC, so a host whose local time is UTC can't pass them by ignoring the flag.

#[rstest]
#[case::offset("--offset 8", "2026-11-26 05:00 +08:00")]
#[case::short_offset("-o 8", "2026-11-26 05:00 +08:00")]
#[case::west_offset("--offset -5", "2026-11-26 05:00 -05:00")]
#[case::named("--timezone Asia/Tokyo", "2026-11-26 05:00 +09:00")]
#[case::offset_over_timezone("--timezone Asia/Tokyo --offset 3", "2026-11-26 05:00 +03:00")]
fn unformatted_input_applies_zone_flag_as_wall_clock(
    #[case] flag: &str,
    #[case] expected: &str,
) -> Result {
    let code =
        format!("'26-11-2026 05:00:00' | into datetime {flag} | format date '%Y-%m-%d %H:%M %:z'");
    test().run(code).expect_value_eq(expected)
}

#[test]
fn unformatted_input_with_offset_flag_is_that_instant() -> Result {
    test()
        .run("'26-11-2026 05:00:00' | into datetime --offset 8 | date to-timezone '+01:00' | format date '%Y-%m-%d %H:%M %:z'")
        .expect_value_eq("2026-11-25 22:00 +01:00")
}

#[rstest]
#[case::winter("2024-01-01 12:00", "2024-01-01 12:00 +01:00")]
#[case::summer("2024-07-01 12:00", "2024-07-01 12:00 +02:00")]
#[case::date_only("2024-07-01", "2024-07-01 00:00 +02:00")]
fn named_timezone_interprets_unformatted_wall_clock(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    let code = "
        $in
        | into datetime --timezone eUrOpE/bErLiN
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test().run_with_data(code, input).expect_value_eq(expected)
}

#[rstest]
#[case::layout("2024-01-01 00:00 +00:00", "2024-01-01 01:00 +01:00")]
#[case::rfc3339("2024-07-01T00:00:00Z", "2024-07-01 02:00 +02:00")]
#[case::rfc2822("Mon, 1 Jul 2024 00:00:00 +0000", "2024-07-01 02:00 +02:00")]
#[case::bracketed_zone("2024-07-01T09:00:00+09:00[Asia/Tokyo]", "2024-07-01 02:00 +02:00")]
fn named_timezone_converts_unformatted_input_with_offset(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    let code = "
        $in
        | into datetime --timezone Europe/Berlin
        | format date '%Y-%m-%d %H:%M %:z'
    ";

    test().run_with_data(code, input).expect_value_eq(expected)
}

// A time alone takes today's date in the zone, with or without --format, read before and after
// in case the date changes.
#[rstest]
#[case::unformatted("")]
#[case::formatted("--format '%H:%M'")]
fn time_alone_takes_today_in_the_zone(#[case] format: &str) -> Result {
    let code = format!(
        "
        let today = {{ date now | date to-timezone Pacific/Kiritimati | format date '%F' }}
        let before = do $today
        let read = '05:00' | into datetime {format} --timezone Pacific/Kiritimati
        let after = do $today
        ($read | format date '%H:%M %:z') == '05:00 +14:00' and ($read | format date '%F') in [$before $after]
    "
    );
    test().run(code).expect_value_eq(true)
}

#[cfg(feature = "os")]
#[rstest]
#[case::named("--timezone Asia/Tokyo", "10:00 +09:00")]
#[case::offset("--offset 8", "10:00 +08:00")]
#[case::utc("--timezone utc", "10:00 +00:00")]
fn unformatted_relative_time_reads_in_the_zone(
    #[case] flag: &str,
    #[case] expected: &str,
) -> Result {
    let code = format!("'tomorrow 10am' | into datetime {flag} | format date '%H:%M %:z'");
    test().run(code).expect_value_eq(expected)
}

#[cfg(feature = "os")]
#[test]
fn unformatted_relative_time_with_own_rule_is_converted() -> Result {
    test()
        .run(r#"'TZ="Asia/Tokyo" 2024-07-01 10:00' | into datetime --timezone utc | format date '%Y-%m-%d %H:%M %:z'"#)
        .expect_value_eq("2024-07-01 01:00 +00:00")
}

#[rstest]
#[case::offset("--offset 15")]
#[case::timezone("--timezone invalid")]
fn unformatted_input_rejects_invalid_zone_flag(#[case] flag: &str) -> Result {
    let err = test()
        .run(format!("'2026-03-21 00:25' | into datetime {flag}"))
        .expect_shell_error()?;

    match err {
        ShellError::TypeMismatch { err_message, .. } => {
            assert_eq!(err_message, "Invalid timezone or offset");
            Ok(())
        }
        err => Err(err.into()),
    }
}

/// A bracketed zone and `--timezone` with an IANA name give dates that keep the zone.
#[rstest]
#[case::bracketed(
    "'2025-03-29T12:33:00-04:00[America/New_York]' | into datetime",
    "2025-03-29T12:33:00-04:00 America/New_York"
)]
#[case::bracketed_wall_clock(
    "'2025-03-29T12:33[America/New_York]' | into datetime",
    "2025-03-29T12:33:00-04:00 America/New_York"
)]
#[case::bracketed_then_converted(
    "'2025-03-29T12:33:00-04:00[America/New_York]' | into datetime --timezone Asia/Tokyo",
    "2025-03-30T01:33:00+09:00 Asia/Tokyo"
)]
#[case::timezone_flag(
    "'2025-03-29 12:33' | into datetime --timezone America/Chicago",
    "2025-03-29T12:33:00-05:00 America/Chicago"
)]
#[case::timezone_flag_any_case(
    "'2025-03-29 12:33' | into datetime --timezone america/chicago",
    "2025-03-29T12:33:00-05:00 America/Chicago"
)]
#[case::timezone_flag_with_format(
    "'2025-03-29 12:33' | into datetime --format '%Y-%m-%d %H:%M' --timezone Europe/Berlin",
    "2025-03-29T12:33:00+01:00 Europe/Berlin"
)]
#[case::timezone_flag_on_a_timestamp(
    "1743266000000000000 | into datetime --timezone Europe/Paris",
    "2025-03-29T17:33:20+01:00 Europe/Paris"
)]
fn into_datetime_keeps_the_zone(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | format date '%+ %:Q'"))
        .expect_value_eq(expected)
}

/// `utc` and `--offset` give dates at an offset, as before.
#[rstest]
#[case::utc("--timezone utc", "2025-03-29T12:33:00+00:00 +00:00")]
#[case::utc_short("--timezone u", "2025-03-29T12:33:00+00:00 +00:00")]
#[case::offset("--offset 5", "2025-03-29T12:33:00+05:00 +05:00")]
fn into_datetime_without_a_zone(#[case] flag: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!(
            "'2025-03-29 12:33' | into datetime {flag} | format date '%+ %:Q'"
        ))
        .expect_value_eq(expected)
}

/// `--timezone local` keeps the system zone when the system names it, and gives a date at an
/// offset when it doesn't.
#[rstest]
#[case::named("America/New_York", "2025-03-29T12:33:00-04:00 America/New_York")]
#[case::posix_rule("EST5EDT,M3.2.0,M11.1.0", "2025-03-29T12:33:00-04:00 -04:00")]
#[nu_test_support::test]
#[deps(NU)]
fn into_datetime_local(#[case] tz: &str, #[case] expected: &str) -> Result {
    let code = "'2025-03-29 12:33' | into datetime --timezone local | format date '%+ %:Q'";
    let shown: String = test().run_with_data(
        super::date::WITH_TZ,
        test_record! {"tz" => tz, "code" => code},
    )?;
    assert_eq!(shown, expected);
    Ok(())
}

#[test]
fn into_datetime_zone_survives_nuon() -> Result {
    test()
        .run("'2025-03-29T12:33[America/New_York]' | into datetime | to nuon")
        .expect_value_eq("2025-03-29T12:33:00-04:00[America/New_York]")?;
    test()
        .run("'2025-03-29T12:33:00-04:00' | into datetime | to nuon")
        .expect_value_eq("2025-03-29T12:33:00-04:00")
}

// A nanosecond timestamp string with whitespace around it reads the same as
// without: the whitespace comes from e.g. a file read with `open --raw`.
// Sibling of the `into int` (#19740) and `into duration` (#19755) fixes.
#[rstest]
#[case::spaces(" 1744972472500000000 ", "2025-04-18T10:34:32.500+00:00")]
#[case::newline("1744972472500000000\n", "2025-04-18T10:34:32.500+00:00")]
#[case::tabs("\t1744972472500000000\t", "2025-04-18T10:34:32.500+00:00")]
#[case::negative(" -1000000000 ", "1969-12-31T23:59:59+00:00")]
fn into_datetime_reads_nanosecond_string_with_surrounding_whitespace(
    #[case] input: &str,
    #[case] expected: &str,
) -> Result {
    test()
        .run_with_data("$in | into datetime | to nuon", input)
        .expect_value_eq(expected)
}

#[test]
fn into_datetime_still_rejects_non_digit_strings_with_surrounding_whitespace() -> Result {
    test()
        .run("\" 1,000 \" | into datetime")
        .expect_shell_error()?;
    test().run("\"   \" | into datetime").expect_shell_error()?;
    Ok(())
}
