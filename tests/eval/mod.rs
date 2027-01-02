use fancy_regex::Regex;
use nu_protocol::PipelineData;
use nu_test_support::{prelude::*, tester::TestError};
use rstest::rstest;

#[test]
fn record_with_redefined_key() -> Result {
    test()
        .run("{x: 1, x: 2}")
        .expect_error_code_eq("nu::parser::column_defined_twice")
}

#[test]
#[deps(NU)]
fn run_file_parse_error() -> Result {
    let result: CompleteResult = test()
        .cwd("tests/fixtures/eval")
        .run("nu script.nu | complete")?;

    assert_ne!(result.exit_code, 0);
    assert_contains("unknown type", result.stderr);
    Ok(())
}

#[rstest]
#[case::literal_bool("true", true)]
#[case::literal_int("1", 1)]
#[case::literal_float("1.5", 1.5)]
#[case::literal_filesize("30MB", Value::test_filesize(30_000_000))]
#[case::literal_duration("30ms", Value::test_duration(30_000_000))]
#[case::literal_closure_to_nuon("{||} | to nuon --serialize", "\"{||}\"")]
#[case::literal_closure_to_json("{||} | to json --serialize", "\"{||}\"")]
#[case::literal_closure_to_toml("{a: {||}} | to toml --serialize", "a = \"{||}\"\n")]
#[case::literal_closure_to_yaml("{||} | to yaml --serialize", "!closure \"{||}\"\n")]
#[case::literal_string(r#""foobar""#, "foobar")]
#[case::literal_raw_string("r#'bazquux'#", "bazquux")]
// https://github.com/nushell/nushell/issues/18807
#[case::interp_quote_inside_subexpr(r#"$"('" "')""#, "\" \"")]
#[case::interp_double_quote_inside_single_interp(r#"$'(", ")'"#, ", ")]
#[case::interp_nested_parens(r#"$"(1 + (2 * 3))""#, "7")]
#[case::interp_escaped_paren_is_literal(r#"$"\('a')""#, "('a')")]
#[case::interp_escaped_quote_in_nested_string(r#"$"("a\"b")""#, "a\"b")]
#[case::interp_escaped_quote_then_tail(r#"$"("a\"b")c""#, "a\"bc")]
#[case::interp_sequential_subexprs(r#"$"a(1)b(2)""#, "a1b2")]
#[case::interp_nested_interp(r#"$"($"in(2)ner")""#, "in2ner")]
#[case::literal_nothing("null", ())]
#[case::list_spread("[foo bar ...[baz quux]] | length", 4)]
#[case::record_spread("{foo: bar ...{baz: quux}} | columns | length", 2)]
#[case::binary_op_example(
    "(([1 2] ++ [3 4]) == [1 2 3 4]) and (([1] ++ [2 3 4]) == [1 2 3 4])",
    true
)]
#[case::range_from_expressions("(1 + 1)..(2 + 2) | each { |x| $x }", vec![2, 3, 4])]
#[case::list_from_expressions("[('foo' | str upcase) ('BAR' | str downcase)]", vec!["FOO", "bar"])]
#[case::record_from_expressions("{('foo' | str upcase): 42}", test_record! { "FOO" => 42 })]
#[case::call_flag("def flag-test [--flag] { $flag }; flag-test --flag", true)]
#[case::call_named("10.123 | into string --decimals 1", "10.1")]
#[case::let_variable("let foo = 'test'; $foo", "test")]
#[case::constant("const foo = 1 + 2; $foo", 3)]
#[case::mut_variable("mut foo = 'test'; $foo = 'bar'; $foo", "bar")]
#[case::mut_variable_append_assign("mut foo = 'test'; $foo ++= 'bar'; $foo", "testbar")]
#[case::bind_in_variable_to_input("3 | (4 + $in)", 7)]
#[case::if_true("if true { 'foo' }", "foo")]
#[case::if_false("if false { 'foo' }", ())]
#[case::if_else_true("if 5 > 3 { 'foo' } else { 'bar' }", "foo")]
#[case::if_else_false("if 5 < 3 { 'foo' } else { 'bar' }", "bar")]
#[case::match_empty_fallthrough("match 42 { }; 'pass'", "pass")]
#[case::match_value("match 1 { 1 => 'pass', 2 => 'fail' }", "pass")]
#[case::match_value_default("match 3 { 1 => 'fail1', 2 => 'fail2', _ => 'pass' }", "pass")]
#[case::match_value_fallthrough("match 3 { 1 => 'fail1', 2 => 'fail2' }", ())]
#[case::match_variable("match 'pass' { $s => { $s }, _ => { 'fail' } }", "pass")]
#[case::match_variable_in_list("match [fail pass] { [$f, $p] => { $p } }", "pass")]
#[case::match_passthrough_input(
    "'yes' | match [pass fail] { [$p, ..] => (collect { |y| $y ++ $p }) }",
    "yespass"
)]
#[case::while_mutate_var(
    "mut out = ''; mut x = 2; while $x > 0 { $out ++= ($x | into string); $x -= 1 }; $out",
    "21"
)]
#[case::for_list(
    "mut out = ''; for v in [1 2 3] { $out ++= (($v * 2) | into string) }; $out",
    "246"
)]
#[case::for_seq(
    "mut out = ''; for v in (seq 1 4) { $out ++= (($v * 2) | into string) }; $out",
    "2468"
)]
#[case::early_return("do { return 'foo'; 'bar' }", "foo")]
#[case::early_return_from_if("do { if true { return 'pass' }; 'fail' }", "pass")]
#[case::early_return_from_loop("do { loop { return 'pass' } }", "pass")]
#[case::early_return_from_while("do { let x = true; while $x { return 'pass' } }", "pass")]
#[case::early_return_from_for("do { for x in [pass fail] { return $x } }", "pass")]
#[case::try_no_catch("try { error make { msg: foo } }; 'pass'", "pass")]
#[case::try_catch_no_var("try { error make { msg: foo } } catch { 'pass' }", "pass")]
#[case::try_catch_var("try { error make { msg: foo } } catch { |err| $err.msg }", "foo")]
#[case::try_catch_with_non_literal_closure_no_var(
    r#"
        let error_handler = { || "pass" }
        try { error make { msg: foobar } } catch $error_handler
    "#,
    "pass"
)]
#[case::try_catch_with_non_literal_closure(
    "
        let error_handler = { |err| $err.msg }
        try { error make { msg: foobar } } catch $error_handler
    ",
    "foobar"
)]
#[case::row_condition("[[a b]; [1 2] [3 4]] | where a < 3", test_table![
    ["a", "b"];
    [1, 2],
])]
#[case::custom_command(
    r#"
        def cmd [a: int, b: string = 'fail', ...c: string, --x: int] { $"($a)($b)($c)($x)" }
        cmd 42 pass foo --x 30
    "#,
    "42pass[foo]30"
)]
#[nu_test_support::test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn eval_value_eq(#[case] source: &str, #[case] expected: impl IntoValue) -> Result {
    test().run(source).expect_value_eq(expected)
}

#[rstest]
#[case::literal_binary("0x[1f 2f f0] | table --width 80", "(?s)Length.*1f.*2f.*f0")]
#[case::literal_closure("{||} | to nuon --serialize", r#""\{\|\|\}""#)]
#[case::literal_range("0..2..10 | table --width 80", "10")]
#[case::literal_list("[foo bar baz] | table --width 80", "(?s)foo.*bar.*baz")]
#[case::literal_record("{foo: bar, baz: quux} | table --width 80", "(?s)foo.*bar.*baz.*quux")]
#[case::literal_table("[[a b]; [1 2] [3 4]] | table --width 80", "(?s)a.*b.*1.*2.*3.*4")]
#[case::literal_date("2020-01-01T00:00:00Z | format date '%Y'", "2020")]
#[case::call_spread(
    "echo foo bar ...[baz quux nushell] | table --width 80",
    "(?s)foo.*bar.*baz.*quux.*nushell"
)]
fn eval_rendered_matches(#[case] source: &str, #[case] regex: &str) -> Result {
    let actual: String = test().run(source)?;
    let compiled_regex = Regex::new(regex).expect("regex failed to compile");
    assert!(
        compiled_regex.is_match(&actual).unwrap_or(false),
        "eval out does not match: {regex}\n{actual}",
    );
    Ok(())
}

/// A stream of `1`, `2` and then an error, made only when the third item is read.
const STREAM_THEN_ERROR: &str = "def s [] { 1..3 | each {|i| if $i == 3 { 1 / 0 } else { $i } } }";

/// A `$in` read once, at the head of the first statement that uses it, takes the block's input as
/// it streams. Statements before it are setup and get no input. `first 2` stops before the third
/// item is made, so its error never happens. Collecting `$in` first would read all three items
/// and fail.
#[rstest]
#[case::do_block("s | do { $in | first 2 }")]
#[case::after_setup("s | do { let n = 2; $in | first $n }")]
#[case::after_a_value("s | do { null; $in | first 2 }")]
#[case::custom_command_after_setup("def f [] { let n = 2; $in | first $n }; s | f")]
#[case::closure("s | do {|| $in | first 2 }")]
#[case::if_body("s | if true { $in | first 2 }")]
#[case::custom_command("def f [] { $in | first 2 }; s | f")]
#[case::bare_in("def f [] { $in }; s | f | first 2")]
#[case::mid_pipeline("s | $in | first 2")]
#[case::parentheses("s | do { ($in | first 2) }")]
#[case::nested_parentheses("def f [] { (($in | first 2)) | each {|x| $x } }; s | f")]
#[case::parentheses_mid_pipeline("s | ($in | first 2)")]
fn in_at_head_streams_its_input(#[case] code: &str) -> Result {
    test()
        .run_multiple([STREAM_THEN_ERROR, code])
        .expect_value_eq([1, 2])
}

/// Any other read of `$in` still collects the input, so every read sees all of it.
#[rstest]
#[case::read_twice("s | do { $in | first 2; $in | first 2 }")]
#[case::read_twice_after_setup("s | do { let n = 2; $in | first $n; $in | length }")]
#[case::not_at_head_in_parentheses("s | do { ([$in] | flatten | first 2) }")]
#[case::not_at_head("s | do { [$in] | flatten | first 2 }")]
#[case::cell_path("s | do { $in.0 }")]
fn other_in_reads_still_collect(#[case] code: &str) -> Result {
    test()
        .run_multiple([STREAM_THEN_ERROR, code])
        .expect_error_code_eq("nu::shell::division_by_zero")
}

/// A `$in` that passes an external's output on leaves it as it is, so the commands after it get
/// what they get with no `$in`. Collecting the output as bytes keeps its last newline; collecting
/// it into a string drops just that one, both as without `$in`.
#[rstest]
#[case::bytes(
    "0x[61 62 63 0a] | relay | do { $in | into binary | bytes length }",
    "0x[61 62 63 0a] | relay | do { into binary | bytes length }",
    4
)]
#[case::crlf(
    "0x[61 62 63 0d 0a] | relay | do { $in | into binary | bytes length }",
    "0x[61 62 63 0d 0a] | relay | do { into binary | bytes length }",
    5
)]
#[case::hash(
    "0x[61 62 63 0a] | relay | do { $in | hash md5 }",
    "0x[61 62 63 0a] | relay | do { hash md5 }",
    "0bee89b07a248e27c83fc3d5951213c1"
)]
#[case::string(
    "0x[61 62 63 0a 0a] | relay | do { $in | str length }",
    "0x[61 62 63 0a 0a] | relay | do { str length }",
    4
)]
#[case::lines(
    "0x[61 0a 0a 62 0a 0a] | relay | do { $in | lines }",
    "0x[61 0a 0a 62 0a 0a] | relay | do { lines }",
    test_value!(["a", "", "b", ""])
)]
#[case::to_an_external(
    "0x[61 62 63 0a] | relay | do { $in | relay } | into binary | bytes length",
    "0x[61 62 63 0a] | relay | do { relay } | into binary | bytes length",
    4
)]
#[case::block_result(
    "0x[61 62 63 0a] | relay | do { $in } | into binary | bytes length",
    "0x[61 62 63 0a] | relay | into binary | bytes length",
    4
)]
#[case::do_capture_errors(
    "0x[61 62 63 0a] | relay | do -c { $in } | into binary | bytes length",
    "0x[61 62 63 0a] | relay | into binary | bytes length",
    4
)]
#[nu_test_support::test]
#[deps(TESTBIN_RELAY)]
fn in_at_head_passes_an_externals_output_as_is(
    #[case] with_in: &str,
    #[case] without_in: &str,
    #[case] expected: impl IntoValue + Clone,
) -> Result {
    test().run(without_in).expect_value_eq(expected.clone())?;
    test().run(with_in).expect_value_eq(expected)
}

/// A block that uses `$in` gives its input to the first statement that uses `$in`. The statements
/// before it get none, and the statement that uses `$in` gets it as before, so its head and the
/// bodies of an `if` or `match` there still see the input. A command at the head of a later
/// statement gets the input too, whether or not it reads it, and an external there reads it on
/// stdin.
#[rstest]
#[case::setup_gets_none("[1 2 3] | do { let n = length; [$n ($in | length)] }", test_value!([0, 3]))]
#[case::first_statement_keeps_it("[1 2] | do { append $in }", test_value!([1, 2, 1, 2]))]
#[case::command_after_setup("[1 2] | do { let n = 1; append $in }", test_value!([1, 2, 1, 2]))]
#[case::command_ignoring_input_after_setup("5 | do { let n = 2; seq $n $in }", test_value!([2, 3, 4, 5]))]
#[case::custom_command_after_setup(
    "def f [] { let n = 2; seq 1 $in | first $n }; 5 | f",
    test_value!([1, 2])
)]
#[case::command_after_a_value("[1 2] | do { 1; append $in }", test_value!([1, 2, 1, 2]))]
#[case::command_after_an_external("[1 2] | do { cococo x; append $in }", test_value!([1, 2, 1, 2]))]
#[case::if_body_with_setup(
    "[1 2] | if true { let n = 1; append $in }",
    test_value!([1, 2, 1, 2])
)]
#[case::external_after_setup("'abc' | do { let n = 1; cococo $in }", "abc")]
#[case::external_reads_it_after_setup("'relay' | do { let n = 1; ^$in }", "relay")]
#[case::if_body_keeps_it("[1 2] | do { if ($in | is-empty) { 0 } else { length } }", 2)]
#[case::no_in_keeps_it("[1 2 3] | do { length }", 3)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO, TESTBIN_RELAY)]
fn in_block_input_goes_to_first_statement_using_in(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn in_at_head_compiles_without_collect() -> Result {
    let ir: String = test().run("view ir { $in | first 3 }")?;
    assert_contains_not("collect", ir.as_str());
    assert_contains_not("store-variable", ir.as_str());
    let ir: String = test().run("view ir { let n = 3; $in | first $n }")?;
    assert_contains_not("collect", ir.as_str());
    Ok(())
}

/// The input passed through takes the span of `$in`, as loading a collected `$in` gives it, so
/// errors and `metadata` still point at `$in` rather than at where the value came from.
#[test]
fn in_at_head_keeps_the_span_of_in() -> Result {
    test()
        .run("'abc' | do { $in | metadata | get span | view span $in.start $in.end }")
        .expect_value_eq("$in")
}

#[rstest]
#[case::streamed("ls | do { $in } | metadata | get path_columns")]
#[case::collected_multi_read(
    "ls | do { if ($in | is-empty) { [] } else { $in } } | metadata | get path_columns"
)]
#[case::collected_after_inspect(
    "ls | do { let n = ($in | length); $in } | metadata | get path_columns"
)]
fn in_preserves_ls_metadata(#[case] code: &str) -> Result {
    test()
        .cwd("tests/fixtures/eval")
        .run(code)
        .expect_value_eq(["name"])
}

#[test]
fn in_preserves_content_type_metadata_when_collected() -> Result {
    test()
        .run(
            "'abc' | metadata set --content-type text/x-foo | do { let n = ($in | str length); $in } | metadata | get content_type",
        )
        .expect_value_eq("text/x-foo")
}

#[rstest]
#[case::ignores_in("ls | do { [[name]; [House.MD]] } | metadata | get path_columns?")]
#[case::reads_in_then_replaces(
    "ls | do { let n = ($in | length); [[name]; [House.MD]] } | metadata | get path_columns?"
)]
fn ignoring_in_does_not_leak_ls_metadata(#[case] code: &str) -> Result {
    test()
        .cwd("tests/fixtures/eval")
        .run(code)
        .expect_value_eq(())
}

#[test]
fn binary_op_rhs_collects_in_variable() -> Result {
    // Regression test for #18323: a binary op whose RHS collects `$in` (e.g. through `not`,
    // a list literal, or a subexpression) used to clobber the LHS register and emit a
    // `register_uninitialized` compiler error.
    //
    // `$in` (not `$it`) is deliberate: it is the form that triggers the bug. The `$it`
    // equivalent compiles fine on `main`, so it would not guard this regression.
    test()
        .run("[[v]; [1] [2] [6]] | where $in.v > 0 and not ($in.v > 5) | get v")
        .expect_value_eq([1, 2])?;
    test()
        .run("[[v]; [1] [2] [6]] | where ($in.v == 1) or (0..($in.v) | is-empty) | get v")
        .expect_value_eq([1])
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn external_call() -> Result {
    test()
        .run("cococo foo=bar baz")
        .expect_value_eq("foo=bar baz")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn external_call_redirect_pipe() -> Result {
    test()
        .run("cococo foo=bar baz | str upcase")
        .expect_value_eq("FOO=BAR BAZ")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn external_call_redirect_capture() -> Result {
    test()
        .run("echo (cococo foo=bar baz) | str upcase")
        .expect_value_eq("FOO=BAR BAZ")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn external_call_redirect_file(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("cococo hello out> hello.txt")?;
    let read_contents = std::fs::read_to_string(playground.path().join("hello.txt"))?;
    assert_eq!(read_contents.trim(), "hello");
    Ok(())
}

#[test]
fn let_variable_mutate_error() -> Result {
    test()
        .run("let foo = 'test'; $foo = 'bar'; $foo")
        .expect_error_code_eq("nu::parser::assignment_requires_mutable_variable")
}

#[test]
fn constant_assign_error() -> Result {
    test()
        .run("const foo = 1 + 2; $foo = 4; $foo")
        .expect_error_code_eq("nu::parser::assignment_requires_mutable_variable")
}

#[test]
#[deps(NU)]
fn try_catch_external() -> Result {
    test()
        .run("try { nu -c 'exit 1' } catch { $env.LAST_EXIT_CODE }")
        .expect_value_eq(1)
}

#[test]
fn early_return_keeps_metadata() -> Result {
    // An early `return` used to drop pipeline metadata that a value in tail position kept.
    // https://github.com/nushell/nushell/issues/18552
    let code = r#"
        def foo [] { if true { return ("body" | metadata set { merge {my: 302} }) } }
        foo | metadata | get my
    "#;

    test().run(code).expect_value_eq(302)
}

#[test]
fn early_return_keeps_stream() -> Result {
    // An early `return` used to collect its value; it should stay a stream like a value in
    // tail position does. Assert on the pipeline structure rather than `describe` output, so a
    // regression that collects the stream into a list is caught directly.
    let output = test().run_raw("def foo [] { return (1..3 | each { |x| $x }) }; foo")?;
    let PipelineData::ListStream(stream, _) = output.body else {
        panic!("early return should stay a stream")
    };
    stream
        .into_value()
        .map_err(TestError::from)
        .expect_value_eq(vec![1i64, 2, 3])
}

#[test]
fn early_return_with_finally_runs_cleanup_and_keeps_value() -> Result {
    // In-process `print` output isn't captured, so the `finally` block reports through the root
    // job's mailbox (`job send 0`) instead. The recovered message and the returned value confirm
    // the cleanup ran and the early-return value survived it. The pipeline is single-threaded, so
    // by the time `job recv` runs the message is already queued and no timeout is needed.
    let code = r#"
        def foo [] { try { return 1 } finally { "cleanup" | job send 0 } }
        let val = foo;
        {
            finally: (job recv --timeout 0sec),
            returned: $val,
        }
    "#;

    test().run(code).expect_value_eq(test_value!({
        finally: "cleanup",
        returned: 1,
    }))
}

#[test]
fn early_return_with_finally_keeps_metadata() -> Result {
    let code = r#"
        def foo [] { try { return ("body" | metadata set { merge {my: 302} }) } finally { } }
        foo | metadata | get my
    "#;

    test().run(code).expect_value_eq(302)
}

#[test]
fn early_return_not_intercepted_by_catch() -> Result {
    test()
        .run("def foo [] { try { return early } catch { 'caught' } }; foo")
        .expect_value_eq("early")
}

#[test]
fn early_return_in_export_env_stays_in_env_block() -> Result {
    // `return` inside `export-env` ends the environment block; it used to unwind further and
    // abort the enclosing command.
    test()
        .run("def foo [] { export-env { return }; 'after' }; foo")
        .expect_value_eq("after")
}

#[test]
fn early_return_in_export_env_guard_skips_rest_of_env_block() -> Result {
    let code = "
        def foo [] { export-env { if true { return }; $env.FOO = 'set' }; $env.FOO? }
        foo
    ";

    test().run(code).expect_value_eq(())
}

#[test]
#[deps(NU)]
fn early_return_inside_command_does_not_skip_main(playground: Playground) -> Result {
    // A `return` inside a command called at the top level of a script is consumed where the
    // command is called; only a top-level `return` should prevent `main` from running. This runs
    // the `nu` binary because that "skip main" decision lives in file evaluation, not in the
    // in-process engine.
    playground.file(
        "script.nu",
        "def helper [] { return 1 }\nhelper\ndef main [] { print 'main ran' }",
    )?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n script.nu | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_contains("main ran", result.stdout);
    Ok(())
}

#[test]
fn early_return_in_module_export_env_does_not_abort_caller(playground: Playground) -> Result {
    playground.file("mod.nu", "export-env { return }\nexport def hi [] { 'hi' }")?;
    test()
        .cwd(playground.path())
        .run("def foo [] { use mod.nu *; hi }; foo")
        .expect_value_eq("hi")
}

/// `$in` is the same everywhere in the body of a command, also in the blocks of `if`, `for` and so
/// on. Closures and later elements of a pipeline have their own.
#[rstest]
#[case::if_("let x = 1; if true { $in }", ["a", "b"])]
#[case::else_("let x = 1; if false { } else if true { $in }", ["a", "b"])]
#[case::match_("let x = 1; match 1 { _ => { $in } }", ["a", "b"])]
#[case::try_("let x = 1; try { $in }", ["a", "b"])]
#[case::nested("let x = 1; if true { let y = 1; if true { $in } }", ["a", "b"])]
#[case::used_before("let x = $in; if true { $in }", ["a", "b"])]
#[case::used_after("if true { print -n ($in | length) }; $in", ["a", "b"])]
#[case::let_("let x = 1; let y = if true { $in }; $y", ["a", "b"])]
#[case::assignment("mut x = []; $x = if true { $in }; $x", ["a", "b"])]
#[case::in_a_list("[...(if true { $in })]", ["a", "b"])]
#[case::for_("mut x = []; for i in 1..2 { $x ++= [($in | get ($i - 1))] }; $x", ["a", "b"])]
#[case::while_("mut x = []; while ($x | length) < 2 { $x ++= [($in | get ($x | length))] }; $x", ["a", "b"])]
#[case::loop_("loop { return $in }", ["a", "b"])]
#[case::nested_loops("for i in [1] { for j in [1] { return $in } }", ["a", "b"])]
#[case::alias_after("let x = 1; let y = if true { $in }; alias z = ls; $y", ["a", "b"])]
#[case::alias_statement("let y = collect; alias z = if true { $in }; $y", ["a", "b"])]
#[case::closure("[c d] | each { let x = 1; if true { $in } }", ["c", "d"])]
#[case::own_input("let x = 1; [c d] | if true { $in }", ["c", "d"])]
#[case::own_input_in_a_list("let x = 1; [c d] | [...(if true { $in })]", ["c", "d"])]
#[nu_test_support::test]
fn in_is_the_same_in_nested_blocks(#[case] body: &str, #[case] expected: [&str; 2]) -> Result {
    test()
        .run(format!("def f [] {{ {body} }}; [a b] | f"))
        .expect_value_eq(expected)
}

/// All uses of an alias share its blocks, so they keep their own `$in`.
#[rstest]
#[case::after_a_statement("let x = 1; a")]
#[case::in_a_loop("for i in [1] { a }")]
#[case::after_a_statement_in_the_same_source("alias b = if true { $in }; let x = 1; b")]
#[nu_test_support::test]
fn in_of_an_alias_is_left_alone(#[case] code: &str) -> Result {
    test()
        .run_multiple(["alias a = if true { $in }", code])
        .expect_value_eq(())
}

/// A parenthesized `if` with a cell path after it still streams its input.
#[test]
fn if_with_a_cell_path_streams_its_input() -> Result {
    test()
        .run(
            "[1 2]
            | each {|x| if $x == 2 { error make {msg: boom} }; $x }
            | (if true { $in | first 1 }).0",
        )
        .expect_value_eq(1)
}
