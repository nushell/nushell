use nu_protocol::{Range, Signals, Span};
use nu_test_support::prelude::*;
use rstest::rstest;
use std::ops::Bound;

#[rstest]
#[case("..2")]
#[case("0..0")]
#[case("1..2")]
#[case("1..<2")]
#[case("1..")]
#[case("-2..2")]
#[case("2..-2")]
#[case("1..3..9")]
#[case("9..7..1")]
#[case("1.0..2.0")]
#[case("1..2.0")]
#[case("1.0..2")]
#[case("1.0..<2.0")]
#[case("-2.0..2.0")]
#[case("2.0..-2.0")]
#[case("-2.0..<2")]
#[case("0.1..0.2..0.5")]
#[case("-0.5..-0.4..0.0")]
fn engine_eq_from_str(#[case] input: &str) -> Result {
    let mut tester = test();
    let via_engine: Range = tester.run(input)?;
    let via_from_str: Range = input.parse().expect("range parses");
    assert_eq!(via_engine, via_from_str, "{input}");
    Ok(())
}

#[rstest]
#[case(Range::new_int(None, None, Bound::Included(2)))]
#[case(Range::new_int(0, None, Bound::Included(0)))]
#[case(Range::new_int(1, None, Bound::Included(2)))]
#[case(Range::new_int(1, None, Bound::Excluded(2)))]
#[case(Range::new_int(1, None, Bound::Unbounded))]
#[case(Range::new_int(-2, None, Bound::Included(2)))]
#[case(Range::new_int(2, None, Bound::Included(-2)))]
#[case(Range::new_int(1, 3, Bound::Included(9)))]
#[case(Range::new_int(9, 7, Bound::Included(1)))]
#[case(Range::new_float(1.0, None, Bound::Included(2.0)))]
#[case(Range::new_float(1.0, None, Bound::Included(2.0)))]
#[case(Range::new_float(1.0, None, Bound::Included(2.0)))]
#[case(Range::new_float(1.0, None, Bound::Excluded(2.0)))]
#[case(Range::new_float(-2.0, None, Bound::Included(2.0)))]
#[case(Range::new_float(2.0, None, Bound::Included(-2.0)))]
#[case(Range::new_float(-2.0, None, Bound::Excluded(2.0)))]
#[case(Range::new_float(0.1, 0.2, Bound::Included(0.5)))]
#[case(Range::new_float(-0.5, -0.4, Bound::Included(0.0)))]
fn serde_round_trip(#[case] range: Range) {
    let serialized = serde_json::to_string(&range).unwrap();
    let deserialized = serde_json::from_str(&serialized).unwrap();
    assert_eq!(range, deserialized, "{range:?}");
}

#[rstest]
#[case("-9223372036854775808..9223372036854775807..0")]
#[case("-1..9223372036854775807..0")]
#[case("-9223372036854775808..0..0")]
#[case("-9223372036854775808..0..")]
fn error_on_overflow(#[case] input: &str) -> Result {
    let mut tester = test();
    tester
        .run(input)
        .expect_error_code_eq("nu::shell::range_to_countable")
}

#[rstest]
#[case("'!range -9223372036854775808..0..0' | from yaml")]
#[case("'!range -9223372036854775808..0..' | from yaml")]
fn error_on_overflow_parse(#[case] input: &str) -> Result {
    let mut tester = test();
    tester
        .run(input)
        .expect_error_code_eq("shell::yaml::parse::range")
}

#[rstest]
#[case("let min = -9223372036854775807 - 1; $min in 0..$min", true)]
#[case("let min = -9223372036854775807 - 1; $min not-in 0..$min", false)]
#[case("9223372036854775807 in (-5)..(-2)..", true)]
#[case("9223372036854775805 in (-5)..(-2)..", false)]
#[case("(-9223372036854775807 - 1) in 5..2..", false)]
#[case("-9223372036854775807 in 5..2..", true)]
#[case(
    "let min = -9223372036854775807 - 1; 9223372036854775807 in $min..9223372036854775807",
    true
)]
fn int_range_contains_extremes(#[case] input: &str, #[case] expected: bool) -> Result {
    let mut tester = test();
    tester.run(input).expect_value_eq(expected)
}

#[rstest]
#[case::ascending(0.0, 0.25, Bound::Included(1.0), &[0.0, 0.25, 0.5, 0.75, 1.0])]
#[case::descending(0.75, 0.5, Bound::Included(0.25), &[0.75, 0.5, 0.25])]
#[case::offset(0.125, 0.625, Bound::Excluded(1.125), &[0.125, 0.625])]
#[case::large_offset(
    140_737_488_355_328.0,
    140_737_488_355_328.25,
    Bound::Included(140_737_488_355_328.5),
    &[140_737_488_355_328.0, 140_737_488_355_328.25, 140_737_488_355_328.5],
)]
#[case::very_large_offset(
    281_474_976_710_656.0,
    281_474_976_710_656.25,
    Bound::Included(281_474_976_710_656.5),
    &[281_474_976_710_656.0, 281_474_976_710_656.25, 281_474_976_710_656.5],
)]
#[case::decimal_cleanup(0.1, 0.2, Bound::Included(0.3), &[0.1, 0.2, 0.3])]
#[case::nonzero_start(
    1.0,
    1.1,
    Bound::Included(2.0),
    &[1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 2.0],
)]
#[case::larger_start(
    30.0,
    30.1,
    Bound::Included(32.0),
    &[
        30.0, 30.1, 30.2, 30.3, 30.4, 30.5, 30.6, 30.7, 30.8, 30.9, 31.0, 31.1, 31.2, 31.3, 31.4,
        31.5, 31.6, 31.7, 31.8, 31.9, 32.0,
    ],
)]
#[case::crossing_zero(-1.0, -0.7, Bound::Included(1.0), &[-1.0, -0.7, -0.4, -0.1, 0.2, 0.5, 0.8])]
#[case::crossing_zero_desc(0.7, 0.4, Bound::Included(-0.5), &[0.7, 0.4, 0.1, -0.2, -0.5])]
#[case::two_decimal_step(0.0, 0.15, Bound::Included(0.6), &[0.0, 0.15, 0.3, 0.45, 0.6])]
#[case::two_decimal_offset(0.05, 0.15, Bound::Included(0.45), &[0.05, 0.15, 0.25, 0.35, 0.45])]
#[case::computed_start(
    0.1 * 3.0,
    0.4,
    Bound::Included(1.0),
    &[0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0],
)]
#[case::computed_start_higher_magnitude(
    2.3 * 3.0,
    7.0,
    Bound::Included(8.0),
    &[6.9, 7.0, 7.1, 7.2, 7.3, 7.4, 7.5, 7.6, 7.7, 7.8, 7.9, 8.0],
)]
#[case::summed_start(
    0.4 + 0.6 + 9.2 + 9.6 + 3.4 + 5.4,
    28.7,
    Bound::Included(29.0),
    &[28.6, 28.7, 28.8, 28.9, 29.0],
)]
#[case::subtracted_start_small(
    10.1 - 10.0,
    0.2,
    Bound::Included(0.5),
    &[0.1, 0.2, 0.3, 0.4, 0.5],
)]
#[case::repeating_decimal_step(
    0.0,
    1.0 / 3.0,
    Bound::Included(1.0),
    &[0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0],
)]
#[case::step_below_tolerance(
    10_000_000_000_000.0,
    10_000_000_000_000.002,
    Bound::Included(10_000_000_000_000.01),
    &[
        10_000_000_000_000.0,
        10_000_000_000_000.002,
        10_000_000_000_000.004,
        10_000_000_000_000.006,
        10_000_000_000_000.008,
        10_000_000_000_000.01,
    ],
)]
fn float_range_preserves_fractional_steps(
    #[case] start: f64,
    #[case] next: f64,
    #[case] end: Bound<f64>,
    #[case] expected: &[f64],
) {
    let range = Range::new_float(start, next, end);
    let values: Vec<_> = range
        .into_range_iter(Span::test_data(), Signals::empty())
        .map(|value| value.as_float().unwrap())
        .collect();

    assert_eq!(values.as_slice(), expected);
}

#[test]
fn float_range_one_ulp_step_does_not_repeat_start() {
    let start = 1.0_f64;
    let next = f64::from_bits(start.to_bits() + 1);
    let end = 1.000000000000002_f64;
    let range = Range::new_float(start, next, Bound::Included(end));
    let values: Vec<_> = range
        .into_range_iter(Span::test_data(), Signals::empty())
        .take(200)
        .map(|value| value.as_float().unwrap())
        .collect();

    assert!(values.len() < 200);
    assert_eq!(values[0], start);
    assert_ne!(values[1], start);
}

#[test]
fn float_range_subtracted_and_loop_summed_starts() {
    let collect = |start: f64, next: f64, end: f64| -> Vec<f64> {
        Range::new_float(start, next, Bound::Included(end))
            .into_range_iter(Span::test_data(), Signals::empty())
            .map(|value| value.as_float().unwrap())
            .collect()
    };

    let sub_hundred = collect(100.1 - 99.9, 0.3, 5.0);
    assert_eq!(sub_hundred.len(), 49);
    assert_eq!(sub_hundred.first(), Some(&0.2));
    assert_eq!(sub_hundred.last(), Some(&5.0));

    let sub_thousand = collect(1000.3 - 999.9, 0.5, 2.0);
    assert_eq!(sub_thousand.len(), 17);
    assert_eq!(sub_thousand.first(), Some(&0.4));
    assert_eq!(sub_thousand.last(), Some(&2.0));

    let sub_more_decimals = collect(10.001 - 10.0, 0.501, 30.001);
    assert_eq!(sub_more_decimals.len(), 61);
    assert_eq!(sub_more_decimals.first(), Some(&0.001));
    assert_eq!(sub_more_decimals.last(), Some(&30.001));

    let sub_three_decimals = collect(411.323 - 410.576, 1.577, 19.837);
    assert_eq!(sub_three_decimals.len(), 24);
    assert_eq!(sub_three_decimals.first(), Some(&0.747));
    assert_eq!(sub_three_decimals.last(), Some(&19.837));

    let mut sum = 0.0_f64;
    for _ in 0..100 {
        sum += 0.1;
    }
    assert_eq!(
        collect(sum, 10.1, 10.5),
        [10.0, 10.1, 10.2, 10.3, 10.4, 10.5]
    );
}
