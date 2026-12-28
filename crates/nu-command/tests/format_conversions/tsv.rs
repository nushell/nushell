use nu_protocol::Type;
use nu_test_support::prelude::*;

#[test]
fn table_to_tsv_text_and_from_tsv_text_back_into_table() -> Result {
    let code = "open caco3_plastics.tsv | to tsv | from tsv | first | get origin";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("SPAIN")
}

#[test]
fn table_to_tsv_text_and_from_tsv_text_back_into_table_using_csv_separator() -> Result {
    let code =
        r#"open caco3_plastics.tsv | to tsv | from csv --separator "\t" | first | get origin"#;
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("SPAIN")
}

#[test]
fn table_to_tsv_text(playground: Playground) -> Result {
    playground.file(
        "tsv_text_sample.txt",
        indoc::indoc! {"
        importer	shipper	tariff_item	name	origin
        Plasticos Rival	Reverte	2509000000	Calcium carbonate	Spain
        Tigre Ecuador	OMYA Andina	3824909999	Calcium carbonate	Colombia
    "},
    )?;

    let code = r#"
        open tsv_text_sample.txt
        | lines
        | split column "\t" a b c d origin
        | last 1
        | to tsv
        | lines
        | get 1
    "#;

    let outcome: String = test().cwd(playground.path()).run(code)?;
    assert_contains("Colombia", outcome);
    Ok(())
}

#[test]
fn table_to_tsv_text_skipping_headers_after_conversion(playground: Playground) -> Result {
    playground.file(
        "tsv_text_sample.txt",
        indoc::indoc! {"
        importer    shipper tariff_item name    origin
        Plasticos Rival Reverte 2509000000  Calcium carbonate   Spain
        Tigre Ecuador   OMYA Andina 3824909999  Calcium carbonate   Colombia
    "},
    )?;

    let code = r#"
        open tsv_text_sample.txt
        | lines
        | split column "\t" a b c d origin
        | last 1
        | to tsv --noheaders
    "#;

    let outcome: String = test().cwd(playground.path()).run(code)?;
    assert_contains("Colombia", outcome);
    Ok(())
}

#[test]
fn table_to_tsv_float_doesnt_become_int() -> Result {
    // `to tsv` has to write `1.0`, not `1`, for `--infer` to read a float back.
    let code = "[[a]; [1.0]] | to tsv | from tsv --infer | get 0.a | describe";

    test().run(code).expect_value_eq("float")
}

#[test]
fn from_tsv_text_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_amigos.txt",
        indoc::indoc! {"
        first Name	Last Name	rusty_luck
        Andrés	Robalino	1
        JT	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = "
        open los_tres_amigos.txt
        | from tsv
        | get rusty_luck
        | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(3)
}

#[test]
#[ignore = "csv crate has a bug when the last line is a comment: https://github.com/BurntSushi/rust-csv/issues/363"]
fn from_tsv_text_with_comments_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {"
        # This is a comment
        first_name	last_name	rusty_luck
        # This one too
        Andrés	Robalino	1
        Jonathan	Turner	1
        Yehuda	Katz	1
        # This one also
    "},
    )?;

    let code = r##"
        open los_tres_caballeros.txt
        | from tsv --comment "#"
        | get rusty_luck
        | length
    "##;

    test().cwd(playground.path()).run(code).expect_value_eq(3)
}

#[test]
fn from_tsv_text_with_custom_quotes_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {"
        first_name	last_name	rusty_luck
        'And''rés'	Robalino	1
        Jonathan	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = r#"
        open los_tres_caballeros.txt
        | from tsv --quote "'"
        | first
        | get first_name
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("And'rés")
}

#[test]
fn to_tsv_quote_round_trips() -> Result {
    let code = "[[foo]; [\"a\\tb\"]] | to tsv --quote '|' | from tsv --quote '|' | get 0.foo";
    test().run(code).expect_value_eq("a\tb")
}

#[test]
fn to_tsv_escape_round_trips_data_containing_the_escape_char() -> Result {
    let code = r#"[[foo]; ['a\b']] | to tsv --escape '\' | from tsv --escape '\' | get 0.foo"#;
    test().run(code).expect_value_eq(r"a\b")
}

#[test]
fn streaming_to_tsv_escape_round_trips() -> Result {
    let code = r#"
        1..2 | each {|i| {foo: $"a\\($i)b"} }
        | to tsv --escape '\'
        | from tsv --escape '\'
        | get foo
        | to nuon
    "#;
    test().run(code).expect_value_eq(r#"["a\\1b", "a\\2b"]"#)
}

#[test]
fn from_tsv_text_with_custom_escapes_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {r#"
        first_name	last_name	rusty_luck
        "And\"rés"	Robalino	1
        Jonathan	Turner	1
        Yehuda	Katz	1
    "#},
    )?;

    let code = r#"
        open los_tres_caballeros.txt
        | from tsv --escape '\'
        | first
        | get first_name
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("And\"rés")
}

#[test]
fn from_tsv_text_skipping_headers_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_amigos.txt",
        indoc::indoc! {"
        Andrés	Robalino	1
        JT	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = "
        open los_tres_amigos.txt
        | from tsv --noheaders
        | get column2
        | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(3)
}

#[test]
fn from_tsv_text_with_missing_columns_to_table(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {"
        first_name	last_name	rusty_luck
        Andrés	Robalino
        Jonathan	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = "
        open los_tres_caballeros.txt
        | from tsv --flexible
        | get -o rusty_luck
        | compact
        | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(2)
}

#[test]
fn from_tsv_text_with_multiple_char_comment(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {"
        first_name	last_name	rusty_luck
        Andrés	Robalino	1
        Jonathan	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = r#"
        open los_tres_caballeros.txt
        | from csv --comment "li"
    "#;

    let err = test()
        .cwd(playground.path())
        .run(code)
        .expect_shell_error()?;
    assert_contains("single character comment", err.to_string());
    Ok(())
}

#[test]
fn from_tsv_text_with_wrong_type_comment(playground: Playground) -> Result {
    playground.file(
        "los_tres_caballeros.txt",
        indoc::indoc! {"
        first_name	last_name	rusty_luck
        Andrés	Robalino	1
        Jonathan	Turner	1
        Yehuda	Katz	1
    "},
    )?;

    let code = "
        open los_tres_caballeros.txt
        | from csv --comment ('123' | into int)
    ";

    let outcome = test()
        .cwd(playground.path())
        .run(code)
        .expect_parse_error()?;
    match outcome {
        ParseError::TypeMismatch(expected, got, _) => {
            assert_eq!(expected, Type::String);
            assert_eq!(got, Type::Int);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn streaming_heterogeneous_table_reports_tsv_specific_error() -> Result {
    let code = "
        1..3 | each {|i|
            if $i == 1 {
                {a: $i}
            } else {
                {a: $i b: ($i * 10)}
            }
        } | to tsv
    ";

    let outcome = test().run(code).expect_shell_error()?;
    let message = outcome.to_string();
    assert_contains("streamed tsv schema changed", message.as_str());
    assert!(!message.contains("csv"));
    Ok(())
}

#[test]
fn uses_runtime_filesize_precision() -> Result {
    let code = "$env.config.filesize.precision = 3; [[size]; [10.1234MB]] | to tsv";
    test().run(code).expect_value_eq("size\n10.123 MB\n")
}

#[test]
fn const_to_and_from_tsv() -> Result {
    test()
        .run("const text = [[a b]; [1 2]] | to tsv; const rows = $text | from tsv --infer; $rows.0.b")
        .expect_value_eq(2)?;

    test()
        .run("const rows = \"1\\t2\" | from tsv --noheaders --infer; $rows.0.column1")
        .expect_value_eq(2)
}

#[test]
fn const_tsv_errors_fail_at_parse_time() -> Result {
    for code in [
        "const x = \"a\\tb\\n1\\t2\\t3\" | from tsv; 'unused'",
        "const x = [{a: [1 2]}] | to tsv; 'unused'",
    ] {
        let err = test().run(code).expect_parse_error()?;
        assert!(
            matches!(err, ParseError::ParseTimeEval { .. }),
            "expected ParseTimeEval for {code}, got {err:?}"
        );
    }
    Ok(())
}
