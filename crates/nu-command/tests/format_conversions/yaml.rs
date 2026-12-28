use indoc::indoc;
use nu_protocol::{Record, test_record};
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn table_to_yaml_text_and_from_yaml_text_back_into_table() -> Result {
    let code = "
        open appveyor.yml
        | to yaml
        | from yaml
        | get environment.global.PROJECT_NAME
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("nushell")
}

#[test]
fn table_to_yml_text_and_from_yml_text_back_into_table() -> Result {
    let code = "
        open appveyor.yml
        | to yml
        | from yml
        | get environment.global.PROJECT_NAME
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("nushell")
}

#[test]
fn embedded_yaml_float_tokens_remain_strings() -> Result {
    test()
        .run(r#""key: a.infra" | from yaml | get key"#)
        .expect_value_eq("a.infra")?;

    test()
        .run(r#""key: a.nanotube" | from yaml | get key"#)
        .expect_value_eq("a.nanotube")
}

#[test]
fn convert_dict_to_yaml_with_boolean_key() -> Result {
    let code = r#""true: BooleanKey " | from yaml --key-resolution verbatim"#;

    let outcome: Record = test().run(code)?;
    assert!(outcome.columns().any(|col| col == "true"));
    Ok(())
}

#[test]
fn convert_dict_to_yaml_with_integer_key() -> Result {
    let code = r#""200: [] " | from yaml --key-resolution verbatim"#;

    let outcome: Record = test().run(code)?;
    assert!(outcome.columns().any(|col| col == "200"));
    Ok(())
}

#[test]
fn convert_dict_to_yaml_with_float_key() -> Result {
    let code = r#""2.11: "1" " | from yaml --key-resolution verbatim"#;

    let outcome: Record = test().run(code)?;
    assert!(outcome.columns().any(|col| col == "2.11"));
    Ok(())
}

#[rstest]
#[case::y("y")]
#[case::n("n")]
#[case::no("no")]
#[case::on("On")]
#[case::off("OFF")]
fn convert_yaml_11_booleans_are_quoted_in_output(#[case] input: &str) -> Result {
    test()
        .run_with_data("$in | to yaml --spec 1.1", input)
        .expect_value_eq(format!("{input:?}\n"))
}

#[test]
fn convert_issue_16072_strings_are_quoted_in_output() -> Result {
    let input = test_record! {
        "value" => "off",
        "path" => "/dev/stdout",
        "listen" => "0.0.0.0:8444,0.0.0.0:8445 ssl"
    };

    let expected = indoc! {r#"
        value: "off"
        path: /dev/stdout
        listen: 0.0.0.0:8444,0.0.0.0:8445 ssl
    "#};

    test()
        .run_with_data("$in | to yaml --spec 1.1", input)
        .expect_value_eq(expected)
}

#[test]
fn convert_strings_with_colons_are_not_corrupted() -> Result {
    test()
        .run("{addr: 'on:80'} | to yaml")
        .expect_value_eq("addr: on:80\n")
}

#[test]
fn convert_multiline_string_uses_literal_block_scalar() -> Result {
    let code = "{string: \"Hello\\nworld\"} | to yaml";

    test()
        .run(code)
        .expect_value_eq("string: |-\n  Hello\n  world\n")
}

#[test]
fn convert_multiline_sequence_item_uses_literal_block_scalar() -> Result {
    let code = "[\"Hello\\nworld\"] | to yaml";

    test().run(code).expect_value_eq("- |-\n  Hello\n  world\n")
}

#[test]
fn convert_multiline_string_uses_chomping_indicators() -> Result {
    test()
        .run("{string: \"Hello\\nworld\"} | to yaml")
        .expect_value_eq("string: |-\n  Hello\n  world\n")?;

    test()
        .run("{string: \"Hello\\nworld\\n\"} | to yaml")
        .expect_value_eq("string: |\n  Hello\n  world\n")?;

    // The kept trailing blank line is written without indentation, so it carries no trailing whitespace.
    test()
        .run("{string: \"Hello\\nworld\\n\\n\"} | to yaml")
        .expect_value_eq("string: |+\n  Hello\n  world\n\n")
}

#[test]
fn multiline_string_roundtrips_through_yaml() -> Result {
    let code = "{text: \"foo\\nbar\\n\\n\"} | to yaml | from yaml | get text";

    test().run(code).expect_value_eq("foo\nbar\n\n")
}

#[test]
fn convert_plain_strings_are_not_quoted_when_not_required() -> Result {
    let input = test_record! {
        "name" => "kong",
        "kind" => "Deployment",
        "env" => "KONG_DATABASE",
        "path" => "/dev/stdout",
        "addr" => "on:80",
        // "hash" => "abc#def"
    };

    // the serializer doesn't have to quote this but our used crate does quote here

    let expected = indoc! {"
        name: kong
        kind: Deployment
        env: KONG_DATABASE
        path: /dev/stdout
        addr: on:80
    "};

    test()
        .run_with_data("$in | to yaml --spec 1.1", input)
        .expect_value_eq(expected)
}

#[rstest]
#[case::off("off")]
#[case::bool_true("true")]
#[case::null("null")]
#[case::zero("0")]
#[case::one_dot_five("1.5")]
#[case::hex_one("0x1")]
#[case::oct_seven("0o7")]
#[case::dot_inf(".inf")]
#[case::dot_nan(".nan")]
#[case::a_colon_b("a: b")]
#[case::a_hash_b("a #b")]
#[case::dash_x("- x")]
#[case::question_x("? x")]
#[case::colon_x(": x")]
#[case::square_x("[x")]
#[case::curvy_x("{x")]
#[case::white_foo(" foo")]
fn convert_strings_are_quoted_when_required_for_plain_scalars(#[case] input: &str) -> Result {
    test()
        .run_with_data("$in | to yaml --spec 1.1 --quote auto", input)
        .expect_value_eq(format!("{input:?}\n"))
}

#[rstest]
#[case::kong("kong", false)]
#[case::bool_like("true", true)]
#[case::numeric_like("0", true)]
#[case::colon("a:b", true)]
#[case::space("a b", false)]
#[case::hash_no_space("abc#def", false)]
#[case::colon_space("a: b", true)]
#[case::hash_with_space("a #b", true)]
fn convert_keys_are_quoted_only_when_required(#[case] input: &str, #[case] quoted: bool) -> Result {
    let output: String = test().run_with_data("{$in: null} | to yaml", input)?;
    match quoted {
        true => assert_eq!(output, format!("{input:?}: null\n"), "expected quotes"),
        false => assert_eq!(output, format!("{input}: null\n"), "expected no quotes"),
    };
    Ok(())
}

#[rstest]
#[case::raw_null("null")]
#[case::string_null("'null'")]
#[nu_test_support::test]
fn null_as_non_roundtrip_value(#[case] null: &str) -> Result {
    test()
        .run(format!("{{|| version}} | to yaml --non-roundtrip {null}"))
        .expect_value_eq("null\n")
}

#[test]
fn const_to_and_from_yaml_and_yml() -> Result {
    test()
        .run("const text = {a: 1, b: [2, 3]} | to yaml; const data = $text | from yaml; $data.b.1")
        .expect_value_eq(3)?;
    test()
        .run("const text = {a: 1, b: [2, 3]} | to yml; const data = $text | from yml; $data.b.1")
        .expect_value_eq(3)
}

#[test]
fn const_to_yaml_serializes_closure_source() -> Result {
    let output: String = test()
        .run("const text = attr structured [-x] { from json } | to yaml --serialize; $text")?;
    assert!(
        output.contains("!closure \"{ from json }\""),
        "unexpected yaml output: {output}"
    );

    let lossy: String = test().run(
        "const text = attr structured [-x] { from json } | to yaml --non-roundtrip lossy; $text",
    )?;
    assert_eq!(lossy, output);
    Ok(())
}

#[rstest]
#[case::invalid_yaml("const x = 'a: [1, 2' | from yaml; 'unused'")]
#[case::unserialized_closure("const x = attr structured [-x] { from json } | to yaml; 'unused'")]
fn const_yaml_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
