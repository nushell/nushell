use nu_test_support::prelude::*;
use nu_utils::consts::LINE_SEPARATOR_STR;
use rstest::rstest;
use std::{fs, io::Write};

#[test]
fn writes_out_csv(playground: Playground) -> Result {
    let expected_file = playground.path().join("cargo_sample.csv");

    let () = test()
        .cwd(playground.path())
        .run(r#"[[name, version, description, license, edition]; [nu, "0.14", "A new type of shell", "MIT", "2018"]] | save cargo_sample.csv"#)?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("nu,0.14,A new type of shell,MIT,2018"));
    Ok(())
}

/// `to file` is no format for `.file`.
#[test]
fn writes_out_list_to_dot_file(playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run("[a b] | save x.file; open --raw x.file | into string | lines")
        .expect_value_eq(["a", "b"])
}

#[test]
fn writes_out_list(playground: Playground) -> Result {
    let expected_file = playground.path().join("list_sample.txt");

    let () = test()
        .cwd(playground.path())
        .run("[a b c d] | save list_sample.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, ["a", "b", "c", "d", ""].join(LINE_SEPARATOR_STR));
    Ok(())
}

#[test]
fn writes_structured_data_as_text(playground: Playground) -> Result {
    let expected_file = playground.path().join("structured.txt");

    let () = test()
        .cwd(playground.path())
        .run("[[a, b]; [1, 2]] | save structured.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, ["a: 1, b: 2", ""].join(LINE_SEPARATOR_STR));
    Ok(())
}

#[test]
fn saves_explicit_table_rendering_as_is(playground: Playground) -> Result {
    let expected_file = playground.path().join("rendered.txt");

    let () = test().cwd(playground.path()).run(
        "
                $env.config.use_ansi_coloring = true
                [[name]; [value]] | table | save rendered.txt
            ",
    )?;

    let actual = fs::read_to_string(expected_file)?;
    assert_contains("\u{1b}[", &actual);
    assert_contains("value", actual);
    Ok(())
}

#[test]
fn custom_txt_converter_takes_precedence(playground: Playground) -> Result {
    let expected_file = playground.path().join("custom.txt");

    let () = test().cwd(playground.path()).run(
        r#"
                def "to txt" []: any -> string { "custom txt" }
                [[a, b]; [1, 2]] | save custom.txt
            "#,
    )?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "custom txt");
    Ok(())
}

#[test]
fn custom_converter_binds_its_flags(playground: Playground) -> Result {
    let expected_file = playground.path().join("out.foo");

    let () = test().cwd(playground.path()).run(
        r#"
                def "to foo" [--upper, --times: int = 2] {
                    if $upper { "UP" } else { $"down($times)" }
                }
                [1] | save out.foo
            "#,
    )?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "down2");
    Ok(())
}

#[test]
fn custom_converter_checks_its_input_type(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run(r#"def "to foo" []: int -> string { "int" }; [1 2] | save out.foo"#)
        .expect_shell_error()?;

    assert!(
        matches!(err, ShellError::OnlySupportsThisInputType { .. }),
        "{err:?}"
    );
    assert!(!playground.path().join("out.foo").exists());
    Ok(())
}

#[test]
fn unknown_extension_does_not_default_to_text(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("[[a, b]; [1, 2]] | save structured.unknown")
        .expect_error()?;

    // No serializer for the extension: report unsupported input with an
    // actionable message pointing at the explicit conversions.
    assert_contains("Unsupported input", err.to_string());
    assert_contains("to json", format!("{err:?}"));
    assert!(!playground.path().join("structured.unknown").exists());
    Ok(())
}

#[test]
fn no_extension_gives_actionable_error_for_structured_data(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("[[a, b]; [1, 2]] | save structured")
        .expect_error()?;

    assert_contains("Unsupported input", err.to_string());
    assert_contains("to json", format!("{err:?}"));
    Ok(())
}

#[test]
fn save_append_will_create_file_if_not_exists(playground: Playground) -> Result {
    let expected_file = playground.path().join("new-file.txt");

    let () = test()
        .cwd(playground.path())
        .run("'hello' | save --raw --append new-file.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "hello");
    Ok(())
}

#[test]
fn save_append_will_not_overwrite_content(playground: Playground) -> Result {
    let expected_file = playground.path().join("new-file.txt");

    {
        let mut file = fs::File::create(&expected_file)?;
        write!(file, "hello ")?;
        file.flush()?;
    }

    let () = test()
        .cwd(playground.path())
        .run("'world' | save --append new-file.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "hello world");
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_stderr_and_stdout_to_same_file(playground: Playground) -> Result {
    playground.file("new-file.txt", "original")?;
    let code = r#"
        $env.FOO = "bar";
        $env.BAZ = "ZZZ";
        echo_env_mixed out-err FOO BAZ | save -r -f new-file.txt --stderr new-file.txt
    "#;

    let err = test().cwd(playground.path()).run(code).expect_error()?;
    assert_contains("input and stderr input to same file", err.to_string());
    let actual = fs::read_to_string(playground.path().join("new-file.txt"))?;
    assert_eq!(actual, "original");
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_stderr_and_stdout_to_diff_file(playground: Playground) -> Result {
    let expected_file = playground.path().join("log.txt");
    let expected_stderr_file = playground.path().join("err.txt");

    let code = r#"
        $env.FOO = "bar";
        $env.BAZ = "ZZZ";
        echo_env_mixed out-err FOO BAZ | save -r log.txt --stderr err.txt
    "#;

    let () = test().cwd(playground.path()).run(code)?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("bar"));
    assert!(!actual.contains("ZZZ"));

    let actual = fs::read_to_string(expected_stderr_file)?;
    assert!(actual.contains("ZZZ"));
    assert!(!actual.contains("bar"));
    Ok(())
}

#[test]
fn save_string_and_stream_as_raw(playground: Playground) -> Result {
    let expected_file = playground.path().join("temp.html");
    let () = test()
        .cwd(playground.path())
        .run(r#"
            "<!DOCTYPE html><html><body><a href='http://example.org/'>Example</a></body></html>" | save temp.html
        "#)?;
    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(
        actual,
        "<!DOCTYPE html><html><body><a href='http://example.org/'>Example</a></body></html>"
    );
    Ok(())
}

#[test]
fn save_not_override_file_by_default(playground: Playground) -> Result {
    playground.empty_file("log.txt")?;

    let err = test()
        .cwd(playground.path())
        .run(r#""abcd" | save log.txt"#)
        .expect_error()?;
    assert_contains("Destination file already exists", err.to_string());
    Ok(())
}

#[test]
fn save_override_works(playground: Playground) -> Result {
    let expected_file = playground.empty_file("log.txt")?;
    let () = test()
        .cwd(playground.path())
        .run(r#""abcd" | save log.txt -f"#)?;
    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "abcd");
    Ok(())
}

#[test]
fn save_failure_not_overrides(playground: Playground) -> Result {
    let test_dir = playground.dir("save_test_10")?;

    playground.file("save_test_10/result.toml", "Old content")?;

    let expected_file = test_dir.as_path().join("result.toml");
    let _ = test()
        .cwd(playground.path())
        // Writing number to file as toml fails
        .run("3 | save result.toml -f")
        .expect_error()?;
    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "Old content");
    Ok(())
}

/// A stream that comes a row per chunk is saved as it is, in order, though `save` joins the
/// chunks that are waiting into one write.
#[test]
fn save_stream_matches_its_collected_value(playground: Playground) -> Result {
    let code = "
        1..10000 | each {|i| {a: $i}} | to csv | save stream.csv
        1..10000 | each {|i| {a: $i}} | collect | to csv | save value.csv
        (open --raw stream.csv) == (open --raw value.csv)
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(true)
}

/// When the stream fails, the rows that came before the failure are in the file.
#[test]
fn save_stream_keeps_the_rows_before_an_error(playground: Playground) -> Result {
    let code = "
        1..5
        | each {|i| if $i == 4 { error make {msg: boom} } else { {a: $i} } }
        | to csv
        | save err.csv
    ";
    test().cwd(playground.path()).run(code).expect_error()?;
    let actual = fs::read_to_string(playground.path().join("err.csv"))?;
    assert_eq!(actual, "a\n1\n2\n3\n");
    Ok(())
}

#[test]
fn save_preserves_toml_comment_and_inline_table_after_update(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"# keep this comment
[package]
name = "demo"
version = "0.1.0"
metadata = { repo = "https://example.com", keywords = ["alpha", "beta"] }
"#,
    )?;

    let expected_file = playground.path().join("out.toml");

    let () = test()
        .cwd(playground.path())
        .run("open sample.toml | update package.version '0.2.0' | save -f out.toml")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(
        actual,
        r#"# keep this comment
[package]
name = "demo"
version = "0.2.0"
metadata = { repo = "https://example.com", keywords = ["alpha", "beta"] }
"#
    );
    Ok(())
}

#[test]
fn save_leaves_out_null_fields_of_opened_toml(playground: Playground) -> Result {
    playground.file("sample.toml", "# kept\na = 1\nb = 2\n")?;

    let () = test()
        .cwd(playground.path())
        .run("open sample.toml | update b null | insert c null | save -f out.toml")?;

    let actual = fs::read_to_string(playground.path().join("out.toml"))?;
    assert_eq!(actual, "# kept\na = 1\n");
    Ok(())
}

#[test]
fn save_preserves_toml_array_of_tables_comments(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"# project config
[settings]
verbose = true

# first item
[[items]]
name = "alpha"
value = 1

# second item
[[items]]
name = "beta"
value = 2
"#,
    )?;

    let expected_file = playground.path().join("out.toml");

    let () = test()
        .cwd(playground.path())
        .run("open sample.toml | update items.0.value 99 | save -f out.toml")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(
        actual,
        r#"# project config
[settings]
verbose = true

# first item
[[items]]
name = "alpha"
value = 99

# second item
[[items]]
name = "beta"
value = 2
"#
    );
    Ok(())
}

#[test]
fn save_preserves_toml_inline_and_array_comments(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"# package metadata
[package]
name = "demo" # crate name
version = "0.1.0" # bumped on release
features = [
  "std", # default runtime
  "serde", # serialization support
  # keep footer comment
]
"#,
    )?;

    let expected_file = playground.path().join("out.toml");

    let () = test().cwd(playground.path()).run(
        "open sample.toml \
             | update package.version '0.2.0' \
             | update package.features { append 'async' } \
             | save -f out.toml",
    )?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(
        actual,
        r#"# package metadata
[package]
name = "demo" # crate name
version = "0.2.0" # bumped on release
features = [
  "std", # default runtime
  "serde", # serialization support
  "async",
  # keep footer comment
]
"#
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_append_works_on_stderr(playground: Playground) -> Result {
    playground.file("log.txt", "Old")?;
    playground.file("err.txt", "Old Err")?;

    let expected_file = playground.path().join("log.txt");
    let expected_stderr_file = playground.path().join("err.txt");

    let () = test().cwd(playground.path()).run(
        r#"
            $env.FOO = " New";
            $env.BAZ = " New Err";
            echo_env_mixed out-err FOO BAZ | save -a -r log.txt --stderr err.txt"#,
    )?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "Old New\n");

    let actual = fs::read_to_string(expected_stderr_file)?;
    assert_eq!(actual, "Old Err New Err\n");
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_not_overrides_err_by_default(playground: Playground) -> Result {
    playground.file("err.txt", "Old Err")?;

    let code = r#"
        $env.FOO = " New";
        $env.BAZ = " New Err";
        echo_env_mixed out-err FOO BAZ | save -r log.txt --stderr err.txt
    "#;

    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains("Destination file already exists", err.to_string());
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_override_works_stderr(playground: Playground) -> Result {
    playground.file("save_test_13/log.txt", "Old")?;
    playground.file("save_test_13/err.txt", "Old Err")?;

    let expected_file = playground.path().join("log.txt");
    let expected_stderr_file = playground.path().join("err.txt");

    let code = r#"
        $env.FOO = "New";
        $env.BAZ = "New Err";
        echo_env_mixed out-err FOO BAZ | save -f -r log.txt --stderr err.txt
    "#;

    let () = test().cwd(playground.path()).run(code)?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "New\n");

    let actual = fs::read_to_string(expected_stderr_file)?;
    assert_eq!(actual, "New Err\n");
    Ok(())
}

#[test]
fn save_list_stream(playground: Playground) -> Result {
    let expected_file = playground.path().join("list_sample.txt");

    let () = test()
        .cwd(playground.path())
        .run("[a b c d] | each {|i| $i} | save -r list_sample.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "a\nb\nc\nd\n");
    Ok(())
}

#[test]
fn save_empty_list_as_raw(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("[] | save --raw empty.txt")?;

    assert_eq!(fs::read_to_string(playground.path().join("empty.txt"))?, "");
    Ok(())
}

#[test]
fn writes_out_range(playground: Playground) -> Result {
    let expected_file = playground.path().join("list_sample.json");

    let () = test()
        .cwd(playground.path())
        .run("1..3 | save list_sample.json")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "[\n  1,\n  2,\n  3\n]");
    Ok(())
}

// https://github.com/nushell/nushell/issues/10044
#[test]
fn save_file_correct_relative_path(playground: Playground) -> Result {
    playground.file(
        "test.nu",
        r#"
                export def main [] {
                    let foo = "foo"
                    mkdir bar
                    cd bar
                    'foo!' | save $foo
                }
            "#,
    )?;

    let expected_file = playground.path().join("bar/foo");

    let () = test().cwd(playground.path()).run("use test.nu; test")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "foo!");
    Ok(())
}

#[test]
fn save_same_file_with_extension(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save --raw hello.md;
            open --raw hello.md
            | save --raw --force hello.md
        ";

    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );
    Ok(())
}

// `lines` keeps the source of the byte stream, so `save` can refuse to truncate the file that the
// lines are still read from. `drop` streams, so without this the file would end up empty.
#[test]
fn save_same_file_through_lines(playground: Playground) -> Result {
    for filter in ["drop 1", "skip 1"] {
        let code = format!(
            "
                'x\ny\nz\n' | save --raw --force a.txt;
                open a.txt | lines | {filter} | save --raw --force a.txt
            "
        );

        let err = test().cwd(playground.path()).run(code).expect_error()?;
        assert_contains(
            "pipeline input and output are the same file",
            err.to_string(),
        );

        // `collect` reads all of the lines first, so it is the way to edit a file in place.
        test()
            .cwd(playground.path())
            .run(format!(
                "open a.txt | lines | {filter} | collect | save --raw --force a.txt; open --raw a.txt | lines | length"
            ))
            .expect_value_eq(2)?;
    }
    Ok(())
}

#[rstest]
// Without a filter `save` gets the bytes of the file, `lines` gives it a list.
#[case::hard_link_bytes("hard.txt", "", "green\nblue\n")]
#[case::hard_link_list("hard.txt", "| lines | str uppercase", "GREEN\nBLUE\n")]
#[cfg_attr(unix, case::symlink_bytes("soft.txt", "", "green\nblue\n"))]
#[cfg_attr(
    unix,
    case::symlink_list("soft.txt", "| lines | str uppercase", "GREEN\nBLUE\n")
)]
#[cfg_attr(windows, case::different_case_bytes("COLORS.TXT", "", "green\nblue\n"))]
#[cfg_attr(
    windows,
    case::different_case_list("COLORS.TXT", "| lines | str uppercase", "GREEN\nBLUE\n")
)]
#[nu_test_support::test]
fn save_to_other_name_of_source(
    #[ignore] playground: Playground,
    #[case] other_name: &str,
    #[case] filter: &str,
    #[case] expected: &str,
) -> Result {
    let source = playground.file("colors.txt", "green\nblue\n")?;
    fs::hard_link(&source, playground.path().join("hard.txt"))?;
    #[cfg(unix)]
    playground.symlink("colors.txt", "soft.txt")?;

    let () = test().cwd(playground.path()).run(format!(
        "open --raw colors.txt {filter} | save --raw --force {other_name}"
    ))?;
    assert_eq!(fs::read_to_string(&source)?, expected);
    Ok(())
}

#[rstest]
#[case::error_in_input(
    "each {|color| if $color == blue { error make 'no blue' } else { $color } } | save -rf link.txt",
    "no blue"
)]
#[case::stderr(
    "save -rf out.txt --stderr link.txt",
    "pipeline input and output are the same file"
)]
#[nu_test_support::test]
fn save_error_keeps_source_under_other_name(
    #[ignore] playground: Playground,
    #[case] save: &str,
    #[case] message: &str,
) -> Result {
    let source = playground.file("colors.txt", "green\nblue\n")?;
    fs::hard_link(&source, playground.path().join("link.txt"))?;

    let err = test()
        .cwd(playground.path())
        .run(format!("open --raw colors.txt | lines | {save}"))
        .expect_error()?;
    assert_contains(message, err.to_string());
    assert_eq!(fs::read_to_string(source)?, "green\nblue\n");
    Ok(())
}

#[test]
fn save_same_file_with_extension_pipeline(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save --raw hello.md;
            open --raw hello.md
            | prepend 'hello'
            | save --raw --force hello.md
        ";

    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );
    Ok(())
}

#[test]
fn save_same_file_without_extension(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save hello;
            open hello
            | save --force hello
        ";

    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );
    Ok(())
}

#[test]
fn save_same_file_without_extension_pipeline(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save hello;
            open hello
            | prepend 'hello'
            | save --force hello
        ";

    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains(
        "pipeline input and output are the same file",
        err.to_string(),
    );
    Ok(())
}

#[test]
fn save_with_custom_converter(playground: Playground) -> Result {
    let file = playground.path().join("test.ndjson");

    let code = r#"
            def "to ndjson" []: any -> string { each { to json --raw } | to text --no-newline } ;
            {a: 1, b: 2} | save test.ndjson
        "#;

    let () = test().cwd(playground.path()).run(code)?;

    let actual = fs::read_to_string(file)?;
    assert_eq!(actual, r#"{"a":1,"b":2}"#);
    Ok(())
}

/// A `to <ext>` alias is rejected with an error suggesting a `def`, instead of failing with
/// "Can't run alias directly" (#18725).
#[test]
fn save_with_a_to_alias_suggests_def(playground: Playground) -> Result {
    let code = r#"alias "to jsonc" = to json --raw; {a: 1, b: 2} | save test.jsonc"#;
    let err = test().cwd(playground.path()).run(code).expect_error()?;

    assert_contains("Can't save file with alias `to jsonc`", err.to_string());
    assert_contains("def 'to jsonc' [] { to json --raw }", format!("{err:?}"));
    assert!(!format!("{err:?}").contains("Can't run alias directly"));
    assert!(!playground.path().join("test.jsonc").exists());
    Ok(())
}

/// The error points at the file, as `open`'s does, and an alias over the converter it shadows gets
/// the explicit pipeline instead of a `def` that would call itself.
#[test]
fn save_with_a_shadowing_to_alias_labels_the_file(playground: Playground) -> Result {
    let code = r#"alias "to json" = to json --raw; {a: 1} | save out.json"#;
    let mut tester = test().cwd(playground.path());
    let err = tester.run::<nu_protocol::Value>(code).expect_error()?;
    assert_contains("Can't save file with alias `to json`", err.to_string());
    assert_contains("... | to json --raw | save out.json", format!("{err:?}"));
    let nu_protocol::ShellError::Generic(generic) = &err else {
        panic!("a generic error: {err:?}")
    };
    let nu_protocol::shell_error::ErrorSite::Span(span) = generic.site else {
        panic!("a span: {generic:?}")
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"out.json");
    assert!(!playground.path().join("out.json").exists());
    Ok(())
}

#[test]
fn save_same_file_with_collect(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save hello;
            open hello
            | prepend 'hello'
            | collect
            | save --force hello;
            open hello
        ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("hello\nworld\n")
}

#[test]
fn save_same_file_with_collect_and_filter(playground: Playground) -> Result {
    let code = "
            echo 'world'
            | save hello;
            open hello
            | prepend 'hello'
            | collect
            | where { true }
            | save --force hello;
            open hello
        ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("hello\nworld\n")
}

#[test]
#[deps(NU, TESTBIN_ECHO_ENV_MIXED)]
fn save_from_child_process_dont_sink_stderr(playground: Playground) -> Result {
    playground.file("log.txt", "Old")?;
    playground.file("err.txt", "Old Err")?;

    let expected_file = playground.path().join("log.txt");
    let expected_stderr_file = playground.path().join("err.txt");

    let code = r#"
        $env.FOO = " New";
        $env.BAZ = " New Err";
        echo_env_mixed out-err FOO BAZ | save -a -r log.txt
    "#;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stderr.trim_end(), " New Err");

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual.trim_end(), "Old New");

    let actual = fs::read_to_string(expected_stderr_file)?;
    assert_eq!(actual.trim_end(), "Old Err");
    Ok(())
}

#[test]
#[deps(NU, TESTBIN_ECHO_ENV_MIXED)]
fn parent_redirection_doesnt_affect_save(playground: Playground) -> Result {
    playground.file("log.txt", "Old")?;
    playground.file("err.txt", "Old Err")?;

    let expected_file = playground.path().join("log.txt");
    let expected_stderr_file = playground.path().join("err.txt");

    let code = r#"
        $env.FOO = " New";
        $env.BAZ = " New Err";
        def tttt [] {
            echo_env_mixed out-err FOO BAZ | save -a -r log.txt
        };
        tttt e> empty_file
    "#;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.stderr.trim_end(), " New Err");

    assert_eq!(fs::read_to_string(expected_file)?.trim_end(), "Old New");
    assert_eq!(
        fs::read_to_string(expected_stderr_file)?.trim_end(),
        "Old Err"
    );
    assert_eq!(
        fs::read_to_string(playground.path().join("empty_file"))?.trim_end(),
        ""
    );
    Ok(())
}

#[test]
#[deps(NU, TESTBIN_ECHO_ENV_MIXED)]
fn job_spawn_save_preserves_child_stderr(playground: Playground) -> Result {
    let expected_file = playground.path().join("log.txt");

    let code = r#"
        $env.FOO = "bg-out"
        $env.BAZ = "bg-err"
        let j = job spawn { echo_env_mixed out-err FOO BAZ | save -f log.txt }
        for _ in 0..250 {
            if (job list | where id == $j | is-empty) {
                break
            }
            sleep 20ms
        }
        if (job list | where id == $j | is-not-empty) {
            error make { msg: "timed out waiting for save background job" }
        }
    "#;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stderr.trim_end(), "bg-err");

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual.trim_end(), "bg-out");
    Ok(())
}

#[test]
fn save_missing_parent_dir(playground: Playground) -> Result {
    playground.dir("save_test_24")?;

    let err = test()
        .cwd(playground.path())
        .run("'hello' | save foobar/hello.txt")
        .expect_error()?;

    assert_contains("Directory not found", err.to_string());
    Ok(())
}

#[test]
fn save_force_long_creates_missing_parent_directories(playground: Playground) -> Result {
    let test_dir = playground.dir("save_test_parents")?;

    let expected_file = test_dir.as_path().join("a/b/c/hello.txt");

    let () = test()
        .cwd(playground.path())
        .run("'hello' | save --force save_test_parents/a/b/c/hello.txt")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_eq!(actual, "hello");
    Ok(())
}

#[test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn save_force_short_creates_missing_stderr_parent_directories(playground: Playground) -> Result {
    let test_dir = playground.dir("save_test_parents_stderr")?;

    let expected_file = test_dir.as_path().join("log.txt");
    let expected_stderr_file = test_dir.as_path().join("logs/err.txt");

    let code = r#"
            $env.FOO = "bar";
            $env.BAZ = "ZZZ";
            echo_env_mixed out-err FOO BAZ | save -f -r save_test_parents_stderr/log.txt --stderr save_test_parents_stderr/logs/err.txt
        "#;

    let () = test().cwd(playground.path()).run(code)?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("bar"));

    let actual = fs::read_to_string(expected_stderr_file)?;
    assert!(actual.contains("ZZZ"));
    Ok(())
}

#[test]
fn save_missing_ancestor_dir(playground: Playground) -> Result {
    let test_dir = playground.dir("save_test_24")?;

    std::fs::create_dir(test_dir.as_path().join("foo"))
        .expect("should have been able to create subdir for test");

    let err = test()
        .cwd(playground.path())
        .run("'hello' | save foo/bar/baz/hello.txt")
        .expect_error()?;

    assert_contains("Directory not found", err.to_string());
    Ok(())
}

#[test]
fn force_save_to_dir() -> Result {
    let err = test()
        .cwd("crates/nu-command/tests/commands")
        .run(
            r#"
        "aaa" | save -f ..
        "#,
        )
        .expect_error()?;

    assert_contains("I/O error", err.to_string());
    Ok(())
}

#[test]
fn save_table_to_csv_with_explicit_columns(playground: Playground) -> Result {
    let expected_file = playground.path().join("test.csv");

    let () = test()
        .cwd(playground.path())
        .run("[[a b]; [1 2] [3 4]] | to csv --columns [a b] | save -f test.csv")?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("a,b"));
    assert!(actual.contains("1,2"));
    assert!(actual.contains("3,4"));
    Ok(())
}

#[test]
fn save_table_to_csv_without_explicit_columns(playground: Playground) -> Result {
    let expected_file = playground.path().join("test.csv");

    let () = test()
        .cwd(playground.path())
        .run("[[a b]; [1 2] [3 4]] | to csv | save -f test.csv")?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("a,b"));
    assert!(actual.contains("1,2"));
    assert!(actual.contains("3,4"));
    Ok(())
}

#[test]
fn save_record_to_csv(playground: Playground) -> Result {
    let expected_file = playground.path().join("test.csv");

    let () = test()
        .cwd(playground.path())
        .run("{a: 1, b: 2} | to csv | save -f test.csv")?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("a,b"));
    assert!(actual.contains("1,2"));
    Ok(())
}

#[test]
fn save_table_to_tsv(playground: Playground) -> Result {
    let expected_file = playground.path().join("test.tsv");

    let () = test()
        .cwd(playground.path())
        .run("[[a b]; [1 2] [3 4]] | to tsv | save -f test.tsv")?;

    let actual = fs::read_to_string(expected_file)?;
    assert!(actual.contains("a\tb"));
    assert!(actual.contains("1\t2"));
    assert!(actual.contains("3\t4"));
    Ok(())
}

#[test]
fn save_streaming_list_stream_to_csv(playground: Playground) -> Result {
    // Exercises the streaming path (ListStream -> ByteStream -> save) rather than
    // the materialized table path, ensuring rows are streamed to disk progressively.

    let expected_file = playground.path().join("test.csv");

    let () = test()
        .cwd(playground.path())
        .run("1..5 | each { |i| {a: $i, b: ($i * 10)} } | to csv | save -f test.csv")?;

    let actual = fs::read_to_string(expected_file)?;
    assert_contains("a,b", &actual);
    assert_contains("1,10", &actual);
    assert_contains("5,50", &actual);
    Ok(())
}

#[test]
fn save_and_open_ods_round_trip(playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run("[[a b]; [1 'x'] [2 'y']] | save out.ods; open out.ods | get Sheet1.1.b")
        .expect_value_eq("y")?;

    test()
        .cwd(playground.path())
        .run("[[a]; [1]] | to ods | save piped.ods; open piped.ods | get Sheet1.0.a")
        .expect_value_eq(1.0)?;

    let () = test()
        .cwd(playground.path())
        .run("0x[01 02] | save raw.ods")?;
    assert_eq!(fs::read(playground.path().join("raw.ods"))?, [1, 2]);

    test()
        .cwd(playground.path())
        .run("[[a]; [1]] | to msgpack | save out.msgpack; open out.msgpack | get 0.a")
        .expect_value_eq(1)?;

    test()
        .cwd(playground.path())
        .run("{First: [[k v]; [a 1]], Second: [[k v]; [b 2]]} | save book.ODS; open book.ODS | get Second.0.k")
        .expect_value_eq("b")?;

    test()
        .cwd(playground.path())
        .run("1..3 | each {|i| {n: $i}} | save stream.ods; open stream.ods | get Sheet1.2.n")
        .expect_value_eq(3.0)
}
