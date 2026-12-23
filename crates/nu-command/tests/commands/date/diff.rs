use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn diff_defaults_to_year_through_nanosecond() -> Result {
    test()
        .run("2023-10-09T00:00:00Z | date diff 2022-10-09T00:00:00.000000001Z")
        .expect_value_eq(test_record! {
            "year" => 0,
            "month" => 11,
            "day" => 29,
            "hour" => 23,
            "minute" => 59,
            "second" => 59,
            "millisecond" => 999,
            "microsecond" => 999,
            "nanosecond" => 999,
        })
}

#[rstest]
#[case::days_and_hours("--largest day --smallest hour", test_record! {"day" => 435, "hour" => 6})]
#[case::months_only("--largest month --smallest month", test_record! {"month" => 14})]
#[case::weeks("--largest week --smallest day", test_record! {"week" => 62, "day" => 1})]
#[case::smallest_week("--smallest week", test_record! {"year" => 1, "month" => 2, "week" => 1})]
#[case::hours_only("--largest hour --smallest hour", test_record! {"hour" => 10446})]
fn diff_largest_and_smallest(#[case] flags: &str, #[case] expected: Value) -> Result {
    test()
        .run(format!(
            "2025-03-11T06:30:00Z | date diff 2024-01-01T00:00:00Z {flags}"
        ))
        .expect_value_eq(expected)
}

#[test]
fn diff_is_negative_when_input_is_earlier() -> Result {
    test()
        .run("2024-01-01T00:00:00Z | date diff 2025-03-11T06:30:00Z --smallest minute")
        .expect_value_eq(test_record! {
            "year" => -1,
            "month" => -2,
            "day" => -10,
            "hour" => -6,
            "minute" => -30,
        })
}

#[test]
fn diff_of_equal_dates_is_zero() -> Result {
    test()
        .run("2024-01-01T00:00:00Z | date diff 2024-01-01T05:30:00+05:30 --largest day --smallest second")
        .expect_value_eq(test_record! {"day" => 0, "hour" => 0, "minute" => 0, "second" => 0})
}

#[rstest]
// New York moves its clocks forward on 2025-03-09, so that day has 23 hours.
#[case::in_new_york("--time-zone America/New_York", test_record! {"day" => 1, "hour" => 0})]
#[case::at_utc("--time-zone UTC", test_record! {"day" => 0, "hour" => 23})]
#[case::at_an_offset("--time-zone '-05:00'", test_record! {"day" => 0, "hour" => 23})]
// Without --time-zone, the input's offset (-04:00) is used.
#[case::input_offset("", test_record! {"day" => 0, "hour" => 23})]
fn diff_time_zone(#[case] flag: &str, #[case] expected: Value) -> Result {
    test()
        .run(format!(
            "2025-03-09T12:00:00-04:00 | date diff 2025-03-08T12:00:00-05:00 --largest day --smallest hour {flag}"
        ))
        .expect_value_eq(expected)
}

#[rstest]
// The same two instants, 2025-02-01T03:00Z and 2025-03-01T03:00Z. At UTC they are a month apart;
// at -05:00 they are Jan 31 22:00 and Feb 28 22:00, which is 28 days, since Jan 31 plus a month
// clamps to Feb 28.
#[case::input_at_utc(
    "2025-03-01T03:00:00Z | date diff 2025-01-31T22:00:00-05:00",
    test_record! {"year" => 0, "month" => 1, "day" => 0}
)]
#[case::input_at_minus_five(
    "2025-02-28T22:00:00-05:00 | date diff 2025-02-01T03:00:00Z",
    test_record! {"year" => 0, "month" => 0, "day" => 28}
)]
fn diff_uses_the_input_offset(#[case] code: &str, #[case] expected: Value) -> Result {
    test()
        .run(format!("{code} --smallest day"))
        .expect_value_eq(expected)
}

#[test]
fn diff_month_end_clamps_like_the_stdlib() -> Result {
    test()
        .run("2023-03-01T00:00:00Z | date diff 2023-01-31T00:00:00Z --smallest day")
        .expect_value_eq(test_record! {"year" => 0, "month" => 1, "day" => 1})
}

#[test]
fn diff_rejects_unknown_unit() -> Result {
    test()
        .run("2025-01-01 | date diff 2024-01-01 --largest days")
        .expect_error_code_eq("nu::shell::invalid_value")
}

#[test]
fn diff_rejects_smallest_above_largest() -> Result {
    test()
        .run("2025-01-01 | date diff 2024-01-01 --largest day --smallest month")
        .expect_error_code_eq("nu::shell::incorrect_value")
}

#[test]
fn diff_rejects_unknown_time_zone() -> Result {
    test()
        .run("2025-01-01 | date diff 2024-01-01 --time-zone Mars/Base")
        .expect_error_code_eq("nu::shell::type_mismatch")
}
