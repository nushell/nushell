use nu_test_support::prelude::*;

#[test]
fn describe_detailed_empty_returns_record() -> Result {
    test()
        .run("echo hi | ignore | describe --detailed | get type")
        .expect_value_eq("nothing")?;
    test()
        .run("echo hi | ignore | describe --detailed | columns | length")
        .expect_value_eq(4)
}
