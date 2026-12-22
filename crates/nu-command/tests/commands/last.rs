use nu_protocol::DateTime;
use nu_protocol::{
    Filesize, IntRange, IntoPipelineData, LabeledError, ListStream, PipelineData, PipelineMetadata,
    Range, Signals, Span, Value, ast::RangeInclusion,
};
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn binary_last_typechecks_as_int() -> Result {
    test().run("(0x[01 02 03] | last) + 1").expect_value_eq(4)
}

#[test]
fn gets_the_last_row() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("ls | sort-by name | where type == file | last 1 | get name.0 | path basename")
        .expect_value_eq("utf16.ini")
}

#[test]
fn gets_last_rows_by_amount() -> Result {
    test()
        .run_with_data(
            "$in | last 3 | length",
            test_table![
                ["name", "type", "size", "modified"];
                ["los.txt", "file", Filesize::from(1), DateTime::UNIX_EPOCH],
                ["tres.txt", "file", Filesize::from(2), DateTime::UNIX_EPOCH],
                ["amigos.txt", "file", Filesize::from(3), DateTime::UNIX_EPOCH],
                ["arepas.clu", "file", Filesize::from(4), DateTime::UNIX_EPOCH],
            ],
        )
        .expect_value_eq(3)
}

#[test]
fn gets_last_row_when_no_amount_given() -> Result {
    // FIXME: We should probably change last to return a one row table instead of a record here
    test()
        .run_with_data(
            "$in | last | values | length",
            test_table![
                ["name", "type", "size", "modified"];
                ["caballeros.txt", "file", Filesize::from(1), DateTime::UNIX_EPOCH],
                ["arepas.clu", "file", Filesize::from(2), DateTime::UNIX_EPOCH],
            ],
        )
        .expect_value_eq(4)
}

#[test]
fn requests_more_rows_than_table_has() -> Result {
    test().run("[date] | last 50 | length").expect_value_eq(1)
}

#[test]
fn gets_last_row_as_list_when_amount_given() -> Result {
    test()
        .run("[1, 2, 3] | last 1 | describe")
        .expect_value_eq("list<int>")
}

#[test]
fn gets_last_bytes() -> Result {
    test()
        .run("(0x[aa bb cc] | last 2) == 0x[bb cc]")
        .expect_value_eq(true)
}

#[test]
fn gets_last_byte() -> Result {
    test().run("0x[aa bb cc] | last").expect_value_eq(204)
}

#[test]
fn gets_last_bytes_from_stream() -> Result {
    test()
        .run("(1..10 | each { 0x[aa bb cc] } | bytes collect | last 2) == 0x[bb cc]")
        .expect_value_eq(true)
}

#[test]
fn gets_last_byte_from_stream() -> Result {
    test()
        .run("1..10 | each { 0x[aa bb cc] } | bytes collect | last")
        .expect_value_eq(204)
}

#[test]
fn last_errors_on_negative_index() -> Result {
    let err = test().run("[1, 2, 3] | last -2").expect_shell_error()?;

    assert_matches!(err, ShellError::NeedsPositiveValue { .. });
    Ok(())
}

#[test]
fn fail_on_non_iterator() -> Result {
    let err = test().run("1 | last").expect_parse_error()?;

    assert_matches!(err, ParseError::InputMismatch(input_type, _) if input_type == "int");
    Ok(())
}

#[test]
fn errors_on_empty_list_when_no_rows_given_in_strict_mode() -> Result {
    assert_empty_content_diagnostic("[] | last --strict")
}

#[test]
fn error_on_empty_list_stream_in_strict_mode() -> Result {
    assert_empty_content_diagnostic("[1] | where {|x| $x > 1 } | last --strict")
}

#[test]
fn error_on_empty_binary_in_strict_mode() -> Result {
    assert_empty_content_diagnostic("0x[] | last --strict")
}

#[test]
fn const_last() -> Result {
    test()
        .run("const x = [1 2 3] | last; $x")
        .expect_value_eq(3)
}

#[test]
fn const_last_with_rows() -> Result {
    test()
        .run("const x = [1 2 3] | last 2; $x | to nuon --raw")
        .expect_value_eq("[2,3]")
}

#[test]
fn const_last_range() -> Result {
    test()
        .run("const x = 1..5 | last 2; $x | to nuon --raw")
        .expect_value_eq("[4,5]")
}

#[test]
fn const_last_binary_with_filesize() -> Result {
    test()
        .run("const x = 0x[01 02 03] | last 2b; $x | to nuon --raw")
        .expect_value_eq("0x[0203]")
}

#[test]
fn const_last_strict_on_empty_list_errors() -> Result {
    let err = test()
        .run("const x = [] | last --strict")
        .expect_parse_error()?;

    assert_matches!(err, ParseError::ParseTimeEval { report: msg, .. } if msg.contains("Cannot access empty content"));
    Ok(())
}

#[test]
fn last_zero_rows_on_unbounded_range_returns_empty() -> Result {
    test()
        .run("1.. | last 0 | to nuon --raw")
        .expect_value_eq("[]")
}

#[test]
fn last_errors_on_unbounded_range() -> Result {
    test()
        .run("1.. | last")
        .expect_error_code_eq("nu::shell::incorrect_value")
}

#[test]
fn const_last_errors_on_unbounded_range() -> Result {
    let err = test().run("const x = 1.. | last 2").expect_parse_error()?;

    assert_matches!(err, ParseError::ParseTimeEval { report: msg, .. } if msg.contains("Range must be bounded"));
    Ok(())
}

fn assert_empty_content_diagnostic(code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::access_empty_content")?;

    let err = test().run(code).expect_shell_error()?;
    assert_matches!(err, ShellError::AccessEmptyContent { .. });
    let message = err.to_string();
    assert_eq!(message, "Cannot access empty content.");
    assert_contains_not("too large", &message);

    let labeled = LabeledError::from_diagnostic(&err);
    assert_eq!(
        labeled
            .labels
            .iter()
            .map(|label| label.text.as_str())
            .collect::<Vec<_>>(),
        ["content is empty"]
    );
    assert!(
        labeled
            .labels
            .iter()
            .all(|label| !label.text.contains("too large")),
        "empty-content span label should not describe a row or index as too large: {:?}",
        labeled.labels
    );
    Ok(())
}

#[test]
fn does_not_error_on_empty_list_when_no_rows_given() -> Result {
    test()
        .run("[] | last | describe")
        .expect_value_eq("nothing")
}

#[test]
fn returns_nothing_on_empty_list_when_no_rows_given() -> Result {
    test().run("[] | last").expect_value_eq(())
}

#[test]
fn returns_d_on_empty_list_when_no_rows_given_with_default() -> Result {
    test()
        .run("[a b] | where $it == 'c' | last | default 'd'")
        .expect_value_eq("d")
}

#[test]
fn wrapping_last_with_optional_null_rows() -> Result {
    let code = "def wraps-last [rows?: int] { [1, 2, 3] | last $rows }; wraps-last";
    test().run(code).expect_value_eq(3)
}

#[test]
fn wrapping_last_with_optional_explicit_rows() -> Result {
    let code = "def wraps-last [rows?: int] { [1, 2, 3] | last $rows }; wraps-last 2 | length";
    test().run(code).expect_value_eq(2)
}

#[test]
fn last_bytes_with_filesize() -> Result {
    let code = "(0x[aa bb cc] | last 2b) == 0x[bb cc]";
    test().run(code).expect_value_eq(true)
}

#[test]
fn last_filesize_list_error() -> Result {
    let err = test().run("[1 2 3] | last 1kb").expect_shell_error()?;
    assert!(
        matches!(err, ShellError::IncompatibleParametersSingle { .. }),
        "expected IncompatibleParametersSingle, got {err:?}"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum InputKind {
    List,
    Range,
    Binary,
    ListStream,
}

fn range_1_to_3_exclusive() -> Value {
    let r = IntRange::new(
        Value::test_int(1),
        Value::test_int(2),
        Value::test_int(3),
        RangeInclusion::RightExclusive,
        Span::test_data(),
    )
    .expect("valid int range");
    Value::test_range(Range::IntRange(r))
}

fn pipeline_data_with_metadata(kind: InputKind, meta: Option<PipelineMetadata>) -> PipelineData {
    let span = Span::test_data();
    match kind {
        InputKind::List => Value::test_list(vec![Value::test_int(1), Value::test_int(2)])
            .into_pipeline_data_with_metadata(meta),
        InputKind::Range => range_1_to_3_exclusive().into_pipeline_data_with_metadata(meta),
        InputKind::Binary => {
            Value::binary(vec![1, 2, 3], span).into_pipeline_data_with_metadata(meta)
        }
        InputKind::ListStream => {
            let stream = ListStream::new(
                vec![Value::test_int(1), Value::test_int(2)].into_iter(),
                span,
                Signals::empty(),
            );
            PipelineData::list_stream(stream, meta)
        }
    }
}

#[rstest]
#[case::list_last(InputKind::List, "last")]
#[case::list_last_n(InputKind::List, "last 2")]
#[case::range_last(InputKind::Range, "last")]
#[case::range_last_n(InputKind::Range, "last 2")]
#[case::list_stream_last(InputKind::ListStream, "last")]
#[case::list_stream_last_n(InputKind::ListStream, "last 2")]
#[case::binary_last(InputKind::Binary, "last")]
#[case::binary_last_n(InputKind::Binary, "last 2")]
fn last_preserves_pipeline_metadata(#[case] input: InputKind, #[case] code: &str) -> Result {
    let in_meta = Some(
        PipelineMetadata::default()
            .with_content_type(Some("text/x-test".into()))
            .with_path_columns(vec!["name".into()]),
    );
    let data = pipeline_data_with_metadata(input, in_meta.clone());
    let out = test().run_raw_with_data(code, data)?.body.take_metadata();
    let expected = if matches!(input, InputKind::Binary) {
        in_meta.clone().map(|m| m.with_content_type(None))
    } else {
        in_meta.clone()
    };
    assert_eq!(expected, out);
    Ok(())
}

#[test]
fn last_with_huge_count_on_a_byte_stream() -> Result {
    test()
        .run("(random binary 16b | last 9223372036854775807 | length) == 16")
        .expect_value_eq(true)
}

#[test]
fn last_with_huge_count_on_binary() -> Result {
    test()
        .run("(0x[11 22 33] | last 9223372036854775807) == 0x[11 22 33]")
        .expect_value_eq(true)
}

#[test]
fn error_on_empty_inputs_when_rows_given_in_strict_mode() -> Result {
    for code in [
        "[] | last -s 1",
        "[] | last -s 0",
        "[1] | where {|x| $x > 1 } | last -s 1",
        "[1] | where {|x| $x > 1 } | last -s 0",
        "0x[] | last -s 1",
        "0x[] | last -s 0",
        "1..<1 | last -s 1",
        "1..<1 | last -s 0",
    ] {
        assert_empty_content_diagnostic(code)?;
    }

    let empty_stream = PipelineData::byte_stream(
        nu_protocol::ByteStream::read(
            std::io::Cursor::new(Vec::<u8>::new()),
            Span::test_data(),
            Signals::empty(),
            nu_protocol::ByteStreamType::Binary,
        ),
        None,
    );
    let err = test()
        .run_raw_with_data("last --strict 2", empty_stream)
        .expect_err("expected empty byte stream with --strict and rows to fail");
    assert!(
        format!("{err:?}").contains("AccessEmptyContent"),
        "expected AccessEmptyContent error, got {err:?}"
    );

    Ok(())
}

#[test]
fn non_empty_inputs_succeed_with_rows_in_strict_mode() -> Result {
    test()
        .run("[1, 2, 3] | last -s 2")
        .expect_value_eq(Value::test_list(vec![
            Value::test_int(2),
            Value::test_int(3),
        ]))?;
    test()
        .run("[1, 2, 3] | last -s 0")
        .expect_value_eq(Value::test_list(vec![]))?;
    test()
        .run("0x[01 02 03] | last -s 2")
        .expect_value_eq(Value::binary(vec![2, 3], Span::test_data()))?;
    test()
        .run("0x[01 02 03] | last -s 0")
        .expect_value_eq(Value::binary(vec![], Span::test_data()))?;
    test()
        .run("1..3 | last -s 2")
        .expect_value_eq(Value::test_list(vec![
            Value::test_int(2),
            Value::test_int(3),
        ]))?;
    test()
        .run("1..3 | last -s 0")
        .expect_value_eq(Value::test_list(vec![]))?;
    test()
        .run("1.. | last -s 0")
        .expect_value_eq(Value::test_list(vec![]))
}

/// Counting through these ranges item by item would take years.
#[rstest]
#[case::int("0..9223372036854775807 | last", "9223372036854775807")]
#[case::int_rows(
    "0..9223372036854775807 | last 2",
    "[9223372036854775806, 9223372036854775807]"
)]
#[case::int_step("0..2..9223372036854775807 | last", "9223372036854775806")]
#[case::int_exclusive("0..<9223372036854775807 | last", "9223372036854775806")]
#[case::float(
    "0.0..0.5..1000000000000.0 | last 2",
    "[999999999999.5, 1000000000000.0]"
)]
fn last_of_a_long_range_does_not_count_through_it(
    #[case] code: &str,
    #[case] expected: &str,
) -> Result {
    test()
        .run(format!("{code} | to nuon"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::more_rows_than_items("1..3 | last 10", "[1, 2, 3]")]
#[case::empty("3..1 | last 2", "[]")]
#[case::empty_single("3..1 | last", "null")]
fn last_of_a_short_range(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | to nuon"))
        .expect_value_eq(expected)
}
