use nu_protocol::{IntoPipelineData, Span};
use nu_test_support::prelude::*;

#[test]
#[deps(TESTBIN_IECHO)]
pub fn returns_error_for_relative_range_on_infinite_stream() -> Result {
    let code = "iecho 3 | bytes at ..-3";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(
        err,
        ShellError::RelativeRangeOnInfiniteStream { .. }
    ));
    Ok(())
}

#[test]
#[deps(TESTBIN_IECHO)]
pub fn returns_bytes_for_fixed_range_on_infinite_stream_including_end() -> Result {
    let code = "iecho 3 | bytes at ..10 | decode";
    test().run(code).expect_value_eq("3\n3\n3\n3\n3\n3")
}

#[test]
#[deps(TESTBIN_IECHO)]
pub fn returns_bytes_for_fixed_range_on_infinite_stream_excluding_end() -> Result {
    let code = "iecho 3 | bytes at ..<9 | decode";
    test().run(code).expect_value_eq("3\n3\n3\n3\n3")
}

#[test]
pub fn test_string_returns_correct_slice_for_simple_positive_slice() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at ..4 | decode";
    test().run(code).expect_value_eq("Hello")
}

#[test]
pub fn test_string_returns_correct_slice_for_negative_start() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at (-5)..10 | decode";
    test().run(code).expect_value_eq("World")
}

#[test]
pub fn test_string_returns_correct_slice_for_negative_end() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at ..-7 | decode";
    test().run(code).expect_value_eq("Hello")
}

#[test]
pub fn test_string_returns_correct_slice_for_empty_slice() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at 5..<5 | decode";
    test().run(code).expect_value_eq("")
}

#[test]
pub fn test_string_returns_correct_slice_for_out_of_bounds() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at ..20 | decode";
    test().run(code).expect_value_eq("Hello World")
}

#[test]
pub fn test_string_errors_for_descending_range() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at 11..5 | decode";
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::range_counts_up")
}

#[test]
pub fn test_string_returns_correct_slice_for_max_end() -> Result {
    let code = "\"Hello World\" | encode utf8 | bytes at 6..<11 | decode";
    test().run(code).expect_value_eq("World")
}

#[test]
pub fn test_drops_content_type() -> Result {
    let content_type = test()
        .run_raw_with_data(
            "open $in | bytes at 3..5",
            (file!()).into_value(Span::test_data()).into_pipeline_data(),
        )?
        .take_metadata()
        .and_then(|md| md.content_type);

    assert!(content_type.is_none());
    Ok(())
}

#[test]
pub fn test_value_errors_for_descending_negative_range() -> Result {
    let code = "\"abcde\" | encode utf8 | bytes at (-1)..(-3) | decode";
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::range_counts_up")
}

#[rstest::rstest]
#[case::stepped("0..2..4", "ace")]
#[case::stepped_to_a_negative_end("1..3..-1", "bd")]
#[case::ends_cross("(-1)..0", "")]
pub fn test_value_follows_range_positions_and_steps(
    #[case] range: &str,
    #[case] expected: &str,
) -> Result {
    test()
        .run(format!(
            "\"abcde\" | encode utf8 | bytes at {range} | decode"
        ))
        .expect_value_eq(expected)
}

#[test]
pub fn test_sized_stream_steps(playground: Playground) -> Result {
    playground.file("data.txt", "abcde")?;
    test()
        .cwd(playground.path())
        .run("open --raw data.txt | bytes at 0..2.. | decode")
        .expect_value_eq("ace")
}

#[test]
pub fn test_bare_negative_start_is_a_range() -> Result {
    let code = "\"abcde\" | encode utf8 | bytes at -3.. | decode";
    test().run(code).expect_value_eq("cde")
}
