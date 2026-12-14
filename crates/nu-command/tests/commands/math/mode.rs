use nu_test_support::prelude::*;

#[test]
fn const_avg() -> Result {
    let expected = Value::test_list(vec![Value::test_int(3)]);
    test()
        .run("const MODE = [1 3 3 5] | math mode; $MODE")
        .expect_value_eq(expected)
}

#[test]
fn mode_counts_signed_zeros_together() -> Result {
    test()
        .run("[-0.0 -0.0 0.0 0.0 1.0 1.0 1.0] | math mode | to nuon")
        .expect_value_eq("[0.0]")
}

#[test]
fn mode_normalizes_negative_zero() -> Result {
    test()
        .run("[-0.0 -0.0] | math mode | to nuon")
        .expect_value_eq("[0.0]")
}

#[test]
fn mode_includes_zero_once_in_a_tie() -> Result {
    test()
        .run("[-0.0 0.0 1.0 1.0] | math mode | to nuon")
        .expect_value_eq("[0.0, 1.0]")
}

#[test]
fn mode_table_cell_path_gives_column_modes() -> Result {
    // The mode of a column is a list, so the record holds a list per column.
    test()
        .run("[[a b]; [1 x] [2 y] [2 z]] | math mode a | to nuon")
        .expect_value_eq("{a: [2]}")
}

#[test]
fn mode_of_range_matches_list() -> Result {
    // A range goes to `math mode` as the list of numbers it counts through.
    test()
        .run("(1..5 | math mode) == ([1 2 3 4 5] | math mode)")
        .expect_value_eq(true)
}
