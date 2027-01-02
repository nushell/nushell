use nu_test_support::prelude::*;

#[test]
fn generates_a_bool() -> Result {
    let code = "random bool | into string";
    let outcome: String = test().run(code)?;
    let is_boolean_output = outcome == "true" || outcome == "false";
    assert!(is_boolean_output);
    Ok(())
}

#[test]
fn seeded_bool_is_deterministic() -> Result {
    let a: bool = test().run("random bool --seed 42")?;
    let b: bool = test().run("random bool --seed 42")?;
    assert_eq!(a, b);

    let results: Vec<bool> = test().run("0..10 | each { |s| random bool --seed $s }")?;
    assert!(results.contains(&true) && results.contains(&false));
    Ok(())
}
