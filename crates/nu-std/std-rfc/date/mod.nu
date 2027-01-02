def assert-duration-positive [value: duration metadata: record]: nothing -> duration {
    if $value <= 0sec {
        error make {
            msg: "Negative value passed when positive one is required"
            labels: [
                [text, span];
                ["use a positive value", $metadata.span]
            ]
            code: "nu::shell::needs_positive_value"
        }
    } else {
        $value
    }
}

def replace-timezone [tz: string]: datetime -> datetime {
	into record | upsert timezone $tz | into datetime
}

# Read the clock time of a UTC date in the time zone of `date`.
# If the clock shows that time twice, periods under a day keep the offset of `date`,
# and longer ones take the first, where the day starts.
def in-timezone-of [date: datetime period: duration]: datetime -> datetime {
    let clock = $in | into record | reject timezone
    $date
    | into record
    | if $period < 1day { $in } else { reject --optional offset }
    | merge $clock
    | into datetime
}

# Round to the nearest specified datetime boundary at or before the input date.
@category date
@example "Round date up to nearest hour" "2026-07-15T12:11:10-04:00 | date floor 1hr" --result 2026-07-15T12:00:00-04:00
export def "date floor" [
    period: duration # Duration value representing the period boundary to which to round down to.
]: [
    datetime -> datetime
] {
    let input
    let $period = assert-duration-positive $period (metadata $period)

    # Round the clock time, since the boundary can have a different UTC offset than the input.
    let clock_nanos = $input | replace-timezone "+00:00" | into int
    let period_nanos = $period | into int

    # A boundary in a skipped hour moves forward by the gap and can land after the input,
    # so step back enough periods until it doesn't.
    mut boundary = $clock_nanos - ($clock_nanos mod $period_nanos)
    mut floored = $boundary | into datetime | in-timezone-of $input $period
    while $floored > $input {
        let overshoot = ($floored | into int) - ($input | into int)
        let steps = (($overshoot - 1) // $period_nanos) + 1
        $boundary -= $steps * $period_nanos
        $floored = $boundary | into datetime | in-timezone-of $input $period
    }
    $floored
}

# Round to the nearest specified datetime boundary at or after the input date.
@category date
@example "Round date up to nearest hour" "2026-07-15T12:11:10-04:00 | date ceil 1hr" --result 2026-07-15T13:00:00-04:00
export def "date ceil" [
    period: duration # Duration value representing the period boundary to which to round up to.
]: [
    datetime -> datetime
] {
    let input = $in
    let period = assert-duration-positive $period (metadata $period)
    let floored = $input | date floor $period
    if $floored == $input {
        return $input
    }

    let next = $floored + $period
    if $next > $input and ($next | date floor $period) == $next {
        $next
    } else {
        # A clock change in between moved `next` off the boundary or before the input.
        ($input | replace-timezone "+00:00" | date floor $period) + $period
        | in-timezone-of $input $period
    }
}
