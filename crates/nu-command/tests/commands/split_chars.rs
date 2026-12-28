use nu_protocol::{ByteStream, ByteStreamType, PipelineData, Signals, Span};
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;

#[test]
fn split_chars_streams_code_points_across_chunks() -> Result {
    let span = Span::test_data();
    // Split multi-byte UTF-8 ("ほ" = E3 81 BB) across chunks
    let input = ByteStream::from_iter(
        [b"a\xe3".as_slice(), b"\x81\xbb", b"b"],
        span,
        Signals::empty(),
        ByteStreamType::String,
    );
    let out = test()
        .run_raw_with_data("split chars", PipelineData::byte_stream(input, None))?
        .body;
    assert!(matches!(out, PipelineData::ListStream(..)));
    assert_eq!(
        out.into_value(span)?,
        Value::test_list(vec![
            Value::test_string("a"),
            Value::test_string("ほ"),
            Value::test_string("b"),
        ])
    );
    Ok(())
}

#[test]
fn split_chars_streams_graphemes_across_chunks() -> Result {
    let span = Span::test_data();
    // Split regional indicator flag ("🇯🇵") and combining sequence ("e\u{0301}") across chunks
    let input = ByteStream::from_iter(
        ["🇯", "🇵e", "\u{0301}x"],
        span,
        Signals::empty(),
        ByteStreamType::String,
    );
    let out = test()
        .run_raw_with_data(
            "split chars --grapheme-clusters",
            PipelineData::byte_stream(input, None),
        )?
        .body
        .into_value(span)?;
    assert_eq!(
        out,
        Value::test_list(vec![
            Value::test_string("🇯🇵"),
            Value::test_string("e\u{0301}"),
            Value::test_string("x"),
        ])
    );
    Ok(())
}

#[test]
fn split_chars_streams_from_file(playground: Playground) -> Result {
    playground.file("sample.txt", "🇯🇵hi\n")?;

    test()
        .cwd(playground.path())
        .run("open --raw sample.txt | split chars --grapheme-clusters | first 2")
        .expect_value_eq(vec!["🇯🇵", "h"])?;

    test()
        .cwd(playground.path())
        .run("open --raw sample.txt | split chars")
        .expect_value_eq(vec!["🇯", "🇵", "h", "i", "\n"])
}

#[test]
fn split_chars_stream_rejects_binary_and_invalid_utf8() -> Result {
    let span = Span::test_data();

    let bin = ByteStream::from_iter(
        [b"hello".as_slice()],
        span,
        Signals::empty(),
        ByteStreamType::Binary,
    );
    let err = test()
        .run_raw_with_data("split chars", PipelineData::byte_stream(bin, None))
        .and_then(|data| Ok(data.body.into_value(span)?))
        .expect_shell_error()?;
    assert_matches!(err, ShellError::OnlySupportsThisInputType { .. });

    let bad_unknown = ByteStream::from_iter(
        [b"ab".as_slice(), b"\xff"],
        span,
        Signals::empty(),
        ByteStreamType::Unknown,
    );
    let err = test()
        .run_raw_with_data("split chars", PipelineData::byte_stream(bad_unknown, None))
        .and_then(|data| Ok(data.body.into_value(span)?))
        .expect_shell_error()?;
    assert_matches!(err, ShellError::OnlySupportsThisInputType { .. });

    let bad_string = ByteStream::from_iter(
        [b"ab".as_slice(), b"\xff"],
        span,
        Signals::empty(),
        ByteStreamType::String,
    );
    let err = test()
        .run_raw_with_data("split chars", PipelineData::byte_stream(bad_string, None))
        .and_then(|data| Ok(data.body.into_value(span)?))
        .expect_shell_error()?;
    assert_matches!(err, ShellError::NonUtf8Custom { .. });

    Ok(())
}
