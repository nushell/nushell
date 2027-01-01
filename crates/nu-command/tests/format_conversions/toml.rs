use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn record_map_to_toml() -> Result {
    let code = "
        {a: 1 b: 2 c: 'qwe'} 
        | to toml
        | from toml
        | $in == {a: 1 b: 2 c: 'qwe'}
    ";

    let outcome: bool = test().run(code)?;
    assert!(outcome);
    Ok(())
}

#[test]
fn nested_records_to_toml() -> Result {
    let code = "
        {a: {a: a b: b} c: 1} 
        | to toml
        | from toml
        | $in == {a: {a: a b: b} c: 1}
    ";

    let outcome: bool = test().run(code)?;
    assert!(outcome);
    Ok(())
}

#[test]
fn records_with_tables_to_toml() -> Result {
    let code = "
        {a: [[a b]; [1 2] [3 4]] b: [[c d e]; [1 2 3]]}
        | to toml
        | from toml
        | $in == {a: [[a b]; [1 2] [3 4]] b: [[c d e]; [1 2 3]]}
    ";

    let outcome: bool = test().run(code)?;
    assert!(outcome);
    Ok(())
}

#[test]
fn nested_tables_to_toml() -> Result {
    let code = "
        {c: [[f g]; [[[h k]; [1 2] [3 4]] 1]]}
        | to toml
        | from toml
        | $in == {c: [[f g]; [[[h k]; [1 2] [3 4]] 1]]}
    ";

    let outcome: bool = test().run(code)?;
    assert!(outcome);
    Ok(())
}

#[test]
fn table_to_toml_fails() -> Result {
    // Tables can't be represented in toml
    let code = "
        try { [[a b]; [1 2] [5 6]] | to toml | false } catch { true }
    ";

    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch(..)));
    Ok(())
}

#[test]
fn string_to_toml_fails() -> Result {
    // Strings are not a top-level toml structure
    let code = "
        try { 'not a valid toml' | to toml | false } catch { true }
    ";

    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch(..)));
    Ok(())
}

#[test]
fn big_record_to_toml_text_and_from_toml_text_back_into_record() -> Result {
    let code = "
        open cargo_sample.toml
        | to toml
        | from toml
        | get package.name
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("nu")
}

#[rstest]
#[case::nested("{a: {b: null, c: 1}} | to toml", "[a]\nc = 1\n")]
#[case::in_table("{a: [[b c]; [1 null]]} | to toml", "[[a]]\nb = 1\n")]
fn null_fields_are_left_out(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn null_in_list_is_an_error() -> Result {
    let err = test()
        .run("{a: [1 null 2]} | to toml")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::CantConvert { to_type, .. } if to_type == "TOML"));
    Ok(())
}

#[test]
fn null_field_is_removed_from_an_opened_file(playground: Playground) -> Result {
    std::fs::write(playground.path().join("a.toml"), "# kept\na = 1\nb = 2\n")?;

    test()
        .cwd(playground.path())
        .run("open a.toml | update b null | to toml")
        .expect_value_eq("# kept\na = 1\n")
}

#[test]
fn const_to_and_from_toml() -> Result {
    test()
        .run("const text = {a: 1, b: [2, 3]} | to toml; const data = $text | from toml; $data.b.1")
        .expect_value_eq(3)
}

#[test]
fn const_to_toml_serializes_closure_source() -> Result {
    test()
        .run("const text = attr structured [-x] { from json } | to toml --serialize; $text | from toml | get decode")
        .expect_value_eq("{ from json }")
}

#[rstest]
#[case::invalid_toml("const x = 'a = ' | from toml; 'unused'")]
#[case::null_in_list("const x = {a: [1 null 2]} | to toml; 'unused'")]
fn const_toml_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}

#[rstest]
#[case::inclusive("1..3")]
#[case::stepped_exclusive("2..4..<10")]
#[case::open_end("5..")]
fn to_toml_preserves_range(#[case] range: &str) -> Result {
    test()
        .run(format!("{{r: ({range})}} | to toml | from toml | get r"))
        .expect_value_eq(range)
}
