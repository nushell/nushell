use nu_test_support::prelude::*;
use rstest::rstest;

/// `view ir` prints parser info as typed values, not as a debug dump of the parser's
/// `Expression`.
#[rstest]
#[case::import_pattern(
    "module spam { export def foo [] {} }; view ir { use spam [foo] }",
    r#""import_pattern", import "spam" ["foo"]"#
)]
// The parser adds `dirs_var` only when a `$NU_LIB_DIRS` variable is in scope.
#[case::dirs_var(
    "const NU_LIB_DIRS = []; module spam {}; view ir { use spam }",
    r#""dirs_var", var "#
)]
#[case::overlay(
    "module spam {}; view ir { overlay use spam }",
    r#""overlay_expr", module("#
)]
#[case::help_decl_id("view ir { ls --help }", r#""help_decl_id", decl "#)]
#[case::deferred_arguments(r#"let c = "ls"; view ir { %$c }"#, r#""deferred_arguments", flag"#)]
fn view_ir_shows_typed_parser_info(#[case] code: &str, #[case] expected: &str) -> Result {
    let ir: String = test().run(code)?;
    assert_contains(expected, ir.as_str());
    assert_contains_not("Expression", ir.as_str());
    Ok(())
}

/// An operand must not include adjacent data or introduce extra fields or lines.
#[rstest]
#[case::binary(
    r#"view ir { [0x[ff] "before" 0x[ff80] "after" "" 0x[80]] }"#,
    &["binary(0x[ff])", r#"string("before")"#, "binary(0x[ff, 80])", r#"string("after")"#, r#"string("")"#, "binary(0x[80])"]
)]
#[case::record_pattern(
    r#"view ir { match {} { {plain: _, "a: _, b": _, "": _, "a\n\"b": {"x y": _}} => 1 } }"#,
    &[r#"({plain: _, "a: _, b": _, "": _, "a\n\"b": {"x y": _}})"#]
)]
fn view_ir_keeps_each_operand_whole(#[case] code: &str, #[case] expected: &[&str]) -> Result {
    let ir: String = test().run(code)?;
    for operand in expected {
        assert_contains(*operand, ir.as_str());
    }
    Ok(())
}
