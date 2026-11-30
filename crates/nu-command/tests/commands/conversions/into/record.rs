use nu_test_support::prelude::*;

#[test]
fn doesnt_accept_mixed_type_list_as_input() -> Result {
    let code = "[{foo: bar} [quux baz]] | into record";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::TypeMismatch { .. }));
    Ok(())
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
fn date_with_a_zone_has_its_name() -> Result {
    let code = "
        {year: 2025, month: 3, day: 29, hour: 12, minute: 33, timezone: 'America/New_York'}
        | into datetime
        | into record
        | get timezone
    ";
    test().run(code).expect_value_eq("America/New_York")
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
