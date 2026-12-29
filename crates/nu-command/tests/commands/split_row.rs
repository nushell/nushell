use nu_protocol::{ByteStream, ByteStreamType, PipelineData, Signals, Span};
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

fn run_with_chunks(code: &str, chunks: &'static [&'static [u8]]) -> Result<Value> {
    let span = Span::test_data();
    let input = ByteStream::from_iter(
        chunks.iter().copied(),
        span,
        Signals::empty(),
        ByteStreamType::Unknown,
    );
    let data = test().run_raw_with_data(code, PipelineData::byte_stream(input, None))?;
    Ok(data.body.into_value(span)?)
}

#[rstest]
#[case::separator("split row '::'", &["a", "b", "c", "", "d"])]
#[case::number("split row -n 2 '::'", &["a", "b::c::::d"])]
#[case::number_zero("split row -n 0 '::'", &[])]
#[case::empty_separator("split row -n 3 ''", &["", "a", "::b::c::::d"])]
// These still collect the stream.
#[case::number_right("split row -n 2 --right '::'", &["a::b::c::", "d"])]
#[case::regex("split row -r ':+'", &["a", "b", "c", "d"])]
fn split_row_across_stream_chunks(#[case] code: &str, #[case] expected: &[&str]) -> Result {
    let rows = run_with_chunks(code, &[b"a:", b":b::", b"c:::", b":d\r\n", b"\n"])?;
    let expected = expected.iter().map(|s| Value::test_string(*s)).collect();
    assert_eq!(rows, Value::test_list(expected));
    Ok(())
}

#[test]
fn split_row_stream_joins_utf8_across_chunks() -> Result {
    let rows = run_with_chunks("split row 'ほ'", &[b"a\xe3", b"\x81\xbb", b"b"])?;
    assert_eq!(
        rows,
        Value::test_list(vec![Value::test_string("a"), Value::test_string("b")])
    );
    Ok(())
}

#[test]
fn split_row_stream_non_utf8() -> Result {
    let err = run_with_chunks("split row ,", &[b"a,", b"\xff,", b"c"]).expect_shell_error()?;
    assert_matches!(err, ShellError::OnlySupportsThisInputType { .. });
    Ok(())
}

#[test]
fn split_row() -> Result {
    let sample = "importer,shipper,tariff_item,name,origin";
    let code = r#"$in | split row "," | length"#;
    test().run_with_data(code, sample).expect_value_eq(5)
}

#[test]
fn split_row_number() -> Result {
    let sample = "importer,shipper,tariff_item,name,origin";

    let code = r#"$in | split row -n 3 ",""#;
    test().run_with_data(code, sample).expect_value_eq(vec![
        "importer",
        "shipper",
        "tariff_item,name,origin",
    ])?;

    let code = r#"$in | split row -n 3 --right ",""#;
    test().run_with_data(code, sample).expect_value_eq(vec![
        "importer,shipper,tariff_item",
        "name",
        "origin",
    ])
}

#[test]
fn split_row_number_zero() -> Result {
    let code = r#""x" | split row -n 0 ",""#;
    test().run(code).expect_value_eq::<Vec<Value>>(vec![])?;
    let code = r#""x" | split row -n 0 --right ",""#;
    test().run(code).expect_value_eq::<Vec<Value>>(vec![])?;
    Ok(())
}

#[test]
fn split_row_number_error() -> Result {
    let code = r#""x" | split row -n -1 ",""#;
    test().run(code).expect_shell_error()?;
    let code = r#""x" | split row -n -1 --right ",""#;
    test().run(code).expect_shell_error()?;
    Ok(())
}

#[test]
fn to_row_no_sep_found() -> Result {
    let sample = "stuff";

    let code = r#"$in | split row "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(vec![sample])?;

    let code = r#"$in | split row -n 3 "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(vec![sample])?;

    let code = r#"$in | split row -n 3 --right "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(vec![sample])
}

#[test]
fn split_row_regex() -> Result {
    let sample = "importer      ,   shipper      ,  tariff_item,name      ,    origin";
    let code = r#"$in | split row -r '\s*,\s*' | length"#;
    test().run_with_data(code, sample).expect_value_eq(5)
}

#[test]
fn split_row_type() -> Result {
    let code = r#"
        def foo [a: list<string>] {
            $a | describe
        }

        foo (["a b", "c d"] | split row " ")
    "#;
    test().run(code).expect_value_eq("list<string>")
}
