use super::formats::{FormatRow, format_rows, parse_date_text};
use jiff::tz::TimeZone;
use nu_protocol::DateTime;
use nu_protocol::{ShellError, Span, Value, record};

pub(crate) fn parse_date_from_string(input: &str, span: Span) -> Result<DateTime, Value> {
    parse_date_from_string_in(input, None, span)
}

/// [`parse_date_from_string`] with `zone` in place of local time: a date or time without an
/// offset is read in `zone`, and the date is shown in `zone`, so a string with its own offset is
/// converted to it. `None` reads and shows dates as [`parse_date_from_string`] does.
pub(crate) fn parse_date_from_string_in(
    input: &str,
    zone: Option<&TimeZone>,
    span: Span,
) -> Result<DateTime, Value> {
    // RFC 3339 date-times (`2025-04-18T04:04:32-07:00`) are the usual form in data, and read
    // many times faster than trying layouts.
    let date = match DateTime::parse_rfc3339(input) {
        Ok(date) => date,
        Err(_) => parse_date_text(input, zone).ok_or_else(|| {
            Value::error(
                ShellError::DatetimeParseError {
                    msg: input.into(),
                    span,
                },
                span,
            )
        })?,
    };
    Ok(match zone {
        Some(zone) => date.to_time_zone(zone),
        None => date,
    })
}

/// The table for `into datetime --formats`: what `into datetime` reads without `--format`, with
/// an example of each.
pub(crate) fn generate_date_formats_list(head: Span) -> Value {
    // read by `into datetime` itself, after the string isn't a date
    let timestamp = FormatRow {
        kind: "timestamp",
        format: "integer",
        example: "1744972472500000000".into(),
        description: "Nanoseconds since 1970-01-01 UTC, as an int or a string of digits. \
                      Write seconds as @1744972472.",
    };
    let rows = format_rows()
        .into_iter()
        .chain([timestamp])
        .map(|row| {
            Value::record(
                record! {
                    "Recognized_Format" => Value::string(row.example, head),
                    "Format" => Value::string(row.format, head),
                    "Kind" => Value::string(row.kind, head),
                    "Description" => Value::string(row.description, head),
                },
                head,
            )
        })
        .collect();
    Value::list(rows, head)
}

/// Generates a table containing available datetime format specifiers
///
/// # Arguments
/// * `head` - use the call's head
/// * `show_parse_only_formats` - whether parse-only format specifiers (that can't be outputted) should be shown. Should only be used for `into datetime`, not `format date`
pub(crate) fn generate_strftime_list(head: Span, show_parse_only_formats: bool) -> Value {
    // `date now`'s date, so the examples of `%Z` and `%:Q` show what it prints.
    let now = nu_protocol::DateTime::from_zoned_keep_zone(&jiff::ZonedDateTime::now());

    struct FormatSpecification<'a> {
        spec: &'a str,
        description: &'a str,
    }

    let specifications = [
        FormatSpecification {
            spec: "%Y",
            description: "The full proleptic Gregorian year, zero-padded to 4 digits.",
        },
        FormatSpecification {
            spec: "%C",
            description: "The proleptic Gregorian year divided by 100, zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%y",
            description: "The proleptic Gregorian year modulo 100, zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%m",
            description: "Month number (01--12), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%b",
            description: "Abbreviated month name. Always 3 letters.",
        },
        FormatSpecification {
            spec: "%B",
            description: "Full month name. Also accepts corresponding abbreviation in parsing.",
        },
        FormatSpecification {
            spec: "%h",
            description: "Same as %b.",
        },
        FormatSpecification {
            spec: "%d",
            description: "Day number (01--31), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%e",
            description: "Same as %d but space-padded. Same as %_d.",
        },
        FormatSpecification {
            spec: "%a",
            description: "Abbreviated weekday name. Always 3 letters.",
        },
        FormatSpecification {
            spec: "%A",
            description: "Full weekday name. Also accepts corresponding abbreviation in parsing.",
        },
        FormatSpecification {
            spec: "%w",
            description: "Sunday = 0, Monday = 1, ..., Saturday = 6.",
        },
        FormatSpecification {
            spec: "%u",
            description: "Monday = 1, Tuesday = 2, ..., Sunday = 7. (ISO 8601)",
        },
        FormatSpecification {
            spec: "%U",
            description: "Week number starting with Sunday (00--53), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%W",
            description: "Same as %U, but week 1 starts with the first Monday in that year instead.",
        },
        FormatSpecification {
            spec: "%G",
            description: "Same as %Y but uses the year number in ISO 8601 week date.",
        },
        FormatSpecification {
            spec: "%g",
            description: "Same as %y but uses the year number in ISO 8601 week date.",
        },
        FormatSpecification {
            spec: "%V",
            description: "Same as %U but uses the week number in ISO 8601 week date (01--53).",
        },
        FormatSpecification {
            spec: "%q",
            description: "Quarter of the year (1--4).",
        },
        FormatSpecification {
            spec: "%j",
            description: "Day of the year (001--366), zero-padded to 3 digits.",
        },
        FormatSpecification {
            spec: "%D",
            description: "Month-day-year format. Same as %m/%d/%y.",
        },
        FormatSpecification {
            spec: "%x",
            description: "Locale's date representation (e.g., 12/31/99).",
        },
        FormatSpecification {
            spec: "%F",
            description: "Year-month-day format (ISO 8601). Same as %Y-%m-%d.",
        },
        FormatSpecification {
            spec: "%v",
            description: "Day-month-year format. Same as %e-%b-%Y.",
        },
        FormatSpecification {
            spec: "%H",
            description: "Hour number (00--23), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%k",
            description: "Same as %H but space-padded. Same as %_H.",
        },
        FormatSpecification {
            spec: "%I",
            description: "Hour number in 12-hour clocks (01--12), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%l",
            description: "Same as %I but space-padded. Same as %_I.",
        },
        FormatSpecification {
            spec: "%P",
            description: "am or pm in 12-hour clocks.",
        },
        FormatSpecification {
            spec: "%p",
            description: "AM or PM in 12-hour clocks.",
        },
        FormatSpecification {
            spec: "%M",
            description: "Minute number (00--59), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%S",
            description: "Second number (00--59), zero-padded to 2 digits.",
        },
        FormatSpecification {
            spec: "%f",
            description: "The fractional seconds (in nanoseconds) since last whole second.",
        },
        FormatSpecification {
            spec: "%.f",
            description: "Similar to .%f but left-aligned. These all consume the leading dot.",
        },
        FormatSpecification {
            spec: "%.3f",
            description: "Similar to .%f but left-aligned but fixed to a length of 3.",
        },
        FormatSpecification {
            spec: "%.6f",
            description: "Similar to .%f but left-aligned but fixed to a length of 6.",
        },
        FormatSpecification {
            spec: "%.9f",
            description: "Similar to .%f but left-aligned but fixed to a length of 9.",
        },
        FormatSpecification {
            spec: "%3f",
            description: "Similar to %.3f but without the leading dot.",
        },
        FormatSpecification {
            spec: "%6f",
            description: "Similar to %.6f but without the leading dot.",
        },
        FormatSpecification {
            spec: "%9f",
            description: "Similar to %.9f but without the leading dot.",
        },
        FormatSpecification {
            spec: "%N",
            description: "Nanoseconds, always 9 digits. Same as %9f.",
        },
        FormatSpecification {
            spec: "%R",
            description: "Hour-minute format. Same as %H:%M.",
        },
        FormatSpecification {
            spec: "%T",
            description: "Hour-minute-second format. Same as %H:%M:%S.",
        },
        FormatSpecification {
            spec: "%X",
            description: "Locale's time representation (e.g., 23:13:48).",
        },
        FormatSpecification {
            spec: "%r",
            description: "Hour-minute-second format in 12-hour clocks. Same as %I:%M:%S %p.",
        },
        FormatSpecification {
            spec: "%Z",
            description: "The time zone's abbreviation, such as EDT, for a date with a time zone, and the offset, such as +05:30, for a date without one. When parsing, reads UTC or GMT in any case as offset zero, an offset such as +05:30, or an abbreviation the system time zone uses at that date and time, such as CST or CDT in America/Chicago. Other names are an error, unless %z reads the offset: then %Z skips the name, so %z %Z reads +0900 JST.",
        },
        FormatSpecification {
            spec: "%:Q",
            description: "The time zone's IANA name, such as America/New_York, for a date with a time zone, and the offset, such as +05:30, for a date without one.",
        },
        FormatSpecification {
            spec: "%z",
            description: "Offset from the local time to UTC (with UTC being +0000).",
        },
        FormatSpecification {
            spec: "%:z",
            description: "Same as %z but with a colon.",
        },
        FormatSpecification {
            spec: "%::z",
            description: "Same as %:z but with seconds, such as +05:30:00. When parsing, reads an offset as %z does.",
        },
        FormatSpecification {
            spec: "%:::z",
            description: "The offset in whole hours, such as +05. When parsing, reads an offset as %z does.",
        },
        FormatSpecification {
            spec: "%c",
            description: "Locale's date and time (e.g., Thu Mar 3 23:05:25 2005).",
        },
        FormatSpecification {
            spec: "%+",
            description: "ISO 8601 / RFC 3339 date & time format.",
        },
        FormatSpecification {
            spec: "%s",
            description: "UNIX timestamp, the number of seconds since 1970-01-01, negative before it.",
        },
        FormatSpecification {
            spec: "%J",
            description: "Joined date format. Same as %Y%m%d.",
        },
        FormatSpecification {
            spec: "%Q",
            description: "Sequential time format. Same as %H%M%S.",
        },
        FormatSpecification {
            spec: "%t",
            description: "Literal tab (\\t).",
        },
        FormatSpecification {
            spec: "%n",
            description: "Literal newline (\\n).",
        },
        FormatSpecification {
            spec: "%%",
            description: "Literal percent sign.",
        },
    ];

    let mut records = specifications
        .iter()
        // jiff doesn't read the quarter, and `into datetime` doesn't read a zone's name, so it
        // doesn't list them.
        .filter(|s| !(show_parse_only_formats && matches!(s.spec, "%q" | "%:Q")))
        .map(|s| {
            let example = now.format(s.spec).unwrap_or_default();

            Value::record(
                record! {
                    "Specification" => Value::string(s.spec, head),
                    "Example" => Value::string(example, head),
                    "Description" => Value::string(s.description, head),
                },
                head,
            )
        })
        .collect::<Vec<Value>>();

    if show_parse_only_formats {
        // `%#z` reads an offset with or without minutes; show the shortest it reads.
        let example = now.format("%:::z").unwrap_or_default();

        let description = "Parsing only: Same as %z but allows minutes to be missing or present.";

        records.push(Value::record(
            record! {
                "Specification" => Value::string("%#z", head),
                "Example" => Value::string(example, head),
                "Description" => Value::string(description, head),
            },
            head,
        ));
    }

    Value::list(records, head)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn rfc3339_reads_the_same_as_the_layouts() {
        let parse = |input| {
            parse_date_from_string(input, Span::test_data())
                .ok()
                .map(|date| (date, date.offset()))
        };
        let parse_with_layouts =
            |input| parse_date_text(input, None).map(|date| (date, date.offset()));
        for input in [
            "2025-04-18T04:04:32-07:00",
            "2026-05-14T03:37:00Z",
            "2025-04-18t04:04:32z",
            "2025-04-18 04:04:32+05:30",
            "2025-04-18T04:04:32.123456789+01:00",
            "2025-04-18T04:04:32.1-00:00",
        ] {
            assert!(parse(input).is_some(), "{input}");
            assert_eq!(parse(input), parse_with_layouts(input), "{input}");
        }
    }

    #[test]
    fn leap_second_reads_as_59() {
        let date = parse_date_from_string("2016-12-31T23:59:60Z", Span::test_data());
        assert_eq!(
            date.ok().map(DateTime::to_rfc3339).as_deref(),
            Some("2016-12-31T23:59:59+00:00")
        );
    }
}
