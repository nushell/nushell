use nu_protocol::{ByteStream, IntRange, Range, Signals, Span, Value, ast::RangeInclusion};
use std::ops::Bound;

#[test]
pub fn test_simple_positive_slice_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, 5, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello");
}

#[test]
pub fn test_simple_positive_slice_exclusive_streaming() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .with_known_size(None)
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, 5, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello");
}

#[test]
pub fn test_negative_start_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(-5, 11, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "World");
}

#[test]
pub fn test_negative_end_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, -6, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello");
}

#[test]
pub fn test_negative_start_and_end_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(-5, -2, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Wor");
}

#[test]
pub fn test_empty_slice_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(5, 5, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "");
}

#[test]
pub fn test_out_of_bounds_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, 20, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello World");
}

/// A negative end that resolves to a position before the start selects nothing.
#[test]
pub fn test_invalid_range_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(8, -6, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "");
}

#[test]
pub fn test_max_end_exclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(6, i64::MAX, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "World");
}

#[test]
pub fn test_simple_positive_slice_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, 5, RangeInclusion::RightExclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello");
}

#[test]
pub fn test_negative_start_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(-5, 11, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "World");
}

#[test]
pub fn test_negative_end_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, -7, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello");
}

#[test]
pub fn test_negative_start_and_end_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(-5, -1, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "World");
}

#[test]
pub fn test_empty_slice_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(5, 5, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, " ");
}

#[test]
pub fn test_out_of_bounds_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(0, 20, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "Hello World");
}

/// A negative end that resolves to a position before the start selects nothing.
#[test]
pub fn test_invalid_range_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(8, -6, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "");
}

#[test]
pub fn test_max_end_inclusive() {
    let data = b"Hello World".to_vec();
    let stream = ByteStream::read_binary(data, Span::test_data(), Signals::empty());
    let sliced = stream
        .slice(
            Span::test_data(),
            Span::test_data(),
            create_range(6, i64::MAX, RangeInclusion::Inclusive),
        )
        .unwrap();
    let result = sliced.into_bytes().unwrap();
    let result = String::from_utf8(result).unwrap();
    assert_eq!(result, "World");
}

/// `range` sliced out of "Hello World", read as a string, with the stream's size known or not.
fn slice_hello_world(range: &str, known_size: bool) -> String {
    let Ok(nu_protocol::Range::IntRange(range)) = range.parse() else {
        panic!("{range} is not an int range");
    };
    let stream =
        ByteStream::read_binary(b"Hello World".to_vec(), Span::test_data(), Signals::empty());
    let stream = if known_size {
        stream
    } else {
        stream.with_known_size(None)
    };
    let sliced = stream
        .slice(Span::test_data(), Span::test_data(), range)
        .unwrap();
    String::from_utf8(sliced.into_bytes().unwrap()).unwrap()
}

#[rstest::rstest]
#[case::stepped("0..2..10", "HloWrd")]
#[case::stepped_from_middle("1..4..", "eood")]
fn test_stepped_slice(
    #[case] range: &str,
    #[case] expected: &str,
    #[values(true, false)] known_size: bool,
) {
    assert_eq!(slice_hello_world(range, known_size), expected);
}

/// A negative end counts back from the end, so it needs a stream whose size is known.
#[rstest::rstest]
#[case::stepped_to_a_negative_end("0..3..-1", "HlWl")]
#[case::stepped_from_the_end("-11..-9..-2", "HloWr")]
fn test_stepped_slice_with_negative_end(#[case] range: &str, #[case] expected: &str) {
    assert_eq!(slice_hello_world(range, true), expected);
}

#[test]
fn test_stepped_slice_streams() {
    // An endless stream of bytes 0, 1, 2, ..., 255, 0, 1, ...
    let mut next = 0u8;
    let endless = ByteStream::from_fn(
        Span::test_data(),
        Signals::empty(),
        nu_protocol::ByteStreamType::Binary,
        move |buf| {
            buf.extend((0..100).map(|_| {
                let byte = next;
                next = next.wrapping_add(1);
                byte
            }));
            Ok(true)
        },
    );
    let Ok(nu_protocol::Range::IntRange(range)) = "3..10..".parse() else {
        panic!("not an int range");
    };
    let sliced = endless
        .slice(Span::test_data(), Span::test_data(), range)
        .unwrap();
    // 2000 stepped bytes read 14,000 from the stream, more than one chunk of the slice's reader.
    let mut first = vec![0u8; 2000];
    std::io::Read::read_exact(&mut sliced.reader().unwrap(), &mut first).unwrap();
    let expected: Vec<u8> = (0..2000u32).map(|k| ((3 + 7 * k) % 256) as u8).collect();
    assert_eq!(first, expected);
}

/// A stepped slice reads its input a chunk at a time, so check slices that span many chunks.
#[rstest::rstest]
#[case::forward(0, 3, Bound::Unbounded)]
#[case::forward_to_an_end(5, 7, Bound::Included(19_990))]
#[case::to_a_negative_end(3, 5, Bound::Included(-2))]
#[case::forward_from_the_end(-19_000, 11, Bound::Included(-2))]
fn test_stepped_slice_across_chunks(
    #[case] start: i64,
    #[case] step: i64,
    #[case] end: Bound<i64>,
) {
    let Range::IntRange(range) = Range::new_int(start, start + step, end) else {
        panic!("not an int range");
    };
    check_slice(range, (0..20_000u32).map(|i| (i % 251) as u8).collect());
}

/// A stream slice takes the bytes `IntRange::slice_window` selects from a value of the same
/// bytes, for ranges of every shape and short inputs, whether the stream's size is known or not.
/// Without a known size, a negative end is an error.
#[test]
fn test_slice_agrees_with_slice_window() {
    let ends: Vec<Bound<i64>> = (-7..=7)
        .flat_map(|end| [Bound::Included(end), Bound::Excluded(end)])
        .chain([Bound::Unbounded])
        .collect();
    for start in -7..=7 {
        for step in [1, 2, 3] {
            for &end in &ends {
                let Range::IntRange(range) = Range::new_int(start, start + step, end) else {
                    panic!("not an int range");
                };
                for len in 0..=6u8 {
                    check_slice(range, (0..len).collect());
                }
            }
        }
    }
}

fn check_slice(range: IntRange, data: Vec<u8>) {
    let expected: Vec<u8> = range
        .slice_window(data.len())
        .select(data.clone())
        .collect();
    for known_size in [true, false] {
        let stream = ByteStream::read_binary(data.clone(), Span::test_data(), Signals::empty());
        let stream = if known_size {
            stream
        } else {
            stream.with_known_size(None)
        };
        let sliced = stream.slice(Span::test_data(), Span::test_data(), range);
        let case = format!("{range:?} on {} bytes, known size {known_size}", data.len());
        if !known_size && range.is_relative() {
            assert!(sliced.is_err(), "{case}");
        } else {
            let bytes = sliced.and_then(|stream| stream.into_bytes()).unwrap();
            assert_eq!(bytes, expected, "{case}");
        }
    }
}

fn create_range(start: i64, end: i64, inclusion: RangeInclusion) -> IntRange {
    IntRange::new(
        Value::int(start, Span::test_data()),
        Value::nothing(Span::test_data()),
        Value::int(end, Span::test_data()),
        inclusion,
        Span::test_data(),
    )
    .unwrap()
}
