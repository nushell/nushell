use nu_test_support::prelude::*;

#[test]
fn adds_a_row_to_the_end() -> Result {
    let code = r#"
            echo  [ "Andrés N. Robalino", "JT Turner", "Yehuda Katz" ]
            | append "pollo loco"
            | get 3
    "#;

    test().run(code).expect_value_eq("pollo loco")
}

/// Appending an endless range to a list streams it instead of collecting it.
#[test]
fn appends_endless_range_to_list() -> Result {
    test()
        .run("[1] | append 5.. | first 3")
        .expect_value_eq([1, 5, 6])
}
