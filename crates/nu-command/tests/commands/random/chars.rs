use nu_test_support::prelude::*;

#[test]
fn generates_chars_of_specified_length() -> Result {
    let code = "random chars --length 15 | str stats | get chars";
    test().run(code).expect_value_eq(15)
}

#[test]
fn generates_chars_of_specified_filesize() -> Result {
    let code = "random chars --length 1kb | str stats | get bytes";
    test().run(code).expect_value_eq(1000)
}

#[test]
fn seeded_chars_is_deterministic() -> Result {
    let a: String = test().run("random chars --seed 42 --length 16")?;
    let b: String = test().run("random chars --seed 42 --length 16")?;
    let c: String = test().run("random chars --seed 43 --length 16")?;
    assert_eq!(a, b);
    assert_ne!(a, c);
    Ok(())
}
