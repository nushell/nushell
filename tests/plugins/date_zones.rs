use nu_test_support::prelude::*;

/// A date in New York, the day before clocks there move forward.
const ZONED: &str =
    "{year: 2025, month: 3, day: 8, hour: 12, timezone: 'America/New_York'} | into datetime";

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn zoned_date_round_trips_through_a_plugin() -> Result {
    test()
        .run(format!("{ZONED} | example echo | format date '%+ %:Q'"))
        .expect_value_eq("2025-03-08T12:00:00-05:00 America/New_York")
}

#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn zoned_dates_in_a_stream_round_trip_through_a_plugin() -> Result {
    let code = format!(
        "let d = {ZONED}
        0..2 | each {{|days| $d + ($days * 1day) }} | example echo | each {{ format date '%F %T %Z' }}"
    );
    test().run(code).expect_value_eq([
        "2025-03-08 12:00:00 EST",
        "2025-03-09 13:00:00 EDT",
        "2025-03-10 13:00:00 EDT",
    ])
}

// The call after a plugin stops starts it again, whether the plugin GC or `plugin stop` stopped
// it. The engine must have read the plugin's `Hello` before it writes that call, or the date goes
// out without its zone. Missing that is a race, so the test restarts the plugin several times.
#[test]
#[serial]
#[deps(NU_PLUGIN_EXAMPLE)]
fn zoned_date_survives_the_first_call_after_a_restart() -> Result {
    let code = format!(
        "let d = {ZONED}
        1..5 | each {{
            plugin stop example
            $d | example echo | format date '%:Q'
        }}"
    );
    test()
        .run(code)
        .expect_value_eq(vec!["America/New_York"; 5])
}
