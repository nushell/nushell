use nu_test_support::prelude::*;
use rstest::rstest;

/// Runs `$in.code` in a child `nu` whose `TZ` is `$in.tz`.
const WITH_TZ: &str = "
    let args = $in
    with-env {TZ: $args.tz} { nu -n --no-std-lib -c $args.code } | str trim
";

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
