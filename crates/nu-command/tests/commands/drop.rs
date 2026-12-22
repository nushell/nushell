use nu_protocol::{
    ListStream, ParseError, PipelineData, PipelineMetadata, ShellError, Signals, Span,
};
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn drop_column_preserves_metadata_on_empty_list_stream() -> Result {
    let meta = Some(PipelineMetadata::default().with_content_type(Some("text/x-test".into())));
    let stream = ListStream::new(std::iter::empty(), Span::test_data(), Signals::empty());
    let data = PipelineData::list_stream(stream, meta.clone());
    let out = test()
        .run_raw_with_data("drop column", data)?
        .body
        .take_metadata();
    assert_eq!(meta, out);
    Ok(())
}

#[test]
fn drop_column_on_empty_list_returns_empty_list() -> Result {
    test()
        .run("[] | drop column | to nuon")
        .expect_value_eq("[]")
}

#[test]
fn columns() -> Result {
    let code = "
        echo [
            [arepas, color];
            [3,  white]
            [8, yellow]
            [4,  white]
        ] | drop column | columns | length
    ";

    test().run(code).expect_value_eq(1)
}

#[test]
fn drop_columns_positive_value() -> Result {
    let err = test()
        .run("echo [[a, b];[1,2]] | drop column -1")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::NeedsPositiveValue { .. }));
    Ok(())
}

#[test]
fn more_columns_than_table_has() -> Result {
    let code = "
        echo [
            [arepas, color];
            [3,  white]
            [8, yellow]
            [4,  white]
        ] | drop column 3 | columns | is-empty
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn more_columns_than_table_has_from_left() -> Result {
    test()
        .run("[[a b]; [1 2]] | drop column 3 --left | to nuon")
        .expect_value_eq("[{}]")
}

#[test]
fn more_columns_than_stream_has_from_left() -> Result {
    test()
        .run("[[a b]; [1 2] [3 4]] | each {|r| $r} | drop column 3 --left | to nuon")
        .expect_value_eq("[{}, {}]")
}

#[test]
fn rows() -> Result {
    let code = "
        echo [
            [arepas];
            [3]
            [8]
            [4]
        ]
        | drop 2
        | get arepas
        | math sum
    ";

    test().run(code).expect_value_eq(3)
}

#[test]
fn more_rows_than_table_has() -> Result {
    test().run("[date] | drop 50 | length").expect_value_eq(0)
}

#[test]
fn nth_range_inclusive() -> Result {
    test()
        .run("echo 10..15 | drop nth (2..3)")
        .expect_value_eq([10, 11, 14, 15])
}

#[test]
fn nth_range_exclusive() -> Result {
    test()
        .run("echo 10..15 | drop nth (1..<3)")
        .expect_value_eq([10, 13, 14, 15])
}

#[test]
fn nth_missing_first_argument() -> Result {
    let err = test()
        .run(r#"echo 10..15 | drop nth """#)
        .expect_parse_error()?;
    assert!(
        matches!(err, ParseError::ExpectedWithStringMsg(ref msg, _) if msg.contains("[Int, Range]"))
    );
    Ok(())
}

// A typed argument, so a negative start needs no parentheses, as in `slice`.
#[test]
fn nth_negative_start_without_parentheses() -> Result {
    test()
        .run_with_data("drop nth -2..", [0, 1, 2, 3, 4, 5])
        .expect_value_eq([0, 1, 2, 3])
}

#[test]
fn fail_on_non_iterator() -> Result {
    let err = test().run("1 | drop 50").expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch { .. }));
    Ok(())
}

#[test]
fn drop_bytes_with_filesize() -> Result {
    let code = "(0x[aa bb cc] | drop 2b) == 0x[aa]";
    test().run(code).expect_value_eq(true)
}

#[test]
fn drop_filesize_list_error() -> Result {
    let err = test().run("[1 2 3] | drop 1kb").expect_shell_error()?;
    assert!(
        matches!(err, ShellError::IncompatibleParametersSingle { .. }),
        "expected IncompatibleParametersSingle, got {err:?}"
    );
    Ok(())
}

#[test]
fn disjoint_columns_first_row_becomes_empty() -> Result {
    let code = "
        [{a: 1}, {b: 2, c: 3}]
        | drop column
        | columns
        | to nuon
    ";

    test().run(code).expect_value_eq("[b, c]")
}

#[test]
fn disjoint_columns() -> Result {
    let code = "
        [{a: 1, b: 2}, {c: 3}]
        | drop column
        | columns
        | to nuon
    ";

    test().run(code).expect_value_eq("[a, c]")
}

#[test]
fn record() -> Result {
    test()
        .run("{a: 1, b: 2} | drop column | to nuon")
        .expect_value_eq("{a: 1}")
}

#[test]
fn more_columns_than_record_has() -> Result {
    test()
        .run("{a: 1, b: 2} | drop column 3 | to nuon")
        .expect_value_eq("{}")
}

#[test]
fn drop_single_index() -> Result {
    test()
        .run("echo 10..15 | drop nth 2")
        .expect_value_eq([10, 11, 13, 14, 15])
}

#[test]
fn drop_multiple_indices() -> Result {
    test()
        .run("echo 0..10 | drop nth 1 3")
        .expect_value_eq([0, 2, 4, 5, 6, 7, 8, 9, 10])
}

#[test]
fn drop_inclusive_range() -> Result {
    test()
        .run("echo 10..15 | drop nth (2..4)")
        .expect_value_eq([10, 11, 15])
}

#[test]
fn drop_exclusive_range() -> Result {
    test()
        .run("echo 10..15 | drop nth (2..<4)")
        .expect_value_eq([10, 11, 14, 15])
}

#[test]
fn drop_unbounded_range() -> Result {
    test()
        .run("echo 0..5 | drop nth 3..")
        .expect_value_eq([0, 1, 2])
}

#[test]
fn drop_multiple_ranges_including_unbounded() -> Result {
    let code = "
    0..30
    | drop nth 0..10 20..
    ";

    test()
        .run(code)
        .expect_value_eq([11, 12, 13, 14, 15, 16, 17, 18, 19])
}

#[test]
fn drop_combination_of_unbounded_range_and_single_index() -> Result {
    let code = "
        echo 0..15
        | drop nth 10.. 5
        ";

    test()
        .run(code)
        .expect_value_eq([0, 1, 2, 3, 4, 6, 7, 8, 9])
}

#[test]
fn drop_combination_of_two_unbounded_ranges() -> Result {
    let code = "
        echo 0..150
        | drop nth 0..100 999..
        ";

    let expected: Vec<u32> = (101..=150).collect();
    let actual: Vec<u32> = test().run(code)?;
    assert_eq!(actual, expected);
    Ok(())
}

// A row goes when a slice with the range would take it: by the step, and with a negative end
// counting back from the end of the input.
#[rstest]
#[case::forward("drop nth 1..3", [0, 4, 5])]
#[case::exclusive("drop nth 1..<3", [0, 3, 4, 5])]
#[case::empty_exclusive("drop nth 0..<0", [0, 1, 2, 3, 4, 5])]
#[case::unbounded("drop nth 3..", [0, 1, 2])]
#[case::stepped("drop nth 0..2..4", [1, 3, 5])]
#[case::stepped_unbounded("drop nth 1..4..", [0, 2, 3, 5])]
// An end far past the input drops what's there. These used to panic.
#[case::end_at_int_max("drop nth 0..9223372036854775807", [(); 0])]
#[case::step_past_the_input("drop nth 1..9223372036854775807..9223372036854775807", [0, 2, 3, 4, 5])]
// A range whose end is below its start drops nothing.
#[case::descending("drop nth 3..1", [0, 1, 2, 3, 4, 5])]
#[case::negative_end("drop nth 1..-2", [0, 5])]
#[case::negative_end_exclusive("drop nth 1..<-1", [0, 5])]
#[case::negative_start("drop nth (-2)..", [0, 1, 2, 3])]
#[case::negative_ends("drop nth (-3)..(-2)", [0, 1, 2, 5])]
#[case::stepped_to_a_negative_end("drop nth 0..2..-1", [1, 3, 5])]
#[case::negative_end_with_a_cutoff("drop nth 4.. 0..-6", [1, 2, 3])]
#[case::ends_cross("drop nth (-1)..0", [0, 1, 2, 3, 4, 5])]
fn nth_range(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    test()
        .run_with_data(code, [0, 1, 2, 3, 4, 5])
        .expect_value_eq(expected)
}

#[test]
fn nth_range_stepping_down_is_an_error() -> Result {
    test()
        .run_with_data("drop nth 5..3..0", [0, 1, 2, 3, 4, 5])
        .expect_error_code_eq("nu::shell::range_counts_up")
}

// A negative end counts back from the end of the input, as in `slice`, so on short input the
// ends can cross, and nothing is dropped.
#[rstest]
#[case::drops_all_but_the_first("drop nth 1..-1", [0, 1, 2], [0])]
#[case::one_row("drop nth 1..-1", [0], [0])]
#[case::no_rows("drop nth 1..-1", [0; 0], [0; 0])]
fn nth_range_with_a_negative_end(
    #[case] code: &str,
    #[case] input: impl IntoValue,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run_with_data(code, input).expect_value_eq(expected)
}

#[rstest]
#[case::default("drop", [0, 1, 2], [0, 1])]
#[case::zero("drop 0", [0, 1, 2], [0, 1, 2])]
#[case::some("drop 2", [0, 1, 2, 3], [0, 1])]
#[case::as_many_as_there_are("drop 3", [0, 1, 2], [0; 0])]
#[case::more_than_there_are("drop 10", [0, 1, 2], [0; 0])]
fn rows_of_a_stream(
    #[case] code: &str,
    #[case] input: impl IntoValue,
    #[case] expected: impl IntoValue,
) -> Result {
    test()
        .run_with_data(format!("each {{ $in }} | {code}"), input)
        .expect_value_eq(expected)
}

// The rows must flow through before the input ends, so `first` can stop an infinite stream.
#[test]
fn drop_rows_streams_lazily() -> Result {
    test()
        .run("1.. | drop 2 | first 3")
        .expect_value_eq([1, 2, 3])
}

#[test]
fn drop_rows_preserves_metadata_on_list_stream() -> Result {
    let meta = Some(PipelineMetadata::default().with_content_type(Some("text/x-test".into())));
    let stream = ListStream::new(
        [Value::test_int(1), Value::test_int(2)].into_iter(),
        Span::test_data(),
        Signals::empty(),
    );
    let data = PipelineData::list_stream(stream, meta.clone());
    let out = test()
        .run_raw_with_data("drop 1", data)?
        .body
        .take_metadata();
    assert_eq!(meta, out);
    Ok(())
}

// An error takes a place among the rows, so it still counts when later rows arrive. It goes out
// at once, which puts it ahead of the row that was held when it arrived.
#[test]
fn drop_rows_counts_an_error_as_a_row() -> Result {
    let code = "[1 2 3 4]
        | each {|x| if $x == 3 { error make {msg: boom} } else { $x } }
        | drop 2
        | each {|c| try { $c | ignore; $c } catch { 'caught' } }";
    test()
        .run(code)
        .expect_value_eq(test_value!([1, "caught", 2]))
}
