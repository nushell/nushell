use nu_protocol::{ByteStream, ByteStreamType, PipelineData, Signals, Span, record};
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;

#[test]
fn split_column_across_stream_chunks() -> Result {
    let span = Span::test_data();
    let input = ByteStream::from_iter(
        ["first:", ":::sec", "ond\r\n", "\n"],
        span,
        Signals::empty(),
        ByteStreamType::String,
    );
    let row = test()
        .run_raw_with_data(
            "split column -c '::' a b | first",
            PipelineData::byte_stream(input, None),
        )?
        .body
        .into_value(span)?;
    assert_eq!(
        row,
        Value::test_record(record! {
            "a" => Value::test_string("first"),
            "b" => Value::test_string("second"),
        })
    );
    Ok(())
}

#[test]
fn split_column_stream_non_utf8_after_named_column() -> Result {
    let span = Span::test_data();
    let input = ByteStream::from_iter(
        [b"a,".as_slice(), b"\xff,", b"c"],
        span,
        Signals::empty(),
        ByteStreamType::String,
    );
    let err = test()
        .run_raw_with_data("split column , x", PipelineData::byte_stream(input, None))
        .and_then(|data| Ok(data.body.into_value(span)?))
        .expect_shell_error()?;
    assert_matches!(err, ShellError::OnlySupportsThisInputType { .. });
    Ok(())
}

#[test]
fn split_column(playground: Playground) -> Result {
    playground.file(
        "sample.txt",
        indoc::indoc! {"
        importer,shipper,tariff_item,name,origin
    "},
    )?;
    playground.file(
        "sample2.txt",
        indoc::indoc! {"
        importer , shipper  , tariff_item  ,   name  ,  origin
    "},
    )?;

    let code = r#"
        open sample.txt
        | lines
        | str trim
        | split column ","
        | get column1
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["shipper"])?;

    let code = r#"
        open sample.txt
        | lines
        | str trim
        | split column -n 3 ","
        | get column2
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["tariff_item,name,origin"])?;

    let code = r#"
        open sample.txt
        | lines
        | str trim
        | split column -n 3 --right ","
        | get column0
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["importer,shipper,tariff_item"])?;

    let code = r"
        open sample2.txt
        | lines
        | str trim
        | split column --regex '\s*,\s*'
        | get column1
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["shipper"])?;

    Ok(())
}

#[test]
fn split_column_no_sep_found() -> Result {
    let sample = "stuff";
    let expected = vec![Value::test_record(
        record! { "column0" => Value::test_string(sample) },
    )];

    let code = r#"$in | split column "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(expected.clone())?;

    let code = r#"$in | split column -n 3 "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(expected.clone())?;

    let code = r#"$in | split column -n 3 --right "|""#;
    test()
        .run_with_data(code, sample)
        .expect_value_eq(expected.clone())?;
    Ok(())
}

#[test]
fn split_column_number_zero() -> Result {
    let code = r#""x" | split column -n 0 ",""#;
    let expected = vec![Value::test_record(record! {})];
    test().run(code).expect_value_eq(expected.clone())?;
    let code = r#""x" | split column -n 0 --right ",""#;
    test().run(code).expect_value_eq(expected.clone())?;
    Ok(())
}

#[test]
fn split_column_number_error() -> Result {
    let code = r#""x" | split column -n -1 ",""#;
    test().run(code).expect_shell_error()?;
    let code = r#""x" | split column -n -1 --right ",""#;
    test().run(code).expect_shell_error()?;
    Ok(())
}

#[test]
fn split_column_duplicate_column_error() -> Result {
    let code = "'a-b' | split column '-' col col";
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ColumnDefinedTwice {
            col_name,
            first_use,
            second_use,
            ..
        } if col_name == "col" && first_use.start < second_use.start
    );

    // Repeated names are rejected even when some of them would go unused
    let code = "'a' | split column '-' x x";
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ColumnDefinedTwice {
            col_name,
            first_use,
            second_use,
            ..
        } if col_name == "x" && first_use.start < second_use.start
    );
    Ok(())
}

#[test]
fn split_column_duplicate_column_const_error() -> Result {
    let code = "const c = ('a-b' | split column '-' col col)";
    let err = test().run(code).expect_parse_error()?;
    match err {
        ParseError::ParseTimeEval { report, .. } => {
            assert!(report.contains("column_defined_twice"));
        }
        err => panic!("expected ParseTimeEval, got {err:?}"),
    }
    Ok(())
}

#[test]
fn split_column_collapse_empty_number_right() -> Result {
    let code = "'a,,,b' | split column --collapse-empty --number 3 --right ','";
    let expected = vec![Value::test_record(record! {
        "column0" => Value::test_string("a,"),
        "column1" => Value::test_string("b"),
    })];
    test().run(code).expect_value_eq(expected)?;
    Ok(())
}
