mod diff;
mod display;
mod format;
mod from_human;
mod humanize;
mod now;
mod to_timezone;

/// Runs `$in.code` in a child `nu` whose `TZ` is `$in.tz`, for tests of the system time zone.
pub(crate) const WITH_TZ: &str = "
    let args = $in
    with-env {TZ: $args.tz} { nu -n --no-std-lib -c $args.code } | str trim
";
