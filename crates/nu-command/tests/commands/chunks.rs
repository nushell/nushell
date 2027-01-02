use nu_test_support::prelude::*;

#[test]
fn chunk_size_negative() -> Result {
    let err = test().run("[0 1 2] | chunks -1").expect_shell_error()?;
    assert!(matches!(err, ShellError::NeedsPositiveValue { .. }));
    Ok(())
}

#[test]
fn chunk_size_zero() -> Result {
    let err = test().run("[0 1 2] | chunks 0").expect_shell_error()?;
    match err {
        ShellError::IncorrectValue { msg, .. } => {
            assert_eq!(msg, "`chunk_size` cannot be zero");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn chunk_size_not_int_or_filesize() -> Result {
    let err = test()
        .run("[0 1 2] | chunks (echo 1sec)")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::RuntimeTypeMismatch { .. }));
    Ok(())
}

#[test]
fn empty() -> Result {
    test().run("[] | chunks 2 | is-empty").expect_value_eq(true)
}

#[test]
fn huge_chunk_size_list() -> Result {
    test()
        .run("([0 1 2] | chunks 9223372036854775807) == [[0 1 2]]")
        .expect_value_eq(true)
}

#[test]
fn huge_chunk_size_list_stream() -> Result {
    test()
        .run("([0 1 2] | every 1 | chunks 9223372036854775807) == [[0 1 2]]")
        .expect_value_eq(true)
}

#[test]
fn huge_chunk_size_binary() -> Result {
    test()
        .run("(0x[11 22 33] | chunks 9223372036854775807) == [0x[11 22 33]]")
        .expect_value_eq(true)
}

#[test]
fn huge_chunk_size_byte_stream() -> Result {
    test()
        .run("(random binary 16b | chunks 9223372036854775807 | each { length }) == [16]")
        .expect_value_eq(true)
}

#[test]
fn list_stream() -> Result {
    test()
        .run("([0 1 2] | every 1 | chunks 2) == ([0 1 2] | chunks 2)")
        .expect_value_eq(true)
}

#[test]
fn table_stream() -> Result {
    test()
        .run(
            "([[foo bar]; [0 1] [2 3] [4 5]] | every 1 | chunks 2) == ([[foo bar]; [0 1] [2 3] [4 5]] | chunks 2)",
        )
        .expect_value_eq(true)
}

#[test]
fn no_empty_chunks() -> Result {
    test()
        .run("([0 1 2 3 4 5] | chunks 3 | length) == 2")
        .expect_value_eq(true)
}

#[test]
fn chunk_binary_with_filesize() -> Result {
    test()
        .run("(0x[11 22 33 44 55 66 77 88] | chunks 3b | length) == 3")
        .expect_value_eq(true)
}

#[test]
fn chunk_binary_with_int() -> Result {
    test()
        .run(
            "0x[11 22 33 44 55 66 77 88] | chunks 3 | each { |chunk| $chunk | length } | to json -r",
        )
        .expect_value_eq("[3,3,2]")
}

#[test]
fn chunk_size_filesize_list_error() -> Result {
    let err = test().run("[1 2 3] | chunks 1kb").expect_shell_error()?;
    assert!(
        matches!(err, ShellError::IncompatibleParametersSingle { .. }),
        "expected IncompatibleParametersSingle, got {err:?}"
    );
    Ok(())
}

#[test]
fn chunks_clears_stale_metadata_for_collected_and_streamed_inputs(
    playground: Playground,
) -> Result {
    std::fs::write(playground.path().join("data.json"), "[1, 2, 3, 4]")?;
    std::fs::write(playground.path().join("stream.txt"), "a\nb\nc\n")?;
    let raw = playground.path().join("raw.json");
    std::fs::write(&raw, "[1,2]")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("open data.json | chunks 2 | save -f data.json")?;
    tester
        .run("open data.json")
        .expect_value_eq([[1, 2], [3, 4]])?;

    let err = tester
        .run("open --raw stream.txt | lines | chunks 2 | flatten | to text | save -f stream.txt")
        .expect_error()?;
    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );

    let meta: Value = tester.run("open --raw raw.json | chunks 2 | metadata")?;
    let record = meta.as_record()?;
    assert_eq!(
        record.get("source").and_then(|v| v.as_str().ok()),
        Some(raw.to_string_lossy().as_ref()),
    );
    assert!(record.get("content_type").is_none());

    let meta: Value = tester.run(
        r#"0x[01 02 03 04] | metadata set {|m| $m | merge {source: "raw.bin", content_type: "application/octet-stream"} } | chunks 2 | metadata"#,
    )?;
    let record = meta.as_record()?;
    assert!(record.get("source").is_none());
    assert!(record.get("content_type").is_none());
    Ok(())
}

#[test]
fn chunks_clears_kdl_metadata_so_to_kdl_accepts_reshaped_groups() -> Result {
    let out: String = test().run(
        r#""a 1\nb 2\n" | from kdl | chunks 2 | each {|g| {count: ($g | length)}} | to kdl"#,
    )?;
    assert_contains("count", out);
    Ok(())
}
