use nu_protocol::Filesize;
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn int() -> Result {
    test()
        .run("1 | into filesize")
        .expect_value_eq(Filesize::from(1))
}

#[test]
fn float() -> Result {
    test()
        .run("1.2 | into filesize")
        .expect_value_eq(Filesize::from(1))
}

#[test]
fn str() -> Result {
    test()
        .run("'2000' | into filesize")
        .expect_value_eq(Filesize::from(2000))
}

#[rstest]
#[case("'10G' | into filesize --units binary", 10 * 1024_i64.pow(3))]
#[case("'10MB' | into filesize --units binary", 10_485_760)]
#[case("'10MB' | into filesize --units metric", 10_000_000)]
#[case("'10MiB' | into filesize --units metric", 10_485_760)]
#[case("'1.5GiB' | into filesize --units binary", 1_610_612_736)]
#[case("'0.00000096M' | into filesize --units binary", 1)]
#[case("'-1.5 kb' | into filesize --units binary", -1536)]
#[case(
    "'9007199254740993B' | into filesize --units binary",
    9_007_199_254_740_993
)]
#[case("'42' | into filesize --units binary", 42)]
#[case("'-8EB' | into filesize --units binary", i64::MIN)]
#[case("'-8EiB' | into filesize", i64::MIN)]
#[case("'9223372036854775807.0B' | into filesize --units binary", i64::MAX)]
#[case("'0.0000000000000000009E' | into filesize --units binary", 1)]
fn units(#[case] code: &str, #[case] bytes: i64) -> Result {
    test().run(code).expect_value_eq(Filesize::from(bytes))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn units_in_localized_column() -> Result {
    test()
        .run("[[size]; ['1.234,5kB']] | into filesize --units binary size | get 0.size")
        .expect_value_eq(Filesize::from(1_264_128))
}

#[test]
fn units_require_string_input() -> Result {
    let err = test()
        .run("10MB | into filesize --units binary")
        .expect_shell_error()?;
    assert_matches!(err, ShellError::OnlySupportsThisInputType { .. });
    Ok(())
}

#[rstest]
#[case("'8EB' | into filesize --units binary")]
#[case("'-9223372036854775809B' | into filesize --units binary")]
#[case("'-9007199254740992.5K' | into filesize --units binary")]
fn units_reject_overflow(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(err, ShellError::CantConvert { .. });
    Ok(())
}

#[test]
fn units_reject_unknown_policy() -> Result {
    let err = test()
        .run("'1MB' | into filesize --units MB")
        .expect_shell_error()?;
    assert_matches!(err, ShellError::InvalidValue { .. });
    Ok(())
}

#[test]
fn str_newline() -> Result {
    test()
        .run_with_data("into filesize", "2000\n ")
        .expect_value_eq(Filesize::from(2000))
}

#[test]
fn str_many_newlines() -> Result {
    test()
        .run_with_data("into filesize", "2000\n \n ")
        .expect_value_eq(Filesize::from(2000))
}

#[test]
fn filesize() -> Result {
    test()
        .run("3kB | into filesize")
        .expect_value_eq(Filesize::from(3000))
}

#[test]
fn negative_filesize() -> Result {
    test()
        .run("-3kB | into filesize")
        .expect_value_eq(Filesize::from(-3000))
}

#[test]
fn negative_str_filesize() -> Result {
    test()
        .run("'-3kB' | into filesize")
        .expect_value_eq(Filesize::from(-3000))
}

#[test]
fn wrong_negative_str_filesize() -> Result {
    let err = test().run("'--3kB' | into filesize").expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn large_negative_str_filesize() -> Result {
    let err = test()
        .run("'-10000PB' | into filesize")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn negative_str() -> Result {
    test()
        .run("'-1' | into filesize")
        .expect_value_eq(Filesize::from(-1))
}

#[test]
fn wrong_negative_str() -> Result {
    let err = test().run("'--1' | into filesize").expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn positive_str_filesize() -> Result {
    test()
        .run("'+1kB' | into filesize")
        .expect_value_eq(Filesize::from(1000))
}

#[test]
fn wrong_positive_str_filesize() -> Result {
    let err = test().run("'++1kB' | into filesize").expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn large_positive_str_filesize() -> Result {
    let err = test()
        .run("'+10000PB' | into filesize")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn positive_str() -> Result {
    test()
        .run("'+1' | into filesize")
        .expect_value_eq(Filesize::from(1))
}

#[test]
fn wrong_positive_str() -> Result {
    let err = test().run("'++1' | into filesize").expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
fn invalid_str() -> Result {
    let err = test()
        .run("'42.0 42.0 kB' | into filesize")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[rstest]
#[case::too_large("1e30")]
#[case::too_small("-1e30")]
#[case::infinite("inf")]
#[case::nan("NaN")]
fn float_out_of_range(#[case] float: &str) -> Result {
    let err = test()
        .run(format!("{float} | into filesize"))
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "float"
    );
    Ok(())
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn str_decimal_dot_in_dot_grouping_locale() -> Result {
    test()
        .run("'3.50kB' | into filesize")
        .expect_value_eq(Filesize::from(3500))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn str_localized_decimal_and_grouping() -> Result {
    test()
        .run("'1.234,5kB' | into filesize")
        .expect_value_eq(Filesize::from(1_234_500))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn str_grouping_separator() -> Result {
    test()
        .run("'1,234kB' | into filesize")
        .expect_value_eq(Filesize::from(1_234_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn str_invalid_grouping_is_rejected() -> Result {
    let err = test()
        .run("'425,1528kB' | into filesize")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn str_single_dot_group_read_as_grouping() -> Result {
    test()
        .run("'1.234kB' | into filesize")
        .expect_value_eq(Filesize::from(1_234_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "hi_IN.UTF-8")]
fn str_indian_grouping_separator() -> Result {
    test()
        .run("'12,34,567kB' | into filesize")
        .expect_value_eq(Filesize::from(1_234_567_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "sv_SE.UTF-8")]
fn str_nbsp_before_unit_is_kept() -> Result {
    test()
        .run("\"1\\u{a0}234\\u{a0}kB\" | into filesize")
        .expect_value_eq(Filesize::from(1_234_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "fr_FR.UTF-8")]
fn str_nnbsp_before_unit_is_kept() -> Result {
    test()
        .run("\"1\\u{202f}234\\u{202f}kB\" | into filesize")
        .expect_value_eq(Filesize::from(1_234_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn str_lone_leading_zero_keeps_decimal_point() -> Result {
    test()
        .run("'0.500kB' | into filesize")
        .expect_value_eq(Filesize::from(500))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn str_lone_leading_zero_group_is_rejected() -> Result {
    let err = test()
        .run("'0,500kB' | into filesize")
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "filesize" && from_type == "string"
    );
    Ok(())
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "hi_IN.UTF-8")]
fn str_indian_grouping_requires_three_digit_last_group() -> Result {
    for input in ["'1,23kB'", "'12,34kB'", "'1,23,45kB'"] {
        let err = test()
            .run(format!("{input} | into filesize"))
            .expect_shell_error()?;

        assert_matches!(
            err,
            ShellError::CantConvert { to_type, from_type, .. }
                if to_type == "filesize" && from_type == "string"
        );
    }
    Ok(())
}
