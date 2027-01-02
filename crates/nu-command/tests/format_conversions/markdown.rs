use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
#[ignore = "incorrect test"]
fn md_empty() -> Result {
    let code = "echo [[]; []] | from json | to md";
    test().run(code).expect_value_eq("")
}

#[test]
fn md_empty_pretty() -> Result {
    let code = r#"echo "{}" | from json | to md -p"#;
    test().run(code).expect_value_eq("")
}

#[test]
fn md_simple() -> Result {
    let code = "echo 3 | to md";
    test().run(code).expect_value_eq("* 3")
}

#[test]
fn md_simple_pretty() -> Result {
    let code = "echo 3 | to md -p";
    test().run(code).expect_value_eq("* 3")
}

#[test]
fn md_table() -> Result {
    let code = "echo [[name]; [jason]] | to md";
    test()
        .run(code)
        .expect_value_eq("| name |\n| --- |\n| jason |")
}

#[test]
fn md_table_pretty() -> Result {
    let code = "echo [[name]; [joseph]] | to md -p";
    test()
        .run(code)
        .expect_value_eq("| name   |\n| ------ |\n| joseph |")
}

#[test]
fn md_table_pretty_aligns_wide_header() -> Result {
    // The wide header must be the widest cell in its column; otherwise
    // .len() in collect_headers produces the same width as .width().
    let code = "[[名前 b]; [x y]] | to md --pretty";
    test()
        .run(code)
        .expect_value_eq("| 名前 | b   |\n| ---- | --- |\n| x    | y   |")
}

#[test]
fn md_table_pretty_centers_wide_cell() -> Result {
    // The centered wide cell must be narrower than the column set by `abcdef`;
    // otherwise .len() in get_centered_string gives the same padding.
    let code = "[{a: 你, b: z} {a: abcdef, b: long}] | to md --pretty --center [a]";
    test().run(code).expect_value_eq(
        "|   a    | b    |\n|:------:| ---- |\n|   你   | z    |\n| abcdef | long |",
    )
}

#[test]
fn md_table_keeps_row_order_with_missing_columns() -> Result {
    let code = "[{a: 1, b: 2} {a: 3} {b: 4} {a: 5}] | to md";
    test()
        .run(code)
        .expect_value_eq("| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 |  |\n|  | 4 |\n| 5 |  |")
}

#[test]
fn md_table_pretty_keeps_row_order_with_missing_columns() -> Result {
    let code = "[{a: 1, b: 2} {a: 3} {b: 4} {a: 5}] | to md --pretty";
    test().run(code).expect_value_eq(
        "| a   | b   |\n| --- | --- |\n| 1   | 2   |\n| 3   |     |\n|     | 4   |\n| 5   |     |",
    )
}

#[test]
fn md_table_with_only_an_empty_column_name() -> Result {
    let code = r#"[{"": 1} {"": 2}] | to md"#;
    test()
        .run(code)
        .expect_value_eq("|  |\n| --- |\n| 1 |\n| 2 |")
}

#[test]
fn md_table_with_empty_column_name_after_other_rows() -> Result {
    let code = r#"[{a: 1} {a: 2} {"": 5}] | to md"#;
    test()
        .run(code)
        .expect_value_eq("|  | a |\n| --- | --- |\n|  | 1 |\n|  | 2 |\n| 5 |  |")
}

#[test]
fn md_per_element_keeps_input_order() -> Result {
    let code = r#"[{h1: "Intro"} {a: 1} {h1: "Next"}] | to md --per-element"#;
    test()
        .run(code)
        .expect_value_eq("# Intro\n| a |\n| --- |\n| 1 |\n\n\n# Next")
}

#[test]
fn md_per_element_splits_different_shapes() -> Result {
    let code = "[{a: 1, b: 2} {c: 3} {ab: 4}] | to md --per-element";
    test().run(code).expect_value_eq(
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n\n\n| c |\n| --- |\n| 3 |\n\n\n| ab |\n| --- |\n| 4 |",
    )
}

#[test]
fn md_per_element_string_does_not_join_record_group() -> Result {
    let code = r#"[{h1: "Title"} "h1"] | to md --per-element"#;
    test().run(code).expect_value_eq("# Title\n* h1")
}

#[rstest::rstest]
#[case::paragraphs(r#"["one\n\ntwo" next] | to md"#, "* one\n\n  two\n* next")]
#[case::carriage_return(r#"["one\r- two" next] | to md"#, "* one\n  - two\n* next")]
#[case::trailing_break(r#"["one\n" next] | to md"#, "* one\n\n* next")]
#[case::ordered(
    r#"["one\r\n- two" next] | to md --list ordered"#,
    "1. one\n   - two\n2. next"
)]
#[case::two_digits(
    r#"[(1..9 | each { into string }) "ten\nmore"] | flatten | to md --list ordered | lines | last 2 | str join (char nl)"#,
    "10. ten\n    more"
)]
#[case::plain(r#"["one\ntwo" next] | to md --list none"#, "one\ntwo\nnext")]
fn md_multiline_list_items(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest::rstest]
#[case::lf(r#"{h1: "first\n# second"} | to md"#, "# first<br># second")]
#[case::crlf(r#"{h2: "a\r\nb\rc"} | to md"#, "## a<br>b<br>c")]
#[case::trailing_break(r#"{h1: "Title\n"} | to md"#, "# Title")]
#[case::trailing_crlf(r#"{h2: "a\r\nb\r\n\r\n"} | to md"#, "## a<br>b")]
#[case::escaped(
    r#"[{h3: "a & b\n*item"} {h1: Next}] | to md --escape-all --per-element"#,
    "### a &amp; b<br>\\*item\n# Next"
)]
fn md_multiline_heading(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn md_combined() -> Result {
    let code = r#"
        def title [] {
            echo [[H1]; ["Nu top meals"]]
        };

        def meals [] {
            echo [[dish]; [Arepa] [Taco] [Pizza]]
        };

        title
        | append (meals)
        | to md --per-element --pretty
    "#;

    test()
        .run(code)
        .expect_value_eq("# Nu top meals\n| dish  |\n| ----- |\n| Arepa |\n| Taco  |\n| Pizza |")
}

#[test]
fn from_md_ast_first_node_type() -> Result {
    let code = "'# Title' | from md --verbose | get 0.type";

    test().run(code).expect_value_eq("h1")
}

#[test]
fn from_md_ast_frontmatter_node() -> Result {
    let code = "'---
title: Demo
---
# Heading' | from md --verbose | get 0.type";

    test().run(code).expect_value_eq("yaml")
}

#[test]
fn from_md_ast_has_position() -> Result {
    let code = "'# Title' | from md --verbose | get 0.position.start.line";

    test().run(code).expect_value_eq(1)
}

#[test]
fn from_md_ast_preserves_interline_text_value() -> Result {
    let code = r#""[a](https://a)
[b](https://b)" | from md --verbose | get 1.attrs.value | str length"#;

    test().run(code).expect_value_eq(1)
}

#[test]
fn from_md_reduced_promotes_heading_text_node() -> Result {
    let code = "'# Title' | from md | get 0.element";

    test().run(code).expect_value_eq("text")
}

#[test]
fn from_md_reduced_inherits_parent_attributes() -> Result {
    // Parent h1 carries depth/level; the promoted text child inherits them.
    let code = "'# Title' | from md | get 0.attributes.depth";

    test().run(code).expect_value_eq(1)
}

#[test]
fn from_md_reduced_merges_parent_and_child_attributes() -> Result {
    // A code fence: parent carries `lang`, child (text) carries no extra attrs.
    // Verifies parent attribute survives on the promoted child row.
    let code = "\"```rust\nhello\n```\" | from md | get 0.attributes.lang";

    test().run(code).expect_value_eq("rust")
}

#[test]
fn md_table_with_repeated_column_shows_last_value() -> Result {
    let code = r#""1 2" | parse "{a} {a}" | to md"#;
    test().run(code).expect_value_eq("| a |\n| --- |\n| 2 |")
}

#[test]
fn const_to_and_from_md() -> Result {
    test()
        .run("const text = [[a b]; [1 2]] | to md --pretty; const ast = $text | from md --verbose; $ast.0.type")
        .expect_value_eq("table_cell")?;

    test()
        .run("const list = [one two] | to md --list ordered; $list")
        .expect_value_eq("1. one\n2. two")
}

#[test]
fn const_md_errors_fail_at_parse_time() -> Result {
    let err = test()
        .run("const x = [a] | to md --list bogus; 'unused'")
        .expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}

#[rstest]
#[case::lone_cr(r#"[{blockquote: "one\r\rtwo"}] | to md"#, "> one\n>\n> two")]
#[case::crlf(
    r#"[{BLOCKQUOTE: "one\r\n# two"}] | to md --escape-md"#,
    "> one\n> \\# two"
)]
#[case::followed_by_heading(
    r#"[{blockquote: "one\n- two"} {h1: End}] | to md --per-element"#,
    "> one\n> - two\n# End"
)]
fn to_md_multiline_blockquote(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}
