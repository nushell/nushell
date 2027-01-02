use std/assert
use std/testing *
use std-rfc/date *

@test
def date_floor [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:00 | date floor 1hr)
        (2026-07-15T12:00:00-04:00)
    )
}

@test
def date_floor_day_duration [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:00 | date floor 1day)
        (2026-07-15T00:00:00-04:00)
    )
}

@test
def date_floor_fractional_timezone [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:30 | date floor 1day)
        (2026-07-15T00:00:00-04:30)
    )
}

@test
def date_floor_before_epoch [] {
    (
        assert equal
        (1969-12-31T23:30:00+00:00 | date floor 1hr)
        (1969-12-31T23:00:00+00:00)
    )
}

@test
def date_floor_timezone_with_seconds [] {
    let date = 1960-06-15T12:34:56Z | date to-timezone Africa/Monrovia
    let rounded = $date | date floor 1hr
    assert equal ($rounded | format date '%H:%M:%S %::z') '11:00:00 -00:44:30'
    assert equal ($rounded | date to-timezone UTC) 1960-06-15T11:44:30Z
}

@test
def date_floor_across_clock_change [] {
    (
        assert equal
        (2025-03-09T12:00:00-04:00[America/New_York] | date floor 1day)
        (2025-03-09T00:00:00-05:00[America/New_York])
    )
    (
        assert equal
        (2025-11-02T12:00:00-05:00[America/New_York] | date floor 1day)
        (2025-11-02T00:00:00-04:00[America/New_York])
    )
}

# Cuba's clocks go back from 01:00 to 00:00, so the day starts at the first of two midnights.
@test
def date_floor_repeated_midnight [] {
    (
        assert equal
        (2025-11-02T12:00:00-05:00[America/Havana] | date floor 1day)
        (2025-11-02T00:00:00-04:00[America/Havana])
    )
}

@test
def date_floor_repeated_hour [] {
    (
        assert equal
        (2025-11-02T01:30:00-04:00[America/New_York] | date floor 1hr)
        (2025-11-02T01:00:00-04:00[America/New_York])
    )
    (
        assert equal
        (2025-11-02T01:30:00-05:00[America/New_York] | date floor 1hr)
        (2025-11-02T01:00:00-05:00[America/New_York])
    )
}

@test
def date_floor_boundary_in_skipped_hour [] {
    (
        assert equal
        (2025-03-09T03:10:00-04:00[America/New_York] | date floor 40min)
        (2025-03-09T03:00:00-04:00[America/New_York])
    )
    (
        assert equal
        (2025-03-09T03:00:01-04:00[America/New_York] | date floor 7sec)
        (2025-03-09T01:59:59-05:00[America/New_York])
    )
}

@test
def date_ceil [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:00 | date ceil 1hr)
        (2026-07-15T13:00:00-04:00)
    )
}


@test
def date_ceil_exact_boundary [] {
    (
        assert equal
        (2026-07-15T12:00:00-04:00 | date ceil 1hr)
        (2026-07-15T12:00:00-04:00)
    )
    (
        assert equal
        (2026-07-15T00:00:00-04:00 | date ceil 1day)
        (2026-07-15T00:00:00-04:00)
    )
    (
        assert equal
        (1969-12-31T23:00:00+00:00 | date ceil 1hr)
        (1969-12-31T23:00:00+00:00)
    )
}

@test
def date_ceil_day_duration [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:00 | date ceil 1day)
        (2026-07-16T00:00:00-04:00)
    )
}

@test
def date_ceil_fractional_timezone [] {
    (
        assert equal
        (2026-07-15T12:11:10-04:30 | date ceil 1day)
        (2026-07-16T00:00:00-04:30)
    )
}

@test
def date_ceil_before_epoch [] {
    (
        assert equal
        (1969-12-31T23:30:00+00:00 | date ceil 1hr)
        (1970-01-01T00:00:00+00:00)
    )
}

@test
def date_ceil_timezone_with_seconds [] {
    let date = 1960-06-15T12:34:56Z | date to-timezone Africa/Monrovia
    let rounded = $date | date ceil 1hr
    assert equal ($rounded | format date '%H:%M:%S %::z') '12:00:00 -00:44:30'
    assert equal ($rounded | date to-timezone UTC) 1960-06-15T12:44:30Z
}

@test
def date_ceil_across_clock_change [] {
    (
        assert equal
        (2025-03-09T00:30:00-05:00[America/New_York] | date ceil 1day)
        (2025-03-10T00:00:00-04:00[America/New_York])
    )
    (
        assert equal
        (2025-11-02T00:30:00-04:00[America/New_York] | date ceil 1day)
        (2025-11-03T00:00:00-05:00[America/New_York])
    )
    (
        assert equal
        (2025-03-09T00:30:00-05:00[America/New_York] | date ceil 6hr)
        (2025-03-09T06:00:00-04:00[America/New_York])
    )
}

@test
def date_ceil_repeated_hour [] {
    (
        assert equal
        (2025-11-02T01:30:00-04:00[America/New_York] | date ceil 1hr)
        (2025-11-02T01:00:00-05:00[America/New_York])
    )
}

@test
def date_ceil_repeated_hour_uneven_period [] {
    (
        assert equal
        (2025-11-02T01:00:00-05:00[America/New_York] | date ceil 45min)
        (2025-11-02T01:30:00-05:00[America/New_York])
    )
}
