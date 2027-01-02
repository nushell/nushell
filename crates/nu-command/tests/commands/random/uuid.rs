use nu_test_support::prelude::*;
use uuid::Uuid;

#[test]
fn generates_valid_uuid4_by_default() -> Result {
    let outcome: String = test().run("random uuid")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    Ok(())
}

#[test]
fn generates_valid_uuid1() -> Result {
    let outcome: String = test().run("random uuid -v 1 -m 00:11:22:33:44:55")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 1);
    Ok(())
}

#[test]
fn generates_valid_uuid3_with_namespace_and_name() -> Result {
    let outcome: String = test().run("random uuid -v 3 -n dns -s example.com")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 3);

    // Python's `uuid.uuid3(uuid.NAMESPACE_DNS, "example.com")`.
    let expected = Uuid::parse_str("9073926b-929f-31c2-abc9-fad77ae3e8eb").unwrap();
    assert_eq!(uuid, expected);
    Ok(())
}

#[test]
fn generates_valid_uuid4() -> Result {
    let outcome: String = test().run("random uuid -v 4")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    Ok(())
}

#[test]
fn generates_valid_uuid5_with_namespace_and_name() -> Result {
    let outcome: String = test().run("random uuid -v 5 -n dns -s example.com")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 5);

    let namespace = Uuid::NAMESPACE_DNS;
    let expected = Uuid::new_v5(&namespace, "example.com".as_bytes());
    assert_eq!(uuid, expected);
    Ok(())
}

#[test]
fn generates_valid_uuid7() -> Result {
    let outcome: String = test().run("random uuid -v 7")?;
    let uuid = Uuid::parse_str(outcome.as_str()).unwrap();
    assert_eq!(uuid.get_version_num(), 7);
    Ok(())
}

#[test]
fn seeded_uuid4_is_deterministic() -> Result {
    let a: String = test().run("random uuid --seed 42")?;
    let b: String = test().run("random uuid -v 4 --seed 42")?;
    let c: String = test().run("random uuid --seed 43")?;
    let uuid = Uuid::parse_str(&a).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    assert_eq!(a, b);
    assert_ne!(a, c);
    Ok(())
}

#[test]
fn rejects_seed_for_non_v4_uuid() -> Result {
    for cmd in [
        "random uuid -v 1 -m 00:11:22:33:44:55 --seed 42",
        "random uuid -v 3 -n dns -s example.com --seed 42",
        "random uuid -v 5 -n dns -s example.com --seed 42",
        "random uuid -v 7 --seed 42",
    ] {
        let err = test().run(cmd).expect_shell_error()?;
        assert!(matches!(
            err,
            ShellError::IncompatibleParametersSingle { .. }
        ));
    }
    Ok(())
}
