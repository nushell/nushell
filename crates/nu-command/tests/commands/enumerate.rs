use nu_test_support::prelude::*;

#[test]
fn enumerate_clears_stale_metadata_and_keeps_stream_source(playground: Playground) -> Result {
    playground.file("data.json", "[1, 2]")?;
    playground.file("stream.txt", "a\nb\n")?;

    let () = test()
        .cwd(playground.path())
        .run("open data.json | enumerate | save -f data.json")?;

    let err = test()
        .cwd(playground.path())
        .run("open --raw stream.txt | lines | enumerate | get item | to text | save -f stream.txt")
        .expect_error()?;
    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );

    test()
        .run(r#""a 1\nb 2" | from kdl | enumerate | each {|r| $r.item } | to kdl"#)
        .expect_value_eq("a 1\nb 2\n")?;
    Ok(())
}
