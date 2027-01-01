use std::{collections::HashMap, fmt::Debug, path::PathBuf, sync::LazyLock};

use nu_protocol::DateTime;
use nu_test_support::prelude::*;
use pretty_assertions::assert_eq;
use rstest::{Context, rstest};

static GENERATE: LazyLock<PathBuf> =
    LazyLock::new(|| FIXTURES.join("formats").join("msgpack").join("generate.nu"));

fn msgpack_test<T: FromValue>(playground: Playground, fixture_name: impl AsRef<str>) -> Result<T> {
    msgpack_test_with_opts(playground, fixture_name, "")
}

fn msgpack_test_with_opts<T: FromValue>(
    playground: Playground,
    fixture_name: impl AsRef<str>,
    opts: impl AsRef<str>,
) -> Result<T> {
    let fixture_name = fixture_name.as_ref().replace('_', "-");
    let opts = opts.as_ref();

    let mut tester = test().cwd(playground.path());

    let generate = format!("use {}; generate main {fixture_name}", GENERATE.display());
    let _: Value = tester
        .run(generate)
        .expect("could not generate msgpack fixture");

    let open = format!("open {fixture_name}.msgpack --raw | from msgpack {opts}");
    tester.run(open)
}

#[rstest]
#[nu_test_support::test]
fn sample(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let values: Vec<Value> = msgpack_test(playground, ctx.name)?;
    let mut values = values.into_iter();
    let values = &mut values;

    fn assert_next<T: FromValue + Debug + PartialEq>(
        values: &mut impl Iterator<Item = Value>,
        comparison: T,
    ) -> Result {
        let expect_msg = format!("expected next value to compare against {comparison:?}");
        let value = T::from_value(values.next().expect(&expect_msg))?;
        assert_eq!(value, comparison);
        Ok(())
    }

    assert_next(values, ())?;
    assert_next(values, false)?;
    assert_next(values, true)?;
    assert_next(values, 17i8)?;
    assert_next(values, -2i8)?;
    assert_next(values, 34u16)?; // FromValue is not implemented for u8
    assert_next(values, 1u16)?;
    assert_next(values, 1u32)?;
    assert_next(values, 1u64)?;
    assert_next(values, -2i8)?;
    assert_next(values, -2i16)?;
    assert_next(values, -2i32)?;
    assert_next(values, -2i64)?;
    assert_next(values, -1024.125f32)?;
    assert_next(values, -1024.125f64)?;
    assert_next(values, String::from(""))?;
    assert_next(values, String::from("foo"))?;
    assert_next(values, String::from("hello"))?;
    assert_next(values, String::from("nushell"))?;
    assert_next(values, String::from("love you"))?;
    assert_next(values, Vec::<u8>::from_iter([0xf0, 0xff, 0x00]))?;
    assert_next(values, Vec::<u8>::from_iter([0xde, 0xad, 0xbe, 0xef]))?;
    assert_next(values, Vec::<u8>::from_iter([0xc0, 0xff, 0xee, 0xff, 0xee]))?;
    assert_next(values, (true, -2))?;
    assert_next(values, (34, 1, ()))?;
    assert_next(values, (-1024.125, String::from("foo")))?;
    assert_next(
        values,
        HashMap::from_iter([
            (String::from("foo"), Value::test_int(-2)),
            (String::from("bar"), Value::test_string("hello")),
        ]),
    )?;
    assert_next(
        values,
        HashMap::from_iter([(String::from("hello"), Value::test_bool(true))]),
    )?;
    assert_next(
        values,
        HashMap::from_iter([
            (String::from("nushell"), String::from("rocks")),
            (String::from("foo"), String::from("bar")),
            (String::from("hello"), String::from("world")),
        ]),
    )?;
    assert_next(
        values,
        DateTime::parse_rfc3339("1970-01-01T00:00:01+00:00").expect("valid datetime format"),
    )?;
    assert_next(
        values,
        DateTime::parse_rfc3339("1970-01-01T00:00:01.100+00:00").expect("valid datetime format"),
    )?;
    assert_next(
        values,
        DateTime::parse_rfc3339("1970-01-01T00:00:01.100+00:00").expect("valid datetime format"),
    )?;
    assert!(values.next().is_none());

    Ok(())
}

#[test]
fn sample_roundtrip() -> Result {
    let path_to_sample_nuon = FIXTURES.join("formats").join("msgpack").join("sample.nuon");

    let sample_nuon =
        std::fs::read_to_string(&path_to_sample_nuon).expect("failed to open sample.nuon");

    let sample_value =
        nuon::from_nuon(&sample_nuon, None).expect("failed to deserialize sample.nuon");

    let outcome: Value = test().run_with_data("to msgpack | from msgpack", sample_value.clone())?;
    assert_eq!(sample_value, outcome);
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn objects(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let value: (HashMap<String, String>, String) =
        msgpack_test_with_opts(playground, ctx.name, "--objects")?;
    assert_eq!(value.0["nushell"], "rocks");
    assert_eq!(value.0.len(), 1);
    assert_eq!(value.1, "seriously");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn max_depth(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let msg = shell_error.generic_msg()?;
    assert_contains("exceeded depth limit", msg);
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn non_utf8(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    assert!(matches!(shell_error, ShellError::NonUtf8Custom { .. }));
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn empty(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let msg = shell_error.generic_msg()?;
    assert_eq!(msg, "failed to fill whole buffer");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn eof(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let msg = shell_error.generic_msg()?;
    assert_eq!(msg, "failed to fill whole buffer");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn after_eof(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let error = shell_error.generic_error()?;
    assert_eq!(error, "Additional data after end of MessagePack object");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn reserved(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let msg = shell_error.generic_msg()?;
    assert_contains("Reserved", msg);
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn u64_too_large(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let error = shell_error.generic_error()?;
    assert_eq!(error, "MessagePack integer too big for Nushell");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn non_string_map_key(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let msg = shell_error.generic_msg()?;
    assert_contains("string key", msg);
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn timestamp_wrong_length(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let error = shell_error.generic_error()?;
    assert_eq!(error, "Unknown MessagePack extension");
    Ok(())
}

#[rstest]
#[nu_test_support::test]
fn other_extension_type(#[context] ctx: Context, #[ignore] playground: Playground) -> Result {
    let shell_error = msgpack_test(playground, ctx.name).expect_error()?;
    let error = shell_error.generic_error()?;
    assert_eq!(error, "Unknown MessagePack extension");
    Ok(())
}

#[test]
fn const_to_and_from_msgpack() -> Result {
    test()
        .run("const bin = {a: 1, b: [2, 3]} | to msgpack; const data = $bin | from msgpack; $data.b.1")
        .expect_value_eq(3)?;

    test()
        .run("const vals = 0x[0102] | from msgpack --objects; $vals")
        .expect_value_eq([1, 2])
}

#[test]
fn const_to_msgpack_serializes_closure_source() -> Result {
    test()
        .run("const bin = attr structured [-x] { from json } | to msgpack --serialize; $bin | from msgpack | get decode")
        .expect_value_eq("{ from json }")
}

#[rstest]
#[case::truncated_msgpack("const x = 0x[81] | from msgpack; 'unused'")]
#[case::unserialized_closure("const x = attr structured [-x] { from json } | to msgpack; 'unused'")]
fn const_msgpack_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}

#[rstest]
#[case::timestamp_32_last_second("2106-02-07T06:28:15Z", "D6FFFFFFFFFF")]
#[case::timestamp_64_nanos("1970-01-01T00:00:00.000000001Z", "D7FF0000000400000000")]
#[case::timestamp_64_last_second("2514-05-30T01:53:03.000000001Z", "D7FF00000007FFFFFFFF")]
#[case::timestamp_96_after_64("2514-05-30T01:53:04Z", "C70CFF000000000000000400000000")]
#[case::timestamp_96_negative("1969-12-31T23:59:59Z", "C70CFF00000000FFFFFFFFFFFFFFFF")]
fn to_msgpack_uses_the_smallest_timestamp(#[case] date: &str, #[case] hex: &str) -> Result {
    test()
        .run(format!("{date} | to msgpack | encode hex"))
        .expect_value_eq(hex)
}

// At second 59 the date constructor would otherwise treat excess nanos as a leap second.
#[rstest]
#[case::one_billion("D7FFEE6B28000000003B")]
#[case::all_nanos_bits_set("D7FFFFFFFFFC0000003B")]
fn msgpack_timestamp_64_rejects_invalid_nanos(#[case] hex: &str) -> Result {
    let error = test()
        .run(format!("0x[{hex}] | from msgpack"))
        .expect_error()?;
    assert_eq!(error.generic_error()?, "Invalid MessagePack timestamp");
    Ok(())
}

#[rstest]
#[case::timestamp_64("D7FFEE6B27FC0000003B")]
#[case::timestamp_96("C70CFF3B9AC9FF000000000000003B")]
fn msgpack_timestamp_nanos_accept_last_nanosecond(#[case] hex: &str) -> Result {
    test()
        .run(format!("0x[{hex}] | from msgpack | into int"))
        .expect_value_eq(59_999_999_999_i64)
}
