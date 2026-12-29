use nu_test_support::prelude::*;

const ZONED: &str = "{year: 2025, month: 3, day: 29, hour: 12, minute: 33, timezone: 'America/New_York'} | into datetime";

// A date on its own is shown, in the REPL and in string interpolation, by `to_expanded_string`,
// and `to text` writes it the same way.
#[rstest::rstest]
#[case::interpolation("$'($in)'")]
#[case::to_text("to text")]
fn date_with_a_zone_shows_its_name_on_its_own(#[case] code: &str) -> Result {
    let shown: String = test().run(format!("{ZONED} | {code}"))?;
    assert!(
        shown.starts_with("Sat, 29 Mar 2025 12:33:00 -0400 [America/New_York] ("),
        "{shown}"
    );
    Ok(())
}

#[rstest::rstest]
#[case::interpolation("$'($in)'")]
#[case::to_text("to text")]
fn date_without_a_zone_shows_as_before(#[case] code: &str) -> Result {
    let shown: String = test().run(format!("2025-03-29T12:33:00-04:00 | {code}"))?;
    assert!(
        shown.starts_with("Sat, 29 Mar 2025 12:33:00 -0400 ("),
        "{shown}"
    );
    Ok(())
}

#[test]
fn table_cells_and_into_string_dont_show_the_zone() -> Result {
    let code = format!(
        "let d = {ZONED}
        [($d | into string) ([$d] | table | ansi strip)]"
    );
    let texts: Vec<String> = test().run(code)?;
    assert_eq!(texts[0], "Sat Mar 29 12:33:00 2025");
    assert_contains("ago", &texts[1]);
    assert_contains_not("America", &texts[1]);
    Ok(())
}

/// The forms other than a date's own display and `to text` (and `to nuon` and `debug`) write a
/// date with a time zone exactly as they write the same date without one.
#[rstest::rstest]
#[case::json("to json --raw")]
#[case::yaml("to yaml")]
#[case::toml("{d: $in} | to toml")]
#[case::msgpack("to msgpack")]
#[case::ods("{d: $in} | to ods")]
#[case::kdl("{d: $in} | to kdl")]
#[case::html("[$in] | to html")]
#[case::into_string("into string")]
#[case::str_join("[$in] | str join")]
#[case::table_cell("[$in] | table | ansi strip")]
#[case::rfc3339("format date '%+'")]
#[case::rfc2822("format date '%a, %d %b %Y %T %z'")]
fn zone_leaves_other_text_unchanged(#[case] code: &str) -> Result {
    let zoned: Value = test().run(format!("{ZONED} | {code}"))?;
    let plain: Value = test().run(format!("2025-03-29T12:33:00-04:00 | {code}"))?;
    assert_eq!(zoned, plain, "{code}");
    Ok(())
}

#[test]
fn zone_leaves_sqlite_unchanged(playground: Playground) -> Result {
    let code = format!(
        "[[d]; [({ZONED})]] | into sqlite zoned.db
        [[d]; [2025-03-29T12:33:00-04:00]] | into sqlite plain.db
        [zoned.db plain.db] | each {{ open $in | query db 'select d from main' | get d.0 }}"
    );
    let texts: Vec<String> = test().cwd(playground.path()).run(code)?;
    assert_eq!(texts[0], texts[1]);
    Ok(())
}

/// `to text` must round the relative age the same way as `date humanize`; using the unrounded
/// span truncated a date 3 hours ahead (minus a few microseconds) to `in 2 hours`.
#[test]
fn to_text_rounds_dates_like_date_humanize() -> Result {
    let [text, age]: [String; 2] =
        test().run("let d = (date now) + 3hr; [($d | to text) ($d | date humanize)]")?;
    assert!(text.ends_with(&format!("({age})")), "{text}");
    Ok(())
}
