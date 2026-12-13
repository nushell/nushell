use crate::repl::tests::{TestResult, run_test};
use rstest::rstest;

/// `debug complete` reports failing completers + fallbacks, malformed answer faults, site metadata,
/// completer `place` inputs, `@interactive` terminal deferral, dropped candidates, and cache hits.
#[rstest]
#[case::failing_and_fallback(
    "def 'nu-complete boom' [] { error make {msg: boom} }; @complete 'nu-complete boom'
    def --wrapped cmd [...rest] {}; let r = ('cmd a' | debug complete)
    let failed = $r.sources | where outcome == failed
    [($failed | get name) (try { $failed.0.error } catch {|e| $e.msg }) \
     ($r.sources | where role == fallback | select name outcome)]",
    "[[\"custom: nu-complete boom\"], boom, \
[[name, outcome]; [dynamic, declined], [file, answered]]]"
)]
#[case::answer_faults(
    "def 'nu-complete mixed' [] { [1 {value: a} {nope: 1} {description: x}] }
    def zzq-faults [x: string@'nu-complete mixed'] {}; let r = ('zzq-faults |' | debug complete)
    let custom = $r.sources | where name == 'custom: nu-complete mixed' | first
    [($custom.faults.at) ($custom.raw | length) ($r.shown.value)]",
    "[[2, 3], 4, [\"1\", a]]"
)]
#[case::inputs_match_place(
    "def 'nu-complete echo' [place: record] { [{value: ($place | to nuon)}] }
    def cmd [--flag(-f) x: string@'nu-complete echo'] {}
    let r = ('cmd --flag |' | debug complete)
    [($r.shown.0.value == ($r.inputs.place | to nuon)) ($r.shown | length)]",
    "[true, 1]"
)]
#[case::site_metadata(
    "def 'nu-complete x' [] { [a] }; def zzq-site [x: string@'nu-complete x'] {}
    'zzq-site |' | debug complete | get site | reject input",
    "{kind: positional, command: {name: zzq-site, kind: custom, completer: null}, \
parameter: {name: x, index: 0, flag: null, shape: string, completer: \"nu-complete x\"}}"
)]
#[case::interactive_needs_terminal(
    "@interactive\ndef 'nu-complete pick' [] { error make {msg: boom} }
    def cmd [x: string@'nu-complete pick'] {}
    'cmd |' | debug complete | get sources \
    | where name == 'custom: nu-complete pick' | get outcome",
    "[needs_terminal]"
)]
#[case::dropped_reasons(
    "def 'nu-complete w' [] { [apple banana] }; def zzq-dropped [x: string@'nu-complete w'] {}
    let r = ('zzq-dropped app' | debug complete)
    [($r.shown.value) ($r.dropped | select text reason)]",
    "[[apple], [[text, reason]; [banana, \"no match for \\\"app\\\"\"]]]"
)]
#[case::cache_miss_then_hit(
    "def 'nu-complete kept' [] { [apple banana] }; def zzq-kept [x: string@'nu-complete kept'] {}
    ['zzq-kept a' 'zzq-kept b'] | each {|l| \
      $l | debug complete | get sources \
      | where name == 'custom: nu-complete kept' | get cached.0 }",
    "[miss, hit]"
)]
fn debug_complete_diagnostics_and_contracts(
    #[case] script: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(&format!("{script} | to nuon"), expected)
}

/// What is shown is what `commandline complete` completes, in the same order.
#[rstest]
#[case::command("zzq-b")]
#[case::flag("zzq-bar -")]
#[case::custom("zzq-bar --flag a")]
#[case::list("zzq-bar --list ")]
#[case::path("ls Car")]
fn debug_complete_shows_what_commandline_complete_does(#[case] line: &str) -> TestResult {
    run_test(
        &format!(
            "def nu-complete-fruit [] {{ [apple banana] }}
            def zzq-bar [--flag: string@nu-complete-fruit, --list: string@[red green]] {{}}
            let shown = '{line}' | debug complete | get shown
            [($shown.value == ('{line}' | commandline complete)) ($shown | is-not-empty)] \
            | to nuon"
        ),
        "[true, true]",
    )
}

/// Trailing `|` marks the cursor, `||` escapes a pipe before it, and `--cursor` overrides both.
#[rstest]
#[case::marker("'ls |' | debug complete", "line cursor", "{line: \"ls \", cursor: 3}")]
#[case::after_pipe(
    "'ls ||' | debug complete",
    "line cursor site.kind",
    "{line: \"ls |\", cursor: 4, \"site.kind\": command}"
)]
#[case::flag_wins(
    "'ls |' | debug complete -c 1",
    "line cursor",
    "{line: \"ls |\", cursor: 1}"
)]
#[case::pipe_inside(
    "'ls | wh' | debug complete",
    "line cursor",
    "{line: \"ls | wh\", cursor: 7}"
)]
#[case::as_arg(
    "debug complete 'ls | wh|'",
    "line cursor",
    "{line: \"ls | wh\", cursor: 7}"
)]
#[case::flag_mid(
    "'ls Cargo.toml' | debug complete --cursor 5",
    "line cursor target",
    "{line: \"ls Cargo.toml\", cursor: 5, target: {start: 3, end: 5}}"
)]
fn debug_complete_places_the_cursor(
    #[case] pipeline: &str,
    #[case] cols: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(&format!("{pipeline} | select {cols} | to nuon"), expected)
}
