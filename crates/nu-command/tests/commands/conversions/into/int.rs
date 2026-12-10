use nu_test_support::prelude::*;

#[test]
fn convert_back_and_forth() -> Result {
    let code = "1 | into binary | into int";
    test().run(code).expect_value_eq(1)
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn convert_into_int_decimal_string_with_whitespace() -> Result {
    let code = r#"" 1.5 " | into int"#;
    test().run(code).expect_value_eq(1)?;

    let code = r#""2.5\n" | into int"#;
    test().run(code).expect_value_eq(2)?;

    let code = r#""\t3.9\t" | into int"#;
    test().run(code).expect_value_eq(3)?;

    let code = r#""-1.5 " | into int"#;
    test().run(code).expect_value_eq(-1)
}

#[test]
fn convert_into_int_decimal_string_with_thousands_separator_fails() -> Result {
    let err = test().run(r#""1,000.5" | into int"#).expect_shell_error()?;
    match err {
        ShellError::CantConvert {
            to_type, from_type, ..
        } => {
            assert_eq!(to_type, "int");
            assert_eq!(from_type, "string");
        }
        err => return Err(err.into()),
    }

    Ok(())
}

#[test]
fn convert_into_int_little_endian() -> Result {
    let code = "0x[00 ff] | into int --endian little";
    test().run(code).expect_value_eq(65280)?;

    let code = "0x[01 00 00 00 00 00 00 00] | into int --endian little";
    test().run(code).expect_value_eq(1)?;

    let code = "0x[00 00 00 00 00 00 00 01] | into int --endian little";
    test().run(code).expect_value_eq(72057594037927936_i64)
}

#[test]
fn convert_into_int_big_endian() -> Result {
    let code = "0x[ff 00] | into int --endian big";
    test().run(code).expect_value_eq(65280)?;

    let code = "0x[00 00 00 00 00 00 00 01] | into int --endian big";
    test().run(code).expect_value_eq(1)?;

    let code = "0x[01 00 00 00 00 00 00 00] | into int --endian big";
    test().run(code).expect_value_eq(72057594037927936_i64)
}

#[test]
fn convert_into_int_at_unsigned_limit() -> Result {
    let code = "0x[ff ff ff ff ff ff ff 7f] | into int --endian little";
    test().run(code).expect_value_eq(i64::MAX)?;

    let code = "0x[7f ff ff ff ff ff ff ff] | into int --endian big";
    test().run(code).expect_value_eq(i64::MAX)
}

#[test]
fn convert_into_int_above_unsigned_limit() -> Result {
    for code in [
        "0x[00 00 00 00 00 00 00 80] | into int --endian little",
        "0x[80 00 00 00 00 00 00 00] | into int --endian big",
    ] {
        let err = test().run(code).expect_shell_error()?;
        match err {
            ShellError::IncorrectValue { msg, .. } => {
                assert_eq!(msg, "unsigned binary input is too large to convert to int");
            }
            err => return Err(err.into()),
        }
    }

    Ok(())
}

#[test]
fn convert_into_signed_int_little_endian() -> Result {
    let code = "0x[00 ff] | into int --endian little --signed";
    test().run(code).expect_value_eq(-256)?;

    let code = "0x[ff 00 00 00 00 00 00 00] | into int --endian little --signed";
    test().run(code).expect_value_eq(255)?;

    let code = "0x[00 00 00 00 00 00 00 ff] | into int --endian little --signed";
    test().run(code).expect_value_eq(-72057594037927936_i64)
}

#[test]
fn convert_into_signed_int_big_endian() -> Result {
    let code = "0x[ff 00] | into int --endian big --signed";
    test().run(code).expect_value_eq(-256)?;

    let code = "0x[00 00 00 00 00 00 00 ff] | into int --endian big --signed";
    test().run(code).expect_value_eq(255)?;

    let code = "0x[ff 00 00 00 00 00 00 00] | into int --endian big --signed";
    test().run(code).expect_value_eq(-72057594037927936_i64)
}

#[test]
fn convert_into_int_radix_matching_prefix() -> Result {
    test().run("'0b10' | into int -r 2").expect_value_eq(2)?;
    test().run("'0o10' | into int -r 8").expect_value_eq(8)?;
    test().run("'0xFF' | into int -r 16").expect_value_eq(255)
}

#[test]
fn convert_into_int_radix_other_prefixes_as_digits() -> Result {
    for (code, expected) in [
        ("'0b10' | into int -r 16", 2832),
        ("'0b01' | into int -r 16", 2817),
        ("'0b' | into int -r 16", 11),
        ("'0b2f' | into int -r 16", 2863),
        ("'0o10' | into int -r 36", 31140),
        ("'0x10' | into int -r 36", 42804),
        ("'0x' | into int -r 36", 33),
        ("' 0b10 ' | into int -r 16", 2832),
    ] {
        test().run(code).expect_value_eq(expected)?;
    }

    Ok(())
}

#[test]
fn convert_into_int_radix_rejects_invalid_prefixes() -> Result {
    for code in [
        "'0x10' | into int -r 2",
        "'0X10' | into int -r 16",
        "'+0x10' | into int -r 16",
        "'-0x10' | into int -r 16",
    ] {
        let err = test().run(code).expect_shell_error()?;
        assert!(
            matches!(err, ShellError::CantConvert { .. }),
            "{code}: {err:?}"
        );
    }

    Ok(())
}

#[test]
fn convert_into_int_radix_rejects_malformed_prefixed_digits() -> Result {
    for code in [
        "'0x' | into int -r 16",
        "'0x0x10' | into int -r 16",
        "'0x+10' | into int -r 16",
        "'0x-10' | into int -r 16",
    ] {
        let err = test().run(code).expect_shell_error()?;
        assert!(
            matches!(err, ShellError::CantConvert { .. }),
            "{code}: {err:?}"
        );
    }

    Ok(())
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn convert_into_int_radix_normalizes_matching_prefixed_digits() -> Result {
    test().run("' FF ' | into int -r 16").expect_value_eq(255)?;
    test()
        .run("' 0xF,F ' | into int -r 16")
        .expect_value_eq(255)
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn convert_into_int_radix_rejects_unsupported_separators() -> Result {
    for code in ["'0xF_F' | into int -r 16", "'F,F' | into int -r 16"] {
        let err = test().run(code).expect_shell_error()?;
        assert!(
            matches!(err, ShellError::CantConvert { .. }),
            "{code}: {err:?}"
        );
    }

    Ok(())
}

#[test]
fn convert_into_int_explicit_decimal_radix_detects_prefixes() -> Result {
    test().run("'0b10' | into int -r 10").expect_value_eq(2)?;
    test().run("'0o10' | into int -r 10").expect_value_eq(8)?;
    test().run("'0x10' | into int -r 10").expect_value_eq(16)
}

#[test]
fn convert_into_int_radix_digits_outside_the_radix_string() -> Result {
    for (code, val_str) in [
        ("'zz' | into int -r 16", "'zz'"),
        ("'0zz' | into int -r 16", "'0zz'"),
        ("'00zz' | into int -r 16", "'00zz'"),
    ] {
        let err = test().run(code).expect_shell_error()?;
        match err {
            ShellError::CantConvert {
                to_type,
                from_type,
                help,
                span,
            } => {
                assert_eq!(to_type, "int");
                assert_eq!(from_type, "string");
                assert_eq!(help.as_deref(), Some("invalid digit found in string"));
                assert_eq!(span.end - span.start, val_str.len());
            }
            err => return Err(err.into()),
        }
    }

    Ok(())
}

#[test]
fn convert_into_int_radix_overflow_string() -> Result {
    let code = "'99999999999999999999' | into int -r 16";
    let val_str = "'99999999999999999999'";
    let err = test().run(code).expect_shell_error()?;
    match err {
        ShellError::CantConvert {
            to_type,
            from_type,
            help,
            span,
        } => {
            assert_eq!(to_type, "int");
            assert_eq!(from_type, "string");
            assert_eq!(
                help.as_deref(),
                Some("number too large to fit in target type")
            );
            assert_eq!(span.end - span.start, val_str.len());
        }
        err => return Err(err.into()),
    }

    Ok(())
}

#[test]
fn convert_into_int_radix_digits_outside_the_radix_float() -> Result {
    let err = test().run("89.0 | into int -r 8").expect_shell_error()?;
    match err {
        ShellError::CantConvert {
            to_type,
            from_type,
            help,
            span,
        } => {
            assert_eq!(to_type, "int");
            assert_eq!(from_type, "float");
            assert_eq!(help.as_deref(), Some("invalid digit found in string"));
            assert_eq!(span.end - span.start, "89.0".len());
        }
        err => return Err(err.into()),
    }

    Ok(())
}

#[test]
fn convert_into_int_radix_digits_outside_the_radix_int() -> Result {
    let err = test().run("89 | into int -r 8").expect_shell_error()?;
    match err {
        ShellError::CantConvert {
            to_type,
            from_type,
            help,
            span,
        } => {
            assert_eq!(to_type, "int");
            assert_eq!(from_type, "int");
            assert_eq!(help.as_deref(), Some("invalid digit found in string"));
            assert_eq!(span.end - span.start, "89".len());
        }
        err => return Err(err.into()),
    }

    Ok(())
}
