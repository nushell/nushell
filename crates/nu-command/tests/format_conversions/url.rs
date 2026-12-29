use nu_test_support::prelude::*;

#[test]
fn can_encode_and_decode_urlencoding() -> Result {
    let code = "
        open sample.url
        | url build-query
        | from url
        | get cheese
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("comté")
}

#[test]
fn const_from_url() -> Result {
    test()
        .run("const data = 'bread=baguette&cheese=comt%C3%A9' | from url; $data.cheese")
        .expect_value_eq("comté")?;

    let err = test()
        .run("const x = '123' | from json | from url; 'unused'")
        .expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
