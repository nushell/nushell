use nu_protocol::{FloatRange, Range, Signals, Span};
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
#[case("0..2..-1")]
#[case("1.0..2.0")]
#[case("1..2.0")]
#[case("1.0..2")]
#[case("1.0..<2.0")]
#[case("-2.0..2.0")]
#[case("2.0..-2.0")]
#[case("2.0..2.0")]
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
#[case(Range::new_int(0, 2, Bound::Included(-1)))]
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

/// `in` reads a range as the interval between its ends, out to the limits of an int.
#[rstest]
#[case("let min = -9223372036854775807 - 1; $min in $min..0", true)]
#[case("let min = -9223372036854775807 - 1; $min not-in $min..0", false)]
#[case("let min = -9223372036854775807 - 1; $min in 0..$min", false)]
#[case("9223372036854775807 in (-5)..", true)]
#[case(
    "let min = -9223372036854775807 - 1; 9223372036854775807 in $min..9223372036854775807",
    true
)]
#[case(
    "let min = -9223372036854775807 - 1; 9223372036854775807 in $min..<9223372036854775807",
    false
)]
#[case("9223372036854775807.0 in 0..9223372036854775807", true)]
fn int_range_contains_extremes(#[case] input: &str, #[case] expected: bool) -> Result {
    let mut tester = test();
    tester.run(input).expect_value_eq(expected)
}

/// The values of the float range `start..next..end`, counted by the `FloatRange` itself. Ranges
/// count up, and rounding treats a value and its negation alike, so a case for rounding a
/// range that would count down negates its numbers and counts up instead.
fn float_values(start: f64, next: f64, end: Bound<f64>) -> impl Iterator<Item = f64> {
    FloatRange::from(Range::new_float(start, next, end)).into_range_iter(Signals::empty())
}

#[rstest]
#[case::ascending(0.0, 0.25, Bound::Included(1.0), &[0.0, 0.25, 0.5, 0.75, 1.0])]
#[case::negative(-0.75, -0.5, Bound::Included(-0.25), &[-0.75, -0.5, -0.25])]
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
#[case::crossing_zero_short(-0.7, -0.4, Bound::Included(0.5), &[-0.7, -0.4, -0.1, 0.2, 0.5])]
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
    let values: Vec<_> = float_values(start, next, end).collect();

    assert_eq!(values.as_slice(), expected);
}

#[test]
fn float_range_one_ulp_step_does_not_repeat_start() {
    let start = 1.0_f64;
    let next = f64::from_bits(start.to_bits() + 1);
    let end = 1.000000000000002_f64;
    let values: Vec<_> = float_values(start, next, Bound::Included(end))
        .take(200)
        .collect();

    assert!(values.len() < 200);
    assert_eq!(values[0], start);
    assert_ne!(values[1], start);
}

#[test]
fn float_range_tiny_steps_keep_their_decimals() {
    // Unbounded, since the end check's absolute margin (100 * f64::EPSILON) dwarfs these steps.
    let first = |start: f64, next: f64, n: usize| -> Vec<f64> {
        float_values(start, next, Bound::Unbounded)
            .take(n)
            .collect()
    };

    assert_eq!(
        first(0.0, 1e-17, 11),
        [
            0.0, 1e-17, 2e-17, 3e-17, 4e-17, 5e-17, 6e-17, 7e-17, 8e-17, 9e-17, 1e-16
        ]
    );
    assert_eq!(
        first(-1.25e-16, -1.2e-16, 6),
        [-1.25e-16, -1.2e-16, -1.15e-16, -1.1e-16, -1.05e-16, -1e-16]
    );
    // A computed start, 3.0000000000000007e-17, takes the loose pass past 15 places.
    let start = (0.1 + 0.2) * 1e-16;
    assert_eq!(first(start, start + 1e-17, 4), [3e-17, 4e-17, 5e-17, 6e-17]);
}

#[test]
fn float_range_sixteen_digit_next_is_not_rounded() {
    // `next` is 0.1285714285714286, a 16-digit value that is exactly its own decimal at 16
    // places. Fitting it there would round every value at the 16th digit, so the range keeps its
    // raw values, as it does for any step with no decimal grid.
    let (start, next) = (0.1, 0.1 + 0.2 / 7.0);
    let step = next - start;
    let values: Vec<_> = float_values(start, next, Bound::Included(0.2)).collect();
    let raw: Vec<_> = (0..4).map(|k| start + step * k as f64).collect();

    assert_eq!(values, raw);
}

#[test]
fn float_range_subtracted_and_loop_summed_starts() {
    let collect = |start: f64, next: f64, end: f64| -> Vec<f64> {
        float_values(start, next, Bound::Included(end)).collect()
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

    // Operands of up to 12 significant digits near 1e6: the starts are off by 5.7e-11 (5.7e-6 of a
    // 5-decimal cell), 2.5e-11 (2.5e-5 of a 6-decimal cell) and 1.16e-10 (1.16e-4 of a 6-decimal
    // cell, within `LOOSE_CELL_FRACTION`).
    let sub_five_decimals = collect(995665.43389 - 995669.4335, -3.39961, 2.60039);
    assert_eq!(sub_five_decimals.len(), 12);
    assert_eq!(sub_five_decimals.first(), Some(&-3.99961));
    assert_eq!(sub_five_decimals.last(), Some(&2.60039));

    let sub_six_decimals = collect(432763.914817 - 432761.645763, 3.239054, 16.819054);
    assert_eq!(sub_six_decimals.len(), 16);
    assert_eq!(sub_six_decimals.first(), Some(&2.269054));
    assert_eq!(sub_six_decimals.last(), Some(&16.819054));
    assert_eq!(
        collect(890145.920048 - 890143.312844, 3.577204, 6.487204),
        [2.607204, 3.577204, 4.547204, 5.517204, 6.487204]
    );

    // A start ~5e-8 off with `next` computed from it, so `next` carries the same error.
    let big_start = 1_000_000_000.2 - 1_000_000_000.0;
    assert_eq!(
        collect(big_start, big_start + 0.05, 0.4),
        [0.2, 0.25, 0.3, 0.35, 0.4]
    );

    // Operands near 1e9 to 1e11: the start is off by up to one ULP of the operands, 4.6e-5 of a
    // 1-decimal cell for `62304802710.2 - 62304802707.9`.
    let big_operands = collect(8442999881.7 - 8442999879.5, 2.3, 2.8);
    assert_eq!(big_operands, [2.2, 2.3, 2.4, 2.5, 2.6, 2.7, 2.8]);
    assert_eq!(
        collect(62304802707.9 - 62304802710.2, -1.9, 0.1),
        [-2.3, -1.9, -1.5, -1.1, -0.7, -0.3, 0.1]
    );
    let small_step = 954888215.2 - 954888215.6;
    let small_step = collect(small_step, small_step + 0.01, -0.01);
    assert_eq!(small_step.len(), 40);
    assert_eq!(small_step.last(), Some(&-0.01));

    // A noisy endpoint must not pull a clean one with up to 11 significant digits onto a coarser
    // grid.
    assert_eq!(
        collect(100.1 - 99.9, 0.30010001, 0.7),
        [0.2, 0.30010001, 0.40020002, 0.50030003, 0.60040004]
    );
    assert_eq!(
        collect(100.1 - 99.9, 0.300000001, 0.7),
        [0.2, 0.300000001, 0.400000002, 0.500000003, 0.600000004]
    );
    assert_eq!(
        collect(100.1 - 99.9, 0.200000001, 0.2000000035),
        [0.2, 0.200000001, 0.200000002, 0.200000003]
    );
    assert_eq!(
        collect(100.2061193 - 100.0, 0.99997659498, 2.6),
        [0.2061193, 0.99997659498, 1.79383388996, 2.58769118494]
    );

    let clean_next = collect(639.6 - 639.5, 0.66299986, 2.9149993);
    assert_eq!(clean_next.len(), 6);
    assert_eq!(clean_next.last(), Some(&2.9149993));
    assert_eq!(
        collect(100.30010001 - 100.0, 0.5, 1.2),
        [0.30010001, 0.5, 0.69989999, 0.89979998, 1.09969997]
    );

    // Noise can land within 4 ULPs of a fine grid by chance and pass for a clean decimal. Here
    // `next` is -0.0799999993667, near a 13-place grid.
    let s = 5328187.44 - 5328188.51;
    let coincidence = collect(s, s + 0.99, 8.83);
    assert_eq!(coincidence.len(), 11);
    assert_eq!(coincidence.last(), Some(&8.83));
    // Digits count on the larger endpoint: `next` -0.0006699999999000283 is within 4 ULPs of
    // -0.0006699999999, 10 digits on its own but 13 at `start`.
    assert_eq!(
        collect(577.9065 - 578.03748, 577.9065 - 577.90717, 0.52),
        [-0.13098, -0.00067, 0.12964, 0.25995, 0.39026]
    );
    // -0.0775000000001 has 12 digits; a lone 12th digit is taken as noise.
    let chance_start = collect(712.3829 - 712.4604, -0.0766, -0.0568);
    assert_eq!(chance_start.len(), 24);
    assert_eq!(chance_start.first(), Some(&-0.0775));
    assert_eq!(chance_start.last(), Some(&-0.0568));
    assert_eq!(
        collect(3281.967 - 3282.065, 3281.967 - 3282.062, -0.095),
        [-0.098, -0.095]
    );
    assert_eq!(
        collect(422.142716 - 422.13321, 422.142719 - 422.13321, 0.009509),
        [0.009506, 0.009509]
    );
    // Both endpoints typed with the same 12-digit tail keep it.
    let paired = collect(8.40000000001, 8.41000000001, 8.69000000001);
    assert_eq!(paired.len(), 30);
    assert_eq!(paired.get(1), Some(&8.41000000001));
    assert_eq!(paired.last(), Some(&8.69000000001));

    let mut sum = 0.0_f64;
    for _ in 0..100 {
        sum += 0.1;
    }
    assert_eq!(
        collect(sum, 10.1, 10.5),
        [10.0, 10.1, 10.2, 10.3, 10.4, 10.5]
    );
}

/// Jumping ahead gives the same item, and leaves the iterator in the same place, as counting.
#[rstest]
#[case("1..5")]
#[case("1..<5")]
#[case("0..2..9")]
#[case("-3..2..4")]
#[case("5..1")]
#[case("9223372036854775805..")]
#[case("0..4611686018427387904..")]
#[case("1.0..5.0")]
#[case("0.0..0.1..0.5")]
#[case("0.0..0.5..<2.0")]
fn nth_matches_counting(#[case] range: &str) -> Result {
    let range: Range = range.parse().expect("valid range");
    for n in 0..8 {
        let mut jumped = range.into_range_iter(Span::test_data(), Signals::empty());
        let mut counted = range.into_range_iter(Span::test_data(), Signals::empty());
        for _ in 0..n {
            counted.next();
        }
        assert_eq!(jumped.nth(n), counted.next(), "item {n} of {range}");
        assert_eq!(jumped.next(), counted.next(), "item after {n} of {range}");
    }
    let mut iter = range.into_range_iter(Span::test_data(), Signals::empty());
    assert_eq!(iter.nth(usize::MAX), None);
    assert_eq!(iter.next(), None);
    Ok(())
}
