use std/assert
use std/testing *

@test
def bench_does_not_write_progress_to_stdout [] {
    let run = {|extra|
        ^$nu.current-exe --no-config-file -c $"use std/bench; bench { 1 } -n 10 ($extra) | columns | to json -r" | complete
    }

    for extra in ['' '-P'] {
        let result = do $run $extra
        assert equal $result.exit_code 0
        assert equal ($result.stdout | from json) [mean min max std]
        assert ($result.stderr | str contains '9;4;1;')
        assert ($result.stderr | str contains '9;4;0')
        if $extra == '-P' {
            assert ($result.stderr | str contains 'Benchmark')
        }
    }
}