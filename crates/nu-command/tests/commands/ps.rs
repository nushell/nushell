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
