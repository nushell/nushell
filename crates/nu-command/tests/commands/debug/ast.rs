use nu_test_support::prelude::*;

#[test]
fn flatten_shapes_the_flags_of_an_extern_call() -> Result {
    let code = "ast --flatten 'extern git [--amend, ...rest]; git commit --amend' \
        | where content == --amend | get shape";
    test()
        .run(code)
        .expect_value_eq(["shape_flag", "shape_flag"])
}
