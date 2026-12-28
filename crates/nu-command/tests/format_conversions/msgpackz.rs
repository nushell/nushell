use nu_test_support::prelude::*;
use pretty_assertions::assert_eq;

#[test]
fn sample_roundtrip() -> Result {
    let path_to_sample_nuon = FIXTURES.join("formats").join("msgpack").join("sample.nuon");

    let sample_nuon =
        std::fs::read_to_string(&path_to_sample_nuon).expect("failed to open sample.nuon");

    let code = "open $in | to msgpackz | from msgpackz | to nuon --indent 4";

    let outcome: String = test().run_with_data(code, path_to_sample_nuon)?;
    assert_eq!(
        outcome.replace("\r\n", "\n").trim(),
        sample_nuon.replace("\r\n", "\n").trim()
    );
    Ok(())
}

#[test]
fn const_to_and_from_msgpackz() -> Result {
    test()
        .run("const bin = {a: 1, b: [2, 3]} | to msgpackz --quality 1 --window-size 16; const data = $bin | from msgpackz; $data.b.1")
        .expect_value_eq(3)?;

    test()
        .run("const bin = {a: 1} | to msgpackz; const vals = $bin | from msgpackz --objects; $vals.0.a")
        .expect_value_eq(1)
}

#[test]
fn const_to_msgpackz_serializes_closure_source() -> Result {
    test()
        .run("const bin = attr structured [-x] { from json } | to msgpackz --serialize; $bin | from msgpackz | get decode")
        .expect_value_eq("{ from json }")
}

#[test]
fn const_msgpackz_errors_fail_at_parse_time() -> Result {
    for code in [
        "const x = 0x[ff] | from msgpackz; 'unused'",
        "const x = attr structured [-x] { from json } | to msgpackz; 'unused'",
    ] {
        let err = test().run(code).expect_parse_error()?;
        assert!(
            matches!(err, ParseError::ParseTimeEval { .. }),
            "expected ParseTimeEval for {code}, got {err:?}"
        );
    }
    Ok(())
}
