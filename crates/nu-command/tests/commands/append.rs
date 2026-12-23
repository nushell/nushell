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

/// What `append` adds is of what it gives: the row a string is put in is a string, though the
/// rows it is given are ints.
#[test]
fn a_row_it_adds_is_of_what_it_gives() -> Result {
    test()
        .run_as_typed("[1 2] | append hello | last")
        .expect_value_eq("hello")
}
