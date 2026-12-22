use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn float_in_seq_leads_to_lists_of_floats() -> Result {
    test()
        .run("seq 1.0 0.5 6 | describe")
        .expect_value_eq("list<float> (stream)")
}

#[test]
fn ints_in_seq_leads_to_lists_of_ints() -> Result {
    test()
        .run("seq 1 2 6 | describe")
        .expect_value_eq("list<int> (stream)")
}

#[rstest]
#[case::non_terminating("seq 5 0 5")]
#[case::empty_range("seq 1 0 5")]
#[case::float("seq 1.0 0.0 5.0")]
#[case::rounds_to_zero("seq 1.0 1e-324 5.0")]
fn zero_increment_is_rejected(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(err, ShellError::IncorrectValue { msg, .. } if msg == "increment cannot be 0");
    Ok(())
}

#[rstest]
#[case::end("seq 0 1 NaN")]
#[case::step("seq 0 NaN 10")]
#[case::start("seq NaN 1 10")]
#[case::solo_negative("seq -NaN")]
fn nan_is_rejected(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(err, ShellError::IncorrectValue { msg, .. } if msg == "NaN values are not allowed");
    Ok(())
}

#[rstest]
#[case::not_end_step_start("seq 0 1 inf 10")]
#[case::step("seq 0 inf 10")]
#[case::start_negative("seq -inf 1")]
#[case::rounds_to_inf("seq 1e309 1")]
#[case::single("seq inf")]
fn non_final_infinite_is_rejected(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(err, ShellError::IncorrectValue { msg, .. } if msg == "First and increment cannot be infinite");
    Ok(())
}

#[rstest]
#[case::start_step_end("seq 0 1 inf", [0.0, 1.0])]
#[case::start_end("seq 0 inf", [0.0, 1.0])]
#[case::negative("seq 5 -1 -inf", [5.0, 4.0])]
fn final_infinite_is_allowed(#[case] code: &str, #[case] expected: [f64; 2]) -> Result {
    let code = format!("{} | first 2", code);
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::positive("seq 0 1e308 inf")]
#[case::negative("seq 0 -1e308 -inf")]
fn overflow_stops_iteration(#[case] code: &str) -> Result {
    let code = format!("{} | first 3 | length", code);
    test().run(code).expect_value_eq(2)
}

#[test]
fn int_sequence_at_max_does_not_panic() -> Result {
    // Advancing past i64::MAX previously panicked with "attempt to add with
    // overflow"; the final in-range value must still be emitted and the
    // sequence must end cleanly.
    test()
        .run("seq 9223372036854775807 9223372036854775807")
        .expect_value_eq([i64::MAX])
}

#[rstest]
#[case::above_2_pow_53("seq 9007199254740993 9007199254740995", [9007199254740993, 9007199254740994, 9007199254740995])]
#[case::up_to_max("seq 9223372036854775805 9223372036854775807", [i64::MAX - 2, i64::MAX - 1, i64::MAX])]
#[case::down("seq 9007199254740995 -1 9007199254740993", [9007199254740995, 9007199254740994, 9007199254740993])]
fn large_ints_are_exact(#[case] code: &str, #[case] expected: [i64; 3]) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::up("seq 0 0.1 0.3", [0.0, 0.1, 0.2, 0.3])]
#[case::down("seq 0 -0.1 -0.3", [0.0, -0.1, -0.2, -0.3])]
#[case::far_from_zero("seq 1000.003 0.001 1000.006", [1000.003, 1000.004, 1000.005, 1000.006])]
#[case::step_below_rounding("seq 1e15 0.25 1000000000000000.75", [1e15, 1e15 + 0.25, 1e15 + 0.5, 1e15 + 0.75])]
fn float_sequence_includes_its_end(#[case] code: &str, #[case] expected: [f64; 4]) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::between_steps("seq 0 0.5 1.2", [0.0, 0.5, 1.0])]
#[case::just_below_a_step("seq 0 1 2.99999999999", [0.0, 1.0, 2.0])]
fn float_sequence_stops_before_an_end_between_steps(
    #[case] code: &str,
    #[case] expected: [f64; 3],
) -> Result {
    test().run(code).expect_value_eq(expected)
}
