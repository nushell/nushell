use nu_protocol::test_record;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn table_to_json_text_and_from_json_text_back_into_table() -> Result {
    let code = "
        open sgml_description.json
        | to json
        | from json
        | get glossary.GlossDiv.GlossList.GlossEntry.GlossSee
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("markup")
}

#[test]
fn table_to_json_float_doesnt_become_int() -> Result {
    let code = "[[a]; [1.0]] | to json | from json | get 0.a";
    let outcome: Value = test().run(code)?;
    assert!(matches!(outcome, Value::Float { .. }));
    Ok(())
}

#[test]
fn from_json_text_to_table(playground: Playground) -> Result {
    playground.file(
        "katz.txt",
        indoc::indoc! {r#"
        {
            "katz": [
                {"name":   "Yehuda", "rusty_luck": 1},
                {"name": "JT", "rusty_luck": 1},
                {"name":   "Andres", "rusty_luck": 1},
                {"name":"GorbyPuff", "rusty_luck": 1}
            ]
        }
    "#},
    )?;

    let code = "
        open katz.txt
        | from json
        | get katz
        | get rusty_luck
        | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(4)
}

#[test]
fn from_json_text_to_table_strict(playground: Playground) -> Result {
    playground.file(
        "katz.txt",
        indoc::indoc! {r#"
        {
            "katz": [
                {"name":   "Yehuda", "rusty_luck": 1},
                {"name": "JT", "rusty_luck": 1},
                {"name":   "Andres", "rusty_luck": 1},
                {"name":"GorbyPuff", "rusty_luck": 1}
            ]
        }
    "#},
    )?;

    let code = "
        open katz.txt
        | from json -s
        | get katz
        | get rusty_luck
        | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(4)
}

#[test]
fn from_json_text_recognizing_objects_independently_to_table(playground: Playground) -> Result {
    playground.file(
        "katz.txt",
        indoc::indoc! {r#"
        {"name":   "Yehuda", "rusty_luck": 1}
        {"name": "JT", "rusty_luck": 1}
        {"name":   "Andres", "rusty_luck": 1}
        {"name":"GorbyPuff", "rusty_luck": 3}
    "#},
    )?;

    let code = r#"
        open katz.txt
        | from json -o
        | where name == "GorbyPuff"
        | get rusty_luck.0
    "#;

    test().cwd(playground.path()).run(code).expect_value_eq(3)
}

#[test]
fn from_json_text_objects_is_stream(playground: Playground) -> Result {
    playground.file(
        "katz.txt",
        indoc::indoc! {r#"
        {"name":   "Yehuda", "rusty_luck": 1}
        {"name": "JT", "rusty_luck": 1}
        {"name":   "Andres", "rusty_luck": 1}
        {"name":"GorbyPuff", "rusty_luck": 3}
    "#},
    )?;

    let code = "open katz.txt | from json -o";
    let nu_protocol::PipelineData::ListStream(_, _) =
        test().cwd(playground.path()).run_raw(code)?.body
    else {
        panic!("Output must be a stream");
    };

    Ok(())
}

#[test]
fn from_json_text_recognizing_objects_independently_to_table_strict(
    playground: Playground,
) -> Result {
    playground.file(
        "katz.txt",
        indoc::indoc! {r#"
        {"name":   "Yehuda", "rusty_luck": 1}
        {"name": "JT", "rusty_luck": 1}
        {"name":   "Andres", "rusty_luck": 1}
        {"name":"GorbyPuff", "rusty_luck": 3}
    "#},
    )?;

    let code = r#"
        open katz.txt
        | from json -o -s
        | where name == "GorbyPuff"
        | get rusty_luck.0
    "#;

    test().cwd(playground.path()).run(code).expect_value_eq(3)
}

#[test]
fn table_to_json_text(playground: Playground) -> Result {
    playground.file(
        "sample.txt",
        indoc::indoc! {"
        JonAndrehudaTZ,3
        GorbyPuff,100
    "},
    )?;

    let code = r#"
        open sample.txt
        | lines
        | split column "," name luck
        | select name
        | to json
        | from json
        | get 0
        | get name
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("JonAndrehudaTZ")
}

#[test]
fn table_to_json_text_strict(playground: Playground) -> Result {
    playground.file(
        "sample.txt",
        indoc::indoc! {"
        JonAndrehudaTZ,3
        GorbyPuff,100
    "},
    )?;

    let code = r#"
        open sample.txt
        | lines
        | split column "," name luck
        | select name
        | to json
        | from json -s
        | get 0
        | get name
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("JonAndrehudaTZ")
}

#[rstest]
#[case("null", ())]
#[case("\u{feff}", ())]
#[case("true", true)]
#[case("false", false)]
fn top_level_values_from_json(#[case] json: &str, #[case] expected: impl IntoValue) -> Result {
    test()
        .run_with_data("from json", json)
        .expect_value_eq(expected)
}

#[rstest]
#[case("null", ())]
#[case("\u{feff}", ())]
#[case("true", true)]
#[case("false", false)]
fn top_level_values_from_json_strict(
    #[case] json: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test()
        .run_with_data("from json --strict", json)
        .expect_value_eq(expected)
}

#[test]
fn strict_parsing_fails_on_comment() -> Result {
    let code = r#"'{ "a": 1, /* comment */ "b": 2 }' | from json -s"#;

    let err = test().run(code).expect_shell_error()?;
    match err {
        ShellError::Generic(err) => {
            assert_contains("error parsing JSON text", err.msg);
            Ok(())
        }
        other => Err(other.into()),
    }
}

#[test]
fn strict_parsing_fails_on_trailing_comma() -> Result {
    let code = r#"'{ "a": 1, "b": 2, }' | from json -s"#;

    let err = test().run(code).expect_shell_error()?;
    match err {
        ShellError::Generic(err) => {
            assert_contains("error parsing JSON text", err.msg);
            Ok(())
        }
        other => Err(other.into()),
    }
}

#[test]
fn ranges_to_json_as_array() -> Result {
    let code = "1..3 | to json";
    test().run(code).expect_value_eq("[\n  1,\n  2,\n  3\n]")
}

#[test]
fn unbounded_from_in_range_fails() -> Result {
    let code = "1.. | to json";

    let err = test().run(code).expect_shell_error()?;
    match err {
        ShellError::Generic(err) => {
            assert_contains("Cannot create range", err.error);
            Ok(())
        }
        other => Err(other.into()),
    }
}

#[test]
fn inf_in_range_fails() -> Result {
    let code = "inf..5 | to json";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CannotCreateRange { .. }));

    let code = "5..inf | to json";
    let err = test().run(code).expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("unexpected err, {err:?}")
    };
    assert_eq!(
        err.msg,
        "Unbounded ranges are not allowed when converting to this format"
    );

    let code = "-inf..inf | to json";
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CannotCreateRange { .. }));

    Ok(())
}

#[test]
fn test_indent_flag() -> Result {
    let code = r#"
        echo '{ "a": 1, "b": 2, "c": 3 }'
        | from json
        | to json --indent 3
    "#;

    let expected_output = "{\n   \"a\": 1,\n   \"b\": 2,\n   \"c\": 3\n}";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(expected_output)
}

#[test]
fn test_tabs_indent_flag() -> Result {
    let code = r#"
        echo '{ "a": 1, "b": 2, "c": 3 }'
        | from json
        | to json --tabs 2
    "#;

    let expected_output = "{\n\t\t\"a\": 1,\n\t\t\"b\": 2,\n\t\t\"c\": 3\n}";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(expected_output)
}

#[rstest]
#[case::object(r#"{"a": 1, "b": 2}"#)]
#[case::empty_input("")]
fn test_from_json_content_type_metadata(#[case] json: &str) -> Result {
    let code = "
        metadata set --content-type 'application/json' --path-columns [name]
        | from json
        | metadata
        | reject span
    ";

    test()
        .run_with_data(code, json)
        .expect_value_eq(test_record! {
            "path_columns" => vec![Value::test_string("name")]
        })
}

#[test]
fn test_to_json_content_type_metadata() -> Result {
    let code = "
        {a: 1 b: 2}
        | to json
        | metadata
        | get content_type
    ";

    test().run(code).expect_value_eq("application/json")
}

#[test]
fn to_json_preserves_metadata() -> Result {
    let code = "
        {a: 1}
        | metadata set --content-type 'text/plain' --path-columns [name]
        | to json
        | metadata
        | reject span
    ";

    test().run(code).expect_value_eq(test_record! {
        "path_columns" => vec![Value::test_string("name")],
        "content_type" => "application/json",
    })
}

#[test]
fn to_json_can_save_back_to_the_input_file(playground: Playground) -> Result {
    playground.file("d.json", r#"[{"a": 1}, {"a": 2}]"#)?;

    test()
        .cwd(playground.path())
        .run("open d.json | to json | from json | where a > 1 | save -f d.json | describe")
        .expect_value_eq("nothing")
}

#[test]
fn to_json_keeps_metadata_on_a_range() -> Result {
    let code = "
        1..3
        | metadata set --path-columns [x]
        | to json
        | metadata
        | reject span
    ";

    test().run(code).expect_value_eq(test_record! {
        "path_columns" => vec![Value::test_string("x")],
        "content_type" => "application/json",
    })
}

#[test]
fn to_json_drops_the_kdl_format_hint() -> Result {
    let code = "
        'a 1; b x=2'
        | from kdl
        | to json
        | from json
        | each {|n| {title: $n.name}}
        | to kdl
        | str contains 'title=a'
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn to_json_escapes_control_characters() -> Result {
    let code = r#""a\u{1}b\u{1b}[31mc\u{1f}" | to json"#;
    test()
        .run(code)
        .expect_value_eq(r#""a\u0001b\u001b[31mc\u001f""#)
}

#[test]
fn to_json_escapes_control_characters_in_keys_and_nested_values() -> Result {
    let code = r#"{"k\u{7}": ["v\u{0}"]} | to json --indent 0"#;
    test()
        .run(code)
        .expect_value_eq("{\n\"k\\u0007\": [\n\"v\\u0000\"\n]\n}")
}

#[test]
fn to_json_matches_raw_for_control_characters() -> Result {
    let code = "
        0..0xa0 | each {|n| char --integer $n } | all {|s| ($s | to json) == ($s | to json --raw) and ($s | to json | from json) == $s }
    ";
    test().run(code).expect_value_eq(true)
}

#[test]
fn const_to_and_from_json() -> Result {
    test()
        .run("const text = {a: 1, b: [2, 3]} | to json --raw; const data = $text | from json --strict; $data.b.1")
        .expect_value_eq(3)
}

#[test]
fn const_from_json_objects() -> Result {
    test()
        .run(
            "const rows = \"{\\\"a\\\": 1}\\n{\\\"a\\\": 2}\" | from json --objects; $rows | get a",
        )
        .expect_value_eq([1, 2])
}

#[test]
fn const_to_json_serializes_closure_source() -> Result {
    test()
        .run("const text = attr structured [-x] { from json } | to json --serialize; $text | from json | get decode")
        .expect_value_eq("{ from json }")
}

#[rstest]
#[case::invalid_json("const x = '{bad' | from json; 'unused'")]
#[case::strict_rejects_comments("const x = '{/*c*/ \"a\": 1}' | from json --strict; 'unused'")]
#[case::invalid_objects_line("const x = \"{\\\"a\\\": 1}\\n{bad\" | from json --objects; 'unused'")]
#[case::unserialized_closure("const x = attr structured [-x] { from json } | to json; 'unused'")]
fn const_json_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}

#[rstest]
#[case::u64_max("18446744073709551615")]
#[case::below_i64_min("-9223372036854775809")]
#[case::more_than_64_bits("12345678901234567890123")]
fn from_json_large_integer(#[case] number: &str, #[values(false, true)] strict: bool) -> Result {
    let json = format!(r#"'{{"a": [1, {number}]}}'"#);
    test()
        .run(format!(
            "{json} | from json --large-ints-as-strings --strict={strict} | get a.1"
        ))
        .expect_value_eq(number)?;

    // The rest of the file can still be used.
    let mut tester = test();
    let () = tester.run(format!("let data = {json} | from json --strict={strict}"))?;
    tester.run("$data.a.0").expect_value_eq(1)?;
    match tester.run("$data.a.1").expect_shell_error()? {
        ShellError::CantConvert {
            to_type, from_type, ..
        } => assert_eq!((to_type.as_str(), from_type.as_str()), ("int", number)),
        err => return Err(err.into()),
    }
    Ok(())
}

// Nothing is lost here: the float is the same number.
#[rstest]
#[case::power_of_two("9223372036854775808", 9223372036854775808.0)]
#[case::power_of_ten("100000000000000000000", 1e20)]
#[case::float_written_by_javascript("123456789012345680000", 1.2345678901234568e20)]
#[case::with_an_exponent("1e20", 1e20)]
fn from_json_large_integer_as_float(
    #[case] number: &str,
    #[case] expected: f64,
    #[values(false, true)] strict: bool,
) -> Result {
    test()
        .run(format!("'{number}' | from json --strict={strict}"))
        .expect_value_eq(expected)
}

#[test]
fn from_json_largest_and_smallest_int() -> Result {
    test()
        .run("'[9223372036854775807, -9223372036854775808]' | from json -l")
        .expect_value_eq([i64::MAX, i64::MIN])
}
