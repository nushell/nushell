use nu_experimental::REORDER_CELL_PATHS;
use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::filesize("1kb", 1000)]
#[case::binary_filesize("1kib", 1024)]
#[case::int("1024", 1024)]
#[case::binary("0x[01010101]", 16843009)]
#[case::empty_binary("0x[]", 0)]
fn into_int_converts_value(#[case] input: &str, #[case] expected: i64) -> Result {
    test()
        .run(format!("{input} | into int"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::binary("0x[f0]", -16)]
#[case::empty_binary("0x[]", 0)]
fn into_int_converts_signed_value(#[case] input: &str, #[case] expected: i64) -> Result {
    test()
        .run(format!("{input} | into int --signed"))
        .expect_value_eq(expected)
}

#[test]
fn into_int_binary_back_and_forth() -> Result {
    test()
        .run("0x[f0] | into int | into binary | to nuon")
        .expect_value_eq("0x[F000000000000000]")
}

#[test]
fn into_int_binary_signed_back_and_forth() -> Result {
    test()
        .run("0x[f0] | into int --signed | into binary | to nuon")
        .expect_value_eq("0x[F0FFFFFFFFFFFFFF]")
}

#[rstest]
#[case("1983-04-13T12:09:14.123456789-05:00", 419101754123456789)] // full precision
#[case("1983-04-13T12:09:14.456789-05:00", 419101754456789000)] // microsec
#[case("1983-04-13T12:09:14-05:00", 419101754000000000)] // sec
#[case("2052-04-13T12:09:14.123456789-05:00", 2596640954123456789)] // future date > 2038 epoch
#[case("1902-04-13T12:09:14.123456789-05:00", -2137042245876543211)] // past date < 1970
fn into_int_datetime(#[case] time_in: &str, #[case] int_out: i64) -> Result {
    test()
        .run_with_data("$in | into datetime --format '%+' | into int", time_in)
        .expect_value_eq(int_out)
}

#[rstest]
#[case("\"nan\" | into float | into int")]
#[case("\"inf\" | into float | into int")]
#[case("\"-inf\" | into float | into int")]
#[case("1e19 | into int")]
#[case("9223372036854775808.0 | into int")]
#[case("-1e19 | into int")]
#[case("'nan' | into int")]
#[case("'1e19' | into int")]
#[case("\"nan\" | into float | into int --radix 16")]
#[case("'-9223372036854775809' | into int")]
#[case("'-9223372036854775809.0' | into int")]
#[case("'9223372036854775808.5' | into int")]
fn into_int_float_not_representable(#[case] code: &str) -> Result {
    test().run(code).expect_shell_error()?;
    Ok(())
}

#[rstest]
#[case("9.2e18 | into int", 9_200_000_000_000_000_000)]
#[case("3.7 | into int", 3)]
#[case("-3.7 | into int", -3)]
#[case("-9223372036854775808.0 | into int", i64::MIN)]
#[case("'9223372036854775807.5' | into int", i64::MAX)]
#[case("'9223372036854775806.5' | into int", 9223372036854775806)]
#[case("'-9223372036854775808.5' | into int", i64::MIN)]
#[case("' -5.9 ' | into int", -5)]
#[case("'1.5e3' | into int", 1500)]
fn into_int_float_in_range(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// Where `.` is the thousands separator, one that doesn't form a group is a decimal point, as
/// for `into filesize`.
#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "de_DE.UTF-8")]
fn into_int_string_in_dot_grouping_locale() -> Result {
    test()
        .run("['5.9' '-5.9' '1234.567' '0.123' '1.5e3' '1.234' '-1.234.567'] | into int")
        .expect_value_eq([5, -5, 1234, 0, 1500, 1234, -1_234_567])
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8")]
fn into_int_rejects_a_separator_outside_a_group() -> Result {
    let err = test().run("'5,9' | into int").expect_shell_error()?;
    assert!(matches!(err, ShellError::CantConvert { .. }), "{err:?}");
    Ok(())
}

#[test]
fn into_int_row_cell_path_on_scalar_list() -> Result {
    test()
        .run("[(date now) ('tomorrow' | into datetime)] | into int $.0 | each { describe }")
        .expect_value_eq(test_value!(["int", "datetime"]))?;

    test()
        .run("['1' '2'] | into int 0 0")
        .expect_value_eq(test_value!([1, "2"]))
}

#[test]
fn into_int_optional_and_oob_row_cell_paths() -> Result {
    test()
        .run("[] | into int $.0?")
        .expect_value_eq(test_value!([]))?;
    test()
        .run("[1] | into int $.5?")
        .expect_value_eq(test_value!([1]))?;
    test()
        .run("[] | each { $in } | into int $.0?")
        .expect_value_eq(test_value!([]))?;
    test()
        .run("[1] | each { $in } | into int $.5?")
        .expect_value_eq(test_value!([1]))?;

    let err = test().run("[] | into int $.0").expect_shell_error()?;
    assert!(matches!(err, ShellError::AccessEmptyContent { .. }));

    let err = test()
        .run("[] | each { $in } | into int $.0")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::AccessEmptyContent { .. }));

    let err = test().run("[1] | into int $.5").expect_shell_error()?;
    assert!(matches!(
        err,
        ShellError::AccessBeyondEnd { max_idx: 0, .. }
    ));

    let err = test()
        .run("[1] | each { $in } | into int $.5")
        .expect_shell_error()?;
    assert!(matches!(
        err,
        ShellError::AccessBeyondEnd { max_idx: 0, .. }
    ));

    Ok(())
}

#[test]
fn into_int_mixed_paths_respect_argument_order() -> Result {
    let err_a = test()
        .run("[{a: 'not_a', b: 'not_b'}] | into int 0.a b")
        .expect_shell_error()?;
    assert!(matches!(
        err_a,
        ShellError::CantConvert {
            help: Some(ref help),
            ..
        } if help.contains("not_a")
    ));

    let err_b = test()
        .run("[{a: 'not_a', b: 'not_b'}] | into int b 0.a")
        .expect_shell_error()?;
    assert!(matches!(
        err_b,
        ShellError::CantConvert {
            help: Some(ref help),
            ..
        } if help.contains("not_b")
    ));

    Ok(())
}

#[test]
fn into_string_lazy_streams_and_ranges_with_row_cell_path() -> Result {
    test()
        .run("0.. | each { $in } | into string $.1 | first 4")
        .expect_value_eq(test_value!([0, "1", 2, 3]))?;

    test()
        .run("do {|| 0.. | into string $.1 } | first 4")
        .expect_value_eq(test_value!([0, "1", 2, 3]))?;

    test()
        .run("0.. | each { $in } | into string $.1000000? | first 3")
        .expect_value_eq(test_value!([0, 1, 2]))
}

#[test]
#[exp(REORDER_CELL_PATHS = false)]
fn into_string_list_valued_column_without_reorder() -> Result {
    test()
        .run("[{a: [1 2]} {a: [3 4]}] | into string a.0")
        .expect_value_eq(test_value!([{a: ["1", 2]}, {a: ["3", 4]}]))
}

#[test]
#[exp(REORDER_CELL_PATHS)]
fn into_string_record_list_field_not_reordered() -> Result {
    test()
        .run("{a: [1 2]} | into string a.0")
        .expect_value_eq(test_value!({a: ["1", 2]}))
}

#[test]
fn into_string_propagates_value_error_with_row_cell_path() -> Result {
    for path in ["$.0", "$.1", "$.5"] {
        let code = format!(
            "[1 2] | each {{|x| if $x == 1 {{ error make {{msg: 'boom'}} }} else {{ $x }} }} | into string {path}"
        );
        let err = test().run(code).expect_shell_error()?;
        assert_contains("boom", format!("{err:?}"));
    }

    let code = "[1 2] | each {|x| if $x == 1 { error make {msg: 'boom'} } else { $x } } | into string $.1 | each {|c| try { $c | ignore; $c } catch { 'caught' } }";
    test()
        .run(code)
        .expect_value_eq(test_value!(["caught", "2"]))
}
