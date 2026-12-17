use nu_test_support::prelude::*;

#[test]
fn const_floor() -> Result {
    test()
        .run("const FLOOR = 15.5 | math floor; $FLOOR")
        .expect_value_eq(15)
}

#[test]
fn can_floor_range_into_list() -> Result {
    let expected: Value = test().run("[1 2 3]")?;
    test()
        .run("(1.8)..(3.8) | math floor")
        .expect_value_eq(expected)
}

#[test]
fn cannot_floor_infinite_range() -> Result {
    let outcome = test().run("0.. | math floor").expect_shell_error()?;

    assert!(matches!(outcome, ShellError::IncorrectValue { .. }));
    Ok(())
}

#[test]
fn filesize_floor_is_noop_on_base_units() -> Result {
    // 2.1KB is stored as 2100 bytes; flooring cannot use the display unit (KB).
    let expected: Value = test().run("2.1KB")?;
    test().run("2.1KB | math floor").expect_value_eq(expected)
}

#[test]
fn floor_rejects_non_finite_and_out_of_range_floats() -> Result {
    for input in [
        "'nan' | into float",
        "'inf' | into float",
        "'-inf' | into float",
        "1e19",
        "-1e19",
        "9223372036854775808.0",
    ] {
        let err = test()
            .run(format!("{input} | math floor"))
            .expect_shell_error()?;
        assert!(
            matches!(err, ShellError::UnsupportedInput { .. }),
            "{input}"
        );
    }
    test().run("-3.5 | math floor").expect_value_eq(-4)
}
