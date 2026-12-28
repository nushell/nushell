use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::get_row("matrix get-row -1")]
#[case::get_col("matrix get-col -1")]
#[case::set_row("matrix set-row -1 [1 2 3]")]
#[case::set_col("matrix set-col -1 [1 2]")]
#[case::sum("matrix sum --axis -1")]
#[case::max("matrix max --axis -1")]
fn negative_index_or_axis_needs_a_positive_value(#[case] command: &str) -> Result {
    let err = test()
        .run(format!("matrix zeros 2 3 | {command}"))
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::NeedsPositiveValue { .. }));
    Ok(())
}
