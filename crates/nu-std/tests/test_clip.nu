use std/assert
use std/clip
use std/testing *

def copied [code: string]: nothing -> string {
    let output = ^$nu.current-exe -n -c $"use std/clip; ($code) | clip copy52"
    $output
    | str replace $"(ansi osc)52;c;" ""
    | str replace (ansi st) ""
    | decode base64
    | decode
}

@test
def copy52_accepts_plain_values [] {
    assert equal (copied "5") "5"
    assert equal (copied "true") "true"
    assert equal (copied "1kb") "1 kB"
    assert equal (copied "1..2" | lines) ["1" "2"]
    assert equal (copied "'a b'") "a b"
    assert equal (copied "0x[61 62]") "ab"
}

@test
def prefix_keeps_dollar_signs [] {
    assert equal ("a\n\nb\n" | clip prefix '$') "$a\n$\n$b\n$"
    assert equal ("a" | clip prefix '$1 ') "$1 a"
}

@test
def prefix_accepts_plain_values [] {
    assert equal (5 | clip prefix "# ") "# 5"
    assert equal (1..2 | clip prefix "# " | lines) ["# 1" "# 2"]
}

@test
def endless_range_fails [] {
    assert error { 1.. | clip prefix "# " }
}
