//! Reads a date or date-time written in one of the layouts people commonly use, for
//! `into datetime` and `detect type` when no format is given.
//!
//! jiff's strptime reads the fields. This module holds the layouts and the order to try them in,
//! rewrites that turn spelling variants into those layouts, and the rules for filling in what a
//! string leaves out: missing parts come from today, as in python-dateutil. With the `os`
//! feature, strings with relative words (`tomorrow 10am`, `3 days ago`, `next friday`) go to
//! parse_datetime, which reads GNU `date -d` syntax.

use fancy_regex::Regex;
use jiff::{
    Timestamp,
    civil::{self, Weekday},
    fmt::strtime::{BrokenDownTime, Meridiem},
    tz::{Offset, TimeZone},
};
use nu_protocol::DateTime;
use std::{borrow::Cow, cell::LazyCell, sync::LazyLock};

/// Date layouts, tried in order as a prefix of the input. Two-digit years come before four-digit
/// ones so `04/18/25` and `18 Apr 25` are 2025 (jiff's `%Y` also reads two digits, as the year
/// 25), and month-first comes before day-first so `01/02/2025` is January 2; the day-first
/// reading is used when month-first doesn't make a date (`18/04/2025`). Month names are rewritten
/// to three letters first, so `%b` reads them all.
const DATES: &[&str] = &[
    "%m/%d/%y",
    "%d/%m/%y",
    "%m/%d/%Y",
    "%d/%m/%Y", //
    "%m-%d-%y",
    "%d-%m-%y",
    "%m-%d-%Y",
    "%d-%m-%Y", //
    "%m.%d.%y",
    "%d.%m.%y",
    "%m.%d.%Y",
    "%d.%m.%Y", //
    "%Y-%m-%d",
    "%Y/%m/%d",
    "%Y.%m.%d",
    "%G-W%V-%u",
    "%GW%V%u", //
    "%m%d%y",
    "%d%m%y",
    "%y%m%d", //
    "%d-%b-%y",
    "%d-%b-%Y",
    "%Y-%b-%d",
    "%b-%d-%y",
    "%b-%d-%Y",
    "%d%b%y",
    "%d%b%Y", //
    "%d %b %y",
    "%d %b %Y",
    "%d %b",
    "%b %d, %y",
    "%b %d, %Y",
    "%b %d %y",
    "%b %d %Y",
    "%b %d",
    "%b", //
    "%Y %b %d",
    "%Y %b", //
    "%m-%d",
    "%m/%d",
    "%Y-%m",
    "%Y-%j",
    "%Y",
];

/// A month name and a year (`Apr 2025`), read before the other layouts: `%b %d %Y` would take it
/// as April 20 of the year 25.
const MONTH_YEAR: &str = "%b %Y";

/// Time layouts after a date, or alone (all but the last [`AFTER_DATE_ONLY`]). A layout counts
/// only when the rest of the string is an offset or nothing, so `4:04 PM` falls through `%H:%M`
/// to `%I:%M %p`. A space in a jiff layout also matches no space, so `%I:%M %p` reads `4:04PM`;
/// `%I%p` is still needed because [`prefix`] wants the separator right after the digits.
const TIMES: &[&str] = &[
    "%H:%M:%S%.f",
    "%H:%M",
    "%I:%M:%S%.f %p",
    "%I:%M %p",
    "%I %p",
    "%I%p",
    "%H%M%S",
    "%H%M",
    "%H",
];

/// The layouts at the end of [`TIMES`] that are tried only after a date: alone they would read
/// bare numbers (`1230`) as times.
const AFTER_DATE_ONLY: usize = 3;

/// Layouts read as the whole string: the year comes after the time (`date`, ctime, git log), or
/// the string starts with a literal.
const WHOLE: &[&str] = &[
    "%b %e %H:%M:%S%.f %Y %z",
    "%b %e %H:%M:%S%.f %Y %:z",
    "%b %e %I:%M:%S%.f %p %Y",
    "%b %e %H:%M:%S%.f %y",
    "%b %e %H:%M:%S%.f %Y",
    "%b %e %H:%M:%S%.f",
    "%d/%b/%Y:%H:%M:%S %z",
    "@%s",
];

/// Offsets after a time. `%Q` (an IANA name such as `America/New_York`) is tried only on text
/// with a `/`, since it would also read `am`.
const ZONES: &[&str] = &["%:z", "%z", "%Q"];

/// Rewrites from spelling variants to the layouts above, applied in order.
static REWRITES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        // one space between tokens
        (r"\s+", " "),
        (" ,", ","),
        // a zone name in parentheses, as in RFC 2822 comments: read like a bare zone name
        (r" ?\(([A-Z]{1,5})\)$", " $1"),
        // a.m. / p.m.
        (r"(?i)([\d ])([ap])\.?m\.?(\s|$)", "$1${2}M$3"),
        // 18th, 1st
        (r"(?i)(\d)(st|nd|rd|th)\b", "$1"),
        // 18 of April
        (r"(?i)\bof ", ""),
        // month names to three letters, with or without a dot: `Apr.`, `Sept.`
        (
            r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)(uary|ruary|ch|il|e|y|ust|t|tember|ober|ember)?(?:\.|\b)",
            "$1",
        ),
        // fraction digits past nanoseconds
        (r"(\.\d{9})\d+", "$1"),
        // '96
        (r"'(\d\d)\b", "$1"),
        // 2003 09 25, 09 25 2003; not 12 25 10:00, where the third number is the hour. This
        // rule, the next one and the basic-time rule match the next character instead of looking
        // ahead, because fancy_regex runs a pattern with a lookaround in its slower backtracking
        // engine.
        (r"^(\d{1,4}) (\d{1,2}) (\d{1,4})( |$)", "$1/$2/$3$4"),
        // 12 25, 12 25 10:00
        (r"^(\d{1,2}) (\d{1,2})( \d{1,2}:|$)", "$1/$2$3"),
        // lowercase ISO 8601 separator
        (r"(\d)t(\d)", "${1}T$2"),
        // T04:04:32
        (r"^T(\d)", "$1"),
        // basic time after an extended date: 2025-04-18T040432, 2025-04-18T040432Z
        (r"([T ])(\d\d)(\d\d)(\d\d)(\D|$)", "$1$2:$3:$4$5"),
        // comma fraction: 04:04:32,5
        (r"(:\d\d),(\d)", "$1.$2"),
        // empty fraction: 04:04:32.
        (r"(:\d\d)[.,]( |$|[+-]|[A-Za-z])", "$1$2"),
        // zero offset by name
        (r"(?i)(\d) ?(UTC|GMT|Z)$", "$1+00:00"),
        // ctime with a zero offset: ... 04:04:32 UTC 2025
        (r"(?i) (UTC|GMT)( \d{4})$", "$2 +00:00"),
        // +1:00, +01:0, +05, 10:00 +05
        (r"([+-])(\d):(\d\d)$", "${1}0$2:$3"),
        (r"([+-]\d\d):(\d)$", "$1:${2}0"),
        (r"(:\d\d(?:\.\d+)?) ?([+-]\d\d)$", "$1$2:00"),
    ]
    .into_iter()
    .map(|(pattern, to)| {
        let re = Regex::new(pattern).expect("date rewrite pattern should be valid");
        (re, to)
    })
    .collect()
});

/// A zone name at the end (`CET`, `CDT`, or ctime's `CDT 2025`), applied after [`REWRITES`].
/// [`normalize`] drops it, so the time is read like one without an offset, unless it's a month
/// name.
static ZONE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r" ([A-Z]{3,5})( \d{4})?$").expect("zone name pattern should be valid")
});

/// The month names the month rewrite in [`REWRITES`] shortens to.
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

static WEEKDAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(mon(day)?|tue(s|sday)?|wed(nesday)?|thu(rs|rsday)?|fri(day)?|sat(urday)?",
        r"|sun(day)?)\b\.?,? ?",
    ))
    .expect("weekday pattern should be valid")
});

/// GNU relative items, `@epoch` and `TZ="..."`: the only strings parse_datetime gets. That keeps
/// it away from what GNU reads differently: bare numbers (`2003` is 20:03 there), single
/// letters (military zones: `10h` is +08:00) and `03 25 Sep` (September 25 at 03:00).
#[cfg(feature = "os")]
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^@|^TZ=|\b(now|today|tomorrow|yesterday|ago|next|last|this|fortnights?|years?",
        r"|months?|weeks?|days?|hours?|minutes?|mins?|seconds?|secs?",
        r"|(mon|tue|wed|thu|fri|sat|sun)[a-z]*)\b",
    ))
    .expect("relative date pattern should be valid")
});

/// Hours, minutes or seconds in a relative date (`3 hours ago`), or a timestamp (`@1744972472`):
/// time counted from an instant, not read off a wall clock.
#[cfg(feature = "os")]
static ELAPSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^@|\b(hours?|minutes?|mins?|seconds?|secs?)\b")
        .expect("elapsed time pattern should be valid")
});

/// Read `input` as a date-time, with a date or time that has no offset in `zone` (local time
/// for `None`), and today's date taken in that zone. A string with an offset keeps it.
pub(crate) fn parse_date_text(input: &str, zone: Option<&TimeZone>) -> Option<DateTime> {
    let input = input.trim();
    if may_be_rfc2822(input)
        && let Ok(zoned) = jiff::fmt::rfc2822::parse(input)
    {
        return Some(DateTime::from_zoned(&zoned));
    }
    let (text, weekday) = normalize(input);
    if text.is_empty() {
        return weekday.and_then(|weekday| build(None, None, None, Some(weekday), zone));
    }
    if is_number(&text) {
        return None;
    }
    if let Some(date) = read_layouts(&text, weekday, zone) {
        return Some(date);
    }
    // RFC 9557, which keeps the zone: 2025-04-18T04:04:32-05:00[America/Chicago]
    if input.ends_with(']') {
        return DateTime::parse_rfc9557(input).ok();
    }
    parse_relative(input, zone)
}

/// Reads `input` with the GNU `date` grammar if it has a relative word, `@` or `TZ=`, so a lone
/// zone letter or number (`x`, `12`) isn't read as one. With a `zone`, the times of day in it
/// (`tomorrow 10am`) are read there, through a GNU `TZ="..."` rule put in front, unless `input`
/// starts with its own rule.
#[cfg(feature = "os")]
pub(crate) fn parse_relative(input: &str, zone: Option<&TimeZone>) -> Option<DateTime> {
    if !RELATIVE.is_match(input).unwrap_or(false) {
        return None;
    }
    // parse_datetime reads the system zone, DST rules included, without a rule.
    let Some(zone) = zone.filter(|zone| !input.starts_with("TZ=") && **zone != TimeZone::system())
    else {
        return parse_gnu_date(input);
    };
    // parse_datetime looks the name up in its own copy of jiff, which reads a name it doesn't
    // have as UTC, and on Unix has only the system's zoneinfo. Its reading counts only when the
    // offset matches `zone`'s.
    if let Some(name) = zone.iana_name()
        && let Some(date) = parse_gnu_date(&format!("TZ=\"{name}\" {input}"))
        && zone.to_offset(date.timestamp()) == date.offset()
    {
        return Some(date);
    }
    // Otherwise the rule is the offset `zone` has now. A POSIX rule counts west of UTC as
    // positive, so `+08:00` is `UTC-8`.
    let parse_at = |offset: Offset| {
        let seconds = offset.seconds();
        let west = if seconds > 0 { '-' } else { '+' };
        let seconds = seconds.unsigned_abs();
        let rule = format!(
            "UTC{west}{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        );
        parse_gnu_date(&format!("TZ=\"{rule}\" {input}"))
    };
    let offset = zone.to_offset(Timestamp::now());
    let date = parse_at(offset)?;
    // The rule has no DST, so a date in a period with another offset comes back at today's. Its
    // wall clock is placed in `zone`, as GNU places it in a zone with DST. A reading at another
    // offset (the text's own, or `@`'s) and hours, minutes or seconds count from an instant,
    // which stays.
    let placed = date.wall_clock_in(zone)?;
    if placed.timestamp() == date.timestamp()
        || date.offset() != offset
        || ELAPSED.is_match(input).unwrap_or(false)
    {
        return Some(date);
    }
    // An offset in the text can match the rule's. It stays when the rule's offset moves, and the
    // rule's own doesn't.
    let shift = if offset.seconds() > 0 { -3600 } else { 3600 };
    let other = Offset::from_seconds(offset.seconds() + shift).ok()?;
    match parse_at(other) {
        Some(again) if again.offset() != other => Some(date),
        _ => Some(placed),
    }
}

/// Reads `input` with the GNU `date` grammar (`tomorrow 10am`, `3 days ago`, `@1744972472`).
#[cfg(feature = "os")]
pub(crate) fn parse_gnu_date(input: &str) -> Option<DateTime> {
    // parse_datetime returns jiff 0.2's `Zoned`, so its parts cross over, not the type.
    let zoned = parse_datetime::parse_datetime(input).ok()?.into_zoned()?;
    let timestamp = zoned.timestamp();
    DateTime::from_unix_seconds(
        timestamp.as_second(),
        timestamp.subsec_nanosecond(),
        Offset::from_seconds(zoned.offset().seconds()).ok()?,
    )
}

/// Relative dates are read by parse_datetime, which nu-command depends on only with the `os`
/// feature.
#[cfg(not(feature = "os"))]
pub(crate) fn parse_relative(_input: &str, _zone: Option<&TimeZone>) -> Option<DateTime> {
    None
}

/// Relative dates are read by parse_datetime, which nu-command depends on only with the `os`
/// feature.
#[cfg(not(feature = "os"))]
pub(crate) fn parse_gnu_date(_input: &str) -> Option<DateTime> {
    None
}

/// Whether `input` can be RFC 2822 (`Fri, 18 Apr 2025 04:04:32 +0530`): after an optional
/// weekday and comma, a one- or two-digit day and a space, and a time somewhere. Most strings
/// aren't, and skipping them saves building jiff's parse error.
fn may_be_rfc2822(input: &str) -> bool {
    let date = input
        .split_once(',')
        .map_or(input, |(_, date)| date)
        .trim_start();
    let day = date.bytes().take_while(u8::is_ascii_digit).count();
    (1..=2).contains(&day)
        && date
            .as_bytes()
            .get(day)
            .is_some_and(u8::is_ascii_whitespace)
        && input.contains(':')
}

/// A signed number, a decimal, or one or two digits stays a number, so `into datetime` can read
/// an integer as a timestamp. Unsigned integers of three or more digits can be years
/// (`2003`) or compact dates (`20250418`).
fn is_number(text: &str) -> bool {
    let unsigned = text.trim_start_matches(['+', '-']);
    let (whole, fraction) = unsigned.split_once(['.', ',']).unwrap_or((unsigned, ""));
    let digits = |part: &str| part.bytes().all(|c| c.is_ascii_digit() || c == b',');
    !unsigned.is_empty()
        && digits(whole)
        && digits(fraction)
        && (unsigned.len() < text.len() || unsigned.len() != whole.len() || whole.len() <= 2)
}

/// The weekday a three-letter English abbreviation names, in any case.
fn weekday_from_abbreviation(abbreviation: &str) -> Option<Weekday> {
    Some(match abbreviation.to_ascii_lowercase().as_str() {
        "mon" => Weekday::Monday,
        "tue" => Weekday::Tuesday,
        "wed" => Weekday::Wednesday,
        "thu" => Weekday::Thursday,
        "fri" => Weekday::Friday,
        "sat" => Weekday::Saturday,
        "sun" => Weekday::Sunday,
        _ => return None,
    })
}

/// Trim, rewrite spelling variants, and take off a leading weekday name (returned separately).
fn normalize(input: &str) -> (String, Option<Weekday>) {
    let trimmed = input.trim_matches(['\'', '"']);
    let mut text = expand_basic(trimmed).unwrap_or_else(|| trimmed.to_string());
    for (re, to) in REWRITES.iter() {
        if let Ok(Cow::Owned(rewritten)) = re.try_replacen(&text, 0, *to) {
            text = rewritten;
        }
    }
    if let Ok(Some(caps)) = ZONE_NAME.captures(&text)
        && let (Some(found), Some(name)) = (caps.get(0), caps.get(1))
        && !MONTHS
            .iter()
            .any(|month| name.as_str().eq_ignore_ascii_case(month))
    {
        let year = caps.get(2).map_or("", |year| year.as_str()).to_string();
        text.replace_range(found.range(), &year);
    }
    let mut weekday = None;
    if let Ok(Some(found)) = WEEKDAY.find(&text) {
        weekday = found.as_str().get(..3).and_then(weekday_from_abbreviation);
        text = text
            .get(found.end()..)
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    (text, weekday)
}

/// ISO 8601 basic format to extended: `20250418` to `2025-04-18`, `20250418T0404` and
/// `202504180404` to `2025-04-18T04:04`.
fn expand_basic(text: &str) -> Option<String> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let after = text.get(digits..)?;
    let joined_time = (digits == 12 || digits == 14)
        && (after.is_empty() || after.starts_with(['.', ',', '+', '-', 'Z', 'z']));
    if digits != 8 && !joined_time {
        return None;
    }
    let mut out = format!("{}-{}-{}", text.get(..4)?, text.get(4..6)?, text.get(6..8)?);
    let rest = text.get(8..)?;
    let Some(time) = rest
        .strip_prefix(['T', 't'])
        .or(joined_time.then_some(rest))
    else {
        out.push_str(rest);
        return Some(out);
    };
    let n = time.bytes().take_while(u8::is_ascii_digit).count();
    out.push('T');
    match n {
        // 20080227T21:26:01 already has an extended time
        2 if time.get(2..)?.starts_with(':') => out.push_str(time.get(..2)?),
        2 => {
            out.push_str(time.get(..2)?);
            out.push_str(":00");
        }
        4 | 6 => {
            let pairs: Vec<&str> = (0..n)
                .step_by(2)
                .filter_map(|i| time.get(i..i + 2))
                .collect();
            out.push_str(&pairs.join(":"));
        }
        _ => out.push_str(time.get(..n)?),
    }
    out.push_str(time.get(n..)?);
    Some(out)
}

/// `layout` as a prefix of `text`: the fields and the text after them.
///
/// A layout whose start can't match is skipped before jiff sees it, because a failed jiff parse
/// builds an error value and most strings fail most layouts: a month name needs a letter, a
/// number needs its digits (three or four for a year, one or two otherwise) followed by the
/// layout's separator, numbers run together (`%m%d%y`, `%H%M`) need two digits each, and every
/// separator in the layout has to be somewhere in the text.
fn prefix<'a>(layout: &str, text: &'a str) -> Option<(BrokenDownTime, &'a str)> {
    let lead = text.bytes().take_while(u8::is_ascii_digit).count();
    let spec = layout.as_bytes().get(1).copied();
    let sep = layout.as_bytes().get(2).copied().filter(|c| *c != b'%');
    let fields_run_together = layout.as_bytes().get(2) == Some(&b'%');
    match spec {
        Some(b'b') if lead > 0 => return None,
        // numbers run together take two digits each: jiff also reads one, so `11111` would be
        // 2001-11-11 and `2025-04-18T123` would be 12:03
        Some(_)
            if fields_run_together
                && layout.bytes().all(|c| c == b'%' || b"mdyHMS".contains(&c))
                && lead != layout.len() =>
        {
            return None;
        }
        Some(b'Y' | b'G') if !fields_run_together && !(3..=4).contains(&lead) => return None,
        Some(b'm' | b'd' | b'y' | b'H' | b'I')
            if !fields_run_together && !(1..=2).contains(&lead) =>
        {
            return None;
        }
        _ => {}
    }
    if !layout.starts_with('%') && !text.starts_with(layout.get(..1)?) {
        return None;
    }
    if let Some(sep) = sep.filter(|_| layout.starts_with('%') && lead > 0)
        && text.len() > lead
        && text.as_bytes().get(lead) != Some(&sep)
    {
        return None;
    }
    let bytes = layout.as_bytes();
    let mut i = 0;
    while let Some(&c) = bytes.get(i) {
        if c == b'%' {
            i += if bytes.get(i + 1) == Some(&b'.') {
                3
            } else {
                2
            };
            continue;
        }
        if !c.is_ascii_alphanumeric() && c != b' ' && !text.as_bytes().contains(&c) {
            return None;
        }
        i += 1;
    }
    let (fields, end) = BrokenDownTime::parse_prefix(layout, text).ok()?;
    Some((fields, text.get(end..)?))
}

/// The time and offset in `rest`, after a date (`T`, a space or a comma first) or alone.
/// After a date, an empty `rest` is a date alone.
fn time_and_zone(
    rest: &str,
    after_date: bool,
) -> Option<(Option<BrokenDownTime>, Option<BrokenDownTime>)> {
    if rest.is_empty() {
        return after_date.then_some((None, None));
    }
    let rest = match rest.strip_prefix(['T', ' ', ',']) {
        Some(rest) => rest.trim_start(),
        None if after_date => return None,
        None => rest,
    };
    let times = if after_date {
        TIMES
    } else {
        TIMES.get(..TIMES.len() - AFTER_DATE_ONLY)?
    };
    times.iter().find_map(|layout| {
        let (time, after) = prefix(layout, rest)?;
        let after = after.trim_start();
        if after.is_empty() {
            return Some((Some(time), None));
        }
        let zones = if after.contains('/') {
            ZONES
        } else {
            ZONES.get(..2)?
        };
        let (zone, _) = zones
            .iter()
            .find_map(|z| prefix(z, after).filter(|(_, left)| left.is_empty()))?;
        Some((Some(time), Some(zone)))
    })
}

/// The first reading of `text` in layout order that makes a valid date-time. A reading that
/// doesn't (`2025-02-30`, or `18/04/2025` month-first) falls through to the next layout.
/// `default_zone` is passed to [`build`].
fn read_layouts(
    text: &str,
    weekday: Option<Weekday>,
    default_zone: Option<&TimeZone>,
) -> Option<DateTime> {
    let whole = |layout: &str| {
        prefix(layout, text)
            .filter(|(_, rest)| rest.is_empty())
            .map(|(fields, _)| fields)
    };
    let month_year = text.split_once(' ').is_some_and(|(month, year)| {
        month
            .trim_end_matches([',', '.'])
            .bytes()
            .all(|c| c.is_ascii_alphabetic())
            && (3..=4).contains(&year.len())
            && year.bytes().all(|c| c.is_ascii_digit())
    });
    if month_year
        && let Some(date) =
            whole(MONTH_YEAR).and_then(|f| build(Some(&f), None, None, weekday, default_zone))
    {
        return Some(date);
    }
    for layout in WHOLE {
        if let Some(fields) = whole(layout) {
            let zone = fields.offset().is_some().then_some(&fields);
            if let Some(date) = build(Some(&fields), Some(&fields), zone, weekday, default_zone) {
                return Some(date);
            }
        }
    }
    for layout in DATES {
        let Some((date, rest)) = prefix(layout, text) else {
            continue;
        };
        let Some((time, zone)) = time_and_zone(rest, true) else {
            continue;
        };
        if let Some(date) = build(
            Some(&date),
            time.as_ref(),
            zone.as_ref(),
            weekday,
            default_zone,
        ) {
            return Some(date);
        }
    }
    let (time, zone) = time_and_zone(text, false)?;
    build(None, time.as_ref(), zone.as_ref(), weekday, default_zone)
}

/// Fill what the string left out from today, move to `weekday` when there's no day, and apply
/// the offset, the IANA zone, or else `default_zone` (local time for `None`), which is also the
/// zone "today" is taken in.
fn build(
    date: Option<&BrokenDownTime>,
    time: Option<&BrokenDownTime>,
    zone: Option<&BrokenDownTime>,
    weekday: Option<Weekday>,
    default_zone: Option<&TimeZone>,
) -> Option<DateTime> {
    if let Some(timestamp) = date.and_then(|d| d.timestamp()) {
        return DateTime::from_unix_seconds(timestamp.as_second(), 0, Offset::UTC);
    }
    // read the clock only when the string leaves out part of the date
    let today = LazyCell::new(|| match default_zone {
        Some(default_zone) => Timestamp::now()
            .to_zoned_datetime(default_zone.clone())
            .date(),
        None => jiff::ZonedDateTime::now().date(),
    });
    let mut day_date = match date {
        Some(d) if d.iso_week().is_some() || d.day_of_year().is_some() => d.to_date().ok()?,
        _ => {
            let year = date.and_then(|d| d.year()).unwrap_or_else(|| today.year());
            let month = date
                .and_then(|d| d.month())
                .unwrap_or_else(|| today.month());
            let day = match date.and_then(|d| d.day()) {
                Some(day) => day,
                // today's day, kept within the month: `Feb 2025` on the 30th is February 28
                None => today
                    .day()
                    .min(civil::Date::new(year, month, 1).ok()?.days_in_month()),
            };
            civil::Date::new(year, month, day).ok()?
        }
    };
    // A week date or an ordinal date fixes the day too, without setting `day`.
    let has_day = date
        .is_some_and(|d| d.day().is_some() || d.iso_week().is_some() || d.day_of_year().is_some());
    if let (Some(weekday), false) = (weekday, has_day) {
        let ahead =
            (7 + weekday.to_monday_zero_offset() - day_date.weekday().to_monday_zero_offset()) % 7;
        day_date = day_date
            .checked_add(jiff::Span::new().days(i64::from(ahead)))
            .ok()?;
    }
    let field = |get: fn(&BrokenDownTime) -> Option<i8>| time.and_then(get).unwrap_or(0);
    let mut hour = field(BrokenDownTime::hour);
    match time.and_then(|t| t.meridiem()) {
        Some(Meridiem::PM) if hour < 12 => hour += 12,
        Some(Meridiem::AM) if hour == 12 => hour = 0,
        _ => {}
    }
    let (minute, second) = (field(BrokenDownTime::minute), field(BrokenDownTime::second));
    let nanosecond = time.and_then(|t| t.subsec_nanosecond()).unwrap_or(0);
    let civil = day_date.to_datetime(civil::Time::new(hour, minute, second, nanosecond).ok()?);
    // In a time zone, a time the clock repeats at a DST change reads as the earlier one, and a
    // time it skips moves forward by the jump (02:30 on the spring-forward day reads as 03:30).
    if let Some(name) = zone.and_then(|z| z.iana_time_zone()) {
        let zone = nu_protocol::time_zone_named(name)?;
        return DateTime::from_civil_in(civil, &zone);
    }
    match zone.and_then(|z| z.offset()) {
        // an offset of a day or more isn't one nushell reads
        Some(offset) if offset.seconds().unsigned_abs() < 86_400 => {
            DateTime::from_civil(civil, offset)
        }
        Some(_) => None,
        None => match default_zone {
            Some(default_zone) => DateTime::from_civil_in(civil, default_zone),
            None => DateTime::from_civil_local(civil),
        },
    }
}

/// A row of `into datetime --formats`: one of the layouts above, or another form
/// [`parse_date_text`] reads.
pub(crate) struct FormatRow {
    pub(crate) kind: &'static str,
    pub(crate) format: &'static str,
    pub(crate) example: String,
    pub(crate) description: &'static str,
}

/// Forms read by something other than the layouts, as kind, name, example and description.
type Form = (&'static str, &'static str, &'static str, &'static str);

/// Standards, listed before the layouts.
const STANDARD_FORMS: &[Form] = &[
    (
        "standard",
        "RFC 3339",
        "2025-04-18T16:04:32.5+05:30",
        "ISO 8601 date and time with an offset.",
    ),
    (
        "standard",
        "RFC 2822",
        "Fri, 18 Apr 2025 16:04:32 +0530",
        "Email and HTTP dates. GMT and US zone names such as PDT read as their offsets.",
    ),
    (
        "standard",
        "RFC 9557",
        "2025-04-18T16:04:32.5+05:30[Asia/Kolkata]",
        "RFC 3339 with an IANA time zone in brackets. The offset can be left out.",
    ),
    (
        "standard",
        "ISO 8601 basic",
        "20250418T160432+0530",
        "Digits run together: 20250418, 20250418T1604, 202504181604.",
    ),
];

/// Spelling variants that [`REWRITES`], [`ZONE_NAME`] and [`WEEKDAY`] turn into the layouts.
const VARIANT_FORMS: &[Form] = &[
    (
        "variant",
        "month names",
        "April 18, 2025",
        "Full or three letters, any case, with or without a dot: Sept. 18.",
    ),
    (
        "variant",
        "ordinals",
        "18th of April 2025",
        "st, nd, rd or th after a day, and of, are dropped.",
    ),
    (
        "variant",
        "weekday",
        "Friday, April 18, 2025",
        "A weekday before the date is dropped. With no day (Friday, Fri 4 PM) it picks that \
         weekday, today or later.",
    ),
    (
        "variant",
        "a.m. and p.m.",
        "4:04 p.m.",
        "Also am, pm, AM and PM, with or without a space.",
    ),
    (
        "variant",
        "spaced numbers",
        "2025 04 18",
        "Spaces between numbers read as slashes: 04 18 2025.",
    ),
    (
        "variant",
        "UTC, GMT and Z",
        "2025-04-18 16:04:32 UTC",
        "Read as +00:00.",
    ),
    (
        "variant",
        "zone names",
        "2025-04-18 16:04:32 CDT",
        "Any other zone abbreviation at the end is dropped, and the time read as one without an offset.",
    ),
];

/// What [`parse_relative`] reads.
#[cfg(feature = "os")]
const RELATIVE_FORMS: &[Form] = &[
    (
        "relative",
        "relative words",
        "tomorrow 10am",
        "GNU date -d words: now, yesterday, 3 days ago, next friday, last month.",
    ),
    (
        "relative",
        "TZ=",
        "TZ=\"Asia/Kolkata\" 2025-04-18 16:04",
        "Reads the rest in that time zone.",
    ),
];

#[cfg(not(feature = "os"))]
const RELATIVE_FORMS: &[Form] = &[];

/// What `into datetime --formats` says about a layout, past its kind and example.
const NOTES: &[(&str, &str)] = &[
    ("%b %e %H:%M:%S%.f %Y %z", "git log, after the weekday."),
    ("%b %e %H:%M:%S%.f %Y", "ctime, after the weekday."),
    (
        "%d/%b/%Y:%H:%M:%S %z",
        "Web server access logs, without the brackets.",
    ),
    ("@%s", "Seconds since 1970-01-01 UTC."),
    (
        "%y%m%d",
        "Only when the first two digits can't be a month or a day: 250418 is 2018-04-25.",
    ),
    ("%G-W%V-%u", "ISO 8601 week date."),
    ("%GW%V%u", "ISO 8601 week date."),
    ("%Y-%j", "Day of the year."),
    (
        "%H:%M:%S%.f",
        "The fraction is optional, up to nanoseconds.",
    ),
    ("%Q", "An IANA time zone name."),
];

/// Examples for layouts that an earlier layout reads differently when written from [`sample`].
const EXAMPLES: &[(&str, &str)] = &[("%y%m%d", "990418")];

/// The zone the `%Q` example names. jiff writes `%Q` as an offset for [`sample`], which has
/// no zone name.
const SAMPLE_ZONE: &str = "Asia/Kolkata";

/// The date-time the layout examples show: Friday 2025-04-18 16:04:32.5 at +05:30. The day is
/// past 12, so a day-first example isn't read month-first.
fn sample() -> Option<jiff::ZonedDateTime> {
    let offset = jiff::tz::Offset::from_seconds(5 * 3600 + 30 * 60).ok()?;
    jiff::civil::DateTime::new(2025, 4, 18, 16, 4, 32, 500_000_000)
        .ok()?
        .to_zoned_datetime(jiff::tz::TimeZone::fixed(offset))
        .ok()
}

/// The layouts in the order [`read_layouts`] tries them, each with its kind and the layout its
/// example is written in: a time that needs a date gets one, and a zone gets a date and a time.
fn listed_layouts() -> impl Iterator<Item = (&'static str, &'static str, String)> {
    let alone = TIMES.len() - AFTER_DATE_ONLY;
    let month_year = std::iter::once(("date", MONTH_YEAR, MONTH_YEAR.to_string()));
    let whole = WHOLE.iter().map(|l| ("datetime", *l, l.to_string()));
    let dates = DATES.iter().map(|l| ("date", *l, l.to_string()));
    let times = TIMES.iter().enumerate().map(move |(i, l)| {
        let context = if i < alone {
            l.to_string()
        } else {
            format!("%Y-%m-%d {l}")
        };
        ("time", *l, context)
    });
    let zones = ZONES
        .iter()
        .map(|l| ("zone", *l, format!("%Y-%m-%d %H:%M:%S%.f {l}")));
    month_year
        .chain(whole)
        .chain(dates)
        .chain(times)
        .chain(zones)
}

/// `layout`'s example: [`sample`] written in `context`.
fn layout_example(layout: &str, context: &str, sample: Option<&jiff::ZonedDateTime>) -> String {
    if let Some((_, example)) = EXAMPLES.iter().find(|(l, _)| *l == layout) {
        return example.to_string();
    }
    let context = context.replace("%Q", SAMPLE_ZONE);
    sample
        .and_then(|sample| jiff::fmt::strtime::format(&context, sample).ok())
        .unwrap_or_default()
}

/// `layout`'s description in `into datetime --formats`.
fn layout_note(kind: &str, layout: &'static str) -> &'static str {
    if let Some((_, note)) = NOTES.iter().find(|(l, _)| *l == layout) {
        note
    } else if kind == "date" && layout.starts_with("%d") && layout.contains("%m") {
        // each day-first numeric layout comes after its month-first twin in DATES
        "Day first, when month first isn't a date."
    } else if kind == "time"
        && TIMES
            .get(TIMES.len() - AFTER_DATE_ONLY..)
            .is_some_and(|after_date| after_date.contains(&layout))
    {
        "Only after a date."
    } else {
        ""
    }
}

/// Everything [`parse_date_text`] reads, for `into datetime --formats`: the standards, the
/// layouts in the order they're tried, then the spelling variants and relative forms.
pub(crate) fn format_rows() -> Vec<FormatRow> {
    let form = |&(kind, format, example, description): &Form| FormatRow {
        kind,
        format,
        example: example.to_string(),
        description,
    };
    let sample = sample();
    let layouts = listed_layouts().map(|(kind, layout, context)| FormatRow {
        kind,
        format: layout,
        example: layout_example(layout, &context, sample.as_ref()),
        description: layout_note(kind, layout),
    });
    STANDARD_FORMS
        .iter()
        .map(form)
        .chain(layouts)
        .chain(VARIANT_FORMS.iter().chain(RELATIVE_FORMS).map(form))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> civil::Date {
        jiff::ZonedDateTime::now().date()
    }

    /// The wall-clock reading, without the offset, which depends on the local zone.
    fn wall(input: &str) -> Option<String> {
        parse_date_text(input, None).and_then(|d| d.format("%Y-%m-%d %H:%M:%S%.f").ok())
    }

    /// The reading with its offset, for inputs that carry one.
    fn exact(input: &str) -> Option<String> {
        parse_date_text(input, None).map(|d| d.to_rfc3339())
    }

    #[test]
    fn iso_8601_shapes() {
        for (input, expected) in [
            ("2025-04-18", "2025-04-18 00:00:00"),
            ("2025-4-8", "2025-04-08 00:00:00"),
            ("2025-04-18 04:04:32", "2025-04-18 04:04:32"),
            ("2025-04-18T04", "2025-04-18 04:00:00"),
            ("2025-04-18t04:04:32,5", "2025-04-18 04:04:32.500"),
            ("2025-04-18 04:04:32.", "2025-04-18 04:04:32"),
            (
                "2025-04-18 04:04:32.1234567891",
                "2025-04-18 04:04:32.123456789",
            ),
            ("20250418", "2025-04-18 00:00:00"),
            ("20250418T040432", "2025-04-18 04:04:32"),
            ("20250418040432", "2025-04-18 04:04:32"),
            ("2025-04-18T040432", "2025-04-18 04:04:32"),
            (
                "20080227T21:26:01.123456789",
                "2008-02-27 21:26:01.123456789",
            ),
            ("2025-04-18T1230", "2025-04-18 12:30:00"),
            ("01/02/2025 1230", "2025-01-02 12:30:00"),
        ] {
            assert_eq!(wall(input).as_deref(), Some(expected), "{input}");
        }
        // a year and month take today's day, kept within the month
        assert!(wall("2025-04").is_some_and(|d| d.starts_with("2025-04-")));
        assert!(wall("Feb 2025").is_some_and(|d| d.starts_with("2025-02-")));
    }

    #[test]
    fn offsets_keep_their_minutes() {
        for (input, expected) in [
            ("2025-04-18 04:04:32 +0530", "2025-04-18T04:04:32+05:30"),
            ("2025-04-18T04:04:32-0330", "2025-04-18T04:04:32-03:30"),
            ("2022-01-01T00:00:00+01", "2022-01-01T00:00:00+01:00"),
            ("2022-01-01T00:00:00+1:00", "2022-01-01T00:00:00+01:00"),
            ("2025-04-18 04:04:32 UTC", "2025-04-18T04:04:32+00:00"),
            ("20250418T040432Z", "2025-04-18T04:04:32+00:00"),
            (
                "Fri, 18 Apr 2025 04:04:32 +0530",
                "2025-04-18T04:04:32+05:30",
            ),
            ("Fri, 18 Apr 2025 04:04:32 GMT", "2025-04-18T04:04:32+00:00"),
            ("Fri, 18 Apr 2025 04:04:32 PDT", "2025-04-18T04:04:32-07:00"),
            ("2025-04-18 10:00 +05", "2025-04-18T10:00:00+05:00"),
            ("2025-04-18 10:00 +0100 (CET)", "2025-04-18T10:00:00+01:00"),
            ("2025-04-18 10:00 (UTC)", "2025-04-18T10:00:00+00:00"),
            (
                "Fri Apr 18 04:04:32 2025 -0700",
                "2025-04-18T04:04:32-07:00",
            ),
            ("Fri Apr 18 04:04:32 UTC 2025", "2025-04-18T04:04:32+00:00"),
            ("18/Apr/2025:04:04:32 +0530", "2025-04-18T04:04:32+05:30"),
            ("@1745000000", "2025-04-18T18:13:20+00:00"),
        ] {
            assert_eq!(exact(input).as_deref(), Some(expected), "{input}");
        }
    }

    #[test]
    fn iana_zones() {
        assert_eq!(
            exact("2025-04-18T04:04:32[America/Chicago]").as_deref(),
            Some("2025-04-18T04:04:32-05:00")
        );
        assert_eq!(
            exact("2025-04-18T04:04:32-05:00[America/Chicago]").as_deref(),
            Some("2025-04-18T04:04:32-05:00")
        );
        assert_eq!(
            exact("2025-04-18 04:04:32 America/New_York").as_deref(),
            Some("2025-04-18T04:04:32-04:00")
        );
    }

    #[test]
    fn numeric_dates_read_month_first_then_day_first() {
        for (input, expected) in [
            ("04/18/2025", "2025-04-18"),
            ("18/04/2025", "2025-04-18"),
            ("01/02/2025", "2025-01-02"),
            ("04/18/25", "2025-04-18"),
            ("09-25-2003", "2003-09-25"),
            ("18.04.2025", "2025-04-18"),
            ("10.09.2003", "2003-10-09"),
            ("2025/04/18", "2025-04-18"),
            ("2025.04.18", "2025-04-18"),
            ("2003 09 25", "2003-09-25"),
            ("09 25 2003", "2003-09-25"),
            ("250418", "2018-04-25"),
            ("2025-W16-5", "2025-04-18"),
            ("2025-108", "2025-04-18"),
        ] {
            let got = wall(input);
            assert_eq!(got.as_deref().map(|s| &s[..10]), Some(expected), "{input}");
        }
    }

    #[test]
    fn weekday_before_week_date_or_day_of_year_is_dropped() {
        assert_eq!(
            wall("Monday, 2025-W16-5").as_deref(),
            Some("2025-04-18 00:00:00")
        );
        assert_eq!(
            wall("Monday, 2025-108").as_deref(),
            Some("2025-04-18 00:00:00")
        );
    }

    #[test]
    fn month_names_and_times() {
        for (input, expected) in [
            ("April 18, 2025", "2025-04-18 00:00:00"),
            ("18 Apr 2025", "2025-04-18 00:00:00"),
            ("18-Apr-2025 04:04:32.123", "2025-04-18 04:04:32.123"),
            ("2025-Apr-18", "2025-04-18 00:00:00"),
            ("13NOV2017", "2017-11-13 00:00:00"),
            ("Sept 18 2025", "2025-09-18 00:00:00"),
            ("Friday, April 18, 2025", "2025-04-18 00:00:00"),
            ("18th of April 2025", "2025-04-18 00:00:00"),
            ("April 18th, 2025", "2025-04-18 00:00:00"),
            ("Wed, July 10, '96", "1996-07-10 00:00:00"),
            ("Fri Apr 18 04:04:32 2025", "2025-04-18 04:04:32"),
            ("Fri Apr 18 04:04:32 PM CDT 2025", "2025-04-18 16:04:32"),
            ("04/18/2025 4:04 PM", "2025-04-18 16:04:00"),
            ("2025-04-18 12:00 AM", "2025-04-18 00:00:00"),
            ("16.11.1984 8:00 am", "1984-11-16 08:00:00"),
            // two-digit years after a month name
            ("18 Apr 25", "2025-04-18 00:00:00"),
            ("Apr 18 25", "2025-04-18 00:00:00"),
            ("Apr-18-25", "2025-04-18 00:00:00"),
            ("13NOV17", "2017-11-13 00:00:00"),
            ("Fri Apr 18 04:04:32 25", "2025-04-18 04:04:32"),
            // upper case, and a dot after the abbreviation
            ("18 APR 2025", "2025-04-18 00:00:00"),
            ("Apr. 18, 2025", "2025-04-18 00:00:00"),
            ("Sept. 18, 2025", "2025-09-18 00:00:00"),
            ("Dec. 25, 2025 10:00 AM", "2025-12-25 10:00:00"),
            ("2025 Dec 12", "2025-12-12 00:00:00"),
        ] {
            assert_eq!(wall(input).as_deref(), Some(expected), "{input}");
        }
    }

    #[test]
    fn missing_parts_come_from_today() {
        let today = today();
        let at = |h, m| {
            Some(
                today
                    .at(h, m, 0, 0)
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            )
        };
        assert_eq!(wall("10:36"), at(10, 36));
        assert_eq!(wall("4 PM"), at(16, 0));
        assert_eq!(wall("10:00a.m."), at(10, 0));
        assert_eq!(wall("12am"), at(0, 0));
        let friday = parse_date_text("Friday", None)
            .map(|d| d.to_civil())
            .map(|d| d.date());
        assert_eq!(friday.map(|d| d.weekday()), Some(Weekday::Friday));
        let week_later = today.checked_add(jiff::Span::new().days(7)).ok();
        assert!(friday.is_some_and(|d| d >= today && Some(d) < week_later));
        assert_eq!(wall("4:04PM"), at(16, 4));
        for (input, month, day) in [("April 18", 4, 18), ("18 Apr", 4, 18), ("18 APR", 4, 18)] {
            let date = parse_date_text(input, None)
                .map(|d| d.to_civil())
                .map(|d| d.date());
            assert_eq!(
                date.map(|d| (d.year(), d.month(), d.day())),
                Some((today.year(), month, day)),
                "{input}"
            );
        }
        assert_eq!(
            parse_date_text("12 25 10:00", None)
                .map(|d| d.to_civil())
                .map(|d| (d.month(), d.day(), d.hour())),
            Some((12, 25, 10))
        );
        // a year and month
        for (input, month) in [("2025 Dec", 12), ("2025 MAY", 5)] {
            let date = parse_date_text(input, None)
                .map(|d| d.to_civil())
                .map(|d| d.date());
            assert_eq!(
                date.map(|d| (d.year(), d.month())),
                Some((2025, month)),
                "{input}"
            );
        }
    }

    #[test]
    fn not_dates() {
        for input in [
            "",
            "12",
            "3.14",
            "10,000",
            "-0500",
            "2025-02-30",
            "2025-13-01",
            // five digits are a timestamp, not a compact date
            "11111",
            "12251",
            // a basic time needs two digits a field
            "2025-04-18T123",
            "2025-04-18T12345",
            "decimals",
            "7e-05",
            "(1 + (2 * 3))",
            // malformed input that made the previous parser (dtparse 2.0.1) panic
            "Jan-",
            "Jan-01-",
            "5h-",
            "10:00 +",
            "10:00 -03:",
            "0:0:.",
            "263660314029650025864127edc124c2",
        ] {
            assert_eq!(parse_date_text(input, None), None, "{input:?}");
        }
    }

    /// Second 60, a leap second, reads as second 59, as jiff reads it.
    #[test]
    fn leap_second_reads_as_59() {
        for input in [
            "2016-12-31T23:59:60Z",
            "2016-12-31T235960Z",
            "20161231T235960",
        ] {
            let second = parse_date_text(input, None).map(|date| date.parts().second);
            assert_eq!(second, Some(59), "{input:?}");
        }
    }

    #[test]
    fn leap_years_follow_the_gregorian_rule() {
        assert_eq!(wall("2000-02-29").as_deref(), Some("2000-02-29 00:00:00"));
        assert_eq!(wall("1900-02-29"), None);
    }

    /// `date` as a jiff time at the same offset, to write it through a layout.
    fn to_zoned(date: DateTime) -> Option<jiff::ZonedDateTime> {
        Some(date.to_zoned())
    }

    /// Each layout's example reads back as that layout: written through it again, it comes out
    /// the same. An earlier layout that reads the example differently fails this.
    #[test]
    fn listed_layout_examples_read_as_their_layout() {
        let sample = sample();
        for (kind, layout, context) in listed_layouts() {
            let example = layout_example(layout, &context, sample.as_ref());
            let read = parse_date_text(&example, None).and_then(to_zoned);
            let context = context.replace("%Q", SAMPLE_ZONE);
            let again = read
                .as_ref()
                .and_then(|date| jiff::fmt::strtime::format(&context, date).ok());
            assert_eq!(again.as_deref(), Some(example.as_str()), "{layout}");
            if kind == "zone" {
                assert_eq!(
                    read.map(|date| date.timestamp()),
                    sample.as_ref().map(|date| date.timestamp()),
                    "{layout}"
                );
            }
        }
    }

    #[test]
    fn listed_forms_are_read() {
        let forms = STANDARD_FORMS
            .iter()
            .chain(VARIANT_FORMS)
            .chain(RELATIVE_FORMS);
        for (_, name, example, _) in forms {
            assert!(
                parse_date_text(example, None).is_some(),
                "{name}: {example}"
            );
        }
    }

    #[test]
    fn notes_and_examples_name_listed_layouts() {
        let layouts: Vec<_> = listed_layouts().map(|(_, layout, _)| layout).collect();
        for (layout, _) in NOTES.iter().chain(EXAMPLES) {
            assert!(layouts.contains(layout), "{layout}");
        }
    }

    #[test]
    fn a_bare_dot_before_the_zone_is_an_empty_fraction() {
        assert_eq!(
            exact("2025-04-18T04:04:32.Z").as_deref(),
            Some("2025-04-18T04:04:32+00:00")
        );
    }

    #[cfg(feature = "os")]
    #[test]
    fn relative_dates() {
        let today = today();
        let days = |n| today.checked_add(jiff::Span::new().days(n)).ok();
        let date = |input| {
            parse_date_text(input, None)
                .map(|d| d.to_civil())
                .map(|d| d.date())
        };
        assert_eq!(date("tomorrow"), days(1));
        assert_eq!(date("3 days ago"), days(-3));
        assert_eq!(
            parse_date_text("tomorrow 10am", None)
                .map(|d| d.to_civil())
                .map(|d| (d.date(), d.hour())),
            days(1).map(|d| (d, 10))
        );
        assert_eq!(
            exact("TZ=\"Europe/Paris\" 2025-04-18 04:04").as_deref(),
            Some("2025-04-18T04:04:00+02:00")
        );
    }

    /// A zone without an IANA name goes to parse_datetime as a POSIX rule, which counts west of
    /// UTC as positive.
    #[cfg(feature = "os")]
    #[test]
    fn relative_dates_in_a_fixed_zone() {
        for seconds in [8 * 3600, 5 * 3600 + 1800, -5 * 3600, -(9 * 3600 + 1800), 0] {
            let offset = Offset::from_seconds(seconds).ok();
            let zone = offset.map(TimeZone::fixed);
            let read = zone
                .as_ref()
                .and_then(|zone| parse_relative("tomorrow 10am", Some(zone)))
                .map(|d| (d.to_civil().hour(), d.to_civil().minute(), d.offset()));
            assert_eq!(read, offset.map(|offset| (10, 0, offset)), "{seconds}");
        }
    }

    /// A zone with DST and no IANA name takes the offset of the date read, whichever half of the
    /// year today is in. A time the clock skips moves forward, one it repeats takes the earlier
    /// offset, and an instant stays.
    #[cfg(feature = "os")]
    #[test]
    fn relative_dates_in_a_zone_with_dst() {
        let zone = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").expect("rule should be valid");
        for (input, expected) in [
            ("2026-01-01 10:00 next day", "2026-01-02T10:00:00+01:00"),
            ("2026-06-01 10:00 next day", "2026-06-02T10:00:00+02:00"),
            ("2026-03-28 02:30 next day", "2026-03-29T03:30:00+02:00"),
            ("2026-10-24 02:30 next day", "2026-10-25T02:30:00+02:00"),
            (
                "2026-06-01 10:00 +05:00 next day",
                "2026-06-02T07:00:00+02:00",
            ),
            // the zone's offset in the other half of the year, which the rule has half the time
            (
                "2026-06-01 10:00 +01:00 next day",
                "2026-06-02T11:00:00+02:00",
            ),
            (
                "2026-01-01 10:00 +02:00 next day",
                "2026-01-02T09:00:00+01:00",
            ),
            ("@1782900000", "2026-07-01T12:00:00+02:00"),
        ] {
            let read = parse_relative(input, Some(&zone)).map(|d| d.to_time_zone(&zone));
            assert_eq!(
                read.map(|d| d.to_rfc3339()).as_deref(),
                Some(expected),
                "{input}"
            );
        }
        let hours_ago = |now: Timestamp| now.as_second() - 5000 * 3600;
        let before = hours_ago(Timestamp::now());
        let read = parse_relative("5000 hours ago", Some(&zone)).map(|d| d.timestamp().as_second());
        let after = hours_ago(Timestamp::now());
        assert!(
            read.is_some_and(|read| before <= read && read <= after),
            "{read:?}"
        );
    }
}
