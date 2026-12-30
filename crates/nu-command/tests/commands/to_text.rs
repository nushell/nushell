use rstest::rstest;
use rstest_reuse::{apply, template};

use nu_test_support::prelude::*;
use nu_utils::consts::LINE_SEPARATOR_STR;

#[template]
#[rstest]
#[case(&[])]
#[case(&["a"])]
#[case(&["a", "b"])]
fn input_template(#[case] input: &[&str]) -> Result {}

#[apply(input_template)]
fn list(#[case] input: &[&str]) -> Result {
    let mut expect = input.join(LINE_SEPARATOR_STR);
    if !expect.is_empty() {
        expect += LINE_SEPARATOR_STR;
    }
    test()
        .run_with_data("to text", input.to_vec())
        .expect_value_eq(expect)
}

// The output should be the same when `to text` gets a ListStream instead of a Value::List.
#[apply(input_template)]
fn list_stream(#[case] input: &[&str]) -> Result {
    let mut expect = input.join(LINE_SEPARATOR_STR);
    if !expect.is_empty() {
        expect += LINE_SEPARATOR_STR;
    }
    test()
        .run_with_data("each {} | to text", input.to_vec())
        .expect_value_eq(expect)
}

#[apply(input_template)]
fn list_no_newline(#[case] input: &[&str]) -> Result {
    let expect = input.join(LINE_SEPARATOR_STR);
    test()
        .run_with_data("to text --no-newline", input.to_vec())
        .expect_value_eq(expect)
}

// The output should be the same when `to text` gets a ListStream instead of a Value::List.
#[apply(input_template)]
fn list_stream_no_newline(#[case] input: &[&str]) -> Result {
    let expect = input.join(LINE_SEPARATOR_STR);
    test()
        .run_with_data("each {} | to text --no-newline", input.to_vec())
        .expect_value_eq(expect)
}

// `to text` should keep the input metadata for a materialized value, as it does for a ListStream.
#[test]
fn keeps_metadata_on_materialized_values() -> Result {
    test()
        .run("[a b] | metadata set --path-columns [name] | to text | metadata | get path_columns.0")
        .expect_value_eq("name")
}

#[test]
fn can_save_back_to_the_input_file(playground: Playground) -> Result {
    playground.file("d.json", r#"[{"a": 1}, {"a": 2}]"#)?;

    test()
        .cwd(playground.path())
        .run("open d.json | to text | split row (char nl) | save -f d.json | describe")
        .expect_value_eq("nothing")
}

#[test]
fn keeps_metadata_on_a_range() -> Result {
    let code = "
        1..3
        | metadata set --path-columns [x]
        | to text
        | metadata
        | reject span
    ";

    test().run(code).expect_value_eq(nu_protocol::test_record! {
        "path_columns" => vec![Value::test_string("x")],
        "content_type" => "text/plain",
    })
}

#[test]
fn drops_the_kdl_format_hint() -> Result {
    let code = "
        'a 1; b x=2'
        | from kdl
        | to text
        | split row (char nl)
        | wrap title
        | to kdl
        | str contains 'title=\"name: a'
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn uses_runtime_duration_max_unit() -> Result {
    test()
        .run("$env.config.duration_max_unit = 'sec'; 1day | to text")
        .expect_value_eq("86400sec")?;

    test()
        .run("$env.config.duration_max_unit = 'sec'; [1day] | each {} | to text --no-newline")
        .expect_value_eq("86400sec")
}

#[test]
fn const_to_text_and_to_txt() -> Result {
    test()
        .run("const s = [a b] | to text --no-newline; $s")
        .expect_value_eq(format!("a{LINE_SEPARATOR_STR}b"))?;

    test()
        .run("const s = [a b] | to txt --no-newline; $s")
        .expect_value_eq(format!("a{LINE_SEPARATOR_STR}b"))?;

    test()
        .run("const s = 1..3 | to text --no-newline; $s")
        .expect_value_eq(format!("1{LINE_SEPARATOR_STR}2{LINE_SEPARATOR_STR}3"))?;

    test()
        .run("const s = [[a]; [1]] | to csv | to text --serialize; $s")
        .expect_value_eq("a\n1\n")?;

    test()
        .run("const s = \"a,b\\n1,2\" | from csv | to text --serialize; $s == (\"a,b\\n1,2\" | from csv | to text --serialize)")
        .expect_value_eq(true)?;

    test()
        .run("const s = \"a,b\\n1,2\" | from csv | to text --serialize --no-newline; $s == (\"a,b\\n1,2\" | from csv | to text --serialize --no-newline)")
        .expect_value_eq(true)
}

#[test]
fn const_to_text_serializes_closure_source() -> Result {
    let serialized: String = test().run(
        "const s = attr structured [-x] { from json } | to text --serialize --no-newline; $s",
    )?;
    assert!(
        serialized.contains("decode: { from json }"),
        "unexpected serialized text: {serialized}"
    );
    Ok(())
}
