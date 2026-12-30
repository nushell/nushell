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
            {content: "l", shape: "shape_internalcall", span: {start: 19, end: 20}},
            {content: "-a", shape: "shape_flag", span: {start: 21, end: 23}},
            {content: "-l", shape: "shape_flag", span: {start: (), end: ()}},
        ]))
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
fn flatten_shapes_the_flags_of_an_extern_call() -> Result {
    let code = "ast --flatten 'extern git [--amend, ...rest]; git commit --amend' \
        | where content == --amend | get shape";
    test()
        .run(code)
        .expect_value_eq(["shape_flag", "shape_flag"])
}
