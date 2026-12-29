use nu_test_support::prelude::*;

#[test]
fn ps_long_includes_tty_column() -> Result {
    test()
        .run("ps | where pid == $nu.pid | first | columns | 'tty' in $in")
        .expect_value_eq(false)?;
    test()
        .run("ps -l | where pid == $nu.pid | first | columns | 'tty' in $in")
        .expect_value_eq(true)
}

#[test]
fn ps_long_tty_column_type() -> Result {
    let ty: String = test().run("ps -l | where pid == $nu.pid | first | get tty | describe")?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert!(
        ty == "string" || ty == "nothing",
        "expected string or nothing for tty, got {ty}"
    );
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    assert_eq!(ty, "nothing");
    Ok(())
}
