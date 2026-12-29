use std::collections::HashMap;

use crate::repl::tests::{TestResult, fail_test, run_test, run_test_contains};
use miette::Diagnostic;
use nu_experimental::ENFORCE_RUNTIME_ANNOTATIONS;
use nu_protocol::Type;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn chained_operator_typecheck() -> TestResult {
    run_test("1 != 2 and 3 != 4 and 5 != 6", "true")
}

#[test]
fn type_in_list_of_this_type() -> TestResult {
    run_test("42 in [41 42 43]", "true")
}

#[test]
fn type_in_list_of_non_this_type() -> TestResult {
    fail_test(
        "'hello' in [41 42 43]",
        "nu::parser::operator_incompatible_types",
    )
}

#[test]
fn number_int() -> TestResult {
    run_test("def foo [x:number] { $x }; foo 1", "1")
}

#[test]
fn int_record_mismatch() -> TestResult {
    fail_test("def foo [x:int] { $x }; foo {}", "expected int")
}

#[test]
fn number_float() -> TestResult {
    run_test("def foo [x:number] { $x }; foo 1.4", "1.4")
}

#[test]
fn date_minus_duration() -> TestResult {
    let input = "2023-04-22 - 2day | format date %Y-%m-%d";
    let expected = "2023-04-20";
    run_test(input, expected)
}

#[test]
fn duration_minus_date_not_supported() -> TestResult {
    fail_test(
        "2day - 2023-04-22",
        "nu::parser::operator_incompatible_types",
    )
}

#[test]
fn date_plus_duration() -> TestResult {
    let input = "2023-04-18 + 2day | format date %Y-%m-%d";
    let expected = "2023-04-20";
    run_test(input, expected)
}

#[test]
fn duration_plus_date() -> TestResult {
    let input = "2024-11-10T00:00:00-00:00 + 4hr | format date";
    let expected = "Sun, 10 Nov 2024 04:00:00 +0000";
    run_test(input, expected)
}

#[test]
fn block_not_first_class_def() -> TestResult {
    fail_test(
        "def foo [x: block] { do $x }",
        "Blocks are not support as first-class values",
    )
}

#[test]
fn block_not_first_class_let() -> TestResult {
    fail_test(
        "let x: block = { 3 }",
        "Blocks are not support as first-class values",
    )
}

#[test]
fn record_subtyping() -> TestResult {
    run_test(
        "def test [rec: record<name: string, age: int>] { $rec | describe };
        test { age: 4, name: 'John' }",
        "record<age: int, name: string>",
    )
}

#[test]
fn record_subtyping_2() -> TestResult {
    run_test(
        "def test [rec: record<name: string, age: int>] { $rec | describe };
        test { age: 4, name: 'John', height: '5-9' }",
        "record<age: int, name: string, height: string>",
    )
}

#[test]
fn record_subtyping_3() -> TestResult {
    fail_test(
        "def test [rec: record<name: string, age: int>] { $rec | describe };
        test { name: 'Nu' }",
        "expected",
    )
}

#[test]
fn record_subtyping_allows_general_record() -> TestResult {
    run_test(
        "def test []: record<name: string, age: int> -> string { $in; echo 'success' };
        def underspecified []: nothing -> record {{name:'Douglas', age:42}};
        underspecified | test",
        "success",
    )
}

#[test]
fn record_subtyping_allows_record_after_general_command() -> TestResult {
    run_test(
        "def test []: record<name: string, age: int> -> string { $in; echo 'success' };
        {name:'Douglas', surname:'Adams', age:42} | select name age | test",
        "success",
    )
}

#[test]
fn record_subtyping_allows_general_inner() -> TestResult {
    run_test(
        "def merge_records [other: record<bar: int>]: record<foo: string> -> record<foo: string, bar: int> { merge $other }",
        "",
    )
}

#[test]
fn record_subtyping_works() -> TestResult {
    run_test(
        r#"def merge_records [other: record<bar: int>] { "" }; merge_records {"bar": 3, "foo": 4}"#,
        "",
    )
}

#[rstest]
// [ int, number ] is widened to list<number>
#[case("let n: number = 1; let foo = [ 1, $n ];", "list<number>")]
// supertype of list elements (records)
#[case("let foo = [ { a: 1 }, { a: 1, b: 2 } ];", "list<record<a: int>>")]
// [ list supertype, table ]
#[case(
    "let foo = [ [ { a: 1 } ], [ [a, b]; [1, 2] ] ];",
    "list<oneof<list<record<a: int>>, table<a: int, b: int>>>"
)]
// [ list, table supertype ]
#[case(
    "let foo = [ [{ a: 1, b: 2 }], [ [a]; [1] ] ];",
    "list<oneof<list<record<a: int, b: int>>, table<a: int>>>"
)]
// disjoint element types: empty element supertype
#[case(
    "let foo = [[ [bar]; [1] ], [ { baz: 1 } ] ];",
    "list<oneof<table<bar: int>, list<record<baz: int>>>>"
)]
// `bar: int` and `bar: number` are widened to table<bar: number>
#[case(
    "let n: number = 1; let foo = [ [bar]; [1], [$n] ];",
    "table<bar: number>"
)]
// supertype of table values (records)
#[case(
    "let foo = [ [item]; [ {a: 1} ], [ {a: 1, b: 1 } ] ];",
    "table<item: record<a: int>>"
)]
// disjoint table values: oneof
#[case("let foo = [ [bar]; [1], [true] ];", "table<bar: oneof<int, bool>>")]
#[case(
    "let a: any = 1; let b: int = 2; let foo = [ [bar]; [$a], [$b] ];",
    "table<bar: any>"
)]
#[test]
fn collection_supertype_inference(
    #[case] assignment: &str,
    #[case] expected_type: &str,
) -> TestResult {
    run_test(
        &format!(r#"{assignment} scope variables | where name == "$foo" | first | get type"#),
        expected_type,
    )
}

#[test]
fn pipeline_oneof() -> TestResult {
    // Empty is compatible with oneof<nothing, ..>
    run_test(
        "def f []: [oneof<int, nothing> -> nothing] { describe }; f",
        "nothing",
    )?;
    // ByteStream is compatible with oneof<binary, ..>
    run_test(
        "def f []: [oneof<int, binary> -> nothing] { describe }; [0x[01]] | bytes collect | f",
        "binary (stream)",
    )?;
    // ListStream is compatible with oneof<list, ..>>
    run_test(
        "def f []: [oneof<string, list<int>> -> nothing] { describe }; [1] | each {} | f",
        "list<int> (stream)",
    )
}

#[rstest]
#[case::filter_output_union(
    "
    let pending = ([a] | each {} | collect | skip 0)
    for item in $pending {}
    "
)]
#[case::union_of_iterables(
    "
    def choose []: nothing -> oneof<list<list<string>>, list<int>> {
        [[a]]
    }
    for item in (choose) {}
    "
)]
#[case::static_list_source(
    "
    let pending: oneof<table, binary, list<int>> = [1 2 3]
    for item in $pending {}
    "
)]
#[case::static_table_source(
    "
    let pending: oneof<table, binary, list<int>> = [[a b]; [1 2], [3 4]]
    for item in $pending {}
    "
)]
#[case::static_binary_source(
    "
    let pending: oneof<table, binary, list<int>> = 0x[deadbeef]
    for item in $pending {}
    "
)]
#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn for_loop_item_type_from_iterable_union(#[case] input: &str) -> Result {
    // should return nothing
    let () = test().run(input)?;
    Ok(())
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn for_loop_incorrect_type_raises_error() -> Result {
    let code = "
        def incorrectly_typed_stream []: nothing -> list<int> {
            # using `each`:
            # - erases the type: bypassing parse time type checking
            # - returns a stream rather than a value: bypassing runtime type checking
            [a b c] | each {}
        }

        for item in (incorrectly_typed_stream) {}
    ";
    let err = test().run(code).expect_shell_error()?;

    assert_eq!(err.code().unwrap().to_string(), "nu::shell::type_mismatch");

    let labels = err
        .labels()
        .into_iter()
        .flatten()
        .filter_map(|label| label.label().map(String::from))
        .collect::<Vec<_>>();

    assert_contains("the value is a string".to_string(), &labels);
    assert_contains("expected int, got string".to_string(), &labels);

    Ok(())
}

/// A runtime type error for a record or list names the fields and items that fail, and leaves
/// out the ones that match, such as an empty list for `list<string>` (#19501).
#[rstest]
#[case::missing_field_beside_empty_lists(
    r#"
    type Cfg = record<a: int, b: int, c: list<int>, d: list<string>, e: list<string>, f: list<string>, g: int, h: int>
    let x: Cfg = ('{"a": 1, "b": 3, "c": [], "d": [], "e": [], "f": [], "g": 3}' | from json)
    "#,
    "nu::shell::type_mismatch",
    Some("missing field `h: int`")
)]
#[case::nested_field(
    r#"let x: record<config: record<chapter: int>> = ('{"config": {"chapter": "one"}}' | from json)"#,
    "nu::shell::type_mismatch",
    Some("field `config.chapter`: expected int, got string")
)]
#[case::table_row(
    r#"let t: table<name: string, size: int> = ('[{"name": "a", "size": 1}, {"name": "b"}]' | from json)"#,
    "nu::shell::type_mismatch",
    Some("missing field `1.size: int`")
)]
// The path starts at the assigned value, as the error's label does.
#[case::cell_path_assignment(
    r#"
    mut x: record<a: record<b: int>> = {a: {b: 1}}
    $x.a = ('{"b": "s"}' | from json)
    "#,
    "nu::shell::type_mismatch",
    Some("field `b`: expected int, got string")
)]
#[case::scalar_has_no_help(
    r#"let x: int = ('"a"' | from json)"#,
    "nu::shell::type_mismatch",
    None
)]
#[case::command_parameter(
    r#"
    def f [x: record<a: int, b: string, tags: list<string>>] { $x }
    f ('{"a": "1", "tags": ["x", 3]}' | from json)
    "#,
    "nu::shell::cant_convert",
    Some(
        "field `a`: expected int, got string\nmissing field `b: string`\nitem `tags.1`: expected string, got int"
    )
)]
#[case::closure_parameter(
    r#"
    let c = {|x: record<a: string>| $x }
    [('{"a": 1}' | from json)] | each $c
    "#,
    "nu::shell::cant_convert",
    Some("field `a`: expected string, got int")
)]
#[case::spread_flag(
    r#"
    def f [--cfg: record<a: int>] { $cfg }
    let r = ('{"cfg": {"a": "x"}}' | from json)
    f ...$r
    "#,
    "nu::shell::cant_convert",
    Some(
        "spread field `cfg` does not match the type of `--cfg`\nfield `a`: expected int, got string"
    )
)]
#[nu_test_support::test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn runtime_mismatch_names_failing_fields(
    #[case] code: &str,
    #[case] error_code: &str,
    #[case] help: Option<&str>,
) -> Result {
    let err = test().run(code).expect_shell_error()?;

    assert_eq!(err.code().unwrap().to_string(), error_code);
    assert_eq!(err.help().map(|help| help.to_string()).as_deref(), help);

    Ok(())
}

#[rstest]
#[case::record_new_field(r#"mut x = { a: 1 }; $x.b = 1; $x.b = "s""#)]
#[case::record_nested_field(r#"mut x = { a: { b: 1 } }; $x.a.c = 1; $x.a.c = "s""#)]
#[case::record_optional_field(r#"mut x = {}; $x.a? = 1; $x.a? = "s""#)]
#[case::table_new_column(r#"mut t = [[a]; [1]]; $t.b = 1; $t.b = "s""#)]
#[case::list_new_column(r#"mut l = [{a: 1}]; $l.b = 1; $l.b = "s""#)]
#[nu_test_support::test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn mutable_cell_path_rejects_type_change_after_upsert(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;

    assert_eq!(err.code().unwrap().to_string(), "nu::shell::type_mismatch");

    let labels = err
        .labels()
        .into_iter()
        .flatten()
        .filter_map(|label| label.label().map(String::from))
        .collect::<Vec<_>>();
    assert_contains("expected int, got string".to_string(), &labels);

    Ok(())
}

#[rstest]
#[case::record_new_field(
    "mut x = { a: 1 }; $x.b = 1; $x.b = 2; $x | describe",
    "record<a: int, b: int>"
)]
#[case::record_nested_field(
    "mut x = { a: { b: 1 } }; $x.a.c = 1; $x.a.c = 2; $x | describe",
    "record<a: record<b: int, c: int>>"
)]
#[case::record_optional_field("mut x = {}; $x.a? = 1; $x | describe", "record<a: int>")]
#[case::table_new_column(
    "mut t = [[a]; [1]]; $t.b = 1; $t.b = 2; $t | describe",
    "table<a: int, b: int>"
)]
#[case::list_new_column(
    "mut l = [{a: 1}]; $l.b = 1; $l.b = 2; $l | describe",
    "table<a: int, b: int>"
)]
#[case::optional_list_append("mut l = [1 2 3]; $l.3? = 4; $l | describe", "list<int>")]
#[case::any_annotation(
    r#"mut x: any = { a: 1 }; $x.a = "s"; $x | describe"#,
    "record<a: string>"
)]
#[case::field_under_any_annotation(
    r#"mut x: record<a: any> = { a: { b: 1 } }; $x.a.b = "s"; $x | describe"#,
    "record<a: record<b: string>>"
)]
#[case::column_under_list_any_annotation(
    r#"mut l: list<any> = [{ a: 1 }]; $l.a = "s"; $l | describe"#,
    "table<a: string>"
)]
#[case::null_placeholder(
    "mut s = {}; $s.result = null; $s.result = 5; $s | describe",
    "record<result: int>"
)]
#[case::runtime_list_append_same_type(
    "mut s = {}; $s.items = []; for i in 1..3 { $s.items ++= [$i] }; $s.items | to nuon",
    "[1, 2, 3]"
)]
#[case::runtime_list_append_union(
    r#"mut s = {}; $s.items = [1, "a"]; $s.items ++= [2]; $s.items | str join ",""#,
    "1,a,2"
)]
#[case::runtime_table_append_null_column(
    "mut s = {}; $s.rows = [{n: 1} {n: null}]; $s.rows ++= [{n: 2}]; $s.rows | get n | to nuon",
    "[1, null, 2]"
)]
#[nu_test_support::test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn mutable_cell_path_accepts_matching_type(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::record_new_field_add_assign("mut x = { a: 1 }; $x.b = 1; $x.b += 0.5")]
#[case::record_new_field_append_assign(r#"mut x = { a: 1 }; $x.b = [1]; $x.b ++= ["s"]"#)]
#[nu_test_support::test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn mutable_cell_path_compound_assignment_rejects_type_change(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;

    assert_eq!(err.code().unwrap().to_string(), "nu::shell::type_mismatch");

    Ok(())
}

#[test]
fn transpose_into_load_env() -> TestResult {
    run_test(
        "[[col1, col2]; [a, 10], [b, 20]] | transpose --ignore-titles -r -d | load-env; $env.a",
        "10",
    )
}

#[test]
fn in_variable_expression_correct_output_type() -> TestResult {
    run_test(r#"def foo []: nothing -> string { 'foo' | $"($in)" }"#, "")
}

#[test]
fn in_variable_expression_wrong_output_type() -> TestResult {
    fail_test(
        r#"def foo []: nothing -> int { 'foo' | $"($in)" }"#,
        "expected int",
    )
}

#[test]
fn pipeline_input_on_rhs_is_type_checked() -> TestResult {
    fail_test(
        r#"def test []: int -> any { "x" + $in }; 3 | test"#,
        "nu::parser::operator_incompatible_types",
    )
}

#[rstest]
#[case("if true {} else { foo 1 }")]
#[case("if true {} else if (foo 1) == null { }")]
#[case("match 1 { 0 => { foo 1 } }")]
#[case("try { } catch { foo 1 }")]
/// type errors should propagate from `OneOf(Block | Closure | Expression, ..)`
fn in_oneof_block_expected_type(#[case] input: &str) -> TestResult {
    let def = "def foo [bar: bool] {};";

    fail_test(&format!("{def} {input}"), "expected bool")
}

#[test]
fn in_oneof_block_expected_block() -> TestResult {
    fail_test("match 1 { 0 => { try 3 } }", "expected block")
}

#[test]
fn pipeline_multiple_types() -> TestResult {
    // https://github.com/nushell/nushell/issues/15485
    run_test_contains("{year: 2019} | into datetime | date humanize", "years ago")
}

const MULTIPLE_TYPES_DEFS: &str = "
def foo []: [int -> int, int -> string] {
  if $in > 2 { 'hi' } else 4
}
def bar []: [int -> filesize, string -> string] {
  if $in == 'hi' { 'meow' } else { into filesize }
}
";

#[test]
fn pipeline_multiple_types_custom() -> TestResult {
    run_test(
        &format!(
            "{MULTIPLE_TYPES_DEFS}
            5 | foo | str trim"
        ),
        "hi",
    )
}

#[test]
fn pipeline_multiple_types_propagate_string() -> TestResult {
    run_test(
        &format!(
            "{MULTIPLE_TYPES_DEFS}
            5 | foo | bar | str trim"
        ),
        "meow",
    )
}

#[test]
fn pipeline_multiple_types_propagate_int() -> TestResult {
    run_test(
        &format!(
            "{MULTIPLE_TYPES_DEFS}
            2 | foo | bar | format filesize B"
        ),
        "4 B",
    )
}

#[test]
fn pipeline_multiple_types_propagate_error() -> TestResult {
    fail_test(
        &format!(
            "{MULTIPLE_TYPES_DEFS}
            2 | foo | bar | values"
        ),
        "parser::input_type_mismatch",
    )
}

#[test]
fn array_of_wrong_types() -> TestResult {
    fail_test(
        "0..128 | each {} | into string | bytes collect",
        "nu::shell::only_supports_this_input_type",
    )
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn optional_parameters_and_flags_are_nullable() -> Result {
    let mut tester = test();

    let code = "
        def foo [opt_param?: int] {
            let var = $opt_param
        }
        foo
    ";
    let () = tester.run(code)?;

    let code = "
        def foo [--flag: int] {
            let var = $flag
        }
        foo
    ";
    let () = tester.run(code)?;

    Ok(())
}

#[test]
fn pipeline_let_type() -> Result {
    let mut tester = test();

    let code = "
        [1, 2, 3]
        | let list_int
        | into string
        | let list_str
        | str join
        | let str
    ";
    let _: Value = tester.run(code)?;

    let code = "scope variables | select name type | transpose -dr";
    let out: HashMap<String, String> = tester.run(code)?;

    assert_eq!(out["$list_int"], "list<int>");
    assert_eq!(out["$list_str"], "list<string>");
    assert_eq!(out["$str"], "string");

    Ok(())
}

#[test]
fn block_let_rhs_pipeline_input() -> Result {
    let code = r#"
        def only-nothing []: nothing -> string { "hello" }
        def foo []: int -> any { let x = only-nothing; $x + 1 }
        5 | foo
    "#;

    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch(ty, _) if ty == "int"));

    Ok(())
}

#[test]
fn closure_body_input_type_not_inherited_from_pipeline_input() -> Result {
    let mut tester = test();

    let () = tester.run("let fn = 42 | {|| $in ++ 'kB'}")?;
    tester.run("'10' | do $fn").expect_value_eq("10kB")
}

#[test]
fn closure_body_input_type_not_inherited_from_surrounding_command() -> Result {
    let mut tester = test();

    let code = r#"
        def cmd [p: string]: nothing -> string {
            let fn = {|| $in ++ "bar"}
            $p | do $fn
        }
    "#;

    let () = tester.run(code)?;
    tester.run("cmd foo").expect_value_eq("foobar")
}

#[rstest]
#[case::left_out("f {a: 1}", "nothing")]
#[case::null("f {a: 1, b: null}", "nothing")]
#[case::given("f {a: 1, b: x}", "string")]
#[case::left_out_with_an_extra_field("f {a: 1, c: 2}", "nothing")]
#[case::left_out_at_runtime("let r: any = {a: 1}; f $r", "nothing")]
#[case::left_out_at_runtime_with_extra_fields("let r: any = {a: 1, c: 2, d: 3}; f $r", "nothing")]
fn optional_record_field(#[case] call: &str, #[case] expected: &str) -> Result {
    let def = "def f [r: record<a: int, b?: string>] { $r.b? | describe }";
    test()
        .run(format!("{def}; {call}"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::wrong_type("f {a: 1, b: 2}")]
#[case::required_field_missing("f {b: x}")]
fn optional_record_field_mismatch(#[case] call: &str) -> Result {
    let code = format!("def f [r: record<a: int, b?: string>] {{}}; {call}");
    let err = test().run(code).expect_parse_error()?;
    assert!(
        matches!(&err, ParseError::TypeMismatch(ty, ..) if ty.to_string() == "record<a: int, b?: string>"),
        "{err:?}"
    );
    Ok(())
}

#[test]
fn optional_record_field_mismatch_at_runtime() -> Result {
    let code = "def f [r: record<a: int, b?: string>] {}; let r: any = {b: 2}; f $r";
    match test().run(code).expect_shell_error()? {
        ShellError::CantConvert { help, .. } => assert_eq!(
            help.as_deref(),
            Some("missing field `a: int`\nfield `b`: expected string, got int")
        ),
        err => return Err(err.into()),
    }
    Ok(())
}

#[rstest]
#[case::without_a_type("record<b?>", "{}")]
#[case::any("record<a: int, b?: any>", "{a: 1}")]
#[case::quoted_name(r#"record<"b c"?: int>"#, "{a: 1}")]
#[case::nested("record<a: record<b?: int>>", "{a: {}}")]
#[case::in_a_list("list<record<a: int, b?: int>>", "[{a: 1} {a: 2, b: 3}]")]
#[case::table("table<a: int, b?: int>", "[{a: 1} {a: 2, b: 3}]")]
fn optional_field_in_other_types(#[case] ty: &str, #[case] value: &str) -> Result {
    let code = format!("let v: any = {value}; def f [x: {ty}] {{ 'ok' }}; f $v");
    test().run(code).expect_value_eq("ok")
}

#[test]
fn question_mark_in_a_quoted_field_name() -> Result {
    let def = r#"def f [r: record<"b?": int>] { 'ok' }"#;
    test()
        .run(format!(r#"{def}; f {{"b?": 1}}"#))
        .expect_value_eq("ok")?;

    let err = test()
        .run(format!("{def}; f {{a: 1}}"))
        .expect_parse_error()?;
    assert!(
        matches!(&err, ParseError::TypeMismatch(ty, ..) if ty.to_string() == r#"record<"b?": int>"#),
        "{err:?}"
    );
    Ok(())
}

#[test]
fn spread_record_with_an_optional_field() -> Result {
    let code = "
        let opts: record<a: int, b?: int> = {a: 1}
        let copy = {...$opts}
        let full = {...$opts, b: '2'}
        def f [r: record<a: int, b?: int>] { $r.b? | describe }
        def g [r: record<b: string>] { $r.b }
        [(f $copy) (g $full)]
    ";
    test().run(code).expect_value_eq(["nothing", "2"])?;

    // Only one of the spreads has the field, and it can be either of them.
    let code = "
        let a: record<c?: int> = {}
        let b: record<c?: string> = {c: x}
        let r = {...$a, ...$b}
        $r.c
    ";
    test().run(code).expect_value_eq("x")
}

// `list` and `table` don't say what the path gives, so the other type alone isn't the answer.
#[rstest]
#[case::list("list")]
#[case::table("table")]
fn cell_path_in_oneof_with_an_unknown_type(#[case] ty: &str) -> Result {
    let code = format!(
        "def f [x: oneof<{ty}, record<name: string>>] {{ let names: list<string> = $x.name; $names }}
        f [{{name: a}}]"
    );
    test().run(code).expect_value_eq(["a"])
}

#[test]
fn cell_path_below_an_optional_field() -> Result {
    let code = "def f [u: record<address?: record<city: string>>] { let c: int = $u.address.city }";
    let err = test().run(code).expect_parse_error()?;
    assert!(
        matches!(err, ParseError::TypeMismatch(Type::Int, Type::String, _)),
        "{err:?}"
    );
    Ok(())
}

/// With several output types for the same input, the body can give any of them.
#[rstest]
#[case::each_type_used("[nothing -> string, nothing -> int]", "if $x { 'a' } else { 1 }")]
#[case::one_type_unused(
    "[nothing -> string, nothing -> int, nothing -> record]",
    "if $x { 'a' } else { 1 }"
)]
#[case::other_input_between(
    "[nothing -> string, string -> bool, nothing -> int, nothing -> list<int>]",
    "if ($in | is-not-empty) { true } else if $x { 'a' } else { 1 }"
)]
#[nu_test_support::test]
fn body_can_give_one_of_several_outputs(#[case] types: &str, #[case] body: &str) -> Result {
    test()
        .run(format!("def f [x: bool]: {types} {{ {body} }}; f true"))
        .expect_value_eq("a")
}

#[rstest]
#[case::no_output_fits("[nothing -> string, nothing -> int]", "if true { [a] } else { [b] }")]
#[case::fits_another_input("[nothing -> string, string -> bool]", "true")]
#[case::no_record_fits(
    "[nothing -> record<a: int>, nothing -> record<b: string>]",
    "{c: true}"
)]
#[nu_test_support::test]
fn body_has_to_give_one_of_the_outputs(#[case] types: &str, #[case] body: &str) -> Result {
    test()
        .run(format!("def f []: {types} {{ {body} }}"))
        .expect_error_code_eq("nu::parser::output_type_mismatch")
}

/// A `null` in the first value of a `mut` says nothing about the values it takes later.
#[rstest]
#[case::whole_value("mut x = null; $x = 5; $x", 5)]
#[case::field("mut x = {a: null}; $x.a = 5; $x.a", 5)]
#[case::nested_field("mut x = {a: {b: null}}; $x.a.b = 5; $x.a.b", 5)]
#[case::whole_record("mut x = {a: null, b: 1}; $x = {a: 5, b: 2}; $x.a", 5)]
#[case::list_item("mut x = [null]; $x = [5]; $x.0", 5)]
#[case::table_column("mut x = [[a]; [null]]; $x = [[a]; [5]]; $x.0.a", 5)]
#[case::destructured("mut {a: $a} = {a: null}; $a = 5; $a", 5)]
#[nu_test_support::test]
fn null_in_mut_takes_other_values(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// The type still comes from the parts that aren't `null`, and from an annotation.
#[rstest]
#[case::other_field("mut x = {a: null, b: 1}; $x.b = 'c'")]
#[case::annotated("mut x: record<a: nothing> = {a: null}; $x.a = 5")]
#[nu_test_support::test]
fn null_in_mut_keeps_the_rest_of_the_type(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::parser::operator_incompatible_types")
}
