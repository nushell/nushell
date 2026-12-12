#[cfg(unix)]
use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;

#[test]
pub fn test_basic_non_const_success() -> Result {
    let code = "let a = 0x[00 00 00]; $a | bytes length";
    test().run(code).expect_value_eq(3)
}

#[test]
pub fn test_basic_const_success() -> Result {
    let code = "const a = 0x[00 00 00] | bytes length; $a";
    test().run(code).expect_value_eq(3)
}

#[test]
pub fn test_array_non_const_success() -> Result {
    let code = "let a = [0x[00 00 00] 0x[00]]; $a | bytes length | to nuon --raw";
    test().run(code).expect_value_eq("[3,1]")
}

#[test]
pub fn test_array_const_success() -> Result {
    let code = "const a = [0x[00 00 00] 0x[00]] | bytes length; $a | to nuon --raw";
    test().run(code).expect_value_eq("[3,1]")
}

#[test]
pub fn test_table_non_const_success() -> Result {
    let code = "let a = [[a]; [0x[00]] [0x[]] [0x[11 ff]]]; $a | bytes length a | to json --raw";
    test()
        .run(code)
        .expect_value_eq(r#"[{"a":1},{"a":0},{"a":2}]"#)
}

#[test]
pub fn test_table_const_success() -> Result {
    let code = "const a = [[a]; [0x[00]] [0x[]] [0x[11 ff]]] | bytes length a; $a | to json --raw";
    test()
        .run(code)
        .expect_value_eq(r#"[{"a":1},{"a":0},{"a":2}]"#)
}

#[test]
pub fn test_non_const_invalid_input() -> Result {
    let code = "let a = 0; $a | bytes length";
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch { .. }));
    Ok(())
}

#[test]
pub fn test_const_invalid_input() -> Result {
    let code = "const a = 0 | bytes length";
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::InputMismatch { .. }));
    Ok(())
}

#[test]
pub fn test_byte_stream_file_and_binary(playground: Playground) -> Result {
    playground.file("sample.bin", [0xFFu8, 0x00, 0xFE, 0x01, 0x02])?;
    playground.file("empty.bin", [])?;
    playground.file("text.txt", "hello")?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("open --raw sample.bin | bytes length")
        .expect_value_eq(5)?;
    tester
        .run("open --raw sample.bin | into binary | bytes length")
        .expect_value_eq(5)?;
    tester
        .run("open --raw empty.bin | into binary | bytes length")
        .expect_value_eq(0)?;
    // Preserves PipelineMetadata (file provenance) just like legacy PipelineData::map.
    tester
        .run("(open --raw sample.bin | bytes length | metadata | get source) == (open --raw sample.bin | metadata | get source)")
        .expect_value_eq(true)?;
    // Valid UTF-8 Unknown streams (including empty) coerce to string and produce legacy Value::Error.
    for code in [
        "open --raw text.txt | bytes length",
        "open --raw empty.bin | bytes length",
    ] {
        let val: Value = tester.run(code)?;
        let err = val.unwrap_error().unwrap_err();
        assert!(matches!(
            err,
            ShellError::OnlySupportsThisInputType {
                ref exp_input_type,
                ref wrong_type,
                ..
            } if exp_input_type == "binary" && wrong_type == "string"
        ));
    }
    Ok(())
}

#[test]
pub fn test_byte_stream_string_rejected() -> Result {
    // Dynamic closure passes ByteStreamType::String through the runtime evaluator type guard.
    test()
        .run("do { ['a' 'b'] | to text } | bytes length")
        .expect_error_code_eq("nu::shell::only_supports_this_input_type")
}

#[test]
#[deps(TESTBIN_COCOCO, TESTBIN_FAIL)]
pub fn test_byte_stream_external_preserves_newline_and_checks_exit() -> Result {
    let mut tester = test();
    // Explicitly binary-tagged external stream counts raw bytes including trailing newline.
    let len: i64 = tester.run("cococo hello | into binary | bytes length")?;
    assert!(len == 6 || len == 7); // "hello\n" or "hello\r\n"

    // Untyped external valid UTF-8 coerces to string and produces legacy Value::Error.
    let val: Value = tester.run("cococo hello | bytes length")?;
    let err = val.unwrap_error().unwrap_err();
    assert!(matches!(
        err,
        ShellError::OnlySupportsThisInputType {
            ref exp_input_type,
            ref wrong_type,
            ..
        } if exp_input_type == "binary" && wrong_type == "string"
    ));

    tester
        .run("fail 3 | bytes length")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[cfg(unix)]
#[test]
pub fn test_byte_stream_child_exit_precedes_type_error() -> Result {
    let mut tester = test();
    // Valid UTF-8 from failing child must report exit code 7, not type mismatch.
    tester
        .run(r#"try { ^/bin/sh -c 'printf "abc"; exit 7' | bytes length } catch { |e| $e.exit_code }"#)
        .expect_value_eq(7)?;
    // Non-UTF-8 from failing child also reports exit code 7.
    tester
        .run(r#"try { ^/bin/sh -c 'printf "\377abc"; exit 7' | bytes length } catch { |e| $e.exit_code }"#)
        .expect_value_eq(7)?;
    // Non-UTF-8 from succeeding child yields exact byte count.
    tester
        .run(r#"^/bin/sh -c 'printf "\377abc"' | bytes length"#)
        .expect_value_eq(4)
}

#[cfg(unix)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
pub fn test_byte_stream_child_exit_precedes_type_error_pipefail() -> Result {
    test()
        .run(r#"try { ^/bin/sh -c 'printf "abc"; exit 7' | bytes length } catch { |e| $e.exit_code }"#)
        .expect_value_eq(7)
}
