use nu_test_support::prelude::*;

const SAMPLE: &str = "[
    [first_name, last_name];
    [Andrés, Robalino],
    [JT, Turner],
    [Yehuda, Katz]
]";

#[test]
fn wrap_rows_into_a_row() -> Result {
    let code = "
        from nuon
        | wrap caballeros
        | get caballeros
        | get 0
        | get last_name
    ";

    test()
        .run_with_data(code, SAMPLE)
        .expect_value_eq("Robalino")
}

#[test]
fn wrap_rows_into_a_table() -> Result {
    let code = "
        from nuon
        | get last_name
        | wrap caballero
        | get 2
        | get caballero
    ";

    test().run_with_data(code, SAMPLE).expect_value_eq("Katz")
}

#[test]
fn wrap_clears_stale_metadata_and_keeps_stream_source(playground: Playground) -> Result {
    playground.file("data.json", "[1, 2]")?;
    playground.file("stream.txt", "a\nb\n")?;
    playground.file("raw.json", "[1,2]")?;

    let () = test()
        .cwd(playground.path())
        .run("open data.json | wrap x | save -f data.json")?;

    let err = test()
        .cwd(playground.path())
        .run("open --raw stream.txt | lines | wrap x | get x | to text | save -f stream.txt")
        .expect_error()?;
    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );

    let meta: Value = test()
        .cwd(playground.path())
        .run("open --raw raw.json | wrap x | metadata")?;
    let record = meta.as_record()?;
    assert!(record.get("source").is_none());
    assert!(record.get("content_type").is_none());

    test()
        .run(r#""a 1\nb 2" | from kdl | wrap x | get x | to kdl"#)
        .expect_value_eq("a 1\nb 2\n")?;
    Ok(())
}
