//! Code that changes between the fast lane for numbers and the general evaluator.

use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::loop_over_a_range("mut s = 0; for i in 0..20 { $s += $i * 2 }; $s", 420)]
#[case::last_int("mut n = 0; for i in 9223372036854775805.. { $n += 1 }; $n", 3)]
#[case::while_with_continue(
    "mut i = 0; mut s = 0
    while true { $i += 1; if $i > 9 { break }; if $i mod 2 == 0 { continue }; $s += $i }; $s",
    25
)]
#[case::loop_after_break(
    "for i in [a b c] { if $i == b { break } }; mut n = 0; for j in 7 { $n += $j }; $n",
    7
)]
#[case::string_halfway(
    "mut n = 0; for i in [1 'two' 3] { $n += if ($i | describe) == 'int' { $i } else { 10 } }; $n",
    14
)]
#[case::variable_changes_its_type("mut x: any = 1; $x = $x + 1; $x = [$x 5]; $x.1 - $x.0", 3)]
#[case::list_operand("let l: any = [1]; let n = 2; ($n * 3) + (($l ++ [$n]) | length)", 8)]
#[case::record_field("let r = {a: 1, b: {c: 2}}; $r.a + $r.b.c", 3)]
#[case::missing_field("let r = {a: 1}; ($r.b? | default 4) + $r.a", 5)]
#[case::duration_operand("let d = 2sec; let n = 3; $n * $d // 1sec", 6)]
#[case::negative_modulo("-7 mod 3", 2)]
#[case::call_with_numbers(
    "def f [a b] { if $a > $b { $a - $b } else { f $b $a } }; f 3 (2 * 5)",
    7
)]
#[case::side_effect_once(
    "mut n = 0; mut l: any = [1]; for i in 0..2 { $n += 1; $l = $l ++ [$n] }; $n + ($l | length)",
    7
)]
fn numbers_and_other_values_mix(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::overflow(
    "mut n = 0; try { mut x = 9223372036854775806; for i in 0..3 { $n += 1; $x += 1 } }; $n",
    2
)]
#[case::modulo_by_zero("mut n = 1; try { $n = 5 mod ($n - 1) }; $n + 6", 7)]
#[case::wrong_type("mut x: int = 1; let y: any = 'a'; try { $x = $y }; $x + 8", 9)]
fn errors_come_from_the_same_place(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn a_number_gets_the_span_of_its_use() -> Result {
    let code = "let x = 5; let y = $x; (metadata $y).span | $in.end - $in.start";
    test().run(code).expect_value_eq(2)
}

#[rstest]
#[case::returned("let n = $in; $in", Some("text/x-foo"))]
#[case::returned_by_a_branch("let n = $in; if $in > 3 { $in } else { 1 }", Some("text/x-foo"))]
#[case::other_variable("let n = $in; $n", None)]
#[case::calculated("let n = $in; $in + 1", None)]
fn a_number_keeps_the_metadata_of_in(#[case] body: &str, #[case] expected: Option<&str>) -> Result {
    let code = format!(
        "5 | metadata set --content-type text/x-foo | do {{ {body} }} | metadata | get content_type?"
    );
    test().run(code).expect_value_eq(expected)
}
