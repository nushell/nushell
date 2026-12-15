use super::WITH_TZ;
use nu_test_support::prelude::*;
use rstest::rstest;

/// The zone name, the offset, and whether `to nuon` writes a zone, of `date now`.
const SHOW_NOW: &str = "
    let now = date now
    [($now | format date '%:Q') ($now | format date '%:z') ($now | to nuon | str contains '[')]
    | str join ' '
";

#[rstest]
#[case::new_york("America/New_York")]
#[case::paris("Europe/Paris")]
#[case::utc("UTC")]
#[nu_test_support::test]
#[deps(NU)]
fn date_now_keeps_a_named_system_zone(#[case] tz: &str) -> Result {
    let shown: String =
        test().run_with_data(WITH_TZ, test_record! {"tz" => tz, "code" => SHOW_NOW})?;
    let [zone, _, bracket] = shown.split(' ').collect::<Vec<_>>()[..] else {
        panic!("unexpected output: {shown}");
    };
    assert_eq!(zone, tz, "{shown}");
    assert_eq!(bracket, "true", "{shown}");
    Ok(())
}

/// A system zone without a name, a POSIX TZ string or a fixed offset, gives a date at an offset,
/// as before.
#[rstest]
#[case::posix_rule("EST5EDT,M3.2.0,M11.1.0")]
#[case::fixed_offset("<+0530>-5:30")]
#[nu_test_support::test]
#[deps(NU)]
fn date_now_without_a_named_system_zone(#[case] tz: &str) -> Result {
    let shown: String =
        test().run_with_data(WITH_TZ, test_record! {"tz" => tz, "code" => SHOW_NOW})?;
    let [zone, offset, bracket] = shown.split(' ').collect::<Vec<_>>()[..] else {
        panic!("unexpected output: {shown}");
    };
    assert_eq!(zone, offset, "{shown}");
    assert_eq!(bracket, "false", "{shown}");
    Ok(())
}

/// `date now` printed with `%Z` reads back with `into datetime --format '%Z'`, with or without
/// the date: as an abbreviation of a named system zone, or as the offset without one.
#[rstest]
#[case::chicago("America/Chicago")]
#[case::paris("Europe/Paris")]
#[case::posix_rule("EST5EDT,M3.2.0,M11.1.0")]
#[nu_test_support::test]
#[deps(NU)]
fn date_now_abbreviation_reads_back(#[case] tz: &str) -> Result {
    let code = "
        let now = date now
        let back = $now | format date '%F %T %Z' | into datetime --format '%F %T %Z'
        let time = $now | format date '%T %Z' | into datetime --format '%T %Z'
        [$now $back $time] | each { format date '%F %T %:z' } | uniq | length
    ";
    let distinct: String =
        test().run_with_data(WITH_TZ, test_record! {"tz" => tz, "code" => code})?;
    assert_eq!(distinct, "1");
    Ok(())
}

/// The system zone's abbreviation picks one of the two times the clocks repeat, and one the zone
/// doesn't use at that date, or another zone's, is an error.
#[rstest]
#[case::earlier("2025-11-02 01:30:00 EDT", "2025-11-02T01:30:00-04:00")]
#[case::later("2025-11-02 01:30:00 est", "2025-11-02T01:30:00-05:00")]
#[case::wrong_season("2025-07-01 12:00:00 EST", "error")]
#[case::other_zone("2025-07-01 12:00:00 CDT", "error")]
#[nu_test_support::test]
#[deps(NU)]
fn abbreviation_of_the_system_zone(#[case] text: &str, #[case] expected: &str) -> Result {
    let code = format!(
        "try {{ '{text}' | into datetime --format '%F %T %Z' | format date '%+' }} catch {{ 'error' }}"
    );
    let shown: String = test().run_with_data(
        WITH_TZ,
        test_record! {"tz" => "America/New_York", "code" => code},
    )?;
    assert_eq!(shown, expected);
    Ok(())
}
