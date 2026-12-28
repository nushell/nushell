use super::*;
use pure_rust_locales::Locale;

fn date(text: &str) -> DateTime {
    DateTime::parse_rfc3339(text).expect("test date parses")
}

fn offset(seconds: i32) -> Offset {
    Offset::from_seconds(seconds).expect("test offset")
}

#[test]
fn text_forms() {
    let d = date("2001-02-03T04:05:06.1+05:30");
    assert_eq!(d.to_string(), "2001-02-03 04:05:06.100 +05:30");
    assert_eq!(format!("{d:?}"), "2001-02-03T04:05:06.100+05:30");
    assert_eq!(d.to_rfc3339(), "2001-02-03T04:05:06.100+05:30");
    assert_eq!(d.to_rfc2822(), "Sat, 3 Feb 2001 04:05:06 +0530");
    assert_eq!(
        serde_json::to_string(&d).expect("serialize"),
        "\"2001-02-03T04:05:06.100+05:30\""
    );

    let utc = date("2001-02-03T04:05:06Z");
    assert_eq!(utc.to_rfc3339(), "2001-02-03T04:05:06+00:00");
    assert_eq!(
        utc.to_rfc3339_opts(SecondsFormat::Millis, true),
        "2001-02-03T04:05:06.000Z"
    );
    assert_eq!(
        serde_json::to_string(&utc).expect("serialize"),
        "\"2001-02-03T04:05:06Z\""
    );

    // RFC 3339 and RFC 2822 round an offset with seconds to the minute, half a minute away from
    // zero, and move the wall clock with it, so the text names the same instant.
    let odd = date("2020-03-04T05:06:07Z").with_offset(offset(5 * 3600 + 30 * 60 + 15));
    assert_eq!(odd.to_string(), "2020-03-04 10:36:22 +05:30:15");
    assert_eq!(odd.to_rfc3339(), "2020-03-04T10:36:07+05:30");
    assert_eq!(odd.to_rfc2822(), "Wed, 4 Mar 2020 10:36:07 +0530");
    assert_eq!(date(&odd.to_rfc3339()), odd);
    let west = date("2020-03-04T05:06:07Z").with_offset(offset(-(5 * 3600 + 30 * 60 + 45)));
    assert_eq!(west.to_rfc3339(), "2020-03-03T23:35:07-05:31");
    assert_eq!(
        serde_json::to_string(&west).expect("serialize"),
        "\"2020-03-03T23:35:07-05:31\""
    );

    let bc = date("0000-01-01T00:00:00Z")
        .checked_sub_nanos(365 * 86_400 * 1_000_000_000)
        .expect("in range");
    assert_eq!(bc.to_rfc3339(), "-0001-01-01T00:00:00+00:00");
}

#[test]
fn serde_round_trip() {
    for text in [
        "\"2001-02-03T04:05:06.123456789-08:00\"",
        "\"2001-02-03T04:05:06Z\"",
        "\"-0044-03-15T00:00:00Z\"",
    ] {
        let d: DateTime = serde_json::from_str(text).expect("deserialize");
        assert_eq!(serde_json::to_string(&d).expect("serialize"), text);
    }
    // Text other languages write: two fraction digits, no colon in the offset, `t` and `z`.
    let d: DateTime = serde_json::from_str("\"2001-02-03T04:05:06.12+0530\"").expect("deserialize");
    assert_eq!(d.to_rfc3339(), "2001-02-03T04:05:06.120+05:30");
    let d: DateTime = serde_json::from_str("\"2001-02-03t04:05:06z\"").expect("deserialize");
    assert_eq!(d.to_rfc3339(), "2001-02-03T04:05:06+00:00");
}

/// Every text form nushell writes reads back as the same instant, over the whole range, at
/// offsets with seconds too.
#[test]
fn text_forms_read_back_over_the_whole_range() {
    let (first, last) = (Timestamp::MIN.as_second(), Timestamp::MAX.as_second());
    let step = (last - first) / 4000;
    let instants = (0..=4000).map(|i| (first + i * step, 0)).chain([
        (first, 0),
        (last, 999_999_999),
        (-1, 500_000_000),
        (0, 0),
    ]);
    // The text readers stop at a day, past the largest offset nushell makes (`+23:59:59`).
    let offsets = [0, 19_800, -28_800, 19_815, -1_845, 86_399, -86_399];
    for (seconds, nanos) in instants {
        for seconds_east in offsets {
            let d = DateTime::from_unix_seconds(seconds, nanos, offset(seconds_east))
                .expect("in range");
            let serialized = serde_json::to_string(&d).expect("serialize");
            let back: DateTime = serde_json::from_str(&serialized).expect("deserialize");
            assert_eq!(back, d, "{serialized}");
            for text in [d.to_rfc3339(), format!("{d:?}")] {
                assert_eq!(date(&text), d, "{text}");
            }
        }
    }
}

/// What jiff's reader takes that chrono's didn't, and what it doesn't take.
#[test]
fn reads_jiffs_forms() {
    for (text, read) in [
        ("2001-02-03T04:05Z", "2001-02-03T04:05:00+00:00"),
        ("2001-02-03T04:05:06+0530", "2001-02-03T04:05:06+05:30"),
        ("2001-02-03T04:05:06-08", "2001-02-03T04:05:06-08:00"),
        ("2001-02-03T04:05:06,5Z", "2001-02-03T04:05:06.500+00:00"),
        ("2001-02-03 04:05:06Z", "2001-02-03T04:05:06+00:00"),
        (" 2001-02-03T04:05:06Z ", "2001-02-03T04:05:06+00:00"),
        ("-0044-03-15T12:00:00Z", "-0044-03-15T12:00:00+00:00"),
    ] {
        assert_eq!(
            DateTime::parse_rfc3339(text)
                .map(DateTime::to_rfc3339)
                .as_deref(),
            Ok(read),
            "{text}"
        );
    }
    for text in [
        "2001-02-03T04:05:06",
        "2001-02-03T04:05:06.1234567891Z",
        "2001-02-03T04:05:06 UTC",
        "2001-2-3T04:05:06Z",
        "2001-02-29T04:05:06Z",
        "",
        // A zone in brackets would be dropped, so `into datetime` reads it instead.
        "2025-04-18T04:04:32Z[America/Chicago]",
        "2025-04-18T04:04:32-07:00[America/Chicago]",
        // jiff reads offsets up to 25:59:59; nushell's other readers stop at a day.
        "2024-01-15T10:00:00+25:00",
        "2024-01-15T10:00:00-24:00:01",
    ] {
        assert!(DateTime::parse_rfc3339(text).is_err(), "{text}");
    }
    // A whole day stays: `+23:59:59` rounded to the minute is written `+24:00`.
    let day = date("2024-01-15T00:00:00Z").with_offset(offset(86_399));
    assert_eq!(day.to_rfc3339(), "2024-01-16T00:00:00+24:00");
    assert_eq!(date(&day.to_rfc3339()), day);
    assert_eq!(date("2024-01-15T10:00:00-24:00").offset(), offset(-86_400));
}

#[test]
fn equality_is_by_instant() {
    use std::hash::{BuildHasher, RandomState};
    let a = date("2001-02-03T04:05:06+05:30");
    let b = date("2001-02-02T22:35:06Z");
    assert_eq!(a, b);
    let hasher = RandomState::new();
    assert_eq!(hasher.hash_one(a), hasher.hash_one(b));
    assert!(date("2001-02-03T04:05:06+05:30") < date("2001-02-03T04:05:06Z"));
}

#[test]
fn second_60_reads_as_59() {
    for (text, read) in [
        ("2016-12-31T23:59:60Z", "2016-12-31T23:59:59+00:00"),
        ("2016-12-31T23:59:60.5Z", "2016-12-31T23:59:59.500+00:00"),
        ("2016-12-31T12:00:60+05:30", "2016-12-31T12:00:59+05:30"),
    ] {
        assert_eq!(date(text).to_rfc3339(), read, "{text}");
    }
    assert!(DateTime::parse_rfc3339("2016-12-31T23:59:61Z").is_err());
    assert_eq!(
        DateTime::from_parts(2016, 12, 31, 23, 59, 60, 500_000_000, Offset::UTC),
        Some(date("2016-12-31T23:59:59.5Z"))
    );
    // chrono's leap second, second 59 with a second's worth of extra nanoseconds, as msgpack
    // timestamps written by nushell before hold it.
    assert_eq!(
        DateTime::from_unix_timestamp(1_483_228_799, 1_500_000_000, Offset::UTC),
        Some(date("2016-12-31T23:59:59.5Z"))
    );
    assert_eq!(
        DateTime::from_unix_timestamp(1_483_228_798, 1_500_000_000, Offset::UTC),
        None
    );
}

#[test]
fn dates_cover_jiffs_range() {
    let first = DateTime::new(Timestamp::MIN, Offset::UTC);
    let last = DateTime::new(Timestamp::MAX, Offset::UTC);
    assert_eq!(first.to_rfc3339(), "-9999-01-02T01:59:59+00:00");
    assert_eq!(last.to_rfc3339(), "9999-12-30T22:00:00.999999999+00:00");
    // At the widest offsets, the wall clock stays within years -9999 to 9999.
    let widest = 25 * 3600 + 59 * 60 + 59;
    assert_eq!(last.with_offset(offset(widest)).parts().year, 9999);
    assert_eq!(first.with_offset(offset(-widest)).parts().year, -9999);
    assert_eq!(last.checked_add_nanos(1), None);
    assert_eq!(first.checked_sub_nanos(1), None);
    assert!(DateTime::parse_rfc3339("9999-12-31T00:00:00Z").is_err());
    assert!("+12345-06-07T08:09:10Z".parse::<DateTime>().is_err());
    assert_eq!(
        date("0000-01-01T00:00:00+05:00").to_rfc3339(),
        "0000-01-01T00:00:00+05:00"
    );
}

#[test]
fn format_specifiers() {
    let d = date("2025-04-18T16:04:32.026490+05:30");
    let f = |spec: &str| d.format_localized(spec, Locale::en_US).expect("formats");
    assert_eq!(f("%f"), "026490000");
    assert_eq!(f("%.f"), ".026490");
    assert_eq!(
        f("%Z %z %:z %::z %:::z"),
        "+05:30 +0530 +05:30 +05:30:00 +05"
    );
    assert_eq!(f("%+"), "2025-04-18T16:04:32.026490+05:30");
    assert_eq!(f("%v"), "18-Apr-2025");
    assert_eq!(f("%J_%Q"), "20250418_160432");
    assert_eq!(f("100%% %Y"), "100% 2025");
    assert_eq!(f("%N %q"), "026490000 2");
    // `%s` rounds down before 1970 with any flag or width, and pads with spaces like jiff.
    let before_1970 = date("1969-12-31T23:59:59.5Z");
    assert_eq!(
        before_1970.format("%s|%-s|%5s|%05s|%_5s").expect("formats"),
        "-1|-1|   -1|-0001|   -1"
    );
    let after_1970 = date("1970-01-01T00:01:40Z");
    assert_eq!(
        after_1970
            .format("%s|%-s|%5s|%05s|%_5s|%^5s")
            .expect("formats"),
        "100|100|  100|00100|  100|  100"
    );
    // `%J` writes the year as `%Y` does.
    let bc = date("-0045-10-30T00:00:00Z");
    assert_eq!(
        bc.format("%J|%Y%m%d").expect("formats"),
        "-00451030|-00451030"
    );
    assert!(d.format_localized("%K", Locale::en_US).is_err());
    assert!(d.format_localized("%", Locale::en_US).is_err());

    let de = |spec: &str| d.format_localized(spec, Locale::de_DE).expect("formats");
    assert_eq!(de("%A %B %.3f %p"), "Freitag April ,026 ");
    assert_eq!(de("%x %r"), "18.04.2025 16:04:32");
    // `th_TH` carries `%Ey` in its date format.
    let th = d
        .format_localized("%x %Ey", Locale::th_TH)
        .expect("formats");
    assert_eq!(th, "18/04/25 25");
}

/// Locale formats expand before formatting, without `%E`/`%O` modifiers, which no locale
/// table here has an alternative form for (#15266).
mod locale_formats {
    use super::*;
    use crate::datetime::format::expand_locale_formats as expand;

    #[test]
    fn modifiers_inside_locale_formats_are_dropped() {
        assert_eq!(expand("%x %X", Locale::th_TH), "%d/%m/%y %H:%M:%S");
        assert_eq!(expand("%x %X", Locale::lo_LA), "%d/%m/%y %H:%M:%S");
        assert_eq!(expand("%Ey", Locale::en_US), "%y");
        assert_eq!(expand("%Od", Locale::en_US), "%d");
    }

    #[test]
    fn the_locale_field_order_is_kept() {
        assert_eq!(expand("%x", Locale::th_TH), "%d/%m/%y");
        assert_eq!(expand("%x", Locale::en_US), "%m/%d/%Y");
        assert_eq!(expand("%c", Locale::ja_JP), "%Y年%m月%d日 %H時%M分%S秒");
    }

    /// `de_DE`, `fr_FR` and `nl_NL` have no am/pm format; `az_IR` and `fa_IR` also carry `%O`
    /// in the plain time format that replaces it.
    #[test]
    fn am_pm_time_falls_back_to_the_plain_time_format() {
        assert_eq!(expand("%r", Locale::de_DE), "%T");
        assert_eq!(expand("%r", Locale::fr_FR), "%T");
        assert_eq!(expand("%r", Locale::en_US), "%I:%M:%S %p");
        assert_eq!(expand("%r", Locale::az_IR), "%H:%M:%S");
        assert_eq!(expand("%r", Locale::fa_IR), "%H:%M:%S");
    }

    #[test]
    fn literal_percents_and_other_specifiers_are_kept() {
        assert_eq!(expand("%%x", Locale::th_TH), "%%x");
        assert_eq!(expand("100%%", Locale::th_TH), "100%%");
        assert_eq!(expand("%Y-%m-%d", Locale::th_TH), "%Y-%m-%d");
        assert_eq!(expand("", Locale::th_TH), "");
        assert_eq!(expand("%", Locale::th_TH), "%");
    }

    /// Every locale whose `LC_TIME` formats carry `%E` or `%O` renders.
    #[test]
    fn every_locale_with_a_modifier_renders() {
        let d = date("2026-08-27T13:45:00Z");
        for locale in [
            Locale::az_IR,
            Locale::fa_IR,
            Locale::lo_LA,
            Locale::lzh_TW,
            Locale::mnw_MM,
            Locale::my_MM,
            Locale::or_IN,
            Locale::shn_MM,
            Locale::th_TH,
        ] {
            for spec in ["%x", "%X", "%c", "%r"] {
                assert!(
                    d.format_localized(spec, locale).is_ok(),
                    "{locale:?} {spec}"
                );
            }
        }
    }
}

#[test]
fn humanize() {
    let text = |seconds: i64| HumanTime::from_seconds(seconds).to_string();
    assert_eq!(text(0), "now");
    assert_eq!(text(-10), "now");
    assert_eq!(text(11), "in 11 seconds");
    assert_eq!(text(-46), "a minute ago");
    assert_eq!(text(-91), "2 minutes ago");
    assert_eq!(text(3600), "in an hour");
    assert_eq!(text(-86_400), "a day ago");
    assert_eq!(text(-86_400 * 400), "a year ago");
    assert_eq!(text(-86_400 * 365 * 25), "25 years ago");
}

/// `ParsedDate` reading `text` with `format`, as an instant.
fn instant(text: &str, format: &str) -> Result<String, DateParseError> {
    ParsedDate::parse(text, format)
        .and_then(|parsed| parsed.to_datetime())
        .map(DateTime::to_rfc3339)
}

/// `ParsedDate` reading `text` with `format`, as a wall-clock date and time.
fn wall_clock(text: &str, format: &str) -> Result<String, DateParseError> {
    ParsedDate::parse(text, format)
        .and_then(|parsed| parsed.to_wall_clock())
        .map(DateTime::to_rfc3339)
}

#[test]
fn unix_timestamps_with_adjacent_fractions() {
    for format in ["%s%3f", "%s%3N"] {
        assert_eq!(
            instant("1769503677954", format).as_deref(),
            Ok("2026-01-27T08:47:57.954+00:00")
        );
    }
    assert_eq!(
        instant("-1999999", "%s%6f").as_deref(),
        Ok("1969-12-31T23:59:59.999999+00:00")
    );
    assert_eq!(
        instant("-0500", "%s%3f").as_deref(),
        Ok("1969-12-31T23:59:59.500+00:00")
    );
    assert_eq!(
        instant("-0500000", "%s%6f").as_deref(),
        Ok("1969-12-31T23:59:59.500+00:00")
    );
}

#[test]
fn signed_unix_timestamps() {
    assert_eq!(
        instant("-5", "%s").as_deref(),
        Ok("1969-12-31T23:59:55+00:00")
    );
    // A fraction after a negative timestamp counts back from it.
    assert_eq!(
        instant("-1.5", "%s%.f").as_deref(),
        Ok("1969-12-31T23:59:58.500+00:00")
    );
    assert_eq!(
        instant("1.5", "%s%.f").as_deref(),
        Ok("1970-01-01T00:00:01.500+00:00")
    );
    // jiff reads `-0` as 0, so the sign of a timestamp under a second comes from the text.
    assert_eq!(
        instant("-0.5", "%s%.f").as_deref(),
        Ok("1969-12-31T23:59:59.500+00:00")
    );
    assert_eq!(
        instant("at -0.000000001", "at %s%.f").as_deref(),
        Ok("1969-12-31T23:59:59.999999999+00:00")
    );
    assert_eq!(
        instant("0.5", "%s%.f").as_deref(),
        Ok("1970-01-01T00:00:00.500+00:00")
    );
    // `%s` wins over a date and time given too.
    assert_eq!(
        instant("2025-04-19 1744972472", "%F %s").as_deref(),
        Ok("2025-04-18T10:34:32+00:00")
    );
}

#[test]
fn zone_names() {
    for name in ["UTC", "GMT", "utc", "gmt", "Utc", "gMt"] {
        assert_eq!(
            instant(&format!("2025-04-18 16:04 {name}"), "%F %H:%M %Z").as_deref(),
            Ok("2025-04-18T16:04:00+00:00"),
            "{name}"
        );
    }
    // An offset, which is how nushell writes `%Z`.
    assert_eq!(
        instant("2025-04-18 16:04 +05:30", "%F %H:%M %Z").as_deref(),
        Ok("2025-04-18T16:04:00+05:30")
    );
    // An abbreviation no zone uses. Which real ones read depends on the system time zone, so
    // nu-command's `date now` tests check those with `TZ` set.
    for text in [
        "2025-04-18 16:04 XQT",
        "2025-04-18 16:04 UTCx",
        "2025-04-18 16:04 日本",
    ] {
        assert!(instant(text, "%F %H:%M %Z").is_err(), "{text}");
    }
    // With an offset specifier, `%Z` skips any zone name, as in `date '+%F %T %z %Z'`
    // output, but `UTC` or `GMT` must agree with the offset.
    for (text, read) in [
        (
            "2021-03-04 10:00:00 +0900 JST",
            Ok("2021-03-04T10:00:00+09:00".to_string()),
        ),
        (
            "2021-03-04 10:00:00 +0200 CEST",
            Ok("2021-03-04T10:00:00+02:00".to_string()),
        ),
        (
            "2021-03-04 10:00:00 -0600 America/Chicago",
            Ok("2021-03-04T10:00:00-06:00".to_string()),
        ),
        (
            "2021-03-04 10:00:00 +0000 GMT",
            Ok("2021-03-04T10:00:00+00:00".to_string()),
        ),
        (
            "2021-03-04 10:00:00 -0800 GMT",
            Err(DateParseError::Impossible),
        ),
        (
            "2021-03-04 10:00:00 +0530 utc",
            Err(DateParseError::Impossible),
        ),
    ] {
        assert_eq!(instant(text, "%F %T %z %Z"), read, "{text}");
    }
    assert_eq!(
        instant("2021-03-04 10:00:00 +09:00 JST", "%F %T %:z %Z").as_deref(),
        Ok("2021-03-04T10:00:00+09:00")
    );
    let read_offset =
        |text: &str, format: &str| ParsedDate::parse(text, format).map(|parsed| parsed.offset());
    assert_eq!(
        read_offset("2025-04-18 +0530", "%F %z"),
        Ok(Some(offset(19_800)))
    );
    assert_eq!(read_offset("2025-04-18", "%F"), Ok(None));
    assert!(read_offset("2025-04-18 +9900", "%F %z").is_err());
    // Offsets past a day are out of range, as in RFC 3339 text; a whole day stays.
    assert_eq!(
        read_offset("2025-04-18 +2500", "%F %z"),
        Err(DateParseError::OutOfRange)
    );
    assert_eq!(
        read_offset("2025-04-18 -24:00", "%F %:z"),
        Ok(Some(offset(-86_400)))
    );
    // A `Z` that ends the text is `+00:00`, and `%+` reads RFC 3339.
    assert_eq!(
        instant("2025-04-18T16:04:32Z", "%Y-%m-%dT%H:%M:%S%:z").as_deref(),
        Ok("2025-04-18T16:04:32+00:00")
    );
    assert_eq!(
        instant("2025-04-18t16:04:32.5z", "%+").as_deref(),
        Ok("2025-04-18T16:04:32.500+00:00")
    );
    // A literal `Z` in the format is text, so the reading is a wall clock.
    assert_eq!(
        instant("2025-04-18T16:04:32Z", "%Y-%m-%dT%H:%M:%SZ"),
        Err(DateParseError::NotEnough)
    );
}

#[test]
fn wall_clock_falls_back_only_for_missing_fields() {
    assert_eq!(
        wall_clock("2025-04-18", "%F").as_deref(),
        Ok("2025-04-18T00:00:00+00:00")
    );
    assert_eq!(
        wall_clock("2025-04-18 10:30", "%F %H:%M").as_deref(),
        Ok("2025-04-18T10:30:00+00:00")
    );
    // A bad date or a wrong weekday is an error, not a reading that leaves the field out.
    assert!(wall_clock("2021-02-30 10:00", "%F %H:%M").is_err());
    assert!(wall_clock("2021-03-04 Mon 10:00", "%F %a %H:%M").is_err());
    // A time alone is no wall clock.
    assert_eq!(wall_clock("10:30", "%H:%M"), Err(DateParseError::NotEnough));
    // Minutes left out after an hour are 0, and an hour without AM or PM is AM.
    assert_eq!(
        wall_clock("2021-03-04 10", "%F %H").as_deref(),
        Ok("2021-03-04T10:00:00+00:00")
    );
    assert_eq!(
        wall_clock("2021-03-04 10 PM", "%F %I %p").as_deref(),
        Ok("2021-03-04T22:00:00+00:00")
    );
    assert_eq!(
        wall_clock("2025-04-03 4:04", "%F %l:%M").as_deref(),
        Ok("2025-04-03T04:04:00+00:00")
    );
    // nushell's `%J` and `%Q`, and chrono's `%c`, `%x`, `%X`, `%r` and `%v`.
    assert_eq!(
        wall_clock("20250418_160432", "%J_%Q").as_deref(),
        Ok("2025-04-18T16:04:32+00:00")
    );
    assert_eq!(
        wall_clock("%J 2021-03-04", "%%J %F").as_deref(),
        Ok("2021-03-04T00:00:00+00:00")
    );
    assert_eq!(
        wall_clock("Fri Apr 18 16:04:32 2025", "%c").as_deref(),
        Ok("2025-04-18T16:04:32+00:00")
    );
    assert_eq!(
        wall_clock("04/18/25 04:04:32 PM", "%x %r").as_deref(),
        Ok("2025-04-18T16:04:32+00:00")
    );
    assert_eq!(
        wall_clock("18-Apr-2025 16:04:32", "%v %X").as_deref(),
        Ok("2025-04-18T16:04:32+00:00")
    );
}

#[test]
fn second_60_reads_as_59_with_a_format() {
    assert_eq!(
        wall_clock("2016-12-31 23:59:60.5", "%F %T%.f").as_deref(),
        Ok("2016-12-31T23:59:59.500+00:00")
    );
    assert_eq!(
        instant("2016-12-31 23:59:60 +0530", "%F %T %z").as_deref(),
        Ok("2016-12-31T23:59:59+05:30")
    );
    let time = ParsedDate::parse("23:59:60", "%T")
        .and_then(|parsed| parsed.to_time())
        .expect("a time");
    assert_eq!(time, jiff::civil::time(23, 59, 59, 0));
}

#[test]
fn system_times_round_trip() {
    let round_trip = |text: &str| {
        let d = date(text);
        let time = d.to_system_time().expect("SystemTime holds the date");
        assert_eq!(DateTime::from_system_time(time), Some(d), "{text}");
    };
    for text in [
        "9999-12-30T22:00:00Z",
        "1969-12-31T23:59:59.25Z",
        "1900-01-01T00:00:00Z",
    ] {
        round_trip(text);
    }
    // Windows' SystemTime counts 100 ns ticks from 1601, so it holds no earlier date.
    let before_1601 = "-0001-06-01T00:00:00Z";
    if cfg!(windows) {
        assert_eq!(date(before_1601).to_system_time(), None);
    } else {
        round_trip(before_1601);
    }
    // NTFS file times reach year 30828, past jiff's range.
    let year_10000 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(253_402_300_800);
    assert_eq!(DateTime::from_system_time(year_10000), None);
}

#[test]
fn wall_clock_at_dst_changes() {
    let new_york = jiff::tz::TimeZone::get("America/New_York").unwrap();
    let read = |text: &str| -> Option<String> {
        let civil: jiff::civil::DateTime = text.parse().unwrap();
        DateTime::from_civil_in(civil, &new_york).map(DateTime::to_rfc3339)
    };
    // Spring forward at 02:00: the skipped hour starts at 02:00:00, not a second later, and
    // moves forward by the hour.
    assert_eq!(
        read("2025-03-09T01:59:59").as_deref(),
        Some("2025-03-09T01:59:59-05:00")
    );
    assert_eq!(
        read("2025-03-09T02:00:00").as_deref(),
        Some("2025-03-09T03:00:00-04:00")
    );
    assert_eq!(
        read("2025-03-09T02:30:00").as_deref(),
        Some("2025-03-09T03:30:00-04:00")
    );
    // Fall back at 02:00: the hour before it repeats and takes the earlier offset, and
    // 02:00:00 itself happens once.
    assert_eq!(
        read("2025-11-02T01:30:00").as_deref(),
        Some("2025-11-02T01:30:00-04:00")
    );
    assert_eq!(
        read("2025-11-02T02:00:00").as_deref(),
        Some("2025-11-02T02:00:00-05:00")
    );
}

/// The offsets `date to-timezone` reads, as it read them before they shared a reader with
/// `parse_utc_offset` and `%z`.
#[test]
fn zone_offsets() {
    use DateParseError::{Invalid, OutOfRange, TooShort};
    for (text, expected) in [
        ("+05", Ok(18_000)),
        ("+0530", Ok(19_800)),
        ("+05:30", Ok(19_800)),
        ("+05 : 30 ", Ok(19_800)),
        ("+05:30:45", Ok(19_845)),
        ("-00:00:30", Ok(-30)),
        ("-05:30", Ok(-19_800)),
        // Only an ASCII sign, and `Invalid` sends the text on to the time zone names.
        ("\u{2212}05:00", Err(Invalid)),
        ("local", Err(Invalid)),
        ("+05:", Err(Invalid)),
        ("+05::30", Err(Invalid)),
        ("+05:30 x", Err(Invalid)),
        ("+05:61", Err(OutOfRange)),
        ("+24:00", Err(OutOfRange)),
        ("+5", Err(TooShort)),
        ("", Err(TooShort)),
    ] {
        let read = parse_zone_offset(text).map(|offset| offset.seconds());
        assert_eq!(read, expected, "{text:?}");
    }
}

/// A record's `timezone` keeps the seconds `into record` writes (`+00:19:32`), so the record
/// reads back as the same instant.
#[test]
fn utc_offsets_keep_seconds() {
    for (text, expected) in [
        ("+00:19:32", 1_172),
        ("-00:00:30", -30),
        ("\u{2212}05:30:45", -19_845),
        ("+0530:45", 19_845),
        ("+05:30 trailing", 19_800),
        ("+05:30:60", 19_800),
    ] {
        let read = parse_utc_offset(text).map(|offset| offset.seconds());
        assert_eq!(read, Ok(expected), "{text:?}");
    }
}

/// Comparisons with chrono, which nushell used before, over a grid of inputs.
mod chrono_compat {
    use super::*;
    use chrono::{FixedOffset, TimeZone};

    const OFFSETS: [i32; 7] = [0, 19_800, -28_800, 19_815, -1_800, 86_340, -86_340];
    const YEARS: [i32; 11] = [-9999, -9998, -44, -1, 0, 1, 999, 1969, 2001, 9998, 9999];
    const NANOS: [i32; 8] = [
        0,
        1,
        1_000,
        1_000_000,
        100_000_000,
        120_000_000,
        123_456_789,
        999_999_999,
    ];

    fn pairs() -> impl Iterator<Item = (DateTime, chrono::DateTime<FixedOffset>)> {
        OFFSETS.into_iter().flat_map(|off| {
            YEARS.into_iter().flat_map(move |year| {
                NANOS.into_iter().map(move |nanos| {
                    let ours = DateTime::from_parts(year, 3, 4, 17, 6, 7, nanos, offset(off))
                        .expect("in range");
                    let theirs = FixedOffset::east_opt(off)
                        .expect("offset")
                        .with_ymd_and_hms(year, 3, 4, 17, 6, 7)
                        .single()
                        .expect("chrono date")
                        + chrono::Duration::nanoseconds(nanos.into());
                    (ours, theirs)
                })
            })
        })
    }

    #[test]
    fn text_forms_match() {
        use chrono::SecondsFormat as C;
        let formats = [
            (SecondsFormat::Secs, C::Secs),
            (SecondsFormat::Millis, C::Millis),
            (SecondsFormat::Micros, C::Micros),
            (SecondsFormat::Nanos, C::Nanos),
            (SecondsFormat::AutoSi, C::AutoSi),
        ];
        for (ours, theirs) in pairs() {
            assert_eq!(ours.to_string(), theirs.to_string());
            assert_eq!(format!("{ours:?}"), format!("{theirs:?}"));
            // RFC 3339, RFC 2822 and serde text round an offset with seconds to the minute and
            // move the wall clock with it, where chrono kept the clock and moved the instant.
            let rounded = ours.to_minute_offset().offset().seconds();
            let theirs = theirs.with_timezone(&FixedOffset::east_opt(rounded).expect("offset"));
            assert_eq!(ours.to_rfc3339(), theirs.to_rfc3339());
            for (a, b) in formats {
                for z in [false, true] {
                    assert_eq!(ours.to_rfc3339_opts(a, z), theirs.to_rfc3339_opts(b, z));
                }
            }
            if (0..=9999).contains(&chrono::Datelike::year(&theirs)) {
                assert_eq!(ours.to_rfc2822(), theirs.to_rfc2822());
            }
            assert_eq!(
                serde_json::to_string(&ours).expect("ours"),
                serde_json::to_string(&theirs).expect("theirs")
            );
            if let Some(nanos) = theirs.timestamp_nanos_opt() {
                assert_eq!(ours.unix_nanos(), i128::from(nanos));
            }
        }
    }

    /// The specifiers `format date --list` shows, and some chrono rejects.
    const SPECS: &[&str] = &[
        "%Y",
        "%C",
        "%y",
        "%m",
        "%b",
        "%B",
        "%h",
        "%d",
        "%e",
        "%a",
        "%A",
        "%w",
        "%u",
        "%U",
        "%W",
        "%G",
        "%g",
        "%V",
        "%j",
        "%D",
        "%x",
        "%F",
        "%v",
        "%H",
        "%k",
        "%I",
        "%l",
        "%P",
        "%p",
        "%M",
        "%S",
        "%f",
        "%.f",
        "%.3f",
        "%.6f",
        "%.9f",
        "%3f",
        "%6f",
        "%9f",
        "%R",
        "%T",
        "%X",
        "%r",
        "%Z",
        "%z",
        "%:z",
        "%::z",
        "%:::z",
        "%c",
        "%+",
        "%s",
        "%t",
        "%n",
        "%%",
        "%-d",
        "%_m",
        "%0e",
        "%-I:%M",
        "100%% %Y",
        "%%x",
        "%Ex %EX %Od",
        "%K",
        "%",
    ];

    /// What `format date` did before: expand the locale specifiers, then chrono.
    fn chrono_format(
        date: chrono::DateTime<FixedOffset>,
        spec: &str,
        locale: Locale,
    ) -> Option<String> {
        use std::fmt::Write;
        let expanded = super::format::expand_locale_formats(spec, locale);
        let mut out = String::new();
        write!(out, "{}", date.format_localized(&expanded, locale)).ok()?;
        Some(out)
    }

    #[test]
    fn strftime_matches() {
        let locales = [
            Locale::en_US,
            Locale::de_DE,
            Locale::fr_FR,
            Locale::ja_JP,
            Locale::th_TH,
            Locale::ko_KR,
            Locale::az_IR,
            Locale::fa_IR,
            Locale::POSIX,
        ];
        let mut mismatches = Vec::new();
        for (ours, theirs) in pairs().step_by(7) {
            for locale in locales {
                for spec in SPECS {
                    // chrono prints garbage for the century of a year outside 0 to 9999 (`?6`,
                    // `<3`).
                    if *spec == "%C" && !(0..=9999).contains(&chrono::Datelike::year(&theirs)) {
                        continue;
                    }
                    // `%+` is RFC 3339 text, which moves the wall clock with an offset rounded
                    // to the minute.
                    let theirs = if *spec == "%+" {
                        let rounded = ours.to_minute_offset().offset().seconds();
                        theirs.with_timezone(&FixedOffset::east_opt(rounded).expect("offset"))
                    } else {
                        theirs
                    };
                    let expected = chrono_format(theirs, spec, locale);
                    let actual = ours.format_localized(spec, locale).ok();
                    if actual != expected {
                        mismatches.push(format!(
                            "{spec:?} {locale:?} {theirs:?}: ours {actual:?}, chrono {expected:?}"
                        ));
                    }
                }
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[cfg(feature = "chrono")]
    #[test]
    fn chrono_conversions_round_trip() {
        for (ours, theirs) in pairs() {
            assert_eq!(
                DateTime::try_from(theirs).map(|d| d.to_rfc3339()),
                Ok(ours.to_rfc3339())
            );
            let back: chrono::DateTime<FixedOffset> = ours.into();
            assert_eq!(back.to_rfc3339(), theirs.to_rfc3339());
        }
        let leap: chrono::DateTime<FixedOffset> = "2016-12-31T23:59:60.5+05:30".parse().unwrap();
        assert_eq!(
            DateTime::try_from(leap).map(|d| d.to_rfc3339()),
            Ok("2016-12-31T23:59:59.500+05:30".into())
        );
        let far: chrono::DateTime<FixedOffset> = "+12345-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(DateTime::try_from(far), Err(DateParseError::OutOfRange));
    }

    #[test]
    fn arithmetic_matches() {
        let texts = [
            "2016-12-31T23:59:59.5Z",
            "2017-01-01T00:00:00Z",
            "2016-12-31T23:59:58Z",
            "-0044-03-15T12:00:00.3+05:30",
            "9999-01-01T00:00:00Z",
        ];
        let steps = [
            -1_500_000_000_i64,
            -1_000_000_000,
            -300_000_000,
            0,
            300_000_000,
            700_000_000,
            1_000_000_000,
        ];
        for text in texts {
            let ours: DateTime = text.parse().unwrap();
            let theirs = text.parse::<chrono::DateTime<FixedOffset>>().unwrap();
            for step in steps {
                assert_eq!(
                    ours.checked_add_nanos(step).map(|d| d.to_rfc3339()),
                    theirs
                        .checked_add_signed(chrono::Duration::nanoseconds(step))
                        .map(|d| d.to_rfc3339()),
                    "{text} + {step}"
                );
            }
            for days in [-200_000_i64, -1, 0, 1, 200_000, 4_000_000] {
                let expected = theirs
                    .checked_add_signed(chrono::Duration::days(days))
                    .filter(|d| (-9999..=9999).contains(&chrono::Datelike::year(d)))
                    .map(|d| d.to_rfc3339());
                assert_eq!(
                    ours.checked_add_seconds(days * 86_400)
                        .map(|d| d.to_rfc3339()),
                    expected,
                    "{text} + {days} days"
                );
            }
            for other in texts {
                let other_ours: DateTime = other.parse().unwrap();
                let other_theirs = other.parse::<chrono::DateTime<FixedOffset>>().unwrap();
                let difference = theirs.signed_duration_since(other_theirs);
                assert_eq!(
                    ours.nanos_since(other_ours),
                    i128::from(difference.num_seconds()) * 1_000_000_000
                        + i128::from(difference.subsec_nanos()),
                    "{text} - {other}"
                );
            }
        }
    }

    #[test]
    fn utc_offset_matches() {
        for text in [
            "+05:30",
            "-0800",
            "+05 30",
            "+05:30 trailing",
            "Z",
            "+24:00",
            "+05",
            "05:30",
            "\u{2212}01:00",
        ] {
            let ours = parse_utc_offset(text).map(|offset| offset.seconds()).ok();
            let theirs = text
                .parse::<FixedOffset>()
                .map(|offset| offset.local_minus_utc())
                .ok();
            assert_eq!(ours, theirs, "{text:?}");
        }
    }

    #[test]
    fn humanize_matches() {
        use chrono_humanize::HumanTime as Theirs;
        let mut seconds = vec![0_i64, 1, 10, 11, 45, 46, 90, 91];
        seconds.extend((0..400).map(|i| i * i * 997));
        seconds.extend((0..200).map(|i| i * 86_400 * 7 + 3_600));
        for s in seconds {
            for s in [s, -s] {
                assert_eq!(
                    HumanTime::from_seconds(s).to_string(),
                    Theirs::from(chrono::Duration::seconds(s)).to_string(),
                    "{s} seconds"
                );
            }
        }
    }
}

/// Check FromValue/IntoValue, jiff is default
mod jiff_compat {
    use super::*;
    use crate::{FromValue, IntoValue, Span, Value};

    #[test]
    fn from_value() {
        // runner-environment time zone
        {
            let now = DateTime::now();

            let value = Value::date(now, Span::test_data());

            let result: ZonedDateTime = FromValue::from_value(value).unwrap();

            assert_eq!(now.to_zoned(), result, "now must round-trip");

            assert_eq!(
                now.to_zoned().time_zone(),
                result.time_zone(),
                "environment time zone must round-trip"
            );
        }

        // explicitly named time zone
        {
            let named: ZonedDateTime = "2026-12-24T18:19:07-08:00[America/Los_Angeles]"
                .parse()
                .unwrap();

            let datetime = DateTime::from_zoned_keep_zone(&named);

            let value = Value::date(datetime, Span::test_data());

            let result: ZonedDateTime = FromValue::from_value(value).unwrap();

            assert_eq!(datetime.to_zoned(), result, "named date must round-trip");

            assert_eq!(
                named.time_zone(),
                result.time_zone(),
                "named time zone must round-trip"
            );
        }
    }

    #[test]
    fn into_value() {
        // runner-environment time zone
        {
            let now = ZonedDateTime::now();

            let value = now.clone().into_value(Span::test_data());

            let result = value.as_date().unwrap().to_zoned();

            assert_eq!(now, result, "now must round-trip");
            assert_eq!(
                now.time_zone(),
                result.time_zone(),
                "environment time zone must round-trip"
            );

            assert_eq!(Span::test_data(), value.span(), "span must match");
        }

        // explicitly named time zone
        {
            let named: ZonedDateTime = "2026-12-24T11:11:20-08:00[America/Los_Angeles]"
                .parse()
                .unwrap();

            let value = named.clone().into_value(Span::test_data());

            let result = value.as_date().unwrap().to_zoned();

            assert_eq!(named, result, "named time must round-trip");
            assert_eq!(
                named.time_zone(),
                result.time_zone(),
                "named time zone must round-trip"
            );

            assert_eq!(Span::test_data(), value.span(), "span must match");
        }
    }
}

fn zone(name: &str) -> TimeZone {
    time_zone_named(name).expect("test zone exists")
}

/// A date in `name`, read from RFC 9557 text such as `2025-03-08T12:00:00-05:00`.
fn zoned(text: &str, name: &str) -> DateTime {
    date(text).with_time_zone(&zone(name))
}

#[test]
fn zones_keep_dates_small() {
    assert_eq!(std::mem::size_of::<DateTime>(), 24);
    assert_eq!(std::mem::size_of::<Option<ZoneId>>(), 8);
}

#[test]
fn zones_leave_other_text_forms_unchanged() {
    let plain = date("2025-03-29T12:33:00.25-04:00");
    let in_zone = zoned("2025-03-29T12:33:00.25-04:00", "America/New_York");
    assert_eq!(in_zone.time_zone_name(), Some("America/New_York"));
    for d in [plain, in_zone] {
        assert_eq!(d.to_string(), "2025-03-29 12:33:00.250 -04:00");
        assert_eq!(d.to_rfc3339(), "2025-03-29T12:33:00.250-04:00");
        assert_eq!(
            d.to_rfc3339_opts(SecondsFormat::Secs, true),
            "2025-03-29T12:33:00-04:00"
        );
        assert_eq!(d.to_rfc2822(), "Sat, 29 Mar 2025 12:33:00 -0400");
        assert_eq!(
            serde_json::to_string(&d).expect("serialize"),
            "\"2025-03-29T12:33:00.250-04:00\""
        );
    }
    assert_eq!(format!("{plain:?}"), "2025-03-29T12:33:00.250-04:00");
    assert_eq!(plain.to_rfc9557(), "2025-03-29T12:33:00.250-04:00");
    assert_eq!(
        format!("{in_zone:?}"),
        "2025-03-29T12:33:00.250-04:00[America/New_York]"
    );
    assert_eq!(
        in_zone.to_rfc9557(),
        "2025-03-29T12:33:00.250-04:00[America/New_York]"
    );
}

#[test]
fn only_iana_zones_are_kept() {
    let d = date("2025-03-29T12:33:00Z");
    assert_eq!(
        d.with_time_zone(&TimeZone::UTC).time_zone_name(),
        Some("UTC")
    );
    let fixed = d.with_time_zone(&TimeZone::fixed(offset(-4 * 3600)));
    assert_eq!(fixed.time_zone_name(), None);
    assert_eq!(fixed.to_rfc9557(), "2025-03-29T08:33:00-04:00");
    let posix = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").expect("POSIX zone");
    let posix = d.with_time_zone(&posix);
    assert_eq!(posix.time_zone_name(), None);
    assert_eq!(posix.to_rfc9557(), "2025-03-29T08:33:00-04:00");
}

#[test]
fn zone_names_are_the_databases_spelling() {
    let d = date("2025-03-29T12:33:00Z").with_time_zone(&zone("america/new_york"));
    assert_eq!(d.time_zone_name(), Some("America/New_York"));
}

#[test]
fn changing_the_offset_drops_the_zone() {
    let d = zoned("2025-03-29T12:33:00-04:00", "America/New_York");
    assert_eq!(d.with_offset(offset(-4 * 3600)).time_zone_name(), None);
    assert_eq!(d.to_time_zone(&zone("Europe/Paris")).time_zone_name(), None);
    assert_eq!(d.to_local().time_zone_name(), None);
    let without = d.without_time_zone();
    assert_eq!(without.time_zone_name(), None);
    assert_eq!(without.to_rfc9557(), "2025-03-29T12:33:00-04:00");
}

#[test]
fn zoned_constructors() {
    let zoned_jiff = date("2025-03-29T16:33:00Z")
        .timestamp()
        .to_zoned_datetime(zone("Europe/Paris"));
    assert_eq!(DateTime::from_zoned(&zoned_jiff).time_zone_name(), None);
    let kept = DateTime::from_zoned_keep_zone(&zoned_jiff);
    assert_eq!(kept.to_rfc9557(), "2025-03-29T17:33:00+01:00[Europe/Paris]");
    let round_trip = kept.to_zoned();
    assert_eq!(round_trip.time_zone().iana_name(), Some("Europe/Paris"));
    assert_eq!(round_trip, zoned_jiff);
    // Without a zone, to_zoned is at a fixed offset.
    assert_eq!(
        kept.without_time_zone().to_zoned().time_zone().iana_name(),
        None
    );
}

#[test]
fn arithmetic_follows_the_zone() {
    // New York springs forward at 2025-03-09T02:00.
    let d = zoned("2025-03-08T12:00:00-05:00", "America/New_York");
    let next_day = d.checked_add_seconds(86_400).expect("in range");
    assert_eq!(
        next_day.to_rfc9557(),
        "2025-03-09T13:00:00-04:00[America/New_York]"
    );
    let back = next_day
        .checked_sub_nanos(86_400 * 1_000_000_000)
        .expect("in range");
    assert_eq!(
        back.to_rfc9557(),
        "2025-03-08T12:00:00-05:00[America/New_York]"
    );

    // And falls back at 2025-11-02T02:00, so 01:30 comes twice.
    let d = zoned("2025-11-02T01:30:00-04:00", "America/New_York");
    let hour_later = d
        .checked_add_nanos(3_600 * 1_000_000_000)
        .expect("in range");
    assert_eq!(
        hour_later.to_rfc9557(),
        "2025-11-02T01:30:00-05:00[America/New_York]"
    );
    assert_eq!(hour_later.nanos_since(d), 3_600 * 1_000_000_000);

    // Without a zone, the offset stays.
    let plain = date("2025-03-08T12:00:00-05:00");
    let next_day = plain.checked_add_seconds(86_400).expect("in range");
    assert_eq!(next_day.to_rfc9557(), "2025-03-09T12:00:00-05:00");
}

#[test]
fn equality_and_hashing_ignore_the_zone() {
    use std::collections::hash_map::DefaultHasher;

    let hash = |d: DateTime| {
        let mut hasher = DefaultHasher::new();
        d.hash(&mut hasher);
        hasher.finish()
    };
    let plain = date("2025-03-29T16:33:00Z");
    let in_zone = plain.with_time_zone(&zone("America/New_York"));
    let elsewhere = plain.with_time_zone(&zone("Asia/Tokyo"));
    assert_eq!(plain, in_zone);
    assert_eq!(in_zone, elsewhere);
    assert_eq!(plain.cmp(&in_zone), Ordering::Equal);
    assert_eq!(hash(plain), hash(in_zone));
    assert_eq!(hash(in_zone), hash(elsewhere));
}

#[test]
fn serde_writes_zones_only_when_asked() {
    let in_zone = zoned("2025-03-29T12:33:00-04:00", "America/New_York");
    let utc = date("2025-03-29T16:33:00Z");
    let json = |d: &DateTime| serde_json::to_string(d).expect("serialize");

    assert_eq!(json(&in_zone), "\"2025-03-29T12:33:00-04:00\"");
    with_zone_annotations(true, || {
        assert_eq!(
            json(&in_zone),
            "\"2025-03-29T12:33:00-04:00[America/New_York]\""
        );
        // A date without a zone is written as before.
        assert_eq!(json(&utc), "\"2025-03-29T16:33:00Z\"");
        // A nested call turns it off for its own duration only.
        with_zone_annotations(false, || {
            assert_eq!(json(&in_zone), "\"2025-03-29T12:33:00-04:00\"");
        });
        assert_eq!(
            json(&in_zone),
            "\"2025-03-29T12:33:00-04:00[America/New_York]\""
        );
    });
    assert_eq!(json(&in_zone), "\"2025-03-29T12:33:00-04:00\"");

    // The setting is restored when the closure panics.
    let _ = std::panic::catch_unwind(|| with_zone_annotations(true, || panic!("unwind")));
    assert_eq!(json(&in_zone), "\"2025-03-29T12:33:00-04:00\"");
}

#[test]
fn serde_reads_zones_leniently() {
    let read = |text: &str| -> DateTime {
        serde_json::from_str(&format!("\"{text}\"")).expect("deserialize")
    };
    let shown = |d: DateTime| d.to_rfc9557();

    // Plain RFC 3339 reads as before.
    assert_eq!(
        shown(read("2025-03-29T16:33:00Z")),
        "2025-03-29T16:33:00+00:00"
    );
    // A matching zone is kept.
    assert_eq!(
        shown(read("2025-03-29T12:33:00-04:00[America/New_York]")),
        "2025-03-29T12:33:00-04:00[America/New_York]"
    );
    // A zone this host doesn't know is dropped; the instant and offset stay.
    assert_eq!(
        shown(read("2025-03-29T12:33:00-04:00[Mars/Olympus_Mons]")),
        "2025-03-29T12:33:00-04:00"
    );
    // An offset that disagrees with the zone keeps the instant and the zone, at the zone's
    // offset, as when the sender's time zone database is older or newer.
    let disagreeing = read("2025-03-29T11:33:00-05:00[America/New_York]");
    assert_eq!(
        shown(disagreeing),
        "2025-03-29T12:33:00-04:00[America/New_York]"
    );
    assert_eq!(disagreeing, date("2025-03-29T16:33:00Z"));
    // `Z` is the instant, shown in the zone.
    assert_eq!(
        shown(read("2025-03-29T16:33:00Z[America/New_York]")),
        "2025-03-29T12:33:00-04:00[America/New_York]"
    );
    // A zone without an offset is the wall clock in the zone.
    assert_eq!(
        shown(read("2025-03-29T12:33:00[America/New_York]")),
        "2025-03-29T12:33:00-04:00[America/New_York]"
    );
    // An offset in the brackets places a wall clock without an offset at that offset, without a
    // zone.
    assert_eq!(
        shown(read("2025-03-29T12:33[+05:30]")),
        "2025-03-29T12:33:00+05:30"
    );
    // One past a day is dropped too.
    assert_eq!(
        shown(read("2025-03-29T12:33:00-04:00[+25:00]")),
        "2025-03-29T12:33:00-04:00"
    );
    // An offset in the brackets is dropped.
    assert_eq!(
        shown(read("2025-03-29T12:33:00-04:00[+05:00]")),
        "2025-03-29T12:33:00-04:00"
    );
    // Text that isn't a date is still an error.
    assert!(serde_json::from_str::<DateTime>("\"2025-03-29[America/New_York\"").is_err());
}

#[test]
fn local_mean_time_offsets_round_trip() {
    for (text, name, expected) in [
        (
            "1850-06-01T12:00:00Z",
            "America/New_York",
            "1850-06-01T07:03:58-04:56:02[America/New_York]",
        ),
        (
            "1968-06-01T12:00:00Z",
            "Africa/Monrovia",
            "1968-06-01T11:15:30-00:44:30[Africa/Monrovia]",
        ),
    ] {
        let d = zoned(text, name);
        assert_eq!(d.to_rfc9557(), expected);
        let read = DateTime::parse_rfc9557(expected).expect("parses");
        assert_eq!(read.to_rfc9557(), expected);
        assert_eq!(read, d);
        let json = with_zone_annotations(true, || serde_json::to_string(&d).expect("serialize"));
        let back: DateTime = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.to_rfc9557(), expected);
        assert_eq!(back, d);
    }
}

#[test]
fn parse_rfc9557_forms() {
    let read = |text: &str| DateTime::parse_rfc9557(text).map(DateTime::to_rfc9557);
    // A date alone is midnight in the zone.
    assert_eq!(
        read("2025-03-29[America/New_York]"),
        Ok("2025-03-29T00:00:00-04:00[America/New_York]".into())
    );
    // A wall-clock time in the zone; one the zone skips moves forward by the gap.
    assert_eq!(
        read("2025-03-29T12:33[America/New_York]"),
        Ok("2025-03-29T12:33:00-04:00[America/New_York]".into())
    );
    assert_eq!(
        read("2025-03-09T02:30[America/New_York]"),
        Ok("2025-03-09T03:30:00-04:00[America/New_York]".into())
    );
    // A repeated time takes the earlier offset.
    assert_eq!(
        read("2025-11-02T01:30[America/New_York]"),
        Ok("2025-11-02T01:30:00-04:00[America/New_York]".into())
    );
    // An offset must be the zone's, and picks between repeated times.
    assert_eq!(
        read("2025-11-02T01:30-05:00[America/New_York]"),
        Ok("2025-11-02T01:30:00-05:00[America/New_York]".into())
    );
    assert_eq!(
        read("2025-03-29T12:33:00-05:00[America/New_York]"),
        Err(DateParseError::ZoneOffsetMismatch)
    );
    // `Z` is the instant, shown in the zone.
    assert_eq!(
        read("2025-03-29T16:33Z[America/New_York]"),
        Ok("2025-03-29T12:33:00-04:00[America/New_York]".into())
    );
    // The zone's name is matched in any case; the database's spelling is kept.
    assert_eq!(
        read("2025-03-29T12:33[america/new_york]"),
        Ok("2025-03-29T12:33:00-04:00[America/New_York]".into())
    );
    // An offset in brackets is a fixed zone, which the date doesn't keep.
    assert_eq!(
        read("2025-03-29T12:33[+05:00]"),
        Ok("2025-03-29T12:33:00+05:00".into())
    );
    assert_eq!(
        read("2025-03-29T12:33+04:00[+05:00]"),
        Err(DateParseError::ZoneOffsetMismatch)
    );
    // A critical flag is accepted.
    assert_eq!(
        read("2025-03-29T12:33[!Europe/Paris]"),
        Ok("2025-03-29T12:33:00+01:00[Europe/Paris]".into())
    );
    // Without brackets it reads what parse_rfc3339 reads.
    assert_eq!(
        read("2025-03-29T12:33:00.5+05:30"),
        Ok("2025-03-29T12:33:00.500+05:30".into())
    );
    assert_eq!(read("2025-03-29T12:33:00"), Err(DateParseError::TooShort));
    // An unknown zone is an error.
    assert_eq!(
        read("2025-03-29T12:33[Mars/Olympus_Mons]"),
        Err(DateParseError::UnknownTimeZone("Mars/Olympus_Mons".into()))
    );
    assert_eq!(
        DateParseError::UnknownTimeZone("Mars/Olympus_Mons".into()).to_string(),
        "unknown time zone `Mars/Olympus_Mons`"
    );
}

/// Why serde writes zones only to readers that ask for them: the readers from before zones, chrono's
/// (Nushell 0.117 and earlier) and this crate's `parse_rfc3339`, reject the brackets.
#[test]
fn older_readers_reject_zones() {
    let text = "2025-03-29T12:33:00-04:00[America/New_York]";
    assert!(
        text.parse::<chrono::DateTime<chrono::FixedOffset>>()
            .is_err()
    );
    assert!(
        serde_json::from_str::<chrono::DateTime<chrono::FixedOffset>>(&format!("\"{text}\""))
            .is_err()
    );
    assert_eq!(DateTime::parse_rfc3339(text), Err(DateParseError::Invalid));
}

#[test]
fn parse_rfc3339_still_rejects_zones() {
    for text in [
        "2025-03-29T12:33:00-04:00[America/New_York]",
        "2025-03-29T16:33:00Z[UTC]",
        "2025-03-29[America/New_York]",
    ] {
        assert_eq!(DateTime::parse_rfc3339(text), Err(DateParseError::Invalid));
        assert_eq!(text.parse::<DateTime>(), Err(DateParseError::Invalid));
    }
}

#[test]
fn format_uses_the_zone() {
    let f = |d: DateTime, spec: &str| d.format_localized(spec, Locale::en_US).expect("formats");
    // Without a zone, %Z and %:Q are the offset, and %Q is nushell's %H%M%S.
    let plain = date("2025-03-29T12:33:00+05:30");
    assert_eq!(f(plain, "%Z|%:Q|%Q|%z"), "+05:30|+05:30|123300|+0530");
    // With one, %Z is the abbreviation and %:Q the IANA name.
    let summer = zoned("2025-03-29T12:33:00-04:00", "America/New_York");
    assert_eq!(
        f(summer, "%Z|%:Q|%Q|%z|%+"),
        "EDT|America/New_York|123300|-0400|2025-03-29T12:33:00-04:00"
    );
    let winter = zoned("2025-01-15T12:33:00-05:00", "America/New_York");
    assert_eq!(f(winter, "%Z %:z"), "EST -05:00");
    // After arithmetic across a DST change, the abbreviation follows the zone.
    let later = winter.checked_add_seconds(90 * 86_400).expect("in range");
    assert_eq!(f(later, "%F %T %Z"), "2025-04-15 13:33:00 EDT");
}

/// Only the `date now` command attaches the system zone; `DateTime::now` and file times, which
/// the prompt, `ls`, `seq date` and others use, stay at an offset.
#[test]
fn now_and_file_times_have_no_zone() {
    assert_eq!(DateTime::now().time_zone_name(), None);
    assert_eq!(DateTime::now_utc().time_zone_name(), None);
    let file_time = DateTime::from_system_time(SystemTime::now()).expect("in range");
    assert_eq!(file_time.time_zone_name(), None);
}
