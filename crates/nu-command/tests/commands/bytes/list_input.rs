use nu_test_support::prelude::*;

#[test]
fn test_starts_with_list() -> Result {
    let code = "let a = [0x[11 22] 0x[11 33]]; $a | bytes starts-with 0x[11] | to nuon --raw";
    test().run(code).expect_value_eq("[true,true]")
}

#[test]
fn test_ends_with_list() -> Result {
    let code = "let a = [0x[11 22] 0x[22 33]]; $a | bytes ends-with 0x[22] | to nuon --raw";
    test().run(code).expect_value_eq("[true,false]")
}

#[test]
fn test_reverse_list() -> Result {
    let code = "let a = [0x[11 22] 0x[AA BB]]; $a | bytes reverse | to nuon --raw";
    test().run(code).expect_value_eq("[0x[2211],0x[BBAA]]")
}

#[test]
fn test_remove_list() -> Result {
    let code = "let a = [0x[11 22 11] 0x[11 11]]; $a | bytes remove --all 0x[11] | to nuon --raw";
    test().run(code).expect_value_eq("[0x[22],0x[]]")
}

#[test]
fn test_replace_list() -> Result {
    let code = "let a = [0x[11 22] 0x[11 11]]; $a | bytes replace 0x[11] 0x[FF] | to nuon --raw";
    test().run(code).expect_value_eq("[0x[FF22],0x[FF11]]")
}

#[test]
fn test_index_of_list() -> Result {
    let code = "let a = [0x[11 22] 0x[22 11]]; $a | bytes index-of 0x[11] | to nuon --raw";
    test().run(code).expect_value_eq("[0,1]")
}

#[test]
fn test_index_of_all_list() -> Result {
    let code = "let a = [0x[11 22 11] 0x[11]]; $a | bytes index-of --all 0x[11] | to nuon --raw";
    test().run(code).expect_value_eq("[[0,2],[0]]")
}
