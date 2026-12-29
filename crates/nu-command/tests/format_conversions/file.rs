use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::text("open --raw (\"a\\nb\" | to file) | into string", "a\nb")]
#[case::empty("open --raw ('' | to file) | into string", "")]
#[case::binary("open --raw (0x[00 ff] | to file) | into binary | encode hex", "00FF")]
#[case::external("open --raw (^cococo a b | to file) | str trim", "a b")]
#[case::read_by_external("^meow ('a' | to file)", "a")]
#[case::two_files(
    "[(open --raw ('a' | to file)) (open --raw ('b' | to file))] | str join",
    "ab"
)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO, TESTBIN_MEOW)]
fn to_file_holds_the_input(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn to_file_needs_text_or_binary() -> Result {
    test()
        .run("[1 2] | to file")
        .expect_error_code_eq("nu::parser::input_type_mismatch")
}

#[rstest]
#[case::end("'a' | to file | print")]
#[case::main("def main [] { 'a' | to file | print }")]
#[case::exit("'a' | to file | print; exit 3")]
#[case::error("'a' | to file | print; error make {msg: x}")]
#[nu_test_support::test]
#[deps(NU)]
fn file_is_deleted_when_the_script_ends(#[case] code: &str) -> Result {
    let result: CompleteResult =
        test().run_with_data("let code; nu -n -c $code | complete", code)?;
    let path = std::path::Path::new(result.stdout.trim());
    assert!(path.is_absolute(), "{}", result.stdout);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn file_is_deleted_when_the_job_ends() -> Result {
    let code = "
        let own = 'a' | to file
        job spawn { 'a' | to file | job send 0 }
        let path = job recv
        while (job list | is-not-empty) { sleep 1ms }
        [($path | path exists) ($own | path exists)]
    ";
    test().run(code).expect_value_eq([false, true])
}
