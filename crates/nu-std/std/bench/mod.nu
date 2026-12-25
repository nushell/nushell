# run a piece of `nushell` code multiple times and measure the time of execution.
#
# this command returns a benchmark report in the form of a table/record, or a string if using `--pretty`
#
# if multiple commands are passed, it will show a comparison of their runtimes.
@example "measure the performance of simple addition" { bench { 1 + 2 } }
@example "do 10 runs and show the time of each" { bench { 1 + 2 } -n 10 --verbose }
@example "get a pretty benchmark report" { bench { 1 + 2 } --pretty }
@example "compare multiple commands" { bench { 2 + 4 } { 2 ** 4 } }
@example "compare multiple commands with pretty report" { bench { 2 + 4 } { 2 ** 4 } --pretty }
@example "use `--setup` to compile before benchmarking" { bench { ./target/release/foo } --setup { cargo build --release } }
@example "use `--prepare` to benchmark rust compilation speed" { bench { cargo build --release } --prepare { cargo clean } }
@example "use `--warmup` to fill the disk cache before benchmarking" { bench { fd } { jwalk . -k } -w 1 -n 10 }
export def main [
    ...commands: closure     # the piece(s) of `nushell` code to measure the performance of
    --rounds (-n): int = 50  # the number of benchmark rounds (hopefully the more rounds the less variance)
    --warmup (-w): int = 0   # the number of warmup rounds (not timed) to do before the benchmark, useful for filling the disk cache in I/O-heavy programs
    --setup (-s): closure    # command to run before all benchmarks
    --cleanup (-c): closure  # command to run after all benchmarks
    --prepare (-S): closure  # command to run before each timing round (for multiple commands, the index is passed to this closure so you can do different behaviour)
    --conclude (-C): closure # command to run after each timing round (for multiple commands, the index is passed to this closure so you can do different behaviour)
    --ignore-errors (-i)     # ignore errors in the command
    --verbose (-v)           # show individual times (has no effect if used with `--pretty`)
    --progress (-P)          # prints the progress
    --pretty (-p)            # shows the results in human-readable format: "<mean> +/- <stddev>"
]: [
    nothing -> record<mean: duration, std: duration, times: list<duration>>
    nothing -> record<mean: duration, std: duration>
    nothing -> table<code: string, mean: duration, std: duration, ratio: float, times: list<duration>>
    nothing -> table<code: string, mean: duration, std: duration, ratio: float>
    nothing -> string
] {
    let $num_commands = ($commands | length)
    let $total_rounds = $rounds * $num_commands
    # the OSC 9;4 progress indicator belongs to the terminal it is drawn on, not to the
    # report, so it goes to stderr and only when stderr is a terminal. otherwise a
    # redirected `bench` output starts with escape codes and cannot be parsed.
    let $progress_codes = (is-terminal --stderr)
    if $setup != null { do $setup | ignore }

    let results = (
        $commands | enumerate | each {|x|
            let code = $x.item
            let idx = $x.index

            let bench_num = if $num_commands > 1 { $" ($idx + 1)"}

            seq 1 $warmup | each {|i|
                if $progress { print -n $"Warmup($bench_num): ($i) / ($warmup)\r" }
                if $prepare != null { $idx | do $prepare $idx | ignore }
                do --ignore-errors=$ignore_errors $code | ignore
                if $conclude != null { $idx | do $conclude $idx | ignore }
            }

            if $progress and $warmup > 0 { print $"Warmup($bench_num): ($warmup) / ($warmup)" }

            let times: list<duration> = (
                seq 1 $rounds | each {|i|
                    if $progress_codes and $i mod 10 == 0 { print -n -e $'(ansi osc)9;4;1;(($idx * $rounds + $i) / $total_rounds * 100 | into int)(ansi st)' }
                    if $progress { print -n $"Benchmark($bench_num): ($i) / ($rounds)\r" }

                    if $prepare != null { $idx | do $prepare $idx | ignore }
                    let time = timeit { do --ignore-errors=$ignore_errors $code | ignore }
                    if $conclude != null { $idx | do $conclude $idx | ignore }

                    $time
                }
            )

            if $progress { print $"Benchmark($bench_num): ($rounds) / ($rounds)" }

            {
                mean: ($times | math avg)
                min: ($times | math min)
                max: ($times | math max)
                std: ($times | into int | into float | math stddev | into int | into duration)
            }
            | if $verbose { merge { times: $times }} else {}
        }
    )

    if $cleanup != null { do $cleanup | ignore }
    if $progress_codes { print -n -e $'(ansi osc)9;4;0(ansi st)' }

    # One benchmark
    if $num_commands == 1 {
        let report = $results | first
        if $pretty {
            return $"($report.mean) +/- ($report.std)"
        } else {
            return $report
        }
    }

    # Multiple benchmarks
    let min_mean = $results | get mean | math min
    let results = (
        $commands
        | each { view source $in | nu-highlight }
        | wrap code
        | merge $results
        | insert ratio { $in.mean / $min_mean }
    )

    if $pretty {
        $results
        | enumerate
        | each {|x|
            let report = $x.item
            print $"Benchmark ($x.index + 1): ($report.code)\n\t($report.mean) +/- ($report.std)"
        }

        let results = $results | sort-by ratio

        print $"\n($results.0.code) ran"

        $results
        | skip
        | each {|report|
            print $"\t(ansi green)($report.ratio | math round -p 2)(ansi reset) times faster than ($report.code)"
        }

        ignore
    } else {
        $results
    }
}
