use nu_protocol::{
    Config, DurationMaxUnit, Record, Span, Value,
    engine::{EngineState, Stack},
    record,
};
use nu_test_support::prelude::{Result, TestResultExt, test};
use rstest::rstest;
use std::cmp::Ordering;

#[rstest]
#[case("0 ** (2 ** 32)", 0)]
#[case("1 ** (2 ** 32)", 1)]
#[case("(-1) ** (2 ** 32)", 1)]
#[case("(-1) ** (2 ** 32 + 1)", -1)]
fn integer_power_with_large_exponent(#[case] input: &str, #[case] expected: i64) -> Result {
    test().run(input).expect_value_eq(expected)
}

#[test]
fn integer_power_with_large_exponent_overflows() -> Result {
    test()
        .run("2 ** (2 ** 32)")
        .expect_error_code_eq("nu::shell::operator_overflow")
}

#[test]
fn test_comparison_nothing() {
    let values = vec![
        Value::test_int(1),
        Value::test_string("string"),
        Value::test_float(1.0),
    ];

    let nothing = Value::nothing(Span::test_data());

    for value in values {
        assert!(matches!(
            value.eq(Span::test_data(), &nothing, Span::test_data()),
            Ok(Value::Bool { val: false, .. })
        ));

        assert!(matches!(
            value.ne(Span::test_data(), &nothing, Span::test_data()),
            Ok(Value::Bool { val: true, .. })
        ));

        assert!(matches!(
            nothing.eq(Span::test_data(), &value, Span::test_data()),
            Ok(Value::Bool { val: false, .. })
        ));

        assert!(matches!(
            nothing.ne(Span::test_data(), &value, Span::test_data()),
            Ok(Value::Bool { val: true, .. })
        ));
    }
}

#[test]
fn test_float_equality_comparison() {
    let values = vec![
        (
            Value::test_float(0.30000000000000004),
            Value::test_float(0.3),
        ),
        (
            Value::test_float(0.1),
            #[allow(clippy::excessive_precision)]
            Value::test_float(0.10000000000000001),
        ),
        (
            Value::test_float(1.0000000000000002),
            Value::test_float(1.0),
        ),
        (
            Value::test_float(2.220446049250313e-16),
            Value::test_float(0.0),
        ),
        (Value::test_float(1e-16), Value::test_float(0.0)),
        (
            #[allow(clippy::eq_op)]
            Value::test_float((1e16 + 1.0) - 1e16),
            Value::test_float(0.0),
        ),
        (
            Value::test_float(10000000000000000.0),
            Value::test_float(10000000000000002.0),
        ),
        (
            Value::test_float(9007199254740992.0),
            Value::test_float(9007199254740993.0),
        ),
        (
            Value::test_float(4503599627370496.0),
            Value::test_float(4503599627370497.0),
        ),
        (
            Value::test_float(1.7976931348623157e308),
            Value::test_float(1.7976931348623155e308),
        ),
        (
            Value::test_float(1.0),
            Value::test_float(0.9999999999999999),
        ),
        (
            #[allow(clippy::approx_constant)]
            Value::test_float(3.141592653589793),
            Value::test_float(3.1415926535897927),
        ),
    ];

    for value in values {
        assert!(matches!(
            value.0.eq(Span::test_data(), &value.1, Span::test_data()),
            Ok(Value::Bool { val: true, .. })
        ));

        assert!(matches!(
            value.1.eq(Span::test_data(), &value.0, Span::test_data()),
            Ok(Value::Bool { val: true, .. })
        ));
    }
}

/// The equality tolerance scales with the operands, so an infinite operand must skip it.
/// Otherwise `inf == 1` and `inf == -inf` would be true.
#[rstest]
#[case::inf_vs_int(
    Value::test_float(f64::INFINITY),
    Value::test_int(1),
    Ordering::Greater
)]
#[case::inf_vs_float(
    Value::test_float(f64::INFINITY),
    Value::test_float(1.0),
    Ordering::Greater
)]
#[case::neg_inf_vs_zero(
    Value::test_float(f64::NEG_INFINITY),
    Value::test_int(0),
    Ordering::Less
)]
#[case::inf_vs_neg_inf(
    Value::test_float(f64::INFINITY),
    Value::test_float(f64::NEG_INFINITY),
    Ordering::Greater
)]
#[case::inf_vs_inf(
    Value::test_float(f64::INFINITY),
    Value::test_float(f64::INFINITY),
    Ordering::Equal
)]
#[case::max_vs_inf(
    Value::test_float(f64::MAX),
    Value::test_float(f64::INFINITY),
    Ordering::Less
)]
fn test_float_infinity_comparison(
    #[case] lhs: Value,
    #[case] rhs: Value,
    #[case] expected: Ordering,
) {
    assert_eq!(lhs.partial_cmp(&rhs), Some(expected));
    assert_eq!(rhs.partial_cmp(&lhs), Some(expected.reverse()));
}

#[rstest]
#[case("1day * 200000.0")]
#[case("-200000.5 * 1day")]
#[case("4611686018427387904ns * 2.0")]
#[case("6148914691236517206ns * -1.5")]
// Rounding the duration to f64 first puts this overflowing product just below 2^63.
#[case("89547301328687144ns * 103.0")]
#[case("1ns * inf")]
#[case("1day * NaN")]
fn duration_float_mul_overflow(#[case] input: &str) -> Result {
    test()
        .run(input)
        .expect_error_code_eq("nu::shell::operator_overflow")
}

#[rstest]
#[case("9223372036854775807ns * 1.0", i64::MAX)]
#[case("-2.0 * 4611686018427387904ns", i64::MIN)]
// The product is less than a nanosecond below i64::MIN before truncation.
#[case("4611686067019394560ns * -1.9999999789265765", i64::MIN)]
#[case("6148914691236517204ns * 1.5", i64::MAX - 1)]
#[case("3ns * 0.5", 1)]
fn duration_float_mul_in_range(#[case] input: &str, #[case] nanos: i64) -> Result {
    test()
        .run(input)
        .expect_value_eq(Value::test_duration(nanos))
}

#[rstest]
#[case(365 * 24 * 3600 * 1_000_000_000, "52wk 1day")]
#[case( (((((((7 + 2) * 24 + 3) * 60 + 4) * 60) + 5) * 1000 + 6) * 1000 + 7) * 1000 + 8,
"1wk 2day 3hr 4min 5sec 6ms 7µs 8ns")]
fn test_duration_to_string(#[case] in_ns: i64, #[case] expected: &str) {
    let dur = Value::test_duration(in_ns);
    assert_eq!(
        expected,
        dur.to_expanded_string("", &Config::default()),
        "expected != observed"
    );
}

// 365 days = 52wk 1day with default (wk) max unit
const ONE_YEAR_NS: i64 = 365 * 24 * 3600 * 1_000_000_000;
// 1wk 2day 3hr 4min 5sec 6ms 7µs 8ns
const MIXED_DURATION_NS: i64 =
    ((((((7 + 2) * 24 + 3) * 60 + 4) * 60 + 5) * 1000 + 6) * 1000 + 7) * 1000 + 8;

fn config_with_duration_max_unit(format: DurationMaxUnit) -> Config {
    Config {
        duration_max_unit: format,
        ..Default::default()
    }
}

#[rstest]
#[case::day_max(ONE_YEAR_NS, DurationMaxUnit::Day, "365day")]
#[case::hr_max(ONE_YEAR_NS, DurationMaxUnit::Hour, "8760hr")]
#[case::min_max(ONE_YEAR_NS, DurationMaxUnit::Minute, "525600min")]
#[case::sec_max(ONE_YEAR_NS, DurationMaxUnit::Second, "31536000sec")]
#[case::ms_max(3_000_000_000, DurationMaxUnit::Millisecond, "3000ms")]
#[case::mixed_day_max(
    MIXED_DURATION_NS,
    DurationMaxUnit::Day,
    "9day 3hr 4min 5sec 6ms 7µs 8ns"
)]
#[case::mixed_hr_max(
    MIXED_DURATION_NS,
    DurationMaxUnit::Hour,
    "219hr 4min 5sec 6ms 7µs 8ns"
)]
#[case::mixed_min_max(
    MIXED_DURATION_NS,
    DurationMaxUnit::Minute,
    "13144min 5sec 6ms 7µs 8ns"
)]
#[case::mixed_sec_max(MIXED_DURATION_NS, DurationMaxUnit::Second, "788645sec 6ms 7µs 8ns")]
#[case::mixed_ms_max(MIXED_DURATION_NS, DurationMaxUnit::Millisecond, "788645006ms 7µs 8ns")]
#[case::mixed_us_max(MIXED_DURATION_NS, DurationMaxUnit::Microsecond, "788645006007µs 8ns")]
#[case::mixed_ns_max(MIXED_DURATION_NS, DurationMaxUnit::Nanosecond, "788645006007008ns")]
#[case::minimum_duration(
    i64::MIN,
    DurationMaxUnit::Week,
    "-15250wk 1day 23hr 47min 16sec 854ms 775µs 808ns"
)]
#[case::minimum_nanosecond(i64::MIN, DurationMaxUnit::Nanosecond, "-9223372036854775808ns")]
#[case::wk_max_unchanged(ONE_YEAR_NS, DurationMaxUnit::Week, "52wk 1day")]
fn test_duration_max_unit_config(
    #[case] in_ns: i64,
    #[case] max_unit: DurationMaxUnit,
    #[case] expected: &str,
) {
    let dur = Value::test_duration(in_ns);
    let config = config_with_duration_max_unit(max_unit);
    assert_eq!(
        expected,
        dur.to_expanded_string("", &config),
        "duration_max_unit={max_unit:?} for {in_ns}ns"
    );
}

#[test]
fn test_case_insensitive_env_var() {
    let mut engine_state = EngineState::new();
    let stack = Stack::new();

    for (name, value) in std::env::vars() {
        engine_state.add_env_var(name, Value::test_string(value));
    }

    let path_lower = engine_state.get_env_var("path");
    let path_upper = engine_state.get_env_var("PATH");
    let path_mixed = engine_state.get_env_var("PaTh");

    assert_eq!(path_lower, path_upper);
    assert_eq!(path_lower, path_mixed);

    let stack_path_lower = stack.get_env_var(&engine_state, "path");
    let stack_path_upper = stack.get_env_var(&engine_state, "PATH");
    let stack_path_mixed = stack.get_env_var(&engine_state, "PaTh");

    assert_eq!(stack_path_lower, stack_path_upper);
    assert_eq!(stack_path_lower, stack_path_mixed);
}

#[test]
fn test_record_partial_ord_transitivity() {
    let r_empty = Value::test_record(Record::new());
    let r_a1 = Value::test_record(record! { "a" => Value::test_int(1) });
    let r_a2 = Value::test_record(record! { "a" => Value::test_int(2) });
    let r_ab = Value::test_record(record! {
        "a" => Value::test_int(3),
        "b" => Value::test_int(1),
    });
    let r_ab_reordered = Value::test_record(record! {
        "b" => Value::test_int(1),
        "a" => Value::test_int(3),
    });
    let r_ac = Value::test_record(record! {
        "a" => Value::test_int(1),
        "c" => Value::test_int(1),
    });

    assert_eq!(r_ab.partial_cmp(&r_ab_reordered), Some(Ordering::Equal));

    // Strictly ascending order: columns compared lexicographically (including length) before values.
    let ordered = [&r_empty, &r_a1, &r_a2, &r_ab, &r_ac];
    for (i, lhs) in ordered.iter().enumerate() {
        assert_eq!(lhs.partial_cmp(lhs), Some(Ordering::Equal));
        for rhs in &ordered[i + 1..] {
            assert_eq!(lhs.partial_cmp(rhs), Some(Ordering::Less));
            assert_eq!(rhs.partial_cmp(lhs), Some(Ordering::Greater));
        }
    }

    // Sorting repeated records whose column lists form prefixes must not violate total-order
    // invariants in std::slice::sort_by (28 elements in [A, B, C, B] pattern panics in std sort
    // if PartialOrd is non-transitive).
    let mut values: Vec<Value> = (0..7)
        .flat_map(|_| [r_ab.clone(), r_ac.clone(), r_a2.clone(), r_ac.clone()])
        .collect();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

    assert_eq!(values.len(), 28);
    assert!(values[..7].iter().all(|v| v == &r_a2));
    assert!(values[7..14].iter().all(|v| v == &r_ab));
    assert!(values[14..].iter().all(|v| v == &r_ac));

    // Records with identical columns and an incomparable value (NaN) still return None.
    let r_nan = Value::test_record(record! {
        "a" => Value::test_int(1),
        "b" => Value::test_float(f64::NAN),
    });
    let r_num = Value::test_record(record! {
        "a" => Value::test_int(1),
        "b" => Value::test_float(2.0),
    });
    assert_eq!(r_nan.partial_cmp(&r_num), None);
}

#[test]
fn to_parsable_string_escapes_single_quote() {
    let config = Config::default();
    assert_eq!(
        Value::test_string("it's").to_parsable_string(", ", &config),
        r#""it's""#
    );
    let rec = Value::test_record(record! {
        "it's" => Value::test_string("it's"),
        "a1" => Value::test_int(1),
    });
    assert_eq!(
        rec.to_parsable_string(", ", &config),
        r#"{"it's": "it's", a1: 1}"#
    );
}
