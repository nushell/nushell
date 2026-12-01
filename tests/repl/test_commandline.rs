use rstest::rstest;

use crate::repl::tests::{TestResult, fail_test, run_test};

#[test]
fn commandline_test_get_empty() -> TestResult {
    run_test("commandline", "")
}

#[test]
fn commandline_test_append() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 2\n\
        commandline edit --append 'ab'\n\
        print (commandline)\n\
        commandline get-cursor",
        "0👩‍❤️‍👩2ab\n\
        2",
    )
}

#[test]
fn commandline_test_insert() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 2\n\
        commandline edit --insert 'ab'\n\
        print (commandline)\n\
        commandline get-cursor",
        "0👩‍❤️‍👩ab2\n\
        4",
    )
}

#[test]
fn commandline_test_replace() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline edit --replace 'ab'\n\
        print (commandline)\n\
        commandline get-cursor",
        "ab\n\
        2",
    )
}

#[test]
fn commandline_test_cursor() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 1\n\
        commandline edit --insert 'x'\n\
        commandline",
        "0x👩‍❤️‍👩2",
    )?;
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 2\n\
        commandline edit --insert 'x'\n\
        commandline",
        "0👩‍❤️‍👩x2",
    )
}

#[test]
fn commandline_test_cursor_show_pos_begin() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩'\n\
        commandline set-cursor 0\n\
        commandline get-cursor",
        "0",
    )
}

#[test]
fn commandline_test_cursor_show_pos_end() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩'\n\
        commandline set-cursor 2\n\
        commandline get-cursor",
        "2",
    )
}

#[test]
fn commandline_test_cursor_show_pos_mid() -> TestResult {
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 1\n\
        commandline get-cursor",
        "1",
    )?;
    run_test(
        "commandline edit --replace '0👩‍❤️‍👩2'\n\
        commandline set-cursor 2\n\
        commandline get-cursor",
        "2",
    )
}

#[test]
fn commandline_test_cursor_too_small() -> TestResult {
    run_test(
        "commandline edit --replace '123456'\n\
        commandline set-cursor -1\n\
        commandline edit --insert '0'\n\
        commandline",
        "0123456",
    )
}

#[test]
fn commandline_test_cursor_too_large() -> TestResult {
    run_test(
        "commandline edit --replace '123456'\n\
        commandline set-cursor 10\n\
        commandline edit --insert '0'\n\
        commandline",
        "1234560",
    )
}

#[test]
fn commandline_test_cursor_invalid() -> TestResult {
    fail_test(
        "commandline edit --replace '123456'\n\
        commandline set-cursor 'abc'",
        "expected int",
    )
}

#[test]
fn commandline_test_cursor_end() -> TestResult {
    run_test(
        "commandline edit --insert '🤔🤔'; commandline set-cursor --end; commandline get-cursor",
        "2", // 2 graphemes
    )
}

#[test]
fn commandline_test_cursor_type() -> TestResult {
    run_test("commandline get-cursor | describe", "int")
}

#[test]
fn commandline_test_accepted_command() -> TestResult {
    run_test(
        "commandline edit --accept \"print accepted\"\n | commandline",
        "print accepted",
    )
}

#[test]
fn commandline_test_complete_input() -> TestResult {
    run_test(
        "$env.config.completions.algorithm = 'prefix'\n\
        def test-bar [] {}\n\
        def test-baz [] {}\n\
        'test-' | commandline complete | to nuon",
        "[test-bar, test-baz]",
    )
}

#[test]
fn commandline_test_complete_no_input() -> TestResult {
    run_test(
        "$env.config.completions.algorithm = 'prefix'\n\
        def test-bar [] {}\n\
        def test-baz [] {}\n\
        commandline edit --replace 'test-'\n\
        commandline complete | to nuon",
        "[test-bar, test-baz]",
    )
}

#[test]
fn commandline_test_complete_waits_for_a_slow_provider() -> TestResult {
    // The editor gives up on a provider after 300 ms; a script asking waits for it.
    run_test(
        "@non-destructive\n\
        def 'slow tags' [] { sleep 600ms; [late] }\n\
        export complete [slow] [tag: by 'slow tags']\n\
        'slow ' | commandline complete | to nuon",
        "[late]",
    )
}

#[test]
fn commandline_test_complete_flags() -> TestResult {
    run_test(
        "def cmd [ --flag: string, --switch(-s) ] {}\n\
        'cmd -' | commandline complete | to nuon",
        // Each flag once: its short form is drawn beside it.
        "[--flag, --help, --switch]",
    )
}

#[test]
fn commandline_test_complete_reentrant() -> TestResult {
    run_test(
        "def recurse [a: string@[a, b, c]] {\n\
            'recurse ' | commandline complete\n\
        }\n\
        def wrapped [arg:string@recurse] {}\n\
        \n\
        'wrapped ' | commandline complete | to nuon",
        "[a, b, c]",
    )
}

#[rstest]
// Detailed output includes suggestion metadata.
#[case::cmd(
    "test-",
    r#"{value: test-cmd, span: {start: 0, end: 5}, description: "", append_whitespace: true, match_indices: [0, 1, 2, 3, 4], kind: command, type: custom}"#
)]
#[case::int(
    "test-cmd --int ",
    r#"{value: "1", span: {start: 15, end: 15}, append_whitespace: true, kind: value, type: int}"#
)]
#[case::string(
    "test-cmd --string ",
    "{value: a, span: {start: 18, end: 18}, append_whitespace: true, kind: value, type: string}"
)]
fn commandline_test_complete_detailed(#[case] cmd: &str, #[case] expected: &str) -> TestResult {
    run_test(
        &format!(
            "
            def complete-int [] {{ [ 1 ] }}
            def test-cmd [
                --int: int@complete-int,
                --string: string@[a],
            ] {{}}\n\
            \n\
            '{cmd}' | commandline complete --detailed | first | to nuon"
        ),
        expected,
    )
}

#[rstest]
#[case::invalid_input("123 | commandline complete", "command doesn't support int input")]
#[case::invalid_type(
    "commandline complete --type foo",
    "one of directory, path, glob, command, variable, env-var"
)]
// `--input` returns the completer input record, not completions; reject flags that shape output.
#[case::input_with_detailed(
    "'ls ' | commandline complete --input --detailed",
    "cannot be used with --input"
)]
#[case::input_with_type(
    "'ls ' | commandline complete --input --type path",
    "cannot be used with --input"
)]
fn commandline_test_complete_invalid_input(
    #[case] cmd: &str,
    #[case] expected_err: &str,
) -> TestResult {
    fail_test(cmd, expected_err)
}

/// `--explain` names the source of each completion and the terms of its score.
#[rstest]
#[case::command(
    "'zzq-ba' | commandline complete --explain | first | select value kind source | to nuon",
    "{value: zzq-bar, kind: command, source: command}"
)]
#[case::flag(
    "'zzq-bar -' | commandline complete --explain | first | select value kind source | to nuon",
    "{value: --flag, kind: flag, source: flag}"
)]
#[case::custom_completer(
    "'zzq-bar --flag a' | commandline complete --explain | first | select value source | to nuon",
    "{value: apple, source: \"custom: nu-complete-fruit\"}"
)]
#[case::list(
    "'zzq-bar --list r' | commandline complete --explain | first | select value source | to nuon",
    "{value: red, source: list}"
)]
// The terms of `why` are the nonzero ones, and they add up to `score`.
#[case::why_adds_up(
    "'zzq-ba' | commandline complete --explain | all {|r| ($r.why | values | math sum) == $r.score} | to nuon",
    "true"
)]
#[case::why_has_only_nonzero_terms(
    "'zzq-ba' | commandline complete --explain | first | get why | values | all {|v| $v != 0} | to nuon",
    "true"
)]
// A completion that nothing ranked has no score.
#[case::unranked(
    "'zzq-bar --unfiltered ' | commandline complete --explain | first | select score why | to nuon",
    "{score: null, why: null}"
)]
fn commandline_test_complete_explain(#[case] cmd: &str, #[case] expected: &str) -> TestResult {
    run_test(
        &format!(
            "
            def nu-complete-fruit [] {{ [apple banana] }}
            def nu-complete-unfiltered [] {{
                {{completions: [one two], options: {{filter: false}}}}
            }}
            def zzq-bar [
                --flag: string@nu-complete-fruit,
                --list: string@[red green],
                --unfiltered: string@nu-complete-unfiltered,
            ] {{}}\n\
            \n\
            {cmd}"
        ),
        expected,
    )
}

#[rstest]
#[case::with_detailed(
    "'ls ' | commandline complete --explain --detailed",
    "cannot be used with --explain"
)]
#[case::with_input(
    "'ls ' | commandline complete --input --explain",
    "cannot be used with --input"
)]
fn commandline_test_complete_explain_conflicts(
    #[case] cmd: &str,
    #[case] expected_err: &str,
) -> TestResult {
    fail_test(cmd, expected_err)
}

/// `--input` reports the resolved cursor and declared shape.
#[rstest]
#[case::command("test-", "{kind: command}")]
#[case::flag_name("test-cmd --", "{kind: flag-name}")]
#[case::flag_value(
    "test-cmd --string ",
    "{kind: flag-value, flag: string, shape: string}"
)]
#[case::short_flag_value("test-cmd -s ", "{kind: flag-value, flag: string, shape: string}")]
// Short-only flags still report their declared shape.
#[case::short_only_flag_value("test-cmd -e ", "{kind: flag-value, flag: e, shape: directory}")]
#[case::positional("test-cmd ", "{kind: positional, index: 0, shape: string}")]
#[case::variable("$ni", "{kind: variable}")]
fn commandline_test_complete_input_cursor(#[case] cmd: &str, #[case] expected: &str) -> TestResult {
    run_test(
        &format!(
            "
            def test-cmd [
                first?: string,
                --string(-s): string@[a],
                -e: directory,
            ] {{}}\n\
            \n\
            '{cmd}' | commandline complete --input \
            | get place | reject --optional cursor target command arguments input | to nuon"
        ),
        expected,
    )
}

/// The whole record for a flat commandline: one context, head first and the completed
/// token last, and both walks landing on that token.
#[test]
fn commandline_test_complete_input_record() -> TestResult {
    run_test(
        "def test-cmd [first?: string] {}\n\
        'test-cmd ab' | commandline complete --input | to nuon",
        "{token: {text: ab, kind: value, span: {start: 9, end: 11}}, \
place: {cursor: 11, target: {start: 9, end: 11}, kind: positional, index: 0, shape: string, arguments: {}, \
command: [test-cmd, ab], input: {type: nothing}}, buffer: \"test-cmd ab\"}",
    )
}

/// `place.command` is the command the cursor is in, not the whole line (#19016).
#[test]
fn commandline_test_complete_input_place_command() -> TestResult {
    run_test(
        "'ls | cargo bld' | commandline complete --input | get place.command | to nuon",
        "[cargo, bld]",
    )
}

/// `place.command` is one shell word per argument: a joined flag stays whole, a spaced
/// one splits, and a quoted string, list, closure, cell path, or spread is one word.
#[rstest]
#[case::joined_flag("test-cmd --flag=val x", "[test-cmd, \"--flag=val\", x]")]
#[case::spaced_flag("test-cmd --flag val x", "[test-cmd, --flag, val, x]")]
#[case::spaced_flag_with_equals("test-cmd --flag foo=bar x", "[test-cmd, --flag, \"foo=bar\", x]")]
#[case::short_flag("test-cmd -f val x", "[test-cmd, -f, val, x]")]
#[case::switch("test-cmd --on x", "[test-cmd, --on, x]")]
#[case::quoted("test-cmd \"a b\" x", "[test-cmd, \"\\\"a b\\\"\", x]")]
#[case::list("test-cmd [a b", "[test-cmd, \"[a b\"]")]
#[case::closure("test-cmd {|x| $x } fil", "[test-cmd, \"{|x| $x }\", fil]")]
#[case::cell_path("test-cmd $env.HOME x", "[test-cmd, \"$env.HOME\", x]")]
#[case::spread("test-cmd ...$args x", "[test-cmd, \"...$args\", x]")]
fn commandline_test_complete_input_place_command_words(
    #[case] line: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(
        &format!(
            "def test-cmd [--flag (-f): string, --on, ...rest] {{}}\n\
            let args = [a]\n\
            '{line}' | commandline complete --input | get place.command | to nuon"
        ),
        expected,
    )
}

/// An alias head stands for its expansion, so a completer sees the real command the way
/// it did before 0.116, through nested aliases too. `^` bypasses the alias and stays a
/// plain word.
#[rstest]
#[case::external_alias("gco ma", "[git, checkout, ma]")]
#[case::external_alias_empty_slot("gco ", "[git, checkout, \"\"]")]
#[case::internal_alias("ll --a", "[ls, -l, --a]")]
#[case::nested_external_alias("gcm x", "[git, checkout, main, x]")]
#[case::nested_internal_alias("lla x", "[ls, -l, -a, x]")]
#[case::caret_bypasses_alias("^gco ma", "[gco, ma]")]
fn commandline_test_complete_input_place_command_expands_aliases(
    #[case] line: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(
        &format!(
            "alias gco = git checkout\n\
            alias ll = ls -l\n\
            alias gcm = gco main\n\
            alias lla = ll -a\n\
            '{line}' | commandline complete --input | get place.command | to nuon"
        ),
        expected,
    )
}

/// An alias declared in the line being completed expands once too: the arguments the
/// parser splices in from the definition are read wherever they sit, on the line or off it.
#[rstest]
#[case::external_alias("alias gco = git checkout; gco ma", "[git, checkout, ma]")]
#[case::external_alias_newline("alias gco = git checkout\ngco ma", "[git, checkout, ma]")]
#[case::internal_alias("alias ll = ls -l; ll x", "[ls, -l, x]")]
fn commandline_test_complete_input_place_command_alias_declared_in_line(
    #[case] line: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(
        &format!("'{line}' | commandline complete --input | get place.command | to nuon"),
        expected,
    )
}

/// An alias shadowing its own target expands once: the parser resolved its head to the
/// real `ls` when the definition was declared.
#[test]
fn commandline_test_complete_input_place_command_self_shadowing_alias() -> TestResult {
    run_test(
        "alias ls = ls -l\n\
        'ls x' | commandline complete --input | get place.command | to nuon",
        "[ls, -l, x]",
    )
}

/// `buffer` is the whole line up to the cursor, with `place` resolving against the command
/// the cursor is actually in — here `test-cmd`'s positional, even though the cursor is nested
/// in a closure.
#[test]
fn commandline_test_complete_input_buffer() -> TestResult {
    run_test(
        "def test-cmd [first?: string] {}\n\
        'ignored | each { test-cmd ab' | commandline complete --input | reject token place.command place.input | to nuon",
        "{place: {cursor: 28, target: {start: 26, end: 28}, kind: positional, index: 0, shape: string, arguments: {}}, \
buffer: \"ignored | each { test-cmd ab\"}",
    )
}

/// `buffer` is the line being completed, so it carries the whole line up to the cursor even
/// where the `commandline` command comes back empty -- e.g. the fresh command after a `;`.
/// This is why an external completer reads `buffer` instead of calling `commandline`.
#[test]
fn commandline_test_complete_input_buffer_survives_a_semicolon() -> TestResult {
    run_test(
        "'foo; ' | commandline complete --input\n\
        | {buffer: $in.buffer, kind: $in.place.kind} | to nuon",
        "{buffer: \"foo; \", kind: command}",
    )
}

/// Resolve a completer named by an alias, through the alias.
#[rstest]
#[case::direct("comp-alias")]
#[case::nested("comp-nested")]
fn commandline_test_complete_alias_as_completer(#[case] completer: &str) -> TestResult {
    run_test(
        &format!(
            "$env.config.completions.algorithm = 'prefix'\n\
            def \"nu-complete a\" [input] {{ [alpha beta] }}\n\
            alias comp-alias = nu-complete a\n\
            alias comp-nested = comp-alias\n\
            def foo [x: string@\"{completer}\"] {{}}\n\
            'foo a' | commandline complete | to nuon"
        ),
        "[alpha]",
    )
}

/// `tokens` is never empty, even where the parser produces none.
#[rstest]
#[case::variable("$")]
#[case::open_paren("(")]
#[case::open_bracket("[")]
#[case::bare_flag("cmd --")]
#[case::cell_path("$env.")]
#[case::assignment("a=b")]
#[case::unclosed_quote("cmd \"un")]
fn commandline_test_complete_input_tokens_never_empty(#[case] line: &str) -> TestResult {
    run_test(
        &format!("('{line}' | commandline complete --input | get token | is-empty)"),
        "false",
    )
}

/// A failing parameter completer is empty, not the working directory; a failing external
/// one still falls back to files.
#[test]
fn commandline_test_complete_failing_completer_is_empty() -> TestResult {
    run_test(
        "def \"nu-complete boom\" [input] { error make {msg: boom} }\n\
        def foo [x: string@\"nu-complete boom\"] {}\n\
        'foo a' | commandline complete | length",
        "0",
    )
}

/// A token the parser consumes outright (a bare `--`) still gets a slot, so `cursor.token`
/// and `replacing` always have one to point at.
#[rstest]
#[case::bare_flag("cmd --", "{text: --, kind: flag}")]
#[case::trailing_slot("cmd ", r#"{text: "", kind: value}"#)]
#[case::partial_flag("cmd --al", "{text: --al, kind: flag}")]
fn commandline_test_complete_input_last_token(
    #[case] line: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(
        &format!(
            "def cmd [--alpha, --beta] {{}}\n\
            '{line}' | commandline complete --input \
            | get token | select text kind | to nuon"
        ),
        expected,
    )
}

/// A closure flattens to its delimiters and the padding around them, so the cursor in a
/// trailing gap must not land on whitespace: `each { ls ⌶` is completing `ls`'s first
/// argument, an empty slot, and never the space before it.
#[rstest]
#[case::closure("each { ls ", "{type: nothing}")]
#[case::nested_closure("do { each { ls ", "{type: nothing}")]
#[case::past_a_pipe(
    "ls | each { ls ",
    "{type: \"record<name: string, type: string, size: filesize, modified: datetime>\", \
columns: [[name, type]; [name, string], [type, string], [size, filesize], [modified, datetime]]}"
)]
fn commandline_test_complete_input_skips_whitespace_tokens(
    #[case] line: &str,
    #[case] input: &str,
) -> TestResult {
    run_test(
        &format!("'{line}' | commandline complete --input | to nuon"),
        &format!(
            "{{token: {{text: \"\", kind: value, span: {{start: {cursor}, end: {cursor}}}}}, \
place: {{cursor: {cursor}, target: {{start: {cursor}, end: {cursor}}}, \
kind: positional, index: 0, shape: \"oneof<glob, string>\", arguments: {{}}, command: [ls, \"\"], input: {input}}}, \
buffer: \"{line}\"}}",
            cursor = line.len()
        ),
    )
}

/// The gap inside a closure belongs to the command the gap is in, not the one enclosing it:
/// the buffer spans the whole closure, but `place` resolves to `ls`'s argument (its shape),
/// never `each`'s block.
#[test]
fn commandline_test_complete_input_gap_resolves_inside_the_closure() -> TestResult {
    run_test(
        "'each { ls ' | commandline complete --input\n\
        | {buffer: $in.buffer, kind: $in.place.kind, shape: $in.place.shape} | to nuon",
        "{buffer: \"each { ls \", kind: positional, shape: \"oneof<glob, string>\"}",
    )
}

/// Resolution is as deep as the cursor goes: an external call inside a subexpression inside a
/// pipeline still resolves to the argument it is really completing, while `buffer` keeps the
/// whole line up to the cursor.
#[test]
fn commandline_test_complete_input_resolves_deep_in_subexpressions() -> TestResult {
    run_test(
        "'ls | where a == (^ext ' | commandline complete --input\n\
        | {buffer: $in.buffer, place: ($in.place | reject cursor target command input)} | to nuon",
        "{buffer: \"ls | where a == (^ext \", place: {kind: external-arg, index: 0}}",
    )
}

/// Every offset is a byte offset: `é` is two bytes, so the `héllo` token — and the target
/// that replaces it — is six bytes wide, not five.
#[test]
fn commandline_test_complete_input_offsets_are_bytes() -> TestResult {
    run_test(
        "'str replace héllo' | commandline complete --input\n\
        | {token: $in.token.text, width: ($in.place.target.end - $in.place.target.start)} | to nuon",
        "{token: héllo, width: 6}",
    )
}

/// An empty line still resolves: a completer reads the head it is about to complete rather
/// than a null it has to guard against, and the buffer is just empty.
#[test]
fn commandline_test_complete_input_empty_line() -> TestResult {
    run_test(
        "'' | commandline complete --input | to nuon",
        "{token: {text: \"\", kind: head, span: {start: 0, end: 0}}, \
place: {cursor: 0, target: {start: 0, end: 0}, kind: command, command: [\"\"], input: {type: nothing}}, buffer: \"\"}",
    )
}

/// A target may run across tokens, and the `token` runs with it: completing a cell path
/// replaces the whole path, so the whole path is what is being completed. A completer that
/// echoes `$token.text` back leaves the line as it found it, rather than dropping the
/// `na.` its answer would have overwritten.
#[test]
fn commandline_test_complete_input_target_spans_tokens() -> TestResult {
    run_test(
        "'ls | get na.fo' | commandline complete --input\n\
        | {token: $in.token.text, target: $in.place.target} | to nuon",
        "{token: \"na.fo\", target: {start: 9, end: 14}}",
    )
}

/// `--type` selects a built-in completion source.
#[rstest]
#[case::command(
    "def my-unique-cmd [] {}",
    "'my-unique' | commandline complete --type command",
    "[my-unique-cmd]"
)]
#[case::variable(
    "",
    "'$n' | commandline complete --type variable | where $it == '$nu'",
    r#"["$nu"]"#
)]
#[case::env_var(
    "$env.MY_UNIQUE_EV = 1",
    "'MY_UNIQUE' | commandline complete --type env-var",
    "[MY_UNIQUE_EV]"
)]
fn commandline_test_complete_type_sources(
    #[case] setup: &str,
    #[case] complete: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(&format!("{setup}\n{complete} | to nuon"), expected)
}

/// `fallback: true` merges custom and command-wide completions.
#[test]
fn commandline_test_complete_fallthrough_stacks_completers() -> TestResult {
    run_test(
        "def per-arg [token] { {completions: [static-a], fallback: true} }\n\
        def cmd-wide [token] { [wide-x] }\n\
        @complete cmd-wide\n\
        def --wrapped my-cmd [x: string@per-arg, ...rest] {}\n\
        'my-cmd ' | commandline complete | to nuon",
        "[static-a, wide-x]",
    )
}

/// Without `fallback`, the parameter completer claims the slot.
#[test]
fn commandline_test_complete_without_fallthrough_claims_the_slot() -> TestResult {
    run_test(
        "def per-arg [token] { [static-a] }\n\
        def cmd-wide [token] { [wide-x] }\n\
        @complete cmd-wide\n\
        def --wrapped my-cmd [x: string@per-arg, ...rest] {}\n\
        'my-cmd ' | commandline complete | to nuon",
        "[static-a]",
    )
}

/// Custom suggestions preserve detailed metadata.
#[rstest]
#[case::kind("kind: directory", "get kind", "directory")]
#[case::append_whitespace("append_whitespace: true", "get append_whitespace", "true")]
fn commandline_test_complete_custom_suggestion_fields(
    #[case] field: &str,
    #[case] project: &str,
    #[case] expected: &str,
) -> TestResult {
    run_test(
        &format!(
            "def comp [token] {{ [{{value: foo, {field}}}] }}\n\
            def my-cmd [x: string@comp] {{}}\n\
            'my-cmd f' | commandline complete --detailed | first | {project}"
        ),
        expected,
    )
}
