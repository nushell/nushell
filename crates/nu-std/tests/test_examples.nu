use std/testing *
use std/assert

# Every `@example` with a `--result` in the std and std-rfc modules must produce that result.
@test
def std_examples_match_their_results [] {
    const nu_std = path self ..
    let modules = ["std" "std-rfc"] | each {|root|
        ls ($nu_std | path join $root)
        | where type == dir
        | each {|dir| $"($root)/($dir.name | path basename)" }
    } | flatten

    let failures = $modules | each {|module|
        nu-check examples $module
        | where status != pass
        | insert module $module
        | select module command description status actual
    } | flatten

    assert equal $failures []
}
