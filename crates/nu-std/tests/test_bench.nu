use std/testing *
use std/assert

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
