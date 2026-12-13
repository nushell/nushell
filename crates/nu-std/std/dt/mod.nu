# Subtract later from earlier datetime and return the unit differences as a record
@example "Get the difference between two dates" {
    dt datetime-diff 2023-05-07T04:08:45.582926123+12:00 2019-05-10T09:59:12.967486456-07:00
} --result {
    year: 3,
    month: 11,
    day: 25,
    hour: 23,
    minute: 9,
    second: 32,
    millisecond: 615,
    microsecond: 439,
    nanosecond: 667,
}
@example "The difference between equal dates is zero" {
    dt datetime-diff 2024-01-01 2024-01-01 | values | math sum
} --result 0
@example "Compare two dates one day apart" {
    dt datetime-diff 2024-01-02 2024-01-01 | get day
} --result 1
export def datetime-diff [
    later: datetime, # a later datetime
    earlier: datetime  # earlier (starting) datetime
]: [nothing -> record] {
    if $earlier > $later {
        let start = (metadata $later).span.start
        let end = (metadata $earlier).span.end
        error make {
            msg: "Incompatible arguments",
            label: {
                span: {
                    start: $start
                    end: $end
                }
                text: $"First datetime must be >= second, but was actually ($later - $earlier) less than it."
            }
        }
    }
    $later | date diff $earlier --time-zone UTC
}

# Convert record from datetime-diff into humanized string
@example "Format the difference between two dates into a human readable string" {
    dt pretty-print-duration (dt datetime-diff 2023-05-07T04:08:45+12:00 2019-05-10T09:59:12+12:00)
} --result "3yrs 11months 26days 18hrs 9mins 33secs"
@example "Format a difference of one year" {
    dt pretty-print-duration (dt datetime-diff 2020-01-01 2019-01-01)
}
@example "Format days, hours, minutes and seconds" {
    dt pretty-print-duration (dt datetime-diff 2024-01-02T03:04:05 2024-01-01T00:00:00)
}
export def pretty-print-duration [dur: record]: [nothing -> string] {
    mut result = ""
    if $dur.year != 0 {
        if $dur.year > 1 {
            $result = $"($dur.year)yrs "
        } else {
            $result = $"($dur.year)yr "
        }
    }
    if $dur.month != 0 {
        if $dur.month > 1 {
            $result = $"($result)($dur.month)months "
        } else {
            $result = $"($result)($dur.month)month "
        }
    }
    if $dur.day != 0 {
        if $dur.day > 1 {
            $result = $"($result)($dur.day)days "
        } else {
            $result = $"($result)($dur.day)day "
        }
    }
    if $dur.hour != 0 {
        if $dur.hour > 1 {
            $result = $"($result)($dur.hour)hrs "
        } else {
            $result = $"($result)($dur.hour)hr "
        }
    }
    if $dur.minute != 0 {
        if $dur.minute > 1 {
            $result = $"($result)($dur.minute)mins "
        } else {
            $result = $"($result)($dur.minute)min "
        }
    }
    if $dur.second != 0 {
        if $dur.second > 1 {
            $result = $"($result)($dur.second)secs "
        } else {
            $result = $"($result)($dur.second)sec "
        }
    }
    if $dur.millisecond != 0 {
        if $dur.millisecond > 1 {
            $result = $"($result)($dur.millisecond)ms "
        } else {
            $result = $"($result)($dur.millisecond)ms "
        }
    }
    if $dur.microsecond != 0 {
        if $dur.microsecond > 1 {
            $result = $"($result)($dur.microsecond)µs "
        } else {
            $result = $"($result)($dur.microsecond)µs "
        }
    }
    if $dur.nanosecond != 0 {
        if $dur.nanosecond > 1 {
            $result = $"($result)($dur.nanosecond)ns "
        } else {
            $result = $"($result)($dur.nanosecond)ns "
        }
    }

    $result | str trim --right
}
