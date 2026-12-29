use nu_test_support::prelude::*;
use rstest::rstest;

// The tokens an alias expands to come from the alias definition, so they have no position
// in the input and their span is null. `--json` must agree with the table output.

#[rstest]
#[case::table("ast 's -x' --flatten")]
#[case::json("ast 's -x' --flatten --json | from json")]
fn flatten_external_alias_reports_the_alias_name(#[case] code: &str) -> Result {
    let mut tester = test();
    let () = tester.run("alias s = myserver --port (pwd)")?;

    tester.run(code).expect_value_eq(test_value!([
        {content: "s", shape: "shape_external", span: {start: 0, end: 1}},
        {content: "--port", shape: "shape_externalarg", span: {start: (), end: ()}},
        {content: "(", shape: "shape_block", span: {start: (), end: ()}},
        {content: "pwd", shape: "shape_internalcall", span: {start: (), end: ()}},
        {content: ")", shape: "shape_block", span: {start: (), end: ()}},
        {content: "-x", shape: "shape_externalarg", span: {start: 2, end: 4}},
    ]))
}

#[rstest]
#[case::table("ast 'echo (l -a)' --flatten")]
#[case::json("ast 'echo (l -a)' --flatten --json | from json")]
fn flatten_nested_internal_alias_has_no_position_for_its_body(#[case] code: &str) -> Result {
    let mut tester = test();
    let () = tester.run("alias l = ls -l")?;

    tester.run(code).expect_value_eq(test_value!([
        {content: "echo", shape: "shape_internalcall", span: {start: 0, end: 4}},
        {content: "-l", shape: "shape_flag", span: {start: (), end: ()}},
        {content: "(", shape: "shape_block", span: {start: 5, end: 6}},
        {content: "l", shape: "shape_internalcall", span: {start: 6, end: 7}},
        {content: "-a", shape: "shape_flag", span: {start: 8, end: 10}},
        {content: ")", shape: "shape_block", span: {start: 10, end: 11}},
    ]))
}

// The delimiters of a subexpression or closure lie between it and the tokens written inside
// it, wherever the tokens an alias expands to come from. Rows with a position stay in order.
#[rstest]
#[case::external_head_sorts_at_alias_name("echo 1 (s -x)", test_value!([
    {content: "echo", shape: "shape_internalcall", span: {start: 0, end: 4}},
    {content: "1", shape: "shape_int", span: {start: 5, end: 6}},
    {content: "(", shape: "shape_block", span: {start: 7, end: 8}},
    {content: "s", shape: "shape_external", span: {start: 8, end: 9}},
    {content: "-x", shape: "shape_externalarg", span: {start: 10, end: 12}},
    {content: ")", shape: "shape_block", span: {start: 12, end: 13}},
]))]
#[case::external_head_alone("echo (s)", test_value!([
    {content: "echo", shape: "shape_internalcall", span: {start: 0, end: 4}},
    {content: "(", shape: "shape_block", span: {start: 5, end: 6}},
    {content: "s", shape: "shape_external", span: {start: 6, end: 7}},
    {content: ")", shape: "shape_block", span: {start: 7, end: 8}},
]))]
#[case::internal_body_last("echo (l)", test_value!([
    {content: "echo", shape: "shape_internalcall", span: {start: 0, end: 4}},
    {content: "-l", shape: "shape_flag", span: {start: (), end: ()}},
    {content: "(", shape: "shape_block", span: {start: 5, end: 6}},
    {content: "l", shape: "shape_internalcall", span: {start: 6, end: 7}},
    {content: ")", shape: "shape_block", span: {start: 7, end: 8}},
]))]
#[case::closure("do { l }", test_value!([
    {content: "do", shape: "shape_internalcall", span: {start: 0, end: 2}},
    {content: "-l", shape: "shape_flag", span: {start: (), end: ()}},
    {content: "{ ", shape: "shape_closure", span: {start: 3, end: 5}},
    {content: "l", shape: "shape_internalcall", span: {start: 5, end: 6}},
    {content: " }", shape: "shape_closure", span: {start: 6, end: 8}},
]))]
fn flatten_alias_keeps_delimiters_and_order(#[case] code: &str, #[case] expected: Value) -> Result {
    let mut tester = test();
    let () = tester.run("alias s = ^myserver; alias l = ls -l")?;

    tester
        .run(format!("ast '{code}' --flatten"))
        .expect_value_eq(expected)
}

// A file the input sources is parsed after the input, so an alias defined there has body
// spans past its end.
#[test]
fn flatten_alias_from_sourced_file_has_no_position_for_its_body(playground: Playground) -> Result {
    playground.file("aliases.nu", "alias l = ls -l\n")?;

    test()
        .cwd(playground.path())
        .run("ast 'source aliases.nu; l -a' --flatten")
        .expect_value_eq(test_value!([
            {content: "source", shape: "shape_internalcall", span: {start: 0, end: 6}},
            {content: "aliases.nu", shape: "shape_filepath", span: {start: 7, end: 17}},
            {content: ";", shape: "shape_semicolon", span: {start: 17, end: 18}},
            {content: "l", shape: "shape_internalcall", span: {start: 19, end: 20}},
            {content: "-a", shape: "shape_flag", span: {start: 21, end: 23}},
            {content: "-l", shape: "shape_flag", span: {start: (), end: ()}},
        ]))
}

#[rstest]
#[case::table("ast 'ls; ls' --flatten")]
#[case::json("ast 'ls; ls' --flatten --json | from json")]
fn flatten_preserves_semicolons_between_pipelines(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(test_value!([
        {content: "ls", shape: "shape_internalcall", span: {start: 0, end: 2}},
        {content: ";", shape: "shape_semicolon", span: {start: 2, end: 3}},
        {content: "ls", shape: "shape_internalcall", span: {start: 4, end: 6}},
    ]))
}

#[test]
fn flatten_preserves_semicolons_in_module() -> Result {
    test()
        .run("ast 'module m { export def a [] {}; export def b [] {} }' --flatten")
        .expect_value_eq(test_value!([
            {content: "module", shape: "shape_internalcall", span: {start: 0, end: 6}},
            {content: "m", shape: "shape_string", span: {start: 7, end: 8}},
            {content: "{ ", shape: "shape_block", span: {start: 9, end: 11}},
            {content: "export def", shape: "shape_internalcall", span: {start: 11, end: 21}},
            {content: "a", shape: "shape_string", span: {start: 22, end: 23}},
            {content: "[]", shape: "shape_signature", span: {start: 24, end: 26}},
            {content: "{}", shape: "shape_closure", span: {start: 27, end: 29}},
            {content: ";", shape: "shape_semicolon", span: {start: 29, end: 30}},
            {content: "export def", shape: "shape_internalcall", span: {start: 31, end: 41}},
            {content: "b", shape: "shape_string", span: {start: 42, end: 43}},
            {content: "[]", shape: "shape_signature", span: {start: 44, end: 46}},
            {content: "{}", shape: "shape_closure", span: {start: 47, end: 49}},
            {content: " }", shape: "shape_block", span: {start: 49, end: 51}},
        ]))
}

#[test]
fn flatten_preserves_semicolons_in_loop_with_in() -> Result {
    test()
        .run("ast 'for x in [1] { $in; ls }' --flatten")
        .expect_value_eq(test_value!([
            {content: "for", shape: "shape_internalcall", span: {start: 0, end: 3}},
            {content: "x", shape: "shape_vardecl", span: {start: 4, end: 5}},
            {content: "in", shape: "shape_keyword", span: {start: 6, end: 8}},
            {content: "[", shape: "shape_list", span: {start: 9, end: 10}},
            {content: "1", shape: "shape_int", span: {start: 10, end: 11}},
            {content: "]", shape: "shape_list", span: {start: 11, end: 12}},
            {content: "{ ", shape: "shape_block", span: {start: 13, end: 15}},
            {content: "$in", shape: "shape_variable", span: {start: 15, end: 18}},
            {content: ";", shape: "shape_semicolon", span: {start: 18, end: 19}},
            {content: "ls", shape: "shape_internalcall", span: {start: 20, end: 22}},
            {content: " }", shape: "shape_block", span: {start: 22, end: 24}},
        ]))
}

#[test]
fn ast_json_includes_semicolon_spans() -> Result {
    test()
        .run("ast 'ls; ls' --json | get block | from json | get semicolons | get span_source")
        .expect_value_eq(test_value!([";"]))
}

#[test]
fn std_structure_leaves_out_alias_body_tokens() -> Result {
    let mut tester = test();
    let () = tester.run("alias l = ls -l")?;

    tester
        .run("use std/util structure; structure 'l -a'")
        .expect_value_eq(test_value!([
            {text: "l", kind: "internalcall", span: {start: 0, end: 1}},
            {text: "-a", kind: "flag", span: {start: 2, end: 4}},
        ]))
}

#[test]
fn flatten_semicolon_precedes_env_shorthand_alias_expansion() -> Result {
    test()
        .run("ast 'alias l = ls -l; FOO=bar l -a' --flatten")
        .expect_value_eq(test_value!([
            {content: "alias", shape: "shape_internalcall", span: {start: 0, end: 5}},
            {content: "l", shape: "shape_string", span: {start: 6, end: 7}},
            {content: "=", shape: "shape_keyword", span: {start: 8, end: 9}},
            {content: "ls", shape: "shape_internalcall", span: {start: 10, end: 12}},
            {content: "-l", shape: "shape_flag", span: {start: 13, end: 15}},
            {content: ";", shape: "shape_semicolon", span: {start: 15, end: 16}},
            {content: "-l", shape: "shape_flag", span: {start: 13, end: 15}},
            {content: "FOO", shape: "shape_string", span: {start: 17, end: 20}},
            {content: "=", shape: "shape_record", span: {start: 20, end: 21}},
            {content: "bar", shape: "shape_string", span: {start: 21, end: 24}},
            {content: "l", shape: "shape_internalcall", span: {start: 25, end: 26}},
            {content: "-a", shape: "shape_flag", span: {start: 27, end: 29}},
        ]))
}
