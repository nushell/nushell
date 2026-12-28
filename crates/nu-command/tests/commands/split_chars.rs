use nu_protocol::{ByteStream, ByteStreamType, PipelineData, Signals, Span};
use nu_test_support::prelude::*;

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
