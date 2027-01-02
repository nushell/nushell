use nu_test_support::prelude::*;
use rstest::rstest;

/// A long stream is reduced in parts, which must not change the result.
#[rstest]
#[case::ints("$n * 3 mod 1009 - 500")]
#[case::floats("$n / 7")]
#[case::ints_and_floats("if $n mod 2 == 0 { $n } else { $n / 3 }")]
#[case::filesizes("$n * 1kb")]
#[case::durations("$n * -1sec")]
fn stream_gives_the_same_as_a_list(
    #[case] item: &str,
    #[values("sum", "min", "max", "product")] command: &str,
    #[values(1, 1024, 1025, 3000)] length: usize,
) -> Result {
    let code = format!(
        "let stream = try {{ 1..{length} | each {{|n| {item} }} | math {command} }} catch {{|e| $e.msg }}
        $stream == (try {{ 1..{length} | each {{|n| {item} }} | collect | math {command} }} catch {{|e| $e.msg }})"
    );
    test().run(code).expect_value_eq(true)
}
