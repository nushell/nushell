use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn generates_an_integer() -> Result {
    let outcome: i64 = test().run("random int 42..43")?;
    assert!(outcome == 42 || outcome == 43);
    Ok(())
}

#[test]
fn generates_55() -> Result {
    test().run("random int 55..55").expect_value_eq(55)
}

#[test]
fn generates_0() -> Result {
    test().run("random int ..<1").expect_value_eq(0)
}

// A range whose end is below its start counts nothing, so there is no number to pick.
#[test]
fn range_ending_below_its_start_is_an_error() -> Result {
    test()
        .run("random int 10..<1")
        .expect_error_code_eq("nu::shell::empty_range")
}

#[test]
fn range_with_a_negative_end_is_an_error() -> Result {
    // Outside a slice, `-5` is a plain number, so `5..-5` counts nothing.
    test()
        .run("random int 5..-5")
        .expect_error_code_eq("nu::shell::empty_range")
}

#[test]
fn range_with_a_step_counting_down_is_an_error() -> Result {
    test()
        .run("random int 5..4..1")
        .expect_error_code_eq("nu::shell::range_counts_up")
}

#[test]
fn generates_a_member_of_a_stepped_range() -> Result {
    // The result is one of the numbers iterating the range gives.
    let outcome: Vec<i64> = test().run("0..200 | each { random int 1..4..10 }")?;
    assert!(outcome.iter().all(|n| [1, 4, 7, 10].contains(n)));
    Ok(())
}

#[test]
fn rejects_empty_range() -> Result {
    test()
        .run("random int 5..<5")
        .expect_error_code_eq("nu::shell::empty_range")
}

#[rstest]
#[case::no_range("")]
#[case::range(" 0..1000000")]
fn seeded_int_is_deterministic(#[case] range: &str) -> Result {
    let a: i64 = test().run(format!("random int --seed 42{range}"))?;
    let b: i64 = test().run(format!("random int --seed 42{range}"))?;
    let c: i64 = test().run(format!("random int --seed (-42){range}"))?;
    assert_eq!(a, b);
    assert_ne!(a, c);
    Ok(())
}
