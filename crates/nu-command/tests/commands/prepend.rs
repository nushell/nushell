use nu_test_support::prelude::*;

#[test]
fn adds_a_row_to_the_beginning() -> Result {
    let input = ["Andrés N. Robalino", "JT Turner", "Yehuda Katz"];
    let code = r#"$in | prepend "pollo loco" | get 0"#;
    test()
        .run_with_data(code, input)
        .expect_value_eq("pollo loco")
}

/// What `prepend` adds is of what it gives: the row a string is put in is a string, though the
/// rows it is given are ints.
#[test]
fn a_row_it_adds_is_of_what_it_gives() -> Result {
    test()
        .run_as_typed("[1 2] | prepend hello | first")
        .expect_value_eq("hello")
}
