use nu_test_support::prelude::*;

#[test]
fn doesnt_accept_mixed_type_list_as_input() -> Result {
    let code = "[{foo: bar} [quux baz]] | into record";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::TypeMismatch { .. }));
    Ok(())
}

/// A repeated key keeps its first position and gets the last value.
#[rstest::rstest]
#[case::records("[{a: 1, b: 2} {c: 3, a: 4}] | into record")]
#[case::pairs("[[a 1] [b 2] [c 3] [a 4]] | into record")]
#[nu_test_support::test]
fn repeated_keys_are_replaced(#[case] code: &str) -> Result {
    test()
        .run(format!("{code} | to nuon"))
        .expect_value_eq("{a: 4, b: 2, c: 3}")
}

#[test]
fn date_without_a_zone_has_its_offset() -> Result {
    test()
        .run("2025-03-29T12:33:00.5+05:30 | into record")
        .expect_value_eq(test_record! {
            "year" => 2025,
            "month" => 3,
            "day" => 29,
            "hour" => 12,
            "minute" => 33,
            "second" => 0,
            "millisecond" => 500,
            "microsecond" => 0,
            "nanosecond" => 0,
            "timezone" => "+05:30",
        })
}

#[test]
fn date_with_a_zone_has_its_name_and_offset() -> Result {
    let code = "
        {year: 2025, month: 3, day: 29, hour: 12, minute: 33, timezone: 'America/New_York'}
        | into datetime
        | into record
        | select timezone offset
    ";
    test().run(code).expect_value_eq(test_record! {
        "timezone" => "America/New_York",
        "offset" => "-04:00",
    })
}

#[rstest::rstest]
#[case::without_a_zone("2025-03-29T12:33:00.123456789+05:30 | into datetime", "+05:30:00")]
#[case::local_mean_time("1850-06-01T07:03:58-04:56:02 | into datetime", "-04:56:02")]
#[case::summer(
    "{year: 2025, month: 7, day: 4, hour: 9, minute: 15, timezone: 'Europe/Paris'} | into datetime",
    "Europe/Paris"
)]
#[case::winter(
    "{year: 2025, month: 1, day: 4, nanosecond: 7, timezone: 'Europe/Paris'} | into datetime",
    "Europe/Paris"
)]
// 01:30 comes twice in New York that day; the offset in the record keeps each one.
#[case::repeated_earlier(
    "2025-11-02T01:30-04:00[America/New_York]",
    "-04:00:00 America/New_York"
)]
#[case::repeated_later(
    "2025-11-02T01:30-05:00[America/New_York]",
    "-05:00:00 America/New_York"
)]
fn record_round_trips(#[case] date: &str, #[case] zone: &str) -> Result {
    let code = format!(
        "let date = {date}
        let back = $date | into record | into datetime
        [$date $back] | each {{ format date '%+ %::z %:Q' }}"
    );
    let texts: Vec<String> = test().run(code)?;
    assert_contains(zone, &texts[0]);
    assert_eq!(texts[0], texts[1]);
    Ok(())
}

/// An offset the zone doesn't have at the record's time, as after a field was changed, gives way
/// to the zone's own.
#[test]
fn changed_record_takes_the_zone_offset() -> Result {
    test()
        .run("2025-07-04T09:00[America/New_York] | into record | update month 1 | into datetime | format date '%+ %:Q'")
        .expect_value_eq("2025-01-04T09:00:00-05:00 America/New_York")
}

/// `offset` without `timezone` places the time at that offset.
#[test]
fn record_offset_alone() -> Result {
    test()
        .run(
            "{year: 2025, month: 3, day: 29, hour: 12, offset: '+05:30'} | into datetime | to nuon",
        )
        .expect_value_eq("2025-03-29T12:00:00+05:30")
}

#[test]
fn record_offset_must_be_an_offset() -> Result {
    let err = test()
        .run("{year: 2025, timezone: 'Europe/Paris', offset: 'Europe/Paris'} | into datetime")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::IncorrectValue { ref msg, .. } if msg == "invalid offset"));
    Ok(())
}
