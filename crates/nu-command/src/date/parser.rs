//! Reading a time zone given as an offset (`+05:30`), `local`, or an IANA name.

use jiff::tz::{TimeZone, TimeZoneDatabase};
use nu_protocol::{DateParseError, DateTime, parse_zone_offset, time_zone_named};
use std::sync::LazyLock;

/// The IANA time zone names in jiff's bundled database, sorted, for completions and
/// `date list-timezone`. Command signatures build this list at startup, so it comes from the
/// copy compiled into nushell rather than a walk of the system's zoneinfo directory, and every
/// host lists the same names. Lookups still prefer the system's data; see [`time_zone_named`].
pub(crate) static TIME_ZONE_NAMES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut names: Vec<&'static str> = TimeZoneDatabase::bundled()
        .available()
        .map(|name| &*name.as_str().to_owned().leak())
        .collect();
    // `posixrules` is a rules file and `Factory` a placeholder; neither was listed before.
    names.retain(|name| !matches!(*name, "posixrules" | "Factory"));
    names.sort_unstable();
    names.dedup();
    names
});

/// The time zone `s` names: an offset such as `+05:30` (a fixed zone), `local` (the system time
/// zone), or an IANA name in any case.
pub(crate) fn time_zone_from_text(s: &str) -> Result<TimeZone, DateParseError> {
    match parse_zone_offset(s) {
        Ok(offset) => Ok(TimeZone::fixed(offset)),
        Err(DateParseError::Invalid) if s.eq_ignore_ascii_case("local") => Ok(TimeZone::system()),
        // The name is trimmed for the newline that ends `/etc/timezone`.
        Err(DateParseError::Invalid) => time_zone_named(s.trim()).ok_or(DateParseError::Invalid),
        Err(e) => Err(e),
    }
}

/// `date` shown in the time zone `s` names, as [`time_zone_from_text`] reads it. An IANA name
/// stays with the date; an offset, `local` and `utc` give the date at the zone's offset in effect
/// at `date`.
pub fn datetime_in_timezone(date: DateTime, s: &str) -> Result<DateTime, DateParseError> {
    let time_zone = time_zone_from_text(s)?;
    let keyword = ["local", "utc"]
        .iter()
        .any(|keyword| s.trim().eq_ignore_ascii_case(keyword));
    Ok(if keyword {
        date.to_time_zone(&time_zone)
    } else {
        date.with_time_zone(&time_zone)
    })
}
