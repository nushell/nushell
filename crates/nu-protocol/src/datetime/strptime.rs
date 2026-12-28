//! `strftime`-style reading for `into datetime --format`, `seq date --input-format` and
//! `from kdl`, on jiff's parser.
//!
//! jiff reads most specifiers the way chrono did. The ones it doesn't read take chrono's
//! meaning in ones it does before jiff sees the format: `%c` is `%a %b %e %H:%M:%S %Y`, `%x` is
//! `%m/%d/%y`, `%X` is `%H:%M:%S`, `%r` is `%I:%M:%S %p`, `%v` is `%e-%b-%Y`, `%+` is RFC 3339,
//! and nushell's own `%J` and `%Q` are `%Y%m%d` and `%H%M%S`. As with chrono, `%z`, `%:z`,
//! `%::z` and `%#z` read an offset with or without colons (`+0530`, `+05:30`, `+05`), and a
//! `Z` that ends the text reads as the offset `+00:00`. `%Z` reads an offset, or `UTC` or `GMT`
//! in any case, or one of the system time zone's abbreviations at that date and time (`CST` and
//! `CDT` in America/Chicago), as Python's `strptime` does, so `format date '%Z'` output of
//! `date now` reads back. Other zone names are an error, unless an offset specifier reads the
//! offset: then `%Z` skips the name, as chrono did, so `%z %Z` reads `+0900 JST` and
//! `date '+%F %T %z %Z'` output. `UTC` or `GMT` beside an offset other than zero is an error.
//!
//! When the entire format is `%s` followed by `%f` or `%N`, the last nine digits are the
//! fraction. A width of 1 to 9, as in `%s%3f` or `%s%3N`, sets the number of fraction digits.
//! As in `format date`, the fraction counts up from the whole second even before 1970.
//!
//! The rest is jiff's reading: second 60 is second 59, a field read twice keeps the last value,
//! `%s` wins over a date and time, two-digit years are 1969 to 2068, and `%f` reads fraction
//! digits, so `123` is 0.123 seconds. Offsets past a day are out of range, as in
//! [`DateTime::parse_rfc3339`].

use super::{DateParseError, DateTime, parse::at_most_a_day};
use jiff::{
    Timestamp, civil,
    fmt::strtime::BrokenDownTime,
    tz::{AmbiguousOffset, Offset, TimeZone},
};

/// The fields a text has in a `strftime`-style format.
#[derive(Debug)]
pub struct ParsedDate {
    fields: BrokenDownTime,
    /// Whether to subtract the fraction. jiff reads `-0` as 0 and keeps the fraction apart
    /// without a sign, so `-0.5` would lose it.
    negative_timestamp: bool,
}

impl ParsedDate {
    /// Reads all of `text` with `format`.
    pub fn parse(text: &str, format: &str) -> Result<Self, DateParseError> {
        // Without a separator, jiff's %s consumes the fraction too.
        let fraction_digits = match format.as_bytes() {
            [b'%', b's', b'%', width @ b'1'..=b'9', b'f' | b'N'] => usize::from(width - b'0'),
            b"%s%f" | b"%s%N" => 9,
            _ => 0,
        };
        if fraction_digits != 0 {
            let (seconds, fraction) = text
                .split_at_checked(text.len().saturating_sub(fraction_digits))
                .ok_or(DateParseError::Invalid)?;
            // `format date` rounds %s down, so the fraction always counts up. jiff reads
            // `-0` as 0, so keep the sign when the whole-second part is negative zero.
            let negative_timestamp = seconds
                .strip_prefix('-')
                .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b == b'0'));
            return Ok(Self {
                fields: BrokenDownTime::parse("%s.%f", format!("{seconds}.{fraction}"))?,
                negative_timestamp,
            });
        }

        if format == "%+" {
            let date = DateTime::parse_rfc3339(text)?;
            let mut fields = BrokenDownTime::from(date.to_civil());
            fields.set_offset(Some(date.offset()));
            return Ok(Self {
                fields,
                negative_timestamp: false,
            });
        }
        // jiff's `%z` reads `+0530` and its `%:::z` reads `+05:30` and `+05`; chrono read all
        // three for any of its offset specifiers.
        let has =
            |offset: &str, zone: &str| to_jiff_format(format, offset, zone, "%s").contains('\0');
        let offsets: &[&str] = if has("\0", "") {
            &["%z", "%:::z"]
        } else {
            &[""]
        };
        // `%Q` reads any zone name without looking it up.
        let zones: &[&str] = if has("", "\0") {
            &["%z", "%:::z", "%Q"]
        } else {
            &[""]
        };
        let zulu = text
            .strip_suffix(['Z', 'z'])
            .map(|rest| format!("{rest}+00:00"));
        let mut error = None;
        for offset in offsets {
            for zone in zones {
                let jiff_format = to_jiff_format(format, offset, zone, "%s");
                for text in std::iter::once(text).chain(zulu.as_deref()) {
                    let mut fields = match BrokenDownTime::parse(&jiff_format, text) {
                        Ok(fields) => fields,
                        Err(err) => {
                            error.get_or_insert(err);
                            continue;
                        }
                    };
                    if let Some(name) = fields.iana_time_zone().map(str::to_owned) {
                        let utc = ["UTC", "GMT"]
                            .iter()
                            .any(|utc| name.eq_ignore_ascii_case(utc));
                        match fields.offset() {
                            Some(offset) if utc && offset != Offset::UTC => {
                                return Err(DateParseError::Impossible);
                            }
                            Some(_) => {}
                            None if utc => fields.set_offset(Some(Offset::UTC)),
                            None => match system_abbreviation_offset(&fields, &name) {
                                Some(offset) => fields.set_offset(Some(offset)),
                                None => continue,
                            },
                        }
                        fields.set_iana_time_zone(None);
                    }
                    if let Some(offset) = fields.offset() {
                        at_most_a_day(offset)?;
                    }
                    let negative_timestamp = match fields.timestamp() {
                        Some(timestamp) if timestamp.as_second() != 0 => timestamp.as_second() < 0,
                        Some(_) if fields.subsec_nanosecond().is_some_and(|nanos| nanos != 0) => {
                            let negated = to_jiff_format(format, offset, zone, "-%s");
                            BrokenDownTime::parse(&negated, text).is_ok()
                        }
                        _ => false,
                    };
                    return Ok(Self {
                        fields,
                        negative_timestamp,
                    });
                }
            }
        }
        // jiff's reason for the first reading of `%Z`, as an offset, would mislead.
        match error {
            Some(error) if zones.len() == 1 => Err(error.into()),
            _ => Err(DateParseError::Invalid),
        }
    }

    /// The offset the text has, if any.
    pub fn offset(&self) -> Option<Offset> {
        self.fields.offset()
    }

    /// The instant, when the text has a Unix timestamp, or an offset and a date. Otherwise
    /// [`DateParseError::NotEnough`].
    pub fn to_datetime(&self) -> Result<DateTime, DateParseError> {
        let fields = &self.fields;
        let offset = fields.offset();
        if let Some(timestamp) = fields.timestamp() {
            // jiff keeps a fraction read with `%s` apart from the timestamp, without a sign.
            let nanos = fields.subsec_nanosecond().unwrap_or(0);
            let nanos = if self.negative_timestamp {
                -nanos
            } else {
                nanos
            };
            let timestamp = Timestamp::new(timestamp.as_second(), nanos)?;
            return Ok(DateTime::new(timestamp, offset.unwrap_or(Offset::UTC)));
        }
        match offset {
            Some(offset) if self.has_date() => {
                let timestamp = offset.to_timestamp(fields.to_datetime()?)?;
                Ok(DateTime::new(timestamp, offset))
            }
            _ => Err(DateParseError::NotEnough),
        }
    }

    /// The wall-clock date and time, held at UTC; a date alone is midnight. Without a date,
    /// [`DateParseError::NotEnough`].
    pub fn to_wall_clock(&self) -> Result<DateTime, DateParseError> {
        if !self.has_date() {
            return Err(DateParseError::NotEnough);
        }
        DateTime::from_civil(self.fields.to_datetime()?, Offset::UTC)
            .ok_or(DateParseError::OutOfRange)
    }

    /// The time of day; midnight when the text has none.
    pub fn to_time(&self) -> Result<civil::Time, DateParseError> {
        Ok(self.fields.to_time()?)
    }

    /// Whether the text names a date, or part of one; see [`has_date`].
    fn has_date(&self) -> bool {
        has_date(&self.fields)
    }
}

/// Whether `fields` name a date, or part of one: a time of day alone, perhaps with a weekday, is
/// no date.
fn has_date(fields: &BrokenDownTime) -> bool {
    fields.year().is_some()
        || fields.month().is_some()
        || fields.day().is_some()
        || fields.day_of_year().is_some()
        || fields.iso_week_year().is_some()
        || fields.iso_week().is_some()
}

/// The offset `name` stands for when it is the system time zone's abbreviation at the date and
/// time `fields` hold, as `CST` or `CDT` is in America/Chicago. `date now` has the system zone, so
/// `format date '%Z'` writes these, and Python's `strptime` reads `%Z` the same way. On the day
/// clocks go back, the abbreviation picks one of the two times the zone repeats. A time alone is
/// today in the system zone, as `into datetime` reads it. `None` for any other name, or when
/// `fields` has part of a date but not a whole one.
fn system_abbreviation_offset(fields: &BrokenDownTime, name: &str) -> Option<Offset> {
    let zone = TimeZone::system();
    let datetime = if has_date(fields) {
        fields.to_datetime().ok()?
    } else {
        let today = Timestamp::now().to_zoned_datetime(zone.clone()).date();
        today.to_datetime(fields.to_time().ok()?)
    };
    let (first, second) = match zone.to_ambiguous_timestamp(datetime).offset() {
        AmbiguousOffset::Unambiguous { offset } => (offset, offset),
        AmbiguousOffset::Gap { before, after } | AmbiguousOffset::Fold { before, after } => {
            (before, after)
        }
    };
    [first, second].into_iter().find(|&offset| {
        offset.to_timestamp(datetime).is_ok_and(|timestamp| {
            let info = zone.to_offset_info(timestamp);
            info.offset() == offset && info.abbreviation().eq_ignore_ascii_case(name)
        })
    })
}

/// `format` with the specifiers jiff doesn't read spelled in ones it does, its offset
/// specifiers (`%z`, `%:z`, `%::z`, `%:::z`, `%#z`) as `offset`, `%Z` as `zone` and `%s` as
/// `timestamp`.
fn to_jiff_format(format: &str, offset: &str, zone: &str, timestamp: &str) -> String {
    let mut out = String::with_capacity(format.len() + 16);
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        match spec {
            'c' => out.push_str("%a %b %e %H:%M:%S %Y"),
            'x' => out.push_str("%m/%d/%y"),
            'X' => out.push_str("%H:%M:%S"),
            'r' => out.push_str("%I:%M:%S %p"),
            'v' => out.push_str("%e-%b-%Y"),
            '+' => out.push_str("%Y-%m-%dT%H:%M:%S%.f%:z"),
            'J' => out.push_str("%Y%m%d"),
            'Q' => out.push_str("%H%M%S"),
            'Z' => out.push_str(zone),
            'z' => out.push_str(offset),
            's' => out.push_str(timestamp),
            ':' | '#' => {
                let mut rest = chars.clone();
                while spec == ':' && rest.clone().next() == Some(':') {
                    rest.next();
                }
                if rest.next() == Some('z') {
                    chars = rest;
                    out.push_str(offset);
                } else {
                    out.push('%');
                    out.push(spec);
                }
            }
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}
