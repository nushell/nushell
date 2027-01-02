use nu_test_support::prelude::*;

#[test]
fn split_list_stream_preserves_file_source_for_save(playground: Playground) -> Result {
    let source = playground.file("data.txt", "a\n--\nb\n")?;

    let err = test()
        .cwd(playground.path())
        .run(r#"open --raw data.txt | lines | split list "--" | flatten | to text | save --force data.txt"#)
        .expect_error()?;
    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );
    assert_eq!(std::fs::read_to_string(&source)?, "a\n--\nb\n");
    Ok(())
}

#[test]
fn split_list_byte_stream_keeps_source_and_clears_stale_metadata(playground: Playground) -> Result {
    let source = playground.file("data.txt", "a\n--\nb\n")?;

    let meta: Value = test().cwd(playground.path()).run(
        r#"open --raw data.txt | metadata set {|m| $m | merge {custom_tag: "ok", content_type: "text/plain", path_columns: [name]} } | split list "--" | metadata"#,
    )?;
    let record = meta.as_record()?;
    assert_eq!(
        record.get("source").and_then(|v| v.as_str().ok()),
        Some(source.to_string_lossy().as_ref()),
    );
    assert_eq!(
        record.get("custom_tag").and_then(|v| v.as_str().ok()),
        Some("ok"),
    );
    assert!(record.get("content_type").is_none());
    assert!(record.get("path_columns").is_none());
    Ok(())
}

#[test]
fn split_list_value_drops_file_source_and_keeps_custom_metadata() -> Result {
    let meta: Value = test().run(
        r#"["a" "b"] | metadata set {|m| $m | merge {source: "data.json", custom_tag: "ok"} } | split list "x" | metadata"#,
    )?;
    let record = meta.as_record()?;
    assert_eq!(
        record.get("custom_tag").and_then(|v| v.as_str().ok()),
        Some("ok"),
    );
    assert!(record.get("source").is_none());
    Ok(())
}

#[test]
fn split_list_clears_kdl_metadata_so_to_kdl_accepts_reshaped_groups() -> Result {
    let out: String = test().run(
        r#""a 1\nsep\nb 2\n" | from kdl | split list {|n| $n.name == sep} | each {|g| {count: ($g | length)}} | to kdl"#,
    )?;
    assert_contains("count=1", out);
    Ok(())
}
