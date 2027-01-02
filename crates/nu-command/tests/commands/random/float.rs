use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn rejects_empty_range() -> Result {
    test()
        .run("random float 1..<1")
        .expect_error_code_eq("nu::shell::empty_range")
}

#[test]
fn rejects_empty_unbounded_range() -> Result {
    let error = test()
        .run("random float 1.7976931348623157e308..")
        .expect_shell_error()?;
    assert!(matches!(error, ShellError::InvalidRange { .. }));
    Ok(())
}

#[test]
fn rejects_unrepresentable_range() -> Result {
    for range in ["(-1e308)..1e308", "(-1e308)..<1e308", "(-1e308).."] {
        let error = test()
            .run(format!("random float {range}"))
            .expect_shell_error()?;
        assert!(matches!(error, ShellError::InvalidRange { .. }));
    }
    Ok(())
}

#[test]
fn generates_negative_float() -> Result {
    let outcome: f64 = test().run("random float (-2.0)..(-1.0)")?;
    assert!((-2.0..=-1.0).contains(&outcome));
    Ok(())
}

#[test]
fn generates_a_float() -> Result {
    let outcome: f64 = test().run("random float 42..43")?;
    assert!((42.0..=43.0).contains(&outcome));

    test()
        .run("random float 42..43 | describe")
        .expect_value_eq("float")?;
    Ok(())
}

#[test]
fn generates_float_in_widest_inclusive_range() -> Result {
    let outcome: f64 = test().run("random float 0..1.7976931348623157e308")?;
    assert!((0.0..=f64::MAX).contains(&outcome));

    let half_max = f64::MAX / 2.0;
    let outcome: f64 =
        test().run("random float (-8.988465674311579e307)..8.988465674311579e307")?;
    assert!((-half_max..=half_max).contains(&outcome));
    Ok(())
}

#[test]
fn generates_55() -> Result {
    test().run("random float 55..55").expect_value_eq(55.0)
}

#[test]
fn generates_0() -> Result {
    let outcome: f64 = test().run("random float ..<1")?;
    assert!((0.0..1.0).contains(&outcome));
    Ok(())
}

#[test]
fn generate_inf() -> Result {
    test()
        .run("random float 1.. | describe")
        .expect_value_eq("float")
}

// The range holds the floats between its ends, and an end below the start leaves none.
#[test]
fn range_ending_below_its_start_is_an_error() -> Result {
    test()
        .run("random float 2.0..1.0")
        .expect_error_code_eq("nu::shell::empty_range")
}

#[test]
fn single_float_range_gives_that_float() -> Result {
    test().run("random float 1.5..1.5").expect_value_eq(1.5)
}

#[rstest]
#[case::no_range("")]
#[case::range(" 1.0..100.0")]
fn seeded_float_is_deterministic(#[case] range: &str) -> Result {
    let a: f64 = test().run(format!("random float --seed 42{range}"))?;
    let b: f64 = test().run(format!("random float --seed 42{range}"))?;
    let c: f64 = test().run(format!("random float --seed 43{range}"))?;
    assert_eq!(a, b);
    assert_ne!(a, c);
    Ok(())
}
