use nu_test_support::prelude::*;

#[test]
fn generates_bytes_of_specified_length() -> Result {
    let code = "random binary 16 | bytes length";
    test().run(code).expect_value_eq(16)
}

#[test]
fn generates_bytes_of_specified_filesize() -> Result {
    let code = "random binary 1kb | bytes length";
    test().run(code).expect_value_eq(1000)
}

#[test]
fn seeded_binary_is_deterministic() -> Result {
    let a: Vec<u8> = test().run("random binary --seed 42 16")?;
    let b: Vec<u8> = test().run("random binary --seed 42 16")?;
    let c: Vec<u8> = test().run("random binary --seed 43 16")?;
    assert_eq!(a, b);
    assert_ne!(a, c);

    // Verify RNG state advances across the 8192-byte stream chunk boundary.
    let long_a: Vec<u8> = test().run("random binary --seed 42 16384")?;
    let long_b: Vec<u8> = test().run("random binary --seed 42 16384")?;
    assert_eq!(long_a, long_b);
    assert_eq!(&long_a[..16], a.as_slice());
    assert_ne!(&long_a[..8192], &long_a[8192..]);
    Ok(())
}
