use std/testing *
use std/assert
use std/bench

# The OSC 9;4 progress codes must not end up in a redirected report.
@test
def bench_report_has_no_progress_codes [] {
    let out = ^$nu.current-exe --no-config-file --commands 'use std/bench; bench { 1 } -n 10 | to nuon' | complete
    assert equal $out.exit_code 0
    assert not ($out.stdout | str contains "\e")
    assert not ($out.stderr | str contains "\e")
}

# Progress output from -P must not end up in a redirected report either.
@test
def bench_progress_flag_stays_off_stdout [] {
    let out = ^$nu.current-exe --no-config-file --commands 'use std/bench; bench { 1 } -n 10 -P | to nuon' | complete
    assert equal $out.exit_code 0
    assert not ($out.stdout | str contains "Benchmark")
    assert not ($out.stdout | str contains "\e")
}

def fail [] {
    ^$nu.current-exe --no-config-file --commands 'exit 1'
}

@test
def bench_reports_failed_external [] {
    assert error { bench -n 1 { fail } }
}

@test
def bench_reports_failed_external_in_hooks [] {
    assert error { bench -n 1 { 1 } --setup { fail } }
    assert error { bench -n 1 { 1 } --prepare { fail } }
    assert error { bench -n 1 { 1 } --conclude { fail } }
    assert error { bench -n 1 { 1 } --cleanup { fail } }
}

@test
def bench_ignore_errors_ignores_failed_external [] {
    bench -n 1 -w 1 --ignore-errors { fail }
}

@test
def bench_runs_cleanup_after_failure [] {
    let out = ^$nu.current-exe --no-config-file --commands 'use std/bench; bench -n 1 { error make { msg: failed } } --cleanup { print cleaned }' | complete
    assert equal $out.exit_code 1
    assert str contains $out.stdout "cleaned"
}
