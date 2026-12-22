use nu_test_support::prelude::*;

#[rstest::rstest]
#[case::starts_with("[0x[11 22] 0x[11 33]] | bytes starts-with 0x[11]", "[true,true]")]
#[case::ends_with("[0x[11 22] 0x[22 33]] | bytes ends-with 0x[22]", "[true,false]")]
#[case::reverse("[0x[11 22] 0x[AA BB]] | bytes reverse", "[0x[2211],0x[BBAA]]")]
#[case::remove(
    "[0x[11 22 11] 0x[11 11]] | bytes remove --all 0x[11]",
    "[0x[22],0x[]]"
)]
#[case::replace(
    "[0x[11 22] 0x[11 11]] | bytes replace 0x[11] 0x[FF]",
    "[0x[FF22],0x[FF11]]"
)]
#[case::index_of("[0x[11 22] 0x[22 11]] | bytes index-of 0x[11]", "[0,1]")]
#[case::index_of_all("[0x[11 22 11] 0x[11]] | bytes index-of --all 0x[11]", "[[0,2],[0]]")]
fn test_list_input(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | to nuon --raw"))
        .expect_value_eq(expected)
}
