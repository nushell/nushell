use nu_parser::*;
use nu_protocol::{
    DeclId, FilesizeUnit, ParseError, ParseWarning, Signature, Span, SyntaxShape, Type, Unit,
    Value,
    ast::{
        Argument, Expr, Expression, ExternalArgument, Math, Operator, PathMember,
        PipelineRedirection, Range, RedirectionSource, RedirectionTarget, Traverse,
    },
    engine::{Command, EngineState, Stack, StateWorkingSet},
};
use rstest::rstest;
use std::{
    ops::ControlFlow,
    sync::{Arc, atomic::Ordering},
};

use mock::{
    Alias, AttrEcho, Const, CountsSignatures, Def, Extern, IfMocked, Let, LsCustom, LsTest,
    MatchMocked, Mut, ToCustom, TryMocked, Where,
};

fn test_int(
    test_tag: &str,     // name of sub-test
    test: &[u8],        // input expression
    expected_val: Expr, // (usually Expr::{Int,String, Float}, not ::BinOp...
    expected_err: Option<&str>,
) // substring in error text
{
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, test, true);

    let err = working_set.parse_errors.first();

    if let Some(err_pat) = expected_err {
        if let Some(parse_err) = err {
            let act_err = format!("{parse_err:?}");
            assert!(
                act_err.contains(err_pat),
                "{test_tag}: expected err to contain {err_pat}, but actual error was {act_err}"
            );
        } else {
            assert!(
                err.is_some(),
                "{test_tag}: expected err containing {err_pat}, but no error returned"
            );
        }
    } else {
        assert!(err.is_none(), "{test_tag}: unexpected error {err:#?}");
        assert_eq!(block.len(), 1, "{test_tag}: result block length > 1");
        let pipeline = &block.pipelines[0];
        assert_eq!(
            pipeline.len(),
            1,
            "{test_tag}: got multiple result expressions, expected 1"
        );
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        compare_rhs_binary_op(test_tag, &expected_val, &element.expr.expr);
    }
}

fn compare_rhs_binary_op(
    test_tag: &str,
    expected: &Expr, // the rhs expr we hope to see (::Int, ::Float, not ::B)
    observed: &Expr, // the Expr actually provided: can be ::Int, ::Float, ::String,
                     // or ::BinOp (in which case rhs is checked), or ::Call (in which case cmd is checked)
) {
    match observed {
        Expr::Int(..) | Expr::Float(..) | Expr::String(..) => {
            assert_eq!(
                expected, observed,
                "{test_tag}: Expected: {expected:#?}, observed {observed:#?}"
            );
        }
        Expr::BinaryOp(_, _, e) => {
            let observed_expr = &e.expr;
            // can't pattern match Box<Foo>, but can match the box, then deref in separate statement.
            assert_eq!(
                expected, observed_expr,
                "{test_tag}: Expected: {expected:#?}, observed: {observed:#?}"
            )
        }
        Expr::ExternalCall(e, _) => {
            let observed_expr = &e.expr;
            assert_eq!(
                expected, observed_expr,
                "{test_tag}: Expected: {expected:#?}, observed: {observed_expr:#?}"
            )
        }
        _ => {
            panic!("{test_tag}: Unexpected Expr:: variant returned, observed {observed:#?}");
        }
    }
}

#[test]
pub fn multi_test_parse_int() {
    struct Test<'a>(&'a str, &'a [u8], Expr, Option<&'a str>);

    // use test expression of form '0 + x' to force parse() to parse x as numeric.
    // if expression were just 'x', parse() would try other items that would mask the error we're looking for.
    let tests = vec![
        Test("binary literal int", b"0 + 0b0", Expr::Int(0), None),
        Test(
            "binary literal invalid digits",
            b"0 + 0b2",
            Expr::Int(0),
            Some("invalid digits for radix 2"),
        ),
        Test("octal literal int", b"0 + 0o1", Expr::Int(1), None),
        Test(
            "octal literal int invalid digits",
            b"0 + 0o8",
            Expr::Int(0),
            Some("invalid digits for radix 8"),
        ),
        Test(
            "octal literal int truncated",
            b"0 + 0o",
            Expr::Int(0),
            Some("invalid digits for radix 8"),
        ),
        Test("hex literal int", b"0 + 0x2", Expr::Int(2), None),
        Test(
            "hex literal int invalid digits",
            b"0 + 0x0aq",
            Expr::Int(0),
            Some("invalid digits for radix 16"),
        ),
        Test(
            "hex literal with 'e' not mistaken for float",
            b"0 + 0x00e0",
            Expr::Int(0xe0),
            None,
        ),
        // decimal (rad10) literal is anything that starts with
        // optional sign then a digit.
        Test("rad10 literal int", b"0 + 42", Expr::Int(42), None),
        Test(
            "rad10 with leading + sign",
            b"0 + -42",
            Expr::Int(-42),
            None,
        ),
        Test("rad10 with leading - sign", b"0 + +42", Expr::Int(42), None),
        Test(
            "flag char is not (invalid) int",
            b"-x",
            Expr::GlobPattern("-x".into(), false),
            None,
        ),
        Test(
            "keyword parameter is not (invalid) int",
            b"--exact",
            Expr::GlobPattern("--exact".into(), false),
            None,
        ),
        Test(
            "ranges or relative paths not confused for int",
            b"./a/b",
            Expr::GlobPattern("./a/b".into(), false),
            None,
        ),
        Test(
            "semver data not confused for int",
            b"'1.0.1'",
            Expr::String("1.0.1".into()),
            None,
        ),
    ];

    for test in tests {
        test_int(test.0, test.1, test.2, test.3);
    }
}

#[ignore]
#[test]
pub fn multi_test_parse_number() {
    struct Test<'a>(&'a str, &'a [u8], Expr, Option<&'a str>);

    // use test expression of form '0 + x' to force parse() to parse x as numeric.
    // if expression were just 'x', parse() would try other items that would mask the error we're looking for.
    let tests = vec![
        Test("float decimal", b"0 + 43.5", Expr::Float(43.5), None),
        //Test("float with leading + sign", b"0 + +41.7", Expr::Float(-41.7), None),
        Test(
            "float with leading - sign",
            b"0 + -41.7",
            Expr::Float(-41.7),
            None,
        ),
        Test(
            "float scientific notation",
            b"0 + 3e10",
            Expr::Float(3.00e10),
            None,
        ),
        Test(
            "float decimal literal invalid digits",
            b"0 + .3foo",
            Expr::Int(0),
            Some("invalid digits"),
        ),
        Test(
            "float scientific notation literal invalid digits",
            b"0 + 3e0faa",
            Expr::Int(0),
            Some("invalid digits"),
        ),
        Test(
            // odd that error is unsupportedOperation, but it does fail.
            "decimal literal int 2 leading signs",
            b"0 + --9",
            Expr::Int(0),
            Some("UnsupportedOperation"),
        ),
        //Test(
        //    ".<string> should not be taken as float",
        //    b"abc + .foo",
        //    Expr::String("..".into()),
        //    None,
        //),
    ];

    for test in tests {
        test_int(test.0, test.1, test.2, test.3);
    }
}

#[ignore]
#[test]
fn test_parse_any() {
    let test = b"1..10";
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, test, true);

    match (block, working_set.parse_errors.first()) {
        (_, Some(e)) => {
            println!("test: {test:?}, error: {e:#?}");
        }
        (b, None) => {
            println!("test: {test:?}, parse: {b:#?}");
        }
    }
}

#[test]
pub fn parse_int() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"3", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Int(3));
}

#[test]
pub fn parse_int_with_underscores() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"420_69_2023", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Int(420692023));
}

#[rstest]
#[case("1", "sec", FlatShape::Int)]
#[case("1_000", "kB", FlatShape::Int)]
#[case("1", "EB", FlatShape::Int)]
#[case("1.", "sec", FlatShape::Float)]
#[case(".1", "sec", FlatShape::Float)]
#[case("1.", "MB", FlatShape::Float)]
#[case(".1", "KiB", FlatShape::Float)]
#[case("-1.25", "MiB", FlatShape::Float)]
#[case("1e2", "ms", FlatShape::Float)]
#[case("1E-1", "MB", FlatShape::Float)]
fn flatten_number_with_unit(#[case] number: &str, #[case] unit: &str, #[case] expected: FlatShape) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let source = format!("{number}{unit}");
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(working_set.parse_errors.is_empty());

    let shapes: Vec<_> = flatten_block(&working_set, &block)
        .into_iter()
        .map(|(span, shape)| (working_set.get_span_contents(span), shape))
        .collect();
    assert_eq!(
        shapes,
        [
            (number.as_bytes(), expected),
            (unit.as_bytes(), FlatShape::String)
        ]
    );
}

#[test]
pub fn parse_filesize() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"95307.27MiB", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    let Expr::ValueWithUnit(value) = &element.expr.expr else {
        panic!("should be a ValueWithUnit");
    };

    assert_eq!(value.expr.expr, Expr::Int(99_936_915_947));
    assert_eq!(value.unit.item, Unit::Filesize(FilesizeUnit::B));
}

// Whole-number literals must convert exactly (see issue #10612). Both types are
// backed by an `i64`, but the literal used to go through an `f64`, which
// silently rounded large values (e.g. `6504534684301572998b` became
// `6504534684301573120`). `KB`, `MB`, `us` and `min` go through the unit
// conversion multiply.
#[rstest]
#[case(
    b"6504534684301572998b",
    6504534684301572998,
    Unit::Filesize(FilesizeUnit::B)
)]
#[case(b"-6504534684301572998b", -6504534684301572998, Unit::Filesize(FilesizeUnit::B))]
#[case(
    b"9007199254740993KB",
    9007199254740993000,
    Unit::Filesize(FilesizeUnit::B)
)]
#[case(
    b"9007199254741MB",
    9_007_199_254_741_000_000,
    Unit::Filesize(FilesizeUnit::B)
)]
#[case(b"8191PiB", 8191 * 1024_i64.pow(5), Unit::Filesize(FilesizeUnit::B))]
#[case(b"6504534684301572998ns", 6504534684301572998, Unit::Nanosecond)]
#[case(b"9007199254740993us", 9007199254740993000, Unit::Nanosecond)]
#[case(b"-153722867min", -153722867 * 60_000_000_000, Unit::Nanosecond)]
fn parse_unit_integer_is_exact(#[case] input: &[u8], #[case] expected: i64, #[case] unit: Unit) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, input, true);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    let element = &block.pipelines[0].elements[0];
    let Expr::ValueWithUnit(value) = &element.expr.expr else {
        panic!("should be a ValueWithUnit");
    };

    assert_eq!(value.expr.expr, Expr::Int(expected));
    assert_eq!(value.unit.item, unit);
}

#[test]
pub fn parse_non_utf8_fails() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    // Panic when parsing units was triggered by non-UTF8 characters
    // due to bad handling via `String::from_utf8_lossy`
    //
    // See https://github.com/nushell/nushell/pull/16355
    let _block = parse(&mut working_set, None, b"0\xffB", true);

    // Asserting on the exact error doesn't make as much sense as
    assert!(!working_set.parse_errors.is_empty());
}

#[test]
pub fn parse_cell_path() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_variable(
        "foo".to_string().into_bytes(),
        Span::test_data(),
        nu_protocol::Type::record(),
        false,
    );

    let block = parse(&mut working_set, None, b"$foo.bar.baz", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    if let Expr::FullCellPath(b) = &element.expr.expr {
        assert!(matches!(b.head.expr, Expr::Var(_)));
        if let [a, b] = &b.tail[..] {
            if let PathMember::String { val, optional, .. } = a {
                assert_eq!(val, "bar");
                assert_eq!(optional, &false);
            } else {
                panic!("wrong type")
            }

            if let PathMember::String { val, optional, .. } = b {
                assert_eq!(val, "baz");
                assert_eq!(optional, &false);
            } else {
                panic!("wrong type")
            }
        } else {
            panic!("cell path tail is unexpected")
        }
    } else {
        panic!("Not a cell path");
    }
}

#[test]
pub fn parse_cell_path_optional() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_variable(
        "foo".to_string().into_bytes(),
        Span::test_data(),
        nu_protocol::Type::record(),
        false,
    );

    let block = parse(&mut working_set, None, b"$foo.bar?.baz", true);

    assert!(working_set.parse_errors.is_empty());

    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    if let Expr::FullCellPath(b) = &element.expr.expr {
        assert!(matches!(b.head.expr, Expr::Var(_)));
        if let [a, b] = &b.tail[..] {
            if let PathMember::String { val, optional, .. } = a {
                assert_eq!(val, "bar");
                assert_eq!(optional, &true);
            } else {
                panic!("wrong type")
            }

            if let PathMember::String { val, optional, .. } = b {
                assert_eq!(val, "baz");
                assert_eq!(optional, &false);
            } else {
                panic!("wrong type")
            }
        } else {
            panic!("cell path tail is unexpected")
        }
    } else {
        panic!("Not a cell path");
    }
}

#[test]
pub fn parse_binary_with_hex_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0x[13]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0x13]));
}

#[test]
pub fn parse_binary_with_incomplete_hex_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0x[3]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0x03]));
}

#[test]
pub fn parse_binary_with_binary_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0b[1010 1000]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0b10101000]));
}

#[test]
pub fn parse_binary_with_incomplete_binary_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0b[10]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0b00000010]));
}

#[test]
pub fn parse_binary_with_octal_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0o[250]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0o250]));
}

#[test]
pub fn parse_binary_with_incomplete_octal_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0o[2]", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert_eq!(element.expr.expr, Expr::Binary(vec![0o2]));
}

#[test]
pub fn parse_binary_with_invalid_octal_format() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"0o[90]", true);

    assert_eq!(working_set.parse_errors.len(), 1);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::InvalidBinaryString(_, _))
    ));
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert!(!matches!(element.expr.expr, Expr::Binary(_)));
}

#[test]
pub fn parse_binary_with_multi_byte_char() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    // found using fuzzing, Rust can panic if you slice into this string
    let contents = b"0x[\xEF\xBF\xBD]";
    let block = parse(&mut working_set, None, contents, true);

    assert_eq!(working_set.parse_errors.len(), 1);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::InvalidBinaryString(_, _))
    ));
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert!(!matches!(element.expr.expr, Expr::Binary(_)))
}

#[test]
pub fn parse_call() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());

    let block = parse(&mut working_set, None, b"foo", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);

    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    if let Expr::Call(call) = &element.expr.expr {
        assert_eq!(call.decl_id, DeclId::new(0));
    }
}

#[test]
pub fn parse_call_missing_flag_arg() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").named("jazz", SyntaxShape::Int, "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());

    parse(&mut working_set, None, b"foo --jazz", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::MissingFlagParam(..))
    ));
}

#[test]
pub fn parse_call_missing_short_flag_arg() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());

    parse(&mut working_set, None, b"foo -j", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::MissingFlagParam(..))
    ));
}

#[test]
pub fn parse_call_short_flag_batch_arg_allowed() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo")
        .named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'))
        .switch("--math", "Math!!.", Some('m'));
    working_set.add_decl(sig.predeclare());

    let block = parse(&mut working_set, None, b"foo -mj 10", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    if let Expr::Call(call) = &element.expr.expr {
        assert_eq!(call.decl_id, DeclId::new(0));
        assert_eq!(call.arguments.len(), 2);
        matches!(call.arguments[0], Argument::Named((_, None, None)));
        matches!(call.arguments[1], Argument::Named((_, None, Some(_))));
    }
}

#[test]
pub fn parse_call_short_flag_batch_arg_disallowed() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo")
        .named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'))
        .switch("--math", "Math!!.", Some('m'));
    working_set.add_decl(sig.predeclare());

    parse(&mut working_set, None, b"foo -jm 10", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::OnlyLastFlagInBatchCanTakeArg(..))
    ));
}

#[test]
pub fn parse_call_short_flag_batch_disallow_multiple_args() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo")
        .named("--math", SyntaxShape::Int, "Math!!.", Some('m'))
        .named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());

    parse(&mut working_set, None, b"foo -mj 10 20", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::OnlyLastFlagInBatchCanTakeArg(..))
    ));
}

/// A flag written with more than one byte doesn't move where the batch ends: `-j` isn't last.
#[test]
pub fn parse_call_short_flag_batch_arg_disallowed_after_a_multibyte_flag() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo")
        .switch("--eh", "Eh.", Some('é'))
        .named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'))
        .switch("--math", "Math!!.", Some('m'));
    working_set.add_decl(sig.predeclare());

    parse(&mut working_set, None, "foo -éjm 10".as_bytes(), true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::OnlyLastFlagInBatchCanTakeArg(..))
    ));
}

/// Parses `code` against `foo [--math(-m) --xylophone(-x) --yodel(-y) --jazz(-j): int]`
/// and returns the text each flag's name span covers, from the parsed call and from
/// `flatten_block` (what `ast --flatten` and editors see), plus the parse errors.
fn short_flag_spans(code: &[u8]) -> (Vec<String>, Vec<String>, Vec<(ParseError, String)>) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo")
        .switch("--math", "Math!!.", Some('m'))
        .switch("--xylophone", "Xylophone!!.", Some('x'))
        .switch("--yodel", "Yodel!!.", Some('y'))
        .named("--jazz", SyntaxShape::Int, "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());

    let block = parse(&mut working_set, None, code, true);
    let contents =
        |span: Span| String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned();

    let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let named = call
        .named_iter()
        .map(|(long, _, _)| contents(long.span))
        .collect();
    let flat = flatten_block(&working_set, &block)
        .into_iter()
        .filter(|(_, shape)| matches!(shape, FlatShape::Flag))
        .map(|(span, _)| contents(span))
        .collect();
    let errors = working_set
        .parse_errors
        .iter()
        .map(|err| (err.clone(), contents(err.span())))
        .collect();
    (named, flat, errors)
}

/// Each flag in a short flag batch gets its own span (#12925): the first one
/// covers the `-` too, the others only their own character. Before, every flag
/// in `-mx` covered all of `-mx`, so `ast --flatten` listed `-mx` twice.
#[rstest]
#[case::single(b"foo -m", &["-m"])]
#[case::batch(b"foo -mx", &["-m", "x"])]
#[case::batch_of_three(b"foo -mxy", &["-m", "x", "y"])]
#[case::batch_ending_with_arg(b"foo -mj 10", &["-m", "j"])]
#[case::separate_flags(b"foo -m -x", &["-m", "-x"])]
fn parse_call_short_flag_spans(#[case] code: &[u8], #[case] expected: &[&str]) {
    let (named, flat, errors) = short_flag_spans(code);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(named, expected);
    assert_eq!(flat, expected);
}

/// A character that isn't a known flag belongs to a neighbouring flag, so the
/// spans of a batch still cover the whole word and completion sees all of it.
#[rstest]
#[case::unknown_last(b"foo -mz", &["-mz"])]
#[case::unknown_first(b"foo -zm", &["-zm"])]
#[case::unknown_in_the_middle(b"foo -mzx", &["-m", "zx"])]
fn parse_call_short_flag_spans_cover_unknown_flags(#[case] code: &[u8], #[case] expected: &[&str]) {
    let (named, flat, errors) = short_flag_spans(code);
    assert!(
        matches!(errors.first(), Some((ParseError::UnknownFlag(..), z)) if z == "z"),
        "{errors:?}"
    );
    assert_eq!(named, expected);
    assert_eq!(flat, expected);
}

/// The missing value of the last flag in a batch is reported at that flag, not at
/// the whole batch.
#[test]
fn parse_call_missing_short_flag_arg_in_batch_points_at_the_flag() {
    let (_, _, errors) = short_flag_spans(b"foo -mj");
    assert!(
        matches!(errors.first(), Some((ParseError::MissingFlagParam(..), j)) if j == "j"),
        "{errors:?}"
    );
}

/// A known external's program reads the rest of `-j8` as the value of `-j`, so the word goes to
/// it as written, and the next word stays an argument of its own. The word is a flag word, so
/// the `int` rest parameter doesn't reject it.
#[rstest]
#[case::value_flag("-Zscript")]
#[case::after_a_switch("-vj8")]
#[case::before_a_switch("-Zv")]
fn extern_forwards_a_short_flag_with_an_attached_value(#[case] word: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let source = format!(
        "extern cmd [-Z: string, --jobs(-j): int, --verbose(-v), ...rest: int]; cmd {word} 1"
    );
    let block = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let [Argument::Unknown(flags), Argument::Positional(next)] = call.arguments.as_slice() else {
        panic!("expected the word and `1`, got {:?}", call.arguments);
    };
    assert!(
        matches!(&flags.expr, Expr::String(s) if s == word),
        "{:?}",
        flags.expr
    );
    assert_eq!(working_set.get_span_contents(next.span), b"1");
}

/// An attached value is checked against the flag's type, as `-j abc` is, even though the word
/// goes to the program as written.
#[test]
fn extern_checks_the_type_of_an_attached_value() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(
        &mut working_set,
        None,
        b"extern cmd [--jobs(-j): int, --verbose(-v), ...rest]; cmd -vjabc",
        false,
    );

    let [err] = working_set.parse_errors.as_slice() else {
        panic!("expected one error, got {:?}", working_set.parse_errors);
    };
    assert_eq!(working_set.get_span_contents(err.span()), b"abc");
}

/// An unknown flag makes `extern --strict` drop the attached value, so the flags before it cover
/// the rest of the word and completion still sees all of it (#12925).
#[test]
fn extern_strict_flag_spans_cover_a_dropped_attached_value() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(
        &mut working_set,
        None,
        b"extern --strict cmd [--jobs(-j): int, --verbose(-v)]; cmd -vzj8",
        false,
    );

    let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let spans: Vec<_> = call
        .named_iter()
        .map(|(long, _, _)| working_set.get_span_contents(long.span))
        .collect();
    assert_eq!(spans, [b"-vzj8"]);
}

/// `-inf` with a value flag `-i` is that flag and its value, as the program reads it, even where
/// a number could go.
#[test]
fn extern_forwards_an_attached_value_that_spells_a_number() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(
        &mut working_set,
        None,
        b"extern cmd [-i: string, n?: number]; cmd -inf",
        false,
    );

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let [Argument::Unknown(word)] = call.arguments.as_slice() else {
        panic!("expected only the word, got {:?}", call.arguments);
    };
    assert_eq!(working_set.get_span_contents(word.span), b"-inf");
}

/// `-1e5` starts with `1`, which isn't a flag, so it stays a number even though `-e` takes a value.
#[test]
fn extern_number_with_a_value_flag_letter_stays_a_number() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(
        &mut working_set,
        None,
        b"extern cmd [-e: string, n: number]; cmd -1e5",
        false,
    );

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let [Argument::Positional(n)] = call.arguments.as_slice() else {
        panic!("expected only `n`, got {:?}", call.arguments);
    };
    assert_eq!(n.expr, Expr::Float(-1e5));
}

/// A value that starts with `$` or `(` reads differently inside the word than on its own, so it
/// isn't checked: `-Z$x` reaches the program as written, and `-Z(1 + 2)` as `-Z3`.
#[rstest]
#[case::variable("-Z$undefined")]
#[case::subexpression("-Z(1 + 2)")]
fn extern_does_not_check_an_attached_value_spelled_with_code(#[case] word: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let source = format!("extern cmd [-Z: string, ...rest]; cmd {word}");
    let block = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
        panic!("expected a call");
    };
    let [Argument::Unknown(arg)] = call.arguments.as_slice() else {
        panic!("expected only the word, got {:?}", call.arguments);
    };
    assert_eq!(working_set.get_span_contents(arg.span), word.as_bytes());
}

#[test]
pub fn parse_call_unknown_shorthand() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").switch("--jazz", "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());
    parse(&mut working_set, None, b"foo -mj", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::UnknownFlag(..))
    ));
}

#[test]
pub fn parse_call_extra_positional() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").switch("--jazz", "Jazz!!.", Some('j'));
    working_set.add_decl(sig.predeclare());
    parse(&mut working_set, None, b"foo -j 100", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::ExtraPositional(..))
    ));
}

#[test]
pub fn parse_call_missing_req_positional() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").required("jazz", SyntaxShape::Int, "Jazz!!.");
    working_set.add_decl(sig.predeclare());
    parse(&mut working_set, None, b"foo", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::MissingPositional(..))
    ));
}

#[test]
pub fn parse_call_missing_req_flag() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let sig = Signature::build("foo").required_named("--jazz", SyntaxShape::Int, "Jazz!!.", None);
    working_set.add_decl(sig.predeclare());
    parse(&mut working_set, None, b"foo", true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::MissingRequiredFlag(..))
    ));
}

#[test]
pub fn parse_attribute_block_check_spans() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = b"
    @foo a 1 2
    @bar b 3 4
    echo baz
    ";
    let block = parse(&mut working_set, None, source, true);

    // There SHOULD be errors here, we're using nonexistent commands
    assert!(!working_set.parse_errors.is_empty());

    assert_eq!(block.len(), 1);

    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());

    let Expr::AttributeBlock(ab) = &element.expr.expr else {
        panic!("Couldn't parse attribute block");
    };

    assert_eq!(
        working_set.get_span_contents(ab.attributes[0].expr.span),
        b"foo a 1 2"
    );
    assert_eq!(
        working_set.get_span_contents(ab.attributes[1].expr.span),
        b"bar b 3 4"
    );
    assert_eq!(working_set.get_span_contents(ab.item.span), b"echo baz");
}

#[test]
pub fn parse_attributes_check_values() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(AttrEcho));

    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = br#"
    @echo "hello world"
    @echo 42
    def foo [] {}
    "#;
    let _ = parse(&mut working_set, None, source, false);

    assert!(working_set.parse_errors.is_empty());

    let decl_id = working_set.find_decl(b"foo").unwrap();
    let cmd = working_set.get_decl(decl_id);
    let attributes = cmd.attributes();

    let (name, val) = &attributes[0];
    assert_eq!(name, "echo");
    assert_eq!(val.as_str(), Ok("hello world"));

    let (name, val) = &attributes[1];
    assert_eq!(name, "echo");
    assert_eq!(val.as_int(), Ok(42));
}

#[test]
pub fn parse_attributes_alias() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));

    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = br#"
    alias "attr test" = attr echo

    @test null
    def foo [] {}
    "#;
    let _ = parse(&mut working_set, None, source, false);

    assert!(working_set.parse_errors.is_empty());

    let decl_id = working_set.find_decl(b"foo").unwrap();
    let cmd = working_set.get_decl(decl_id);
    let attributes = cmd.attributes();

    let (name, val) = &attributes[0];
    assert_eq!(name, "test");
    assert!(val.is_nothing());
}

#[test]
pub fn parse_attributes_external_alias() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));

    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = br#"
    alias "attr test" = ^echo

    @test null
    def foo [] {}
    "#;
    let _ = parse(&mut working_set, None, source, false);

    assert!(!working_set.parse_errors.is_empty());

    let ParseError::ParseTimeEval { report, error, .. } = &working_set.parse_errors[0] else {
        panic!("Expected ParseTimeEval");
    };

    assert!(report.contains("nu::shell::not_a_const_command"));
    assert!(matches!(
        **error,
        nu_protocol::ShellError::NotAConstCommand { .. }
    ));
}

#[rstest]
#[case::double_space("foo  bar")]
#[case::leading_space(" foo")]
#[case::trailing_space("foo ")]
#[case::tab("foo\tbar")]
#[case::hex("0x10")]
#[case::binary("0b101")]
#[case::octal("0o17")]
#[case::digit_separator("1_2")]
#[case::float_digit_separator("1.2_345")]
#[case::hex_digit_separator("0x_10")]
#[case::out_of_range("0x10000000000000000")]
#[case::leading_separator("_1")]
#[case::signed_hex("-0x10")]
#[case::signed_separator("+1_2")]
#[case::filesize_with_separator("1_0kb")]
#[case::duration("1sec")]
#[case::datetime("2020-01-01")]
#[case::range("1..2")]
#[case::head_word_is_a_number("1 2")]
#[case::head_word_is_a_filesize("1kb 2")]
#[case::escaped_number("0x\\u{31}0")]
#[case::binary_literal("0x[FF]")]
#[case::boolean("true")]
pub fn parse_rejects_uncallable_command_names(#[case] name: &str) {
    // https://github.com/nushell/nushell/issues/15539
    // https://github.com/nushell/nushell/issues/16815
    // A call is looked up by its words joined with single spaces, so a name with any other
    // whitespace could never be called. A name that the call site reads as a value is shadowed
    // by that value, so it could never be called either: a number, a filesize, a duration, a
    // datetime and a range all win at the call site.
    let first_error = |source: &str| {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(Def));
        working_set.add_decl(Box::new(Alias));
        working_set.add_decl(Box::new(AttrEcho));
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        working_set.parse_errors.first().cloned()
    };

    // Backticks don't decode escapes, so a backtick name with an escape in it is a bare word.
    let backtick = !name.contains('\\');
    for source in [
        format!("def \"{name}\" [] {{}}"),
        format!("extern \"{name}\" []"),
    ]
    .into_iter()
    .chain(backtick.then(|| format!("def `{name}` [] {{}}")))
    {
        assert!(
            matches!(
                first_error(&source),
                Some(ParseError::CommandDefNotValid(_))
            ),
            "{source:?}"
        );
    }

    for source in [format!("alias \"{name}\" = attr echo")]
        .into_iter()
        .chain(backtick.then(|| format!("alias `{name}` = attr echo")))
    {
        assert!(
            matches!(first_error(&source), Some(ParseError::AliasNotValid(_))),
            "{source:?}"
        );
    }
}

#[rstest]
#[case::hex_without_digits("0xZZ", "0xZZ")]
#[case::binary_without_digits("0b2", "0b2")]
#[case::octal_without_digits("0o18", "0o18")]
#[case::bare_prefix("0x", "0x")]
#[case::value_in_a_later_word("foo 0x10", "foo 0x10")]
#[case::escaped_name("foo\\u{2D}bar", "foo-bar")]
#[case::float_spelling_infinity("infinity", "infinity")]
#[case::float_spelling_inf("INF", "INF")]
#[case::float_spelling_nan("Nan", "Nan")]
#[case::leading_hyphen("-test", "-test")]
#[case::single_hyphen("-", "-")]
#[case::double_hyphen("--flag", "--flag")]
#[case::leading_hyphen_hex_without_digits("-0xZZ", "-0xZZ")]
#[case::leading_hyphen_float_spelling_inf("-INF", "-INF")]
#[case::leading_hyphen_dollar("-$", "-$")]
pub fn parse_accepts_bare_word_names_that_are_not_values(#[case] name: &str, #[case] call: &str) {
    // https://github.com/nushell/nushell/issues/16815
    // These are read as bare words rather than as values, so they name a command that can still
    // be called. The call has to come back as a call to that declaration, not as the value the
    // name looks like.
    // The name is the name as it is written in the definition; the call is the name the
    // declaration is registered under, which for a name written with escapes is the decoded
    // name, because a bare word does not decode escapes.
    let call_of = |source: &str| {
        let mut engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(Def));
        working_set.add_decl(Box::new(Alias));
        working_set.add_decl(Box::new(AttrEcho));

        // The built-in declarations have to be permanent for the `def` keyword to be found,
        // and the declaration itself has to be permanent for the call to find it.
        let _ = engine_state.merge_delta(working_set.render());
        let mut working_set = StateWorkingSet::new(&engine_state);

        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        let _ = engine_state.merge_delta(working_set.render());
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, format!("{call}\n").as_bytes(), true);

        assert!(
            working_set.parse_errors.is_empty(),
            "{name:?}: {:?}",
            working_set.parse_errors
        );

        let decl_id = working_set.find_decl(call.as_bytes());
        let pipeline = block
            .pipelines
            .last()
            .expect("the call should be a pipeline");
        match &pipeline.elements[0].expr.expr {
            Expr::Call(call) => (call.decl_id, decl_id),
            other => panic!("{name:?} should parse as a call, got {other:?}"),
        }
    };

    let (call_decl, decl_id) = call_of(&format!("def \"{name}\" [] {{}}\n"));
    assert_eq!(
        call_decl,
        decl_id.unwrap_or_else(|| panic!("{name:?} should be declared")),
        "{name:?}"
    );

    // An alias is expanded into its body, so the call is to the body rather than to the
    // alias, but it still has to be a call.
    let (_, decl_id) = call_of(&format!("alias \"{name}\" = attr echo hi\n"));
    assert!(decl_id.is_some(), "{name:?} should be declared");
}

#[test]
pub fn parse_accepts_single_spaces_in_command_names() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));

    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = br#"
    def "foo bar" [] {}
    alias "foo bar baz" = attr echo
    "#;
    let _ = parse(&mut working_set, None, source, false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    assert!(working_set.find_decl(b"foo bar").is_some());
    assert!(working_set.find_decl(b"foo bar baz").is_some());
}

#[test]
pub fn parse_aliased_variable_in() {
    // https://github.com/nushell/nushell/issues/13706
    // https://github.com/nushell/nushell/issues/17538
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));

    let source = b"alias e = attr echo ($in)";
    let _ = parse(&mut working_set, None, source, false);
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let source = b"1 | e";
    let _ = parse(&mut working_set, None, source, false);

    assert!(working_set.parse_errors.is_empty());
}

#[test]
pub fn parse_if_in_const_expression() {
    // https://github.com/nushell/nushell/issues/15321
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Const));
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(IfMocked));

    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let source = b"const foo = if t";
    let _ = parse(&mut working_set, None, source, false);

    assert!(!working_set.parse_errors.is_empty());
    let ParseError::MissingPositional(error, _, _) = &working_set.parse_errors[0] else {
        panic!("Expected MissingPositional");
    };

    assert!(error.contains("cond"));

    working_set.parse_errors = Vec::new();
    let source = b"def a [n= (if ]";
    let _ = parse(&mut working_set, None, source, false);

    assert!(!working_set.parse_errors.is_empty());
    match &working_set.parse_errors[0] {
        ParseError::UnexpectedEof(error, _) => assert!(error.contains(')')),
        ParseError::Unclosed(delim, ..) => assert!(delim.contains(')')),
        ParseError::Unbalanced(_, close, ..) => assert!(close.contains(']') || close.contains(')')),
        other => panic!("Expected UnexpectedEof/Unclosed/Unbalanced, got {other:?}"),
    }
}

#[test]
fn parse_percent_prefixed_internal_call() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(LsTest));
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"%ls", true);

    assert!(working_set.parse_errors.is_empty());

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            let decl = working_set.get_decl(call.decl_id);
            assert_eq!(decl.name(), "ls");
        }
        other => {
            panic!("Expected internal call, got: {other:?}");
        }
    }
}

#[test]
fn parse_percent_prefixed_dynamic_dispatch() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"%('echo') hello", true);

    assert!(working_set.parse_errors.is_empty());

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            // Check that the call has the percent_forced_builtin marker
            assert!(call.parser_info.contains_key("percent_forced_builtin"));
        }
        other => {
            panic!("Expected internal call with percent marker, got: {other:?}");
        }
    }
}

#[test]
fn parse_percent_prefixed_dynamic_dispatch_bare_var() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"%$cmd hello", true);

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::VariableNotFound(..)))
    );

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            assert!(call.parser_info.contains_key("percent_forced_builtin"));
        }
        other => {
            panic!("Expected internal call with percent marker, got: {other:?}");
        }
    }
}

#[test]
fn parse_percent_prefixed_dynamic_dispatch_with_spaced_head() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"% ('echo') hello", true);

    assert!(working_set.parse_errors.is_empty());

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            assert!(call.parser_info.contains_key("percent_forced_builtin"));
        }
        other => {
            panic!("Expected internal call with percent marker, got: {other:?}");
        }
    }
}

#[test]
fn parse_percent_prefixed_dynamic_dispatch_with_spread_arg() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"%('echo') ...$args", true);

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::VariableNotFound(..)))
    );

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            assert!(call.parser_info.contains_key("percent_forced_builtin"));
            assert!(matches!(call.arguments.first(), Some(Argument::Spread(_))));
        }
        other => {
            panic!("Expected internal call with percent marker, got: {other:?}");
        }
    }
}

#[test]
fn parse_caret_prefixed_call_forces_external_parse() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(LsTest));
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"^ls", true);

    assert!(working_set.parse_errors.is_empty());

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    assert!(matches!(element.expr.expr, Expr::ExternalCall(..)));
}

#[test]
fn parse_percent_prefixed_prefers_builtin_when_custom_shadows_name() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(LsTest));
    working_set.add_decl(Box::new(LsCustom));
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"%ls", true);

    assert!(working_set.parse_errors.is_empty());

    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];

    match &element.expr.expr {
        Expr::Call(call) => {
            let decl = working_set.get_decl(call.decl_id);
            assert_eq!(decl.name(), "ls");
            assert_eq!(
                decl.command_type(),
                nu_protocol::engine::CommandType::Builtin
            );
        }
        other => {
            panic!("Expected internal call, got: {other:?}");
        }
    }
}

#[test]
fn parse_percent_prefixed_unknown_command_does_not_fallback_to_external() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"%nu --version", true);

    assert!(!working_set.parse_errors.is_empty());
    assert!(
        working_set.parse_errors.iter().any(|err| {
            matches!(
                err,
                ParseError::LabeledErrorWithHelp { error, .. }
                if error.contains("percent sigil requires a built-in command")
            )
        }),
        "Unexpected parse errors: {:?}",
        working_set.parse_errors
    );

    // Keep expression shape for completion while retaining parse-time failure semantics.
    let pipeline = &block.pipelines[0];
    let element = &pipeline.elements[0];
    assert!(matches!(element.expr.expr, Expr::ExternalCall(..)));
}

fn test_external_call(input: &str, tag: &str, f: impl FnOnce(&Expression, &[ExternalArgument])) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, input.as_bytes(), true);
    assert!(
        working_set.parse_errors.is_empty(),
        "{tag}: errors: {:?}",
        working_set.parse_errors
    );

    let pipeline = &block.pipelines[0];
    assert_eq!(1, pipeline.len());
    let element = &pipeline.elements[0];
    match &element.expr.expr {
        Expr::ExternalCall(name, args) => f(name, args),
        other => {
            panic!("{tag}: Unexpected expression in pipeline: {other:?}");
        }
    }
}

fn check_external_call_interpolation(
    tag: &str,
    subexpr_count: usize,
    quoted: bool,
    expr: &Expression,
) -> bool {
    match &expr.expr {
        Expr::StringInterpolation(exprs) => {
            assert!(quoted, "{tag}: quoted");
            assert_eq!(expr.ty, Type::String, "{tag}: expr.ty");
            assert_eq!(subexpr_count, exprs.len(), "{tag}: subexpr_count");
            true
        }
        Expr::GlobInterpolation(exprs, is_quoted) => {
            assert_eq!(quoted, *is_quoted, "{tag}: quoted");
            assert_eq!(expr.ty, Type::Glob, "{tag}: expr.ty");
            assert_eq!(subexpr_count, exprs.len(), "{tag}: subexpr_count");
            true
        }
        _ => false,
    }
}

#[rstest]
#[case("foo-external-call", "foo-external-call", "bare word")]
#[case("^foo-external-call", "foo-external-call", "bare word with caret")]
#[case(
    "foo/external-call",
    "foo/external-call",
    "bare word with forward slash"
)]
#[case(
    "^foo/external-call",
    "foo/external-call",
    "bare word with forward slash and caret"
)]
#[case(r"foo\external-call", r"foo\external-call", "bare word with backslash")]
#[case(
    r"^foo\external-call",
    r"foo\external-call",
    "bare word with backslash and caret"
)]
#[case("`foo external call`", "foo external call", "backtick quote")]
#[case(
    "^`foo external call`",
    "foo external call",
    "backtick quote with caret"
)]
#[case(
    "`foo/external call`",
    "foo/external call",
    "backtick quote with forward slash"
)]
#[case(
    "^`foo/external call`",
    "foo/external call",
    "backtick quote with forward slash and caret"
)]
#[case(
    r"`foo\external call`",
    r"foo\external call",
    "backtick quote with backslash"
)]
#[case(
    r"^`foo\external call`",
    r"foo\external call",
    "backtick quote with backslash and caret"
)]
pub fn test_external_call_head_glob(
    #[case] input: &str,
    #[case] expected: &str,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, is_quoted) => {
                assert_eq!(expected, string, "{tag}: incorrect name");
                assert!(!*is_quoted);
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(0, args.len());
    })
}

#[rstest]
#[case(
    "^r#'foo-external-call'#",
    "foo-external-call",
    "raw string with caret"
)]
#[case(
    "^r#'foo/external-call'#",
    "foo/external-call",
    "raw string with forward slash and caret"
)]
#[case(
    r##"^r#'foo\external-call'#"##,
    r"foo\external-call",
    "raw string with backslash and caret"
)]
pub fn test_external_call_head_raw_string(
    #[case] input: &str,
    #[case] expected: &str,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::RawString(string) => {
                assert_eq!(expected, string, "{tag}: incorrect name");
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(0, args.len());
    })
}

#[rstest]
#[case("^'foo external call'", "foo external call", "single quote with caret")]
#[case(
    "^'foo/external call'",
    "foo/external call",
    "single quote with forward slash and caret"
)]
#[case(
    r"^'foo\external call'",
    r"foo\external call",
    "single quote with backslash and caret"
)]
#[case(
    r#"^"foo external call""#,
    "foo external call",
    "double quote with caret"
)]
#[case(
    r#"^"foo/external call""#,
    "foo/external call",
    "double quote with forward slash and caret"
)]
#[case(
    r#"^"foo\\external call""#,
    r#"foo\external call"#,
    "double quote with backslash and caret"
)]
pub fn test_external_call_head_string(
    #[case] input: &str,
    #[case] expected: &str,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::String(string) => {
                assert_eq!(expected, string);
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(0, args.len());
    })
}

#[rstest]
#[case("~/.foo/(1)", 2, false, "unquoted interpolated string")]
#[case(
    r"~\.foo(2)\(1)",
    4,
    false,
    "unquoted interpolated string with backslash"
)]
#[case("^~/.foo/(1)", 2, false, "unquoted interpolated string with caret")]
#[case(r#"^$"~/.foo/(1)""#, 2, true, "quoted interpolated string with caret")]
pub fn test_external_call_head_interpolated_string(
    #[case] input: &str,
    #[case] subexpr_count: usize,
    #[case] quoted: bool,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        if !check_external_call_interpolation(tag, subexpr_count, quoted, name) {
            panic!("{tag}: Unexpected expression in command name position: {name:?}");
        }
        assert_eq!(0, args.len());
    })
}

#[rstest]
#[case("^foo foo-external-call", "foo-external-call", "bare word")]
#[case(
    "^foo foo/external-call",
    "foo/external-call",
    "bare word with forward slash"
)]
#[case(
    r"^foo foo\external-call",
    r"foo\external-call",
    "bare word with backslash"
)]
#[case(
    "^foo `foo external call`",
    "foo external call",
    "backtick quote with caret"
)]
#[case(
    "^foo `foo/external call`",
    "foo/external call",
    "backtick quote with forward slash"
)]
#[case(
    r"^foo `foo\external call`",
    r"foo\external call",
    "backtick quote with backslash"
)]
#[case(
    r#"^foo --flag="value""#,
    "--flag=value",
    "flag value with double quote"
)]
#[case("^foo --flag='value'", "--flag=value", "flag value with single quote")]
#[case(
    "^foo `hello world`",
    "hello world",
    "value is surrounded by backtick quote"
)]
#[case(
    r#"^foo `"hello world"`"#,
    "\"hello world\"",
    "value is surrounded by backtick quote, with inner double quote"
)]
#[case(
    "^foo `'hello world'`",
    "'hello world'",
    "value is surrounded by backtick quote, with inner single quote"
)]
pub fn test_external_call_arg_glob(#[case] input: &str, #[case] expected: &str, #[case] tag: &str) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, _) => {
                assert_eq!("foo", string, "{tag}: incorrect name");
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(1, args.len());
        match &args[0] {
            ExternalArgument::Regular(expr) => match &expr.expr {
                Expr::GlobPattern(string, is_quoted) => {
                    assert_eq!(expected, string, "{tag}: incorrect arg");
                    assert!(!*is_quoted);
                }
                other => {
                    panic!("Unexpected expression in command arg position: {other:?}")
                }
            },
            other @ ExternalArgument::Spread(..) => {
                panic!("Unexpected external spread argument in command arg position: {other:?}")
            }
        }
    })
}

#[rstest]
#[case("^foo r#'foo-external-call'#", "foo-external-call", "raw string")]
#[case(
    "^foo r#'foo/external-call'#",
    "foo/external-call",
    "raw string with forward slash"
)]
#[case(
    r##"^foo r#'foo\external-call'#"##,
    r"foo\external-call",
    "raw string with backslash"
)]
pub fn test_external_call_arg_raw_string(
    #[case] input: &str,
    #[case] expected: &str,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, _) => {
                assert_eq!("foo", string, "{tag}: incorrect name");
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(1, args.len());
        match &args[0] {
            ExternalArgument::Regular(expr) => match &expr.expr {
                Expr::RawString(string) => {
                    assert_eq!(expected, string, "{tag}: incorrect arg");
                }
                other => {
                    panic!("Unexpected expression in command arg position: {other:?}")
                }
            },
            other @ ExternalArgument::Spread(..) => {
                panic!("Unexpected external spread argument in command arg position: {other:?}")
            }
        }
    })
}

#[rstest]
#[case("^foo 'foo external call'", "foo external call", "single quote")]
#[case(
    "^foo 'foo/external call'",
    "foo/external call",
    "single quote with forward slash"
)]
#[case(
    r"^foo 'foo\external call'",
    r"foo\external call",
    "single quote with backslash"
)]
#[case(r#"^foo "foo external call""#, "foo external call", "double quote")]
#[case(
    r#"^foo "foo/external call""#,
    "foo/external call",
    "double quote with forward slash"
)]
#[case(
    r#"^foo "foo\\external call""#,
    r#"foo\external call"#,
    "double quote with backslash"
)]
#[case("^foo '{a:1}'", "{a:1}", "quoted record-like string")]
pub fn test_external_call_arg_string(
    #[case] input: &str,
    #[case] expected: &str,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, _) => {
                assert_eq!("foo", string, "{tag}: incorrect name");
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(1, args.len());
        match &args[0] {
            ExternalArgument::Regular(expr) => match &expr.expr {
                Expr::String(string) => {
                    assert_eq!(expected, string, "{tag}: incorrect arg");
                }
                other => {
                    panic!("{tag}: Unexpected expression in command arg position: {other:?}")
                }
            },
            other @ ExternalArgument::Spread(..) => {
                panic!(
                    "{tag}: Unexpected external spread argument in command arg position: {other:?}"
                )
            }
        }
    })
}

#[rstest]
#[case("^foo ~/.foo/(1)", 2, false, "unquoted interpolated string")]
#[case(r#"^foo $"~/.foo/(1)""#, 2, true, "quoted interpolated string")]
pub fn test_external_call_arg_interpolated_string(
    #[case] input: &str,
    #[case] subexpr_count: usize,
    #[case] quoted: bool,
    #[case] tag: &str,
) {
    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, _) => {
                assert_eq!("foo", string, "{tag}: incorrect name");
            }
            other => {
                panic!("{tag}: Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(1, args.len());
        match &args[0] {
            ExternalArgument::Regular(expr) => {
                if !check_external_call_interpolation(tag, subexpr_count, quoted, expr) {
                    panic!("Unexpected expression in command arg position: {expr:?}")
                }
            }
            other @ ExternalArgument::Spread(..) => {
                panic!("Unexpected external spread argument in command arg position: {other:?}")
            }
        }
    })
}

#[rstest]
#[case(r#"^foo {|my_var| $"($my_var)" }"#)]
#[case(r#"^foo { |my_var| $"($my_var)" }"#)]
#[case("^foo { 42 }")]
fn test_external_call_arg_closure(#[case] input: &str) {
    test_external_call(input, "closure argument", |_, args| {
        assert_eq!(1, args.len());
        assert!(matches!(
            &args[0],
            ExternalArgument::Regular(Expression {
                expr: Expr::Closure(_),
                ..
            })
        ));
    })
}

#[rstest]
#[case("^foo {a: 1}")]
#[case("^foo {}")]
#[case("^foo {a:1,b:'c',c:'d'}")]
#[case(r#"^foo {a:1,b:"c",c:"d"}"#)]
#[case(r#"^foo {a:1,b:'c',c:"d"}"#)]
#[case("^foo {a: 1, b: 'c', c: 'd'}")]
#[case(r#"^foo {a: 1, b: "c", c: "d"}"#)]
#[case(r#"^foo {a: 1, b: 'c', c: "d"}"#)]
#[case(r#"^foo {"key with spaces": "value"}"#)]
#[case(r#"^foo {outer: {inner: "value"}}"#)]
#[case(r#"^foo {items: [1 "two" true]}"#)]
fn test_external_call_arg_record(#[case] input: &str) {
    test_external_call(input, "record argument", |_, args| {
        assert_eq!(1, args.len());
        let ExternalArgument::Regular(expr) = &args[0] else {
            panic!("Expected a regular external argument")
        };
        let is_record = match &expr.expr {
            Expr::Record(_) => true,
            Expr::FullCellPath(path) => matches!(path.head.expr, Expr::Record(_)),
            _ => false,
        };
        assert!(is_record, "Expected a record expression, found {expr:?}");
    })
}

#[test]
fn test_external_call_argument_spread() {
    let input = "^foo ...[a b c]";
    let tag = "spread";

    test_external_call(input, tag, |name, args| {
        match &name.expr {
            Expr::GlobPattern(string, _) => {
                assert_eq!("foo", string, "incorrect name");
            }
            other => {
                panic!("Unexpected expression in command name position: {other:?}");
            }
        }
        assert_eq!(1, args.len());
        match &args[0] {
            ExternalArgument::Spread(expr) => match &expr.expr {
                Expr::List(items) => {
                    assert_eq!(3, items.len());
                    // that's good enough, don't really need to go so deep into it...
                }
                other => {
                    panic!("Unexpected expression in command arg position: {other:?}")
                }
            },
            other @ ExternalArgument::Regular(..) => {
                panic!("Unexpected external regular argument in command arg position: {other:?}")
            }
        }
    })
}

#[test]
fn test_nothing_comparison_eq() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"2 == null", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);

    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert!(matches!(&element.expr.expr, Expr::BinaryOp(..)));
}

#[rstest]
#[case(b"let a o> file = 1")]
#[case(b"mut a o> file = 1")]
fn test_redirection_inside_letmut_no_panic(#[case] phase: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Let));
    working_set.add_decl(Box::new(Mut));

    parse(&mut working_set, None, phase, true);
}

#[rstest]
#[case(b"let a = 1 err> /dev/null")]
#[case(b"let a = 1 out> /dev/null")]
#[case(b"let a = 1 out+err> /dev/null")]
#[case(b"mut a = 1 err> /dev/null")]
#[case(b"mut a = 1 out> /dev/null")]
#[case(b"mut a = 1 out+err> /dev/null")]
fn test_redirection_with_letmut(#[case] phase: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Let));
    working_set.add_decl(Box::new(Mut));

    let block = parse(&mut working_set, None, phase, true);
    assert!(
        working_set.parse_errors.is_empty(),
        "parse errors: {:?}",
        working_set.parse_errors
    );
    assert_eq!(1, block.pipelines[0].elements.len());

    let element = &block.pipelines[0].elements[0];
    assert!(element.redirection.is_none()); // it should be in the let block, not here

    if let Expr::Call(call) = &element.expr.expr {
        let arg = call.positional_iter().nth(1).expect("no positional args");
        let block_id = arg.as_block().expect("arg 1 is not a block");
        let block = working_set.get_block(block_id);
        let inner_element = &block.pipelines[0].elements[0];
        assert!(inner_element.redirection.is_some());
    } else {
        panic!("expected Call: {:?}", block.pipelines[0].elements[0])
    }
}

#[rstest]
#[case::end_of_input("ls o>", &[("ls", "shape_internalcall"), ("o>", "shape_redirection")])]
#[case::separate("ls o> e> file", &[("ls", "shape_internalcall"), ("o>", "shape_redirection"), ("e>", "shape_redirection"), ("file", "shape_string")])]
#[case::duplicate("ls o> a o>", &[("ls", "shape_internalcall"), ("o>", "shape_globpattern"), ("o>", "shape_redirection"), ("a", "shape_string")])]
fn flatten_incomplete_file_redirection(#[case] source: &str, #[case] expected: &[(&str, &str)]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let sig = Signature::build("ls").optional("pattern", SyntaxShape::GlobPattern, "A glob.");
    working_set.add_decl(sig.predeclare());
    let block = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::Expected("redirection target", _))
    ));
    let flattened = flatten_block(&working_set, &block);
    let shapes: Vec<_> = flattened
        .iter()
        .map(|(span, shape)| {
            let content = std::str::from_utf8(working_set.get_span_contents(*span)).unwrap();
            (content, shape.as_str())
        })
        .collect();
    assert_eq!(shapes, expected);
}

#[rstest]
#[case(b"o>")]
#[case(b"o>>")]
#[case(b"e>")]
#[case(b"e>>")]
#[case(b"o+e>")]
#[case(b"o+e>>")]
#[case(b"e>|")]
#[case(b"o+e>|")]
#[case(b"|o>")]
#[case(b"|o>>")]
#[case(b"|e>")]
#[case(b"|e>>")]
#[case(b"|o+e>")]
#[case(b"|o+e>>")]
#[case(b"|e>|")]
#[case(b"|o+e>|")]
#[case(b"e> file")]
#[case(b"e>> file")]
#[case(b"o> file")]
#[case(b"o>> file")]
#[case(b"o+e> file")]
#[case(b"o+e>> file")]
#[case(b"|e> file")]
#[case(b"|e>> file")]
#[case(b"|o> file")]
#[case(b"|o>> file")]
#[case(b"|o+e> file")]
#[case(b"|o+e>> file")]
fn test_redirecting_nothing(#[case] text: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, text, true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::UnexpectedRedirection { .. })
    ));
}

#[rstest]
#[case(b"foo o>", RedirectionSource::Stdout, 4, 6)]
#[case(b"foo e>", RedirectionSource::Stderr, 4, 6)]
#[case(b"foo o+e>", RedirectionSource::StdoutAndStderr, 4, 8)]
#[case(b"foo o>>", RedirectionSource::Stdout, 4, 7)]
#[case(b"foo o>\nbar", RedirectionSource::Stdout, 4, 6)]
#[case(b"foo o>; bar", RedirectionSource::Stdout, 4, 6)]
#[case(b"foo o> | bar", RedirectionSource::Stdout, 4, 6)]
#[case(b"foo o> # c", RedirectionSource::Stdout, 4, 6)]
fn incomplete_redirection_is_not_a_command_argument(
    #[case] text: &[u8],
    #[case] source: RedirectionSource,
    #[case] connector_start: usize,
    #[case] connector_end: usize,
) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, text, true);
    let connector = Span::new(connector_start, connector_end);

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::Expected("redirection target", _))),
        "parse errors: {:?}",
        working_set.parse_errors
    );

    let element = &block.pipelines[0].elements[0];
    match &element.expr.expr {
        Expr::ExternalCall(_, args) => {
            assert!(
                args.is_empty(),
                "the incomplete redirection must not be parsed as an argument: {args:?}"
            );
        }
        other => panic!("expected external call, got {other:?}"),
    }
    match element.redirection.as_ref() {
        Some(PipelineRedirection::Single {
            source: actual,
            target: RedirectionTarget::Incomplete { span },
        }) => {
            assert_eq!(*actual, source);
            assert_eq!(*span, connector);
        }
        other => panic!("expected incomplete redirection, got {other:?}"),
    }

    let flat = flatten_block(&working_set, &block);
    assert!(
        flat.contains(&(connector, FlatShape::Redirection)),
        "flattened AST: {flat:?}"
    );
    assert_eq!(
        flat.iter().filter(|(span, _)| *span == connector).count(),
        1,
        "the incomplete redirection should only appear once: {flat:?}"
    );
}

#[test]
fn failed_incomplete_redirection_keeps_existing_redirection_and_token() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"ls o> a.txt o>", true);

    let element = &block.pipelines[0].elements[0];
    match element.redirection.as_ref() {
        Some(PipelineRedirection::Single {
            source: RedirectionSource::Stdout,
            target: RedirectionTarget::File { span, .. },
        }) => assert_eq!(*span, Span::new(3, 5)),
        other => panic!("expected the first redirection to survive, got {other:?}"),
    }

    let flat = flatten_block(&working_set, &block);
    assert!(
        flat.iter().any(|(span, _)| *span == Span::new(3, 5)),
        "first redirection missing from flattened AST: {flat:?}"
    );
    assert!(
        flat.iter().any(|(span, _)| *span == Span::new(12, 14)),
        "trailing operator missing from flattened AST: {flat:?}"
    );

    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"o>", true);
    let flat = flatten_block(&working_set, &block);
    assert_eq!(flat.len(), 1, "unexpected flattened AST: {flat:?}");
    assert_eq!(flat[0].0, Span::new(0, 2));
    assert!(
        matches!(flat[0].1, FlatShape::External(_)),
        "a lone incomplete redirection should still be parsed as an external command: {flat:?}"
    );
}

#[test]
fn incomplete_redirection_in_list_pattern_reports_missing_target() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let _ = parse(&mut working_set, None, b"match [1] { [$a o>] => 1 }", false);

    assert!(
        working_set.parse_errors.contains(&ParseError::Expected(
            "redirection target",
            Span::new(16, 18)
        )),
        "parse errors: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn test_nothing_comparison_neq() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"2 != null", true);

    assert!(working_set.parse_errors.is_empty());
    assert_eq!(block.len(), 1);

    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.len(), 1);
    let element = &pipeline.elements[0];
    assert!(element.redirection.is_none());
    assert!(matches!(&element.expr.expr, Expr::BinaryOp(..)));
}

mod string {
    use super::*;

    #[test]
    pub fn parse_string() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, b"\"hello nushell\"", true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1);
        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1);
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        assert_eq!(element.expr.expr, Expr::String("hello nushell".to_string()))
    }

    mod interpolation {
        use nu_protocol::Span;

        use super::*;

        #[test]
        pub fn parse_string_interpolation() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"$\"hello (39 + 3)\"", true);

            assert!(working_set.parse_errors.is_empty());
            assert_eq!(block.len(), 1);

            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::StringInterpolation(expressions) => {
                    expressions.iter().map(|e| &e.expr).collect()
                }
                _ => panic!("Expected an `Expr::StringInterpolation`"),
            };

            assert_eq!(subexprs.len(), 2);

            assert_eq!(subexprs[0], &Expr::String("hello ".to_string()));

            assert!(matches!(subexprs[1], &Expr::FullCellPath(..)));
        }

        #[test]
        pub fn parse_string_interpolation_escaped_parenthesis() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"$\"hello \\(39 + 3)\"", true);

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::StringInterpolation(expressions) => {
                    expressions.iter().map(|e| &e.expr).collect()
                }
                _ => panic!("Expected an `Expr::StringInterpolation`"),
            };

            assert_eq!(subexprs.len(), 1);

            assert_eq!(subexprs[0], &Expr::String("hello (39 + 3)".to_string()));
        }

        #[test]
        pub fn parse_string_interpolation_escaped_backslash_before_parenthesis() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"$\"hello \\\\(39 + 3)\"", true);

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::StringInterpolation(expressions) => {
                    expressions.iter().map(|e| &e.expr).collect()
                }
                _ => panic!("Expected an `Expr::StringInterpolation`"),
            };

            assert_eq!(subexprs.len(), 2);

            assert_eq!(subexprs[0], &Expr::String("hello \\".to_string()));

            assert!(matches!(subexprs[1], &Expr::FullCellPath(..)));
        }

        #[test]
        pub fn parse_string_interpolation_backslash_count_reset_by_expression() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"$\"\\(1 + 3)\\(7 - 5)\"", true);

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::StringInterpolation(expressions) => {
                    expressions.iter().map(|e| &e.expr).collect()
                }
                _ => panic!("Expected an `Expr::StringInterpolation`"),
            };

            assert_eq!(subexprs.len(), 1);
            assert_eq!(subexprs[0], &Expr::String("(1 + 3)(7 - 5)".to_string()));
        }

        #[test]
        pub fn parse_string_interpolation_bare() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(
                &mut working_set,
                None,
                b"\"\" ++ foo(1 + 3)bar(7 - 5)",
                true,
            );

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::BinaryOp(_, _, rhs) => match &rhs.expr {
                    Expr::StringInterpolation(expressions) => {
                        expressions.iter().map(|e| &e.expr).collect()
                    }
                    _ => panic!("Expected an `Expr::StringInterpolation`"),
                },
                _ => panic!("Expected an `Expr::BinaryOp`"),
            };

            assert_eq!(subexprs.len(), 4);

            assert_eq!(subexprs[0], &Expr::String("foo".to_string()));
            assert!(matches!(subexprs[1], &Expr::FullCellPath(..)));
            assert_eq!(subexprs[2], &Expr::String("bar".to_string()));
            assert!(matches!(subexprs[3], &Expr::FullCellPath(..)));
        }

        #[test]
        pub fn parse_string_interpolation_bare_starting_subexpr() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(
                &mut working_set,
                None,
                b"\"\" ++ (1 + 3)foo(7 - 5)bar",
                true,
            );

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::BinaryOp(_, _, rhs) => match &rhs.expr {
                    Expr::StringInterpolation(expressions) => {
                        expressions.iter().map(|e| &e.expr).collect()
                    }
                    _ => panic!("Expected an `Expr::StringInterpolation`"),
                },
                _ => panic!("Expected an `Expr::BinaryOp`"),
            };

            assert_eq!(subexprs.len(), 4);

            assert!(matches!(subexprs[0], &Expr::FullCellPath(..)));
            assert_eq!(subexprs[1], &Expr::String("foo".to_string()));
            assert!(matches!(subexprs[2], &Expr::FullCellPath(..)));
            assert_eq!(subexprs[3], &Expr::String("bar".to_string()));
        }

        /// PR with summary of the issue: https://github.com/nushell/nushell/pull/16235
        /// Release Notes Mention: https://www.nushell.sh/blog/2025-07-23-nushell_0_106_0.html#regression-bare-word-interpolation-on-both-sides-does-not-work-toc
        #[test]
        pub fn parse_string_interpolation_bare_starting_and_ending_subexpr() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(
                &mut working_set,
                None,
                b"(100 + 20 + 3)/bar/(300 + 20 + 1)",
                true,
            );

            assert!(working_set.parse_errors.is_empty(),);

            let [pipeline] = block.pipelines.as_slice() else {
                panic!("expected 1 pipeline")
            };
            let [element] = pipeline.elements.as_slice() else {
                panic!("expected 1 pipeline element")
            };
            assert!(element.redirection.is_none());

            let Expr::StringInterpolation(expressions) = &element.expr.expr else {
                panic!("Expected an `Expr::StringInterpolation`")
            };
            let subexprs: Vec<_> = expressions.iter().map(|e| &e.expr).collect();

            let [
                Expr::FullCellPath(..),
                Expr::String(s),
                Expr::FullCellPath(..),
            ] = subexprs.as_slice()
            else {
                panic!("AST does not have the expected structure")
            };
            assert_eq!(s, "/bar/");
        }

        #[test]
        pub fn parse_string_interpolation_bare_starting_subexpr_external_arg() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"^echo ($nu.home-dir)/path", true);

            assert!(working_set.parse_errors.is_empty());

            assert_eq!(block.len(), 1);
            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::ExternalCall(_, args) => match &args[0] {
                    ExternalArgument::Regular(expression) => match &expression.expr {
                        Expr::StringInterpolation(expressions) => {
                            expressions.iter().map(|e| &e.expr).collect()
                        }
                        _ => panic!("Expected an `ExternalArgument::Regular`"),
                    },
                    _ => panic!("Expected an `Expr::StringInterpolation`"),
                },
                _ => panic!("Expected an `Expr::BinaryOp`"),
            };

            assert_eq!(subexprs.len(), 2);

            assert!(matches!(subexprs[0], &Expr::FullCellPath(..)));
            assert_eq!(subexprs[1], &Expr::String("/path".to_string()));
        }

        #[test]
        pub fn parse_nested_expressions() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_variable(
                "foo".to_string().into_bytes(),
                Span::new(0, 0),
                nu_protocol::Type::CellPath,
                false,
            );

            parse(
                &mut working_set,
                None,
                br#"
                $"(($foo))"
                "#,
                true,
            );

            assert!(working_set.parse_errors.is_empty());
        }

        #[test]
        pub fn parse_path_expression() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_variable(
                "foo".to_string().into_bytes(),
                Span::new(0, 0),
                nu_protocol::Type::CellPath,
                false,
            );

            parse(
                &mut working_set,
                None,
                br#"
                $"Hello ($foo.bar)"
                "#,
                true,
            );

            assert!(working_set.parse_errors.is_empty());
        }

        #[test]
        pub fn parse_string_interpolation_unclosed_subexpression() {
            let engine_state = EngineState::new();
            let mut working_set = StateWorkingSet::new(&engine_state);

            let block = parse(&mut working_set, None, b"$\"foo (2 + 3\"", true);
            assert_eq!(block.len(), 1);

            let pipeline = &block.pipelines[0];
            assert_eq!(pipeline.len(), 1);
            let element = &pipeline.elements[0];
            assert!(element.redirection.is_none());

            let subexprs: Vec<&Expr> = match &element.expr.expr {
                Expr::StringInterpolation(expressions) => {
                    expressions.iter().map(|e| &e.expr).collect()
                }
                _ => panic!("Expected an `Expr::StringInterpolation`"),
            };

            assert_eq!(subexprs.len(), 2);

            assert!(working_set.parse_errors.iter().any(
                |err| matches!(err, ParseError::Unclosed(delimiter, ..) if *delimiter == ")")
            ));
        }
    }

    #[test]
    fn parse_raw_string_as_external_argument() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, b"^echo r#'text'#", true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1);
        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1);
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::ExternalCall(_, args) = &element.expr.expr
            && let [ExternalArgument::Regular(expr)] = args.as_ref()
        {
            assert_eq!(expr.expr, Expr::RawString("text".into()));
            return;
        }

        panic!("wrong expression: {:?}", element.expr.expr)
    }
}

#[rstest]
#[case(b"let a = }")]
#[case(b"mut a = }")]
#[case(b"let a = | }")]
#[case(b"mut a = | }")]
fn test_semi_open_brace(#[case] phrase: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    // this should not panic
    let _block = parse(&mut working_set, None, phrase, true);
}

mod range {
    use super::*;
    use nu_protocol::{
        ParseWarning,
        ast::{RangeInclusion, RangeOperator},
    };

    #[rstest]
    #[case(b"0..10", RangeInclusion::Inclusive, "inclusive")]
    #[case(b"0..=10", RangeInclusion::Inclusive, "=inclusive")]
    #[case(b"0..<10", RangeInclusion::RightExclusive, "exclusive")]
    #[case(b"10..0", RangeInclusion::Inclusive, "reverse inclusive")]
    #[case(b"10..=0", RangeInclusion::Inclusive, "reverse =inclusive")]
    #[case(
        b"(3 - 3)..<(8 + 2)",
        RangeInclusion::RightExclusive,
        "subexpression exclusive"
    )]
    #[case(
        b"(3 - 3)..(8 + 2)",
        RangeInclusion::Inclusive,
        "subexpression inclusive"
    )]
    #[case(
        b"(3 - 3)..=(8 + 2)",
        RangeInclusion::Inclusive,
        "subexpression =inclusive"
    )]
    #[case(b"-10..-3", RangeInclusion::Inclusive, "negative inclusive")]
    #[case(b"-10..=-3", RangeInclusion::Inclusive, "negative =inclusive")]
    #[case(b"-10..<-3", RangeInclusion::RightExclusive, "negative exclusive")]

    fn parse_bounded_range(
        #[case] phrase: &[u8],
        #[case] inclusion: RangeInclusion,
        #[case] tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1, "{tag}: block length");

        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1, "{tag}: expression length");
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::Range(range) = &element.expr.expr {
            if let Range {
                from: Some(_),
                next: None,
                to: Some(_),
                operator:
                    RangeOperator {
                        inclusion: the_inclusion,
                        ..
                    },
            } = range.as_ref()
            {
                assert_eq!(
                    *the_inclusion, inclusion,
                    "{tag}: wrong RangeInclusion {the_inclusion:?}"
                );
            } else {
                panic!("{tag}: expression mismatch.")
            }
        } else {
            panic!("{tag}: expression mismatch.")
        };
    }

    // A literal range written to count down gets a warning, and parses. One whose end is below
    // its start is always empty, and one whose step counts down errors when it runs. A negative
    // end after a start that isn't negative gets none: a slice counts it from the end.
    #[rstest]
    #[case::descending(b"5..1", true)]
    #[case::descending_exclusive(b"2..<1", true)]
    #[case::descending_negative(b"-1..-3", true)]
    #[case::descending_stepped(b"5..6..1", true)]
    #[case::step_down(b"5..4..1", true)]
    #[case::unbounded_step_down(b"5..4..", true)]
    #[case::float_descending(b"2.0..1.0", true)]
    #[case::float_to_a_negative_end(b"1.0..-1.0", true)]
    #[case::ascending(b"1..5", false)]
    #[case::single(b"1..1", false)]
    #[case::exclusive_at_start(b"3..<3", false)]
    #[case::float_single(b"2.0..2.0", false)]
    #[case::negative_end(b"1..-1", false)]
    #[case::stepped_negative_end(b"0..2..-1", false)]
    #[case::no_start_negative_end(b"..-3", false)]
    #[case::negative_ends(b"-3..-1", false)]
    #[case::negative_start(b"-1..0", false)]
    #[case::unbounded(b"5..", false)]
    #[case::variable(b"$in..1", false)]
    fn literal_range_counting_down_warns(#[case] phrase: &[u8], #[case] warns: bool) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        let warned = working_set
            .parse_warnings
            .iter()
            .any(|warning| matches!(warning, ParseWarning::RangeCountsDown { .. }));
        assert_eq!(warned, warns, "{:?}", working_set.parse_warnings);
    }

    #[rstest]
    #[case(
        b"let a = 2; $a..10",
        RangeInclusion::Inclusive,
        "variable start inclusive"
    )]
    #[case(
        b"let a = 2; $a..=10",
        RangeInclusion::Inclusive,
        "variable start =inclusive"
    )]
    #[case(
        b"let a = 2; $a..<($a + 10)",
        RangeInclusion::RightExclusive,
        "subexpression variable exclusive"
    )]
    fn parse_variable_range(
        #[case] phrase: &[u8],
        #[case] inclusion: RangeInclusion,
        #[case] tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        working_set.add_decl(Box::new(Let));

        let block = parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 2, "{tag} block len 2");

        let pipeline = &block.pipelines[1];
        assert_eq!(pipeline.len(), 1, "{tag}: expression length 1");
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::Range(range) = &element.expr.expr {
            if let Range {
                from: Some(_),
                next: None,
                to: Some(_),
                operator:
                    RangeOperator {
                        inclusion: the_inclusion,
                        ..
                    },
            } = range.as_ref()
            {
                assert_eq!(
                    *the_inclusion, inclusion,
                    "{tag}: wrong RangeInclusion {the_inclusion:?}"
                );
            } else {
                panic!("{tag}: expression mismatch.")
            }
        } else {
            panic!("{tag}: expression mismatch.")
        };
    }

    #[rstest]
    #[case(b"0..", RangeInclusion::Inclusive, "right unbounded")]
    #[case(b"0..=", RangeInclusion::Inclusive, "right unbounded =inclusive")]
    #[case(b"0..<", RangeInclusion::RightExclusive, "right unbounded")]

    fn parse_right_unbounded_range(
        #[case] phrase: &[u8],
        #[case] inclusion: RangeInclusion,
        #[case] tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1, "{tag}: block len 1");

        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1, "{tag}: expression length");
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::Range(range) = &element.expr.expr {
            if let Range {
                from: Some(_),
                next: None,
                to: None,
                operator:
                    RangeOperator {
                        inclusion: the_inclusion,
                        ..
                    },
            } = range.as_ref()
            {
                assert_eq!(
                    *the_inclusion, inclusion,
                    "{tag}: wrong RangeInclusion {the_inclusion:?}"
                );
            } else {
                panic!("{tag}: expression mismatch.")
            }
        } else {
            panic!("{tag}: expression mismatch.")
        };
    }

    #[rstest]
    #[case(b"..10", RangeInclusion::Inclusive, "left unbounded inclusive")]
    #[case(b"..=10", RangeInclusion::Inclusive, "left unbounded =inclusive")]
    #[case(b"..<10", RangeInclusion::RightExclusive, "left unbounded exclusive")]

    fn parse_left_unbounded_range(
        #[case] phrase: &[u8],
        #[case] inclusion: RangeInclusion,
        #[case] tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1, "{tag}: block len 1");

        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1, "{tag}: expression length");
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::Range(range) = &element.expr.expr {
            if let Range {
                from: None,
                next: None,
                to: Some(_),
                operator:
                    RangeOperator {
                        inclusion: the_inclusion,
                        ..
                    },
            } = range.as_ref()
            {
                assert_eq!(
                    *the_inclusion, inclusion,
                    "{tag}: wrong RangeInclusion {the_inclusion:?}"
                );
            } else {
                panic!("{tag}: expression mismatch.")
            }
        } else {
            panic!("{tag}: expression mismatch.")
        };
    }

    #[rstest]
    #[case(b"2.0..4.0..10.0", RangeInclusion::Inclusive, "float inclusive")]
    #[case(b"2.0..4.0..=10.0", RangeInclusion::Inclusive, "float =inclusive")]
    #[case(b"2.0..4.0..<10.0", RangeInclusion::RightExclusive, "float exclusive")]

    fn parse_float_range(
        #[case] phrase: &[u8],
        #[case] inclusion: RangeInclusion,
        #[case] tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let block = parse(&mut working_set, None, phrase, true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1, "{tag}: block length 1");

        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 1, "{tag}: expression length");
        let element = &pipeline.elements[0];
        assert!(element.redirection.is_none());
        if let Expr::Range(range) = &element.expr.expr {
            if let Range {
                from: Some(_),
                next: Some(_),
                to: Some(_),
                operator:
                    RangeOperator {
                        inclusion: the_inclusion,
                        ..
                    },
            } = range.as_ref()
            {
                assert_eq!(
                    *the_inclusion, inclusion,
                    "{tag}: wrong RangeInclusion {the_inclusion:?}"
                );
            } else {
                panic!("{tag}: expression mismatch.")
            }
        } else {
            panic!("{tag}: expression mismatch.")
        };
    }

    #[test]
    fn bad_parse_does_crash() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let _ = parse(&mut working_set, None, b"(0)..\"a\"", true);

        assert!(!working_set.parse_errors.is_empty());
    }

    #[test]
    fn vars_not_read_as_units() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        let _ = parse(&mut working_set, None, b"0..<$day", true);

        assert!(working_set.parse_errors.is_empty());
    }

    #[rstest]
    #[case("(to-custom)..")]
    #[case("..(to-custom)")]
    #[case("(to-custom)..0")]
    #[case("..(to-custom)..0")]
    #[case("(to-custom)..0..")]
    #[case("(to-custom)..0..1")]
    #[case("0..(to-custom)")]
    #[case("0..(to-custom)..")]
    #[case("0..(to-custom)..1")]
    #[case("..1..(to-custom)")]
    #[case("0..1..(to-custom)")]
    fn type_mismatch_errors(#[case] code: &str) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(ToCustom));

        let _ = parse(&mut working_set, None, code.as_bytes(), true);

        assert!(matches!(
            &working_set.parse_errors[..],
            [ParseError::OperatorUnsupportedType { .. }]
        ),);
    }

    #[test]
    fn list_argument_to_required_parameter_keeps_plain_type_mismatch() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        // The mock `group-by` takes one required string.
        working_set.add_decl(Box::new(mock::GroupBy));

        let _ = parse(&mut working_set, None, b"group-by ([a b])", false);

        // A spread can only fill the rest parameter, so a required parameter gets no hint.
        assert!(
            matches!(
                working_set.parse_errors.as_slice(),
                [ParseError::TypeMismatch(..)]
            ),
            "Errors: {:?}",
            working_set.parse_errors
        );
    }

    #[rstest]
    #[case("true or ((to-custom) < (to-custom))")]
    #[case("true and ((to-custom) == (to-custom))")]
    #[case("true or ((to-custom) in (to-custom))")]
    fn custom_comparison_is_usable_as_bool(#[case] code: &str) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(ToCustom));

        let _ = parse(&mut working_set, None, code.as_bytes(), true);

        assert!(
            working_set.parse_errors.is_empty(),
            "Errors: {:?}",
            working_set.parse_errors
        );
    }

    #[test]
    fn raw_custom_is_not_a_bool_for_or() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(ToCustom));

        let _ = parse(&mut working_set, None, b"true or (to-custom)", true);

        assert!(matches!(
            &working_set.parse_errors[..],
            [ParseError::OperatorIncompatibleTypes { .. }]
        ));
    }

    #[test]
    fn dont_mess_with_external_calls() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(ToCustom));

        let result = parse(&mut working_set, None, b"../foo", true);

        assert!(
            working_set.parse_errors.is_empty(),
            "Errors: {:?}",
            working_set.parse_errors
        );
        let expr = &result.pipelines[0].elements[0].expr.expr;
        assert!(
            matches!(expr, Expr::ExternalCall(..)),
            "Should've been parsed as a call"
        );
    }
}

#[cfg(test)]
mod mock {
    use super::*;
    use nu_engine::CallExt;
    use nu_protocol::{
        Category, IntoPipelineData, PipelineData, ShellError, Type, Value,
        engine::{Call, CommandType},
    };
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone)]
    pub struct Const;

    impl Command for Const {
        fn name(&self) -> &str {
            "const"
        }

        fn description(&self) -> &str {
            "Create a parse-time constant."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("const")
                .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                .allow_variants_without_examples(true)
                .required("const_name", SyntaxShape::VarWithOptType, "Constant name.")
                .required(
                    "initial_value",
                    SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::MathExpression)),
                    "Equals sign followed by constant value.",
                )
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }

        fn run_const(
            &self,
            _working_set: &StateWorkingSet,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            Ok(PipelineData::empty())
        }
    }

    #[derive(Clone)]
    pub struct Let;

    impl Command for Let {
        fn name(&self) -> &str {
            "let"
        }

        fn description(&self) -> &str {
            "Create a variable and give it a value."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("let")
                .required("var_name", SyntaxShape::VarWithOptType, "Variable name.")
                .required(
                    "initial_value",
                    SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::MathExpression)),
                    "Equals sign followed by value.",
                )
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Mut;

    impl Command for Mut {
        fn name(&self) -> &str {
            "mut"
        }

        fn description(&self) -> &str {
            "Mock mut command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("mut")
                .required("var_name", SyntaxShape::VarWithOptType, "Variable name.")
                .required(
                    "initial_value",
                    SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::MathExpression)),
                    "Equals sign followed by value.",
                )
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct For;

    impl Command for For {
        fn name(&self) -> &str {
            "for"
        }

        fn description(&self) -> &str {
            "Mock for command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("for")
                .required("var_name", SyntaxShape::VarWithOptType, "Loop variable.")
                .required(
                    "range",
                    SyntaxShape::Keyword(b"in".to_vec(), Box::new(SyntaxShape::Any)),
                    "Values to iterate.",
                )
                .required("block", SyntaxShape::Block, "Loop block.")
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }

        fn command_type(&self) -> nu_protocol::engine::CommandType {
            nu_protocol::engine::CommandType::Keyword
        }
    }
    /// Counts how often its signature is built.
    #[derive(Clone)]
    pub struct CountsSignatures(pub Arc<AtomicUsize>);

    impl Command for CountsSignatures {
        fn name(&self) -> &str {
            "counts-signatures"
        }

        fn description(&self) -> &str {
            "Mock command that counts how often its signature is built."
        }

        fn signature(&self) -> nu_protocol::Signature {
            self.0.fetch_add(1, Ordering::Relaxed);
            Signature::build(self.name())
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct LsTest;

    impl Command for LsTest {
        fn name(&self) -> &str {
            "ls"
        }

        fn description(&self) -> &str {
            "Mock ls command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name()).category(Category::Default)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct LsCustom;

    impl Command for LsCustom {
        fn name(&self) -> &str {
            "ls"
        }

        fn description(&self) -> &str {
            "Mock custom ls command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name()).category(Category::Default)
        }

        fn command_type(&self) -> CommandType {
            CommandType::Custom
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Def;

    impl Command for Def {
        fn name(&self) -> &str {
            "def"
        }

        fn description(&self) -> &str {
            "Mock def command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("def")
                .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                .required("def_name", SyntaxShape::String, "Definition name.")
                .required("params", SyntaxShape::Signature, "Parameters.")
                .required(
                    "body",
                    SyntaxShape::Closure(None),
                    "Body of the definition.",
                )
                .switch("env", "Keep the environment.", None)
                .switch("wrapped", "Allow unknown args.", None)
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Extern;

    impl Command for Extern {
        fn name(&self) -> &str {
            "extern"
        }

        fn description(&self) -> &str {
            "Mock extern command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("extern")
                .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                .required("def_name", SyntaxShape::String, "Definition name.")
                .required("params", SyntaxShape::ExternalSignature, "Parameters.")
                .switch("strict", "Reject unknown flags.", None)
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Alias;

    impl Command for Alias {
        fn name(&self) -> &str {
            "alias"
        }

        fn description(&self) -> &str {
            "Mock alias command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("alias")
                .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                .required("name", SyntaxShape::String, "Name of the alias.")
                .required(
                    "initial_value",
                    SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::Expression)),
                    "Equals sign followed by value.",
                )
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct AttrEcho;

    impl Command for AttrEcho {
        fn name(&self) -> &str {
            "attr echo"
        }

        fn signature(&self) -> Signature {
            Signature::build("attr echo").required(
                "value",
                SyntaxShape::Any,
                "Value to store as an attribute.",
            )
        }

        fn description(&self) -> &str {
            "Add an arbitrary value as an attribute to a command"
        }

        fn run(
            &self,
            engine_state: &EngineState,
            stack: &mut Stack,
            call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            let value: Value = call.req(engine_state, stack, 0)?;
            Ok(value.into_pipeline_data())
        }

        fn is_const(&self) -> bool {
            true
        }

        fn run_const(
            &self,
            _working_set: &StateWorkingSet,
            stack: &mut Stack,
            call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            let value: Value = call.req_const(stack, 0)?;
            Ok(value.into_pipeline_data())
        }
    }

    #[derive(Clone)]
    pub struct GroupBy;

    impl Command for GroupBy {
        fn name(&self) -> &str {
            "group-by"
        }

        fn description(&self) -> &str {
            "Mock group-by command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .required("column", SyntaxShape::String, "Column name.")
                .category(Category::Default)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct ToCustom;

    impl Command for ToCustom {
        fn name(&self) -> &str {
            "to-custom"
        }

        fn description(&self) -> &str {
            "Mock converter command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .input_output_type(Type::Any, Type::Custom("custom".into()))
                .category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct GroupByCustom;

    impl Command for GroupByCustom {
        fn name(&self) -> &str {
            "group-by"
        }

        fn description(&self) -> &str {
            "Mock custom group-by command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .required("column", SyntaxShape::String, "Column name.")
                .required("other", SyntaxShape::String, "Other value.")
                .input_output_type(Type::Custom("custom".into()), Type::Custom("custom".into()))
                .category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct AggCustom;

    impl Command for AggCustom {
        fn name(&self) -> &str {
            "agg"
        }

        fn description(&self) -> &str {
            "Mock custom agg command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .required("operation", SyntaxShape::String, "Operation.")
                .input_output_type(Type::Custom("custom".into()), Type::Custom("custom".into()))
                .category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct AggMin;

    impl Command for AggMin {
        fn name(&self) -> &str {
            "min"
        }

        fn description(&self) -> &str {
            "Mock custom min command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name()).category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct WithColumn;

    impl Command for WithColumn {
        fn name(&self) -> &str {
            "with-column"
        }

        fn description(&self) -> &str {
            "Mock custom with-column command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .rest("operation", SyntaxShape::Any, "operation")
                .input_output_type(Type::Custom("custom".into()), Type::Custom("custom".into()))
                .category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Collect;

    impl Command for Collect {
        fn name(&self) -> &str {
            "collect"
        }

        fn description(&self) -> &str {
            "Mock custom collect command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build(self.name())
                .input_output_type(Type::Custom("custom".into()), Type::Custom("custom".into()))
                .category(Category::Custom("custom".into()))
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct IfMocked;

    impl Command for IfMocked {
        fn name(&self) -> &str {
            "if"
        }

        fn description(&self) -> &str {
            "Mock if command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("if")
                .required("cond", SyntaxShape::MathExpression, "Condition to check.")
                .required(
                    "then_block",
                    SyntaxShape::Block,
                    "Block to run if check succeeds.",
                )
                .optional(
                    "else_expression",
                    SyntaxShape::Keyword(
                        b"else".to_vec(),
                        Box::new(SyntaxShape::OneOf(vec![
                            SyntaxShape::Block,
                            SyntaxShape::Expression,
                        ])),
                    ),
                    "Expression or block to run if check fails.",
                )
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }

        fn command_type(&self) -> CommandType {
            CommandType::Keyword
        }

        fn is_const(&self) -> bool {
            true
        }

        fn run_const(
            &self,
            _working_set: &StateWorkingSet,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            panic!("Should not be called!")
        }
    }

    #[derive(Clone)]
    pub struct TryMocked;

    impl Command for TryMocked {
        fn name(&self) -> &str {
            "try"
        }

        fn description(&self) -> &str {
            "Mock try command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            let clause = |name: &[u8]| {
                SyntaxShape::Keyword(
                    name.to_vec(),
                    Box::new(SyntaxShape::OneOf(vec![
                        SyntaxShape::Closure(None),
                        SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    ])),
                )
            };
            let clauses = SyntaxShape::OneOf(vec![clause(b"catch"), clause(b"finally")]);
            Signature::build("try")
                .required("try_block", SyntaxShape::Block, "Block to run.")
                .optional(
                    "catch",
                    clauses.clone(),
                    "Closure to run if try block fails.",
                )
                .optional("finally", clauses, "Closure to run anyway.")
                .category(Category::Core)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }

        fn command_type(&self) -> CommandType {
            CommandType::Keyword
        }
    }

    #[derive(Clone)]
    pub struct MatchMocked;

    impl Command for MatchMocked {
        fn name(&self) -> &str {
            "match"
        }

        fn description(&self) -> &str {
            "Conditionally run a block on a matched value."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("match")
                .input_output_types(vec![(Type::Any, Type::Any)])
                .required("value", SyntaxShape::Any, "Value to check.")
                .required(
                    "match_block",
                    SyntaxShape::MatchBlock,
                    "Block to run if check succeeds.",
                )
                .category(Category::Core)
        }

        fn command_type(&self) -> CommandType {
            CommandType::Keyword
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    pub struct Where;

    impl Command for Where {
        fn name(&self) -> &str {
            "where"
        }

        fn description(&self) -> &str {
            "Mock `where` command."
        }

        fn signature(&self) -> nu_protocol::Signature {
            Signature::build("where")
                .input_output_types(vec![
                    (
                        Type::List(Box::new(Type::Any)),
                        Type::List(Box::new(Type::Any)),
                    ),
                    (Type::table(), Type::table()),
                    (Type::Range, Type::Any),
                ])
                .required(
                    "condition",
                    SyntaxShape::RowCondition,
                    "Filter row condition or closure.",
                )
                .allow_variants_without_examples(true)
                .category(Category::Filters)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }
}

#[cfg(test)]
mod input_types {
    use super::*;
    use mock::*;
    use nu_protocol::ast::Argument;

    fn add_declarations(engine_state: &mut EngineState) {
        let delta = {
            let mut working_set = StateWorkingSet::new(engine_state);
            working_set.add_decl(Box::new(Let));
            working_set.add_decl(Box::new(Def));
            working_set.add_decl(Box::new(AggCustom));
            working_set.add_decl(Box::new(GroupByCustom));
            working_set.add_decl(Box::new(GroupBy));
            working_set.add_decl(Box::new(LsTest));
            working_set.add_decl(Box::new(ToCustom));
            working_set.add_decl(Box::new(AggMin));
            working_set.add_decl(Box::new(Collect));
            working_set.add_decl(Box::new(WithColumn));
            working_set.add_decl(Box::new(IfMocked));
            working_set.add_decl(Box::new(MatchMocked));
            working_set.add_decl(Box::new(Mut));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");
    }

    #[test]
    fn call_non_custom_types_test() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let input = "ls | group-by name";

        let block = parse(&mut working_set, None, input.as_bytes(), true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1);

        let pipeline = &block.pipelines[0];
        assert_eq!(pipeline.len(), 2);
        assert!(pipeline.elements[0].redirection.is_none());
        assert!(pipeline.elements[1].redirection.is_none());

        match &pipeline.elements[0].expr.expr {
            Expr::Call(call) => {
                let expected_id = working_set.find_decl(b"ls").unwrap();
                assert_eq!(call.decl_id, expected_id)
            }
            _ => panic!("Expected expression Call not found"),
        }

        match &pipeline.elements[1].expr.expr {
            Expr::Call(call) => {
                let expected_id = working_set.find_decl(b"group-by").unwrap();
                assert_eq!(call.decl_id, expected_id)
            }
            _ => panic!("Expected expression Call not found"),
        }
    }

    #[test]
    fn nested_operations_test() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let (block, delta) = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let input = r#"ls | to-custom | group-by name other | agg ("b" | min)"#;
            let block = parse(&mut working_set, None, input.as_bytes(), true);

            (block, working_set.render())
        };

        engine_state.merge_delta(delta).unwrap();

        let pipeline = &block.pipelines[0];
        assert!(pipeline.elements[3].redirection.is_none());
        match &pipeline.elements[3].expr.expr {
            Expr::Call(call) => {
                let arg = &call.arguments[0];
                match arg {
                    Argument::Positional(a) => match &a.expr {
                        Expr::FullCellPath(path) => match &path.head.expr {
                            Expr::Subexpression(id) => {
                                let block = engine_state.get_block(*id);

                                let pipeline = &block.pipelines[0];
                                assert_eq!(pipeline.len(), 2);
                                assert!(pipeline.elements[1].redirection.is_none());

                                match &pipeline.elements[1].expr.expr {
                                    Expr::Call(call) => {
                                        let working_set = StateWorkingSet::new(&engine_state);
                                        let expected_id = working_set.find_decl(b"min").unwrap();
                                        assert_eq!(call.decl_id, expected_id)
                                    }
                                    _ => panic!("Expected expression Call not found"),
                                }
                            }
                            _ => panic!("Expected Subexpression not found"),
                        },
                        _ => panic!("Expected FullCellPath not found"),
                    },
                    _ => panic!("Expected Argument Positional not found"),
                }
            }
            _ => panic!("Expected expression Call not found"),
        }
    }

    #[test]
    fn call_with_list_test() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let input = r#"[[a b]; [1 2] [3 4]] | to-custom | with-column [ ("a" | min) ("b" | min) ] | collect"#;

        let block = parse(&mut working_set, None, input.as_bytes(), true);

        assert!(working_set.parse_errors.is_empty());
        assert_eq!(block.len(), 1);

        let pipeline = &block.pipelines[0];
        assert!(pipeline.elements[2].redirection.is_none());
        assert!(pipeline.elements[3].redirection.is_none());

        match &pipeline.elements[2].expr.expr {
            Expr::Call(call) => {
                let expected_id = working_set.find_decl(b"with-column").unwrap();
                assert_eq!(call.decl_id, expected_id)
            }
            _ => panic!("Expected expression Call not found"),
        }

        match &pipeline.elements[3].expr.expr {
            Expr::Call(call) => {
                let expected_id = working_set.find_decl(b"collect").unwrap();
                assert_eq!(call.decl_id, expected_id)
            }
            _ => panic!("Expected expression Call not found"),
        }
    }

    #[test]
    fn comments_within_blocks_test() {
        // https://github.com/nushell/nushell/issues/15305
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let input = "def dummy []: int -> int { $in }";
        parse(&mut working_set, None, input.as_bytes(), true);

        for prefix in ["let ", "mut ", "mut foo = 1; $"] {
            let input = format!(
                "{prefix}foo = 1 |
                # comment
                dummy"
            );
            let block = parse(&mut working_set, None, input.as_bytes(), true);
            let last_expr = &block.pipelines.last().unwrap().elements[0].expr.expr;
            let block_expr = match last_expr {
                Expr::Call(call) => {
                    assert_eq!(call.arguments.len(), 2);
                    call.arguments[1].expr().unwrap()
                }
                Expr::BinaryOp(_, _, rhs) => rhs.as_ref(),
                _ => panic!("Unexpected expression: {last_expr:?}"),
            };
            let block_id = match block_expr.expr {
                Expr::Block(block_id) | Expr::Subexpression(block_id) => block_id,
                _ => panic!("Unexpected expression: {block_expr:?}"),
            };
            let rhs_expr = working_set.get_block(block_id);
            assert_eq!(rhs_expr.pipelines.len(), 1);
            assert_eq!(rhs_expr.pipelines[0].elements.len(), 2);
            assert!(working_set.parse_errors.is_empty());
        }
    }

    #[test]
    fn operations_within_blocks_test() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let inputs = vec![
            "let a = 'b'; ($a == 'b') or ($a == 'b')",
            "let a = 'b'; ($a == 'b') or ($a == 'b') and ($a == 'b')",
            "let a = 1; ($a == 1) or ($a == 2) and ($a == 3)",
            "let a = 'b'; if ($a == 'b') or ($a == 'b') { true } else { false }",
            "let a = 1; if ($a == 1) or ($a > 0) { true } else { false }",
        ];

        for input in inputs {
            let block = parse(&mut working_set, None, input.as_bytes(), true);

            assert!(working_set.parse_errors.is_empty());
            assert_eq!(block.len(), 2, "testing: {input}");
        }
    }

    #[test]
    fn closure_in_block_position_errors_correctly() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let inputs = ["if true { || print hi }", "if true { |x| $x }"];

        for input in inputs {
            parse(&mut working_set, None, input.as_bytes(), true);
            assert!(
                matches!(
                    working_set.parse_errors.first(),
                    Some(ParseError::Mismatch(_, _, _))
                ),
                "testing: {input}"
            );
        }
    }

    #[test]
    fn else_errors_correctly() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(
            &mut working_set,
            None,
            b"if false { 'a' } else { $foo }",
            true,
        );

        assert!(matches!(
            working_set.parse_errors.first(),
            Some(ParseError::VariableNotFound(_, _))
        ));

        let element = &block
            .pipelines
            .first()
            .unwrap()
            .elements
            .first()
            .unwrap()
            .expr;
        let Expr::Call(call) = &element.expr else {
            panic!("Expected Expr::Call, but found {:?}", element.expr);
        };
        let Expr::Keyword(else_kwd) = &call
            .arguments
            .get(2)
            .expect("This call of `if` should have 3 arguments")
            .expr()
            .unwrap()
            .expr
        else {
            panic!("Expected Expr::Keyword");
        };
        assert!(!matches!(else_kwd.expr.expr, Expr::Garbage))
    }

    #[test]
    fn else_if_errors_correctly() {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);

        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(
            &mut working_set,
            None,
            b"if false { 'a' } else $foo { 'b' }",
            true,
        );

        assert!(matches!(
            working_set.parse_errors.first(),
            Some(ParseError::VariableNotFound(_, _))
        ));
    }

    #[rstest]
    #[case::input_output(b"def q []: int -> int {1}", false)]
    #[case::input_output(b"def q [x: bool]: int -> int {2}", false)]
    #[case::input_output(b"def q []: string -> string {'qwe'}", false)]
    #[case::input_output(b"def q []: nothing -> nothing {null}", false)]
    #[case::input_output(b"def q []: list<string> -> list<string> {[]}", false)]
    #[case::input_output(
        b"def q []: record<a: int b: int> -> record<c: int e: int> {{c: 1 e: 1}}",
        false
    )]
    #[case::input_output(
        b"def q []: table<a: int b: int> -> table<c: int e: int> {[{c: 1 e: 1}]}",
        false
    )]
    #[case::input_output(
        b"def q []: nothing -> record<c: record<a: int b: int> e: int> {{c: {a: 1 b: 2} e: 1}}",
        false
    )]
    #[case::input_output_pass_through(b"def q []: int -> int {}", false)]
    #[case::input_output_pass_through(b"def q []: string -> string {}", false)]
    #[case::input_output_pass_through(b"def q []: [int -> int, string -> string] {}", false)]
    #[case::input_output_pass_through(b"def q []: [int -> string, string -> int] {}", true)]
    #[case::input_output_pass_through(
        b"def q []: record<a: int, b: string> -> record<a: int, b: string> {}",
        false
    )]
    #[case::input_output_pass_through_incorrect(b"def q []: int -> nothing {}", true)]
    #[case::input_output_pass_through_incorrect(b"def q []: nothing -> int {}", true)]
    #[case::input_output(b"def q []: nothing -> list<string {[]}", true)]
    #[case::input_output(b"def q []: nothing -> record<c: int e: int {{c: 1 e: 1}}", true)]
    #[case::input_output(b"def q []: record<c: int e: int -> record<a: int> {{a: 1}}", true)]
    #[case::input_output(b"def q []: nothing -> record<a: record<a: int> {{a: {a: 1}}}", true)]
    #[case::input_output(b"def q []: int []}", true)]
    #[case::input_output(b"def q []: bool {[]", true)]
    // Type signature variants with whitespace between inputs and `:`
    #[case::input_output(b"def q [] : int -> int {1}", false)]
    #[case::input_output(b"def q [x: bool] : int -> int {2}", false)]
    #[case::input_output(b"def q []\t   : string -> string {'qwe'}", false)]
    #[case::input_output(b"def q []  \t : nothing -> nothing {null}", false)]
    #[case::input_output(b"def q [] \t: list<string> -> list<string> {[]}", false)]
    #[case::input_output(
        b"def q []\t: record<a: int b: int> -> record<c: int e: int> {{c: 1 e: 1}}",
        false
    )]
    #[case::input_output(
        b"def q [] : table<a: int b: int> -> table<c: int e: int> {[{c: 1 e: 1}]}",
        false
    )]
    #[case::input_output(
        b"def q [] : nothing -> record<c: record<a: int b: int> e: int> {{c: {a: 1 b: 2} e: 1}}",
        false
    )]
    #[case::input_output(b"def q [] : nothing -> list<string {[]}", true)]
    #[case::input_output(b"def q [] : nothing -> record<c: int e: int {{c: 1 e: 1}}", true)]
    #[case::input_output(b"def q [] : record<c: int e: int -> record<a: int> {{a: 1}}", true)]
    #[case::input_output(b"def q [] : nothing -> record<a: record<a: int> {{a: {a: 1}}}", true)]
    #[case::input_output(b"def q [] : int []}", true)]
    #[case::input_output(b"def q [] : bool {[]", true)]
    // No input-output type signature
    #[case::input_output(b"def qq [] {[]}", false)]
    #[case::input_output(b"def q [] []}", true)]
    #[case::input_output(b"def q [] {", true)]
    #[case::input_output(b"def q []: []}", true)]
    #[case::input_output(b"def q [] int {}", true)]
    #[case::input_output(b"def q [x: string, y: int] {{c: 1 e: 1}}", false)]
    #[case::input_output(b"def q [x: string, y: int]: {}", true)]
    #[case::input_output(b"def q [x: string, y: int] {a: {a: 1}}", true)]
    #[case::input_output(b"def foo {3}", true)]
    #[case::vardecl(b"let a: int = 1", false)]
    #[case::vardecl(b"let a: string = 'qwe'", false)]
    #[case::vardecl(b"let a: nothing = null", false)]
    #[case::vardecl(b"let a: list<string> = []", false)]
    #[case::vardecl(b"let a: record<a: int b: int> = {a: 1 b: 1}", false)]
    #[case::vardecl(
        b"let a: record<c: record<a: int b: int> e: int> = {c: {a: 1 b: 2} e: 1}",
        false
    )]
    #[case::vardecl(b"let a: table<a: int b: int> = [[a b]; [1 1]]", false)]
    #[case::vardecl(b"let a: list<string asd> = []", true)]
    #[case::vardecl(b"let a: record<a: int b: record<a: int> = {a: 1 b: {a: 1}}", true)]
    #[case::opt_param_is_nullable(b"def f [p?: int] { mut x = $p; $x = null }", false)]
    #[case::flag_with_type_is_nullable(b"def f [--flag: int] { mut x = $flag; $x = null }", false)]
    #[case::opt_param_with_default_is_not_nullable(
        b"def f [p?: int = 42] { mut x = $p; $x = null }",
        true
    )]
    #[case::flag_with_type_and_default_is_not_nullable(
        b"def f [--flag: int = 42] { mut x = $flag; $x = null }",
        true
    )]
    #[case::multiple_output_command_to_variable_oneof(
        br#"
            def str-or-int []: [nothing -> int, nothing -> string] { if (random bool) { 42 } else { "hello" } }
            mut x = str-or-int
            $x = "string"
            $x = 42
        "#,
        false
    )]
    #[case::multiple_output_command_to_variable_not_any(
        br#"
            def str-or-int []: [nothing -> int, nothing -> string] { if (random bool) { 42 } else { "hello" } }
            mut x = str-or-int
            $x = [1 2 3]
        "#,
        true
    )]
    fn test_type_annotations(#[case] phrase: &[u8], #[case] expect_errors: bool) {
        let mut engine_state = EngineState::new();
        add_declarations(&mut engine_state);
        let mut working_set = StateWorkingSet::new(&engine_state);
        // this should not panic
        let _block = parse(&mut working_set, None, phrase, false);
        // check that no parse errors happened
        assert_eq!(
            !working_set.parse_errors.is_empty(),
            expect_errors,
            "Got errors {:?}",
            working_set.parse_errors
        )
    }
}

#[cfg(test)]
mod operator {
    use super::*;

    #[rstest]
    #[case(br#""abc" < "bca""#, "string < string")]
    #[case(br#""abc" <= "bca""#, "string <= string")]
    #[case(br#""abc" > "bca""#, "string > string")]
    #[case(br#""abc" >= "bca""#, "string >= string")]
    fn parse_comparison_operators_with_string_and_string(
        #[case] expr: &[u8],
        #[case] test_tag: &str,
    ) {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(&mut working_set, None, expr, false);
        assert_eq!(
            working_set.parse_errors.len(),
            0,
            "{test_tag}: expected to be parsed successfully, but failed."
        );
    }
}

mod record {
    use super::*;

    use nu_protocol::ast::RecordItem;

    #[rstest]
    #[case(b"{ :: x }", "Invalid literal")] // Key is bare colon
    #[case(b"{ a: x:y }", "Invalid literal")] // Value is bare word with colon
    #[case(b"{ a: x('y'):z }", "Invalid literal")] // Value is bare string interpolation with colon
    #[case(b"{ ;: x }", "Unexpected token in record")] // Key is a non-item token
    #[case(b"{ a: || }", "Unexpected token in record value")] // Value is a non-item token
    fn refuse_confusing_record(#[case] expr: &[u8], #[case] error: &str) {
        dbg!(String::from_utf8_lossy(expr));
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(&mut working_set, None, expr, false);
        assert_eq!(
            working_set.parse_errors.first().map(|e| e.to_string()),
            Some(error.to_string())
        );
    }

    #[rstest]
    #[case(b"{ a: 2024-07-23T22:54:54.532100627+02:00 b:xy }")]
    fn parse_datetime_in_record(#[case] expr: &[u8]) {
        dbg!(String::from_utf8_lossy(expr));
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, expr, false);
        assert!(working_set.parse_errors.is_empty());
        let pipeline_el_expr = &block
            .pipelines
            .first()
            .unwrap()
            .elements
            .first()
            .unwrap()
            .expr
            .expr;
        dbg!(pipeline_el_expr);
        match pipeline_el_expr {
            Expr::FullCellPath(v) => match &v.head.expr {
                Expr::Record(fields) => assert!(matches!(
                    fields[0],
                    RecordItem::Pair(_, Expression { ty: Type::Date, .. })
                )),
                _ => panic!("Expected record head"),
            },
            _ => panic!("Expected full cell path"),
        }
    }

    /// Regression test for https://github.com/nushell/nushell/issues/15243
    #[test]
    fn record_terminate_loop() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(&mut working_set, None, b"{a:b}/", false);
        assert_eq!(
            working_set.parse_errors.first().map(|e| e.to_string()),
            Some("Invalid characters after closing delimiter".to_string())
        );
    }

    /// https://github.com/nushell/nushell/issues/16713
    #[test]
    fn garbage_span_of_incomplete_math_op() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, b"$ a", false);
        let pipeline_el_expr = &block
            .pipelines
            .first()
            .unwrap()
            .elements
            .first()
            .unwrap()
            .expr
            .expr;
        let Expr::BinaryOp(_, op, rhs) = pipeline_el_expr else {
            panic!("Expected Expr::BinaryOp, but found {pipeline_el_expr:?}");
        };
        assert_ne!(op.span, rhs.span)
    }
}

#[test]
fn incomplete_math_reports_each_trailing_operator_once() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(&mut working_set, None, b"1 +; 2 + 3 *", false);

    let [
        ParseError::IncompleteMathExpression(first),
        ParseError::IncompleteMathExpression(second),
    ] = working_set.parse_errors.as_slice()
    else {
        panic!(
            "Expected one error per operator, got {:?}",
            working_set.parse_errors
        );
    };
    assert_eq!(working_set.get_span_contents(*first), b"+");
    assert_eq!(working_set.get_span_contents(*second), b"*");
}

#[test]
fn parse_let_in_pipeline() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    // This should parse without errors
    let block = parse(&mut working_set, None, b"ls | let files", true);

    assert!(
        working_set.parse_errors.is_empty(),
        "Parse errors: {:?}",
        working_set.parse_errors
    );

    // Check that we have a pipeline with two elements
    assert_eq!(block.pipelines.len(), 1);
    let pipeline = &block.pipelines[0];
    assert_eq!(pipeline.elements.len(), 2);

    // Both elements should be external calls since ls and let are not declared
    assert!(matches!(
        pipeline.elements[0].expr.expr,
        Expr::ExternalCall(_, _)
    ));
    assert!(matches!(
        pipeline.elements[1].expr.expr,
        Expr::ExternalCall(_, _)
    ));
}

#[test]
fn empty_closure_as_row_condition() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Where));
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, b"[0 1 2] | where {}", true);

    assert_eq!(working_set.parse_errors.as_slice(), &[]);
    let [pipeline] = block.pipelines.as_slice() else {
        panic!("Expected exactly one pipeline")
    };
    let [_, where_call] = pipeline.elements.as_slice() else {
        panic!("Expected exactly two pipeline elements")
    };
    let Expr::Call(where_call) = &where_call.expr.expr else {
        panic!("Expected a call expression")
    };
    let [Argument::Positional(arg)] = where_call.arguments.as_slice() else {
        panic!("Expected exactly one positional argument and no other argument")
    };
    assert!(matches!(arg.expr, Expr::RowCondition(_) | Expr::Closure(_)))
}

#[rstest]
#[case("if true { 2 }", &[Type::Int, Type::Nothing])]
#[case("if true { 2 } else { 'foo' }", &[Type::Int, Type::String])]
#[case("
    def erase []: any -> any {}
    def foo []: [int -> string, list<int> -> list<string>] { erase }
    
    [1, 2, 3] | if true { foo } else { }
    ",
    &[Type::list(Type::String), Type::list(Type::Int)]
)]
#[case(r#"
    match 1 {
        1 => 1,
        2 => "foo",
        3 => [1, 2, 3],
    }
    "#,
    &[Type::Int, Type::String, Type::list(Type::Int), Type::Nothing]
)]
fn conditional_branch_types(#[case] code: &str, #[case] expected_tys: &[Type]) {
    use nu_protocol::TypeSet;

    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);

    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(MatchMocked));

    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);

    let block = parse(&mut working_set, None, code.as_bytes(), true);

    assert_eq!(working_set.parse_errors.as_slice(), &[]);

    let expected_ty = expected_tys
        .iter()
        .cloned()
        .reduce(Type::union)
        .expect("at least one type should have been expected");

    let out_ty = block.output_type();

    assert_eq!(out_ty, expected_ty);
}

fn engine_with_def_and_extern() -> EngineState {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Extern));
    let _ = engine_state.merge_delta(working_set.render());

    engine_state
}

/// Whether a signature was reported as having more than one default value.
fn reports_extra_default_value(working_set: &StateWorkingSet) -> bool {
    working_set.parse_errors.iter().any(|error| {
        matches!(error, ParseError::LabeledErrorWithHelp { error, .. }
            if error == "A positional parameter or flag can have at most one default value.")
    })
}

#[rstest]
#[case::positional("def cmd [arg = 1 = 2] { $arg }")]
#[case::flag("def cmd [--flag = 1 = 2] { $flag }")]
#[case::typed("def cmd [arg: int = 1 = 2 = 3] { $arg }")]
// The first argument's default must not make the second one's count as extra.
#[case::second_param("def cmd [a = 1, b = 2 = 3] { $a }")]
#[case::extern_positional("extern cmd [arg = 1 = 2]")]
#[case::extern_flag("extern cmd [--flag = 1 = 2]")]
#[case::closure("{|a = 1 = 2| $a}")]
fn rejects_multiple_default_values(#[case] source: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        reports_extra_default_value(&working_set),
        "expected extra default value diagnostic, got {:?}",
        working_set.parse_errors
    );
}

// The value of a rejected extra default must be skipped rather than parsed as
// a new parameter, so only the duplicate default diagnostic is reported.
#[rstest]
#[case::positional("def cmd [a = 1 = 2] { $a }")]
#[case::flag("def cmd [--flag = 1 = 2] { $flag }")]
#[case::extern_positional("extern cmd [a = 1 = 2]")]
#[case::closure("{|a = 1 = 2| $a}")]
fn extra_default_value_reports_a_single_error(#[case] source: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert_eq!(
        working_set.parse_errors.len(),
        1,
        "expected exactly one error, got {:?}",
        working_set.parse_errors
    );
    assert!(
        reports_extra_default_value(&working_set),
        "expected extra default value diagnostic, got {:?}",
        working_set.parse_errors
    );
}

#[test]
fn extra_default_value_keeps_the_first_default_and_adds_no_parameter() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, b"def cmd [a = 1 = 2] { $a }", false);

    let decl_id = working_set
        .find_decl(b"cmd")
        .expect("`cmd` should be declared");
    let signature = working_set.get_decl(decl_id).signature();

    assert!(
        signature.required_positional.is_empty(),
        "{:?}",
        signature.required_positional
    );
    assert_eq!(signature.optional_positional.len(), 1);
    let arg = &signature.optional_positional[0];
    assert_eq!(arg.name, "a");
    assert!(
        matches!(arg.default_value, Some(Value::Int { val: 1, .. })),
        "{:?}",
        arg.default_value
    );
}

/// Names of all positional parameters in declaration order: required, then
/// optional, then rest.
fn positional_names(signature: &Signature) -> Vec<&str> {
    signature
        .required_positional
        .iter()
        .chain(&signature.optional_positional)
        .chain(&signature.rest_positional)
        .map(|arg| arg.name.as_str())
        .collect()
}

// A malformed parameter is reported once, and the tokens following the error
// must not be parsed as new parameters.
#[rstest]
#[case::extra_default("def cmd [a = 1 = 2] { $a }", &["a"])]
#[case::extra_defaults("def cmd [a = 1 = 2 = 3] { $a }", &["a"])]
#[case::type_after_default("def cmd [a = 1 : string] { $a }", &["a"])]
#[case::type_after_extra_default("def cmd [a = 1 = 2 : int] { $a }", &["a"])]
#[case::leading_default("def cmd [= 1] { 1 }", &[])]
#[case::leading_default_then_param("def cmd [= 1, b = 2] { $b }", &["b"])]
#[case::missing_extra_default("def cmd [a = 1 = , b = 3] { $b }", &["a", "b"])]
#[case::missing_extra_default_typed("def cmd [a = 1 =, b: int = 3] { $b }", &["a", "b"])]
#[case::invalid_short_flag_default("def cmd [--a(-bc) = 1] { }", &[])]
// `extern` signatures always get an implicit `args` rest parameter.
#[case::extern_leading_default("extern cmd [= 1]", &["args"])]
#[case::extern_type_after_default("extern cmd [a = 1 : string]", &["a", "args"])]
fn malformed_signature_reports_one_error_without_inventing_params(
    #[case] source: &str,
    #[case] expected_names: &[&str],
) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert_eq!(
        working_set.parse_errors.len(),
        1,
        "expected exactly one error, got {:?}",
        working_set.parse_errors
    );
    let decl_id = working_set
        .find_decl(b"cmd")
        .expect("`cmd` should be declared");
    let signature = working_set.get_decl(decl_id).signature();
    assert_eq!(positional_names(&signature), expected_names);
}

// A flag whose declaration failed must not let its `:`/`=` modify the
// previous parameter.
#[test]
fn failed_flag_does_not_modify_previous_param() {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(
        &mut working_set,
        None,
        b"def cmd [x: int = 1, --a(-bc): string = 2] { $x }",
        false,
    );

    assert_eq!(
        working_set.parse_errors.len(),
        1,
        "expected exactly one error, got {:?}",
        working_set.parse_errors
    );
    let decl_id = working_set
        .find_decl(b"cmd")
        .expect("`cmd` should be declared");
    let signature = working_set.get_decl(decl_id).signature();
    assert_eq!(signature.optional_positional.len(), 1);
    let arg = &signature.optional_positional[0];
    assert_eq!(arg.name, "x");
    assert_eq!(arg.shape, SyntaxShape::Int);
    assert!(
        matches!(arg.default_value, Some(Value::Int { val: 1, .. })),
        "{:?}",
        arg.default_value
    );
}

#[rstest]
#[case::type_after_default("{|a = 1 : string| $a}")]
#[case::leading_default("{|= 1| 1}")]
#[case::missing_extra_default("{|a = 1 = , b = 2| $b}")]
fn malformed_closure_signature_reports_one_error(#[case] source: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert_eq!(
        working_set.parse_errors.len(),
        1,
        "expected exactly one error, got {:?}",
        working_set.parse_errors
    );
}

// A type annotation after a default value (`: string`) should also be rejected;
// it was previously accepted silently because the parse mode reset to `Arg`
// after a default value.
#[rstest]
#[case::positional("def cmd [a = 1 : string] { $a }")]
#[case::typed("def cmd [a: int = 1 : string] { $a }")]
#[case::flag("def cmd [--f = 1 : string] { $f }")]
fn rejects_type_annotation_after_default_value(#[case] source: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|error| matches!(error, ParseError::Expected("type", _))),
        "expected Expected(\"type\") error, got {:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::positional("def cmd [arg = 1] { $arg }")]
#[case::flag("def cmd [--flag = 1] { $flag }")]
#[case::distinct_params("def cmd [a = 1, b = 2] { $a }")]
// Commas between arguments are optional, so this is still two arguments with
// one default each rather than one argument with two defaults.
#[case::no_comma("def cmd [a = 1 b = 2] { $a }")]
#[case::extern_positional("extern cmd [arg = 1]")]
#[case::extern_flag("extern cmd [--flag = 1]")]
#[case::closure("{|a = 1| $a}")]
fn accepts_a_single_default_value(#[case] source: &str) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::def_single(b"def cmd [...rest = 1] { $rest }")]
#[case::extern_single(b"extern cmd [...rest = 1]")]
fn rest_positional_default_is_not_reported_as_a_duplicate(#[case] source: &[u8]) {
    // A single default on a rest positional should not trigger the duplicate
    // default value diagnostic. For `def`, the rest param gets its own
    // `AssignmentMismatch` error; for `extern`, defaults aren't stored in the
    // AST so nothing reports it (pre-existing behavior).
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source, false);

    assert!(
        !reports_extra_default_value(&working_set),
        "{:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::def_duplicate(b"def cmd [...rest = 1 = 2] { $rest }")]
#[case::extern_duplicate(b"extern cmd [...rest = 1 = 2]")]
fn rest_positional_duplicate_default_is_reported(#[case] source: &[u8]) {
    // Duplicate defaults on a rest positional should be caught even for
    // extern commands, where defaults aren't stored in the AST.
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source, false);

    assert!(
        reports_extra_default_value(&working_set),
        "{:?}",
        working_set.parse_errors
    );
}

#[test]
fn default_before_any_argument_is_reported_as_an_error() {
    // An `=` with no preceding parameter is an error: `def cmd [= 1, arg = 2]`
    // used to silently drop the `= 1` before this change.
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(
        &mut working_set,
        None,
        b"def cmd [= 1, arg = 2] { $arg }",
        false,
    );

    assert!(
        !working_set.parse_errors.is_empty(),
        "expected an error for a default value with no parameter, got {:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::malformed_table("[a b c; [1 2 3]]")]
#[case::between_items("[1; 2]")]
#[case::before_newline("[1;\n2]")]
#[case::before_variable("[1; $undefined]")]
#[case::leading("[;1]")]
#[case::trailing("[1;]")]
#[case::empty("[;]")]
#[case::repeated("[1;; 2]")]
#[case::nested_list("[[1; 2]]")]
#[case::external_argument("^foo [1; 2]")]
#[case::table_header("[[a; b]; [1]]")]
#[case::table_row("[[a b]; [1 2; 3 4]]")]
fn reject_invalid_list_semicolons(#[case] source: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    let error = working_set
        .parse_errors
        .first()
        .expect("a semicolon in a list must produce a parse error");
    assert!(
        matches!(error, ParseError::LabeledErrorWithHelp { error, .. }
            if error == "Unexpected semicolon in list"),
        "unexpected diagnostic: {error:?}"
    );
    assert_eq!(working_set.get_span_contents(error.span()), b";");
}

#[rstest]
#[case::plain("[[a b];]")]
#[case::whitespace("[[a b]; \n]")]
#[case::comment("[[a b]; # no rows\n]")]
#[case::empty_header("[[];]")]
fn table_without_rows_reports_missing_row(#[case] source: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        matches!(
            working_set.parse_errors.as_slice(),
            [ParseError::Expected("table row", _)]
        ),
        "unexpected diagnostics: {:?}",
        working_set.parse_errors
    );

    let span = working_set.parse_errors[0].span();
    assert_eq!(span.start, span.end);
    assert!(span.start > 0);
    assert_eq!(
        working_set.get_span_contents(Span::new(span.start - 1, span.start)),
        b";"
    );
}

#[rstest]
#[case::double_quoted(r#"["a;b" 2]"#)]
#[case::single_quoted("['a;b' 2]")]
#[case::backtick_quoted("[`a;b` 2]")]
#[case::raw_string("[r#'a;b'# 2]")]
#[case::interpolation(r#"[$"(1; 2)" 3]"#)]
#[case::comment("[1 # ; ignored\n 2]")]
#[case::subexpression("[(1; 2) 3]")]
#[case::closure("[{1; 2} 3]")]
#[case::nested_table("[[[a]; [1]] 2]")]
#[case::table_separator("[[a]; [1]]")]
#[case::table_quoted_header(r#"[["a;b"]; [1]]"#)]
#[case::table_subexpression_cell("[[a]; [(1; 2)]]")]
#[case::table_nested_table_cell("[[a]; [[[b]; [1]]]]")]
fn accept_valid_list_semicolons(#[case] source: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::between_items("[1; 2]")]
#[case::before_newline("[1;\n2]")]
#[case::leading("[;1]")]
#[case::trailing("[1;]")]
#[case::empty("[;]")]
#[case::repeated("[1;; 2]")]
#[case::nested_list("[[1; 2]]")]
#[case::nested_record("[{a: [1; 2]}]")]
#[case::ignore_rest("[1 ..; 2]")]
#[case::capture_rest("[1 ..$rest; 2]")]
fn reject_invalid_list_pattern_semicolons(#[case] pattern: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let source = format!("match [] {{ {pattern} => true, _ => false }}");
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    let error = working_set
        .parse_errors
        .first()
        .expect("a semicolon in a list pattern must produce a parse error");
    assert!(
        matches!(error, ParseError::LabeledErrorWithHelp { error, .. }
            if error == "Unexpected semicolon in list pattern"),
        "unexpected diagnostic: {error:?}"
    );
    assert_eq!(working_set.get_span_contents(error.span()), b";");
}

#[rstest]
#[case::double_quoted(r#"["a;b" 2]"#)]
#[case::single_quoted("['a;b' 2]")]
#[case::backtick_quoted("[`a;b` 2]")]
#[case::raw_string("[r#'a;b'# 2]")]
#[case::comment("[1 # ; ignored\n 2]")]
#[case::constant_subexpression("[(1; 2)]")]
#[case::nested_list(r#"[["a;b"]]"#)]
#[case::nested_record(r#"[{a: "b;c"}]"#)]
#[case::ignore_rest("[1 ..]")]
#[case::capture_rest("[1 ..$rest]")]
fn accept_valid_list_pattern_semicolons(#[case] pattern: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let source = format!("match [] {{ {pattern} => true, _ => false }}");
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
}

/// A second `..` or `..$name` in one list pattern gives one error at the extra rest. The arm
/// body can still use the extra rest's variable without also getting "Variable not found".
#[rstest]
#[case::ignore("[.., 2, ..] => true", "..")]
#[case::capture("[..$a, 2, ..$b] => $b", "..$b")]
fn reject_second_list_pattern_rest(#[case] arm: &str, #[case] extra_rest: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let source = format!("match [] {{ {arm}, _ => false }}");
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    let [error] = working_set.parse_errors.as_slice() else {
        panic!(
            "expected one parse error, got {:?}",
            working_set.parse_errors
        );
    };
    assert!(
        matches!(error, ParseError::LabeledErrorWithHelp { error, .. }
            if error == "`..` can only be used once per list pattern"),
        "unexpected diagnostic: {error:?}"
    );
    assert_eq!(
        working_set.get_span_contents(error.span()),
        extra_rest.as_bytes()
    );
}

#[test]
fn record_semicolon_gives_separator_help() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(
        &mut working_set,
        None,
        b"{ show_banner: false; table_mode: rounded }",
        false,
    );
    assert!(!working_set.parse_errors.is_empty());
    let err = format!("{:?}", working_set.parse_errors[0]);
    assert!(
        err.contains("semicolon")
            || err.contains("`;`")
            || err.contains("Record")
            || err.contains("record"),
        "expected record separator help, got {err}"
    );
}

#[test]
fn explicit_record_invalid_value_token_errors() {
    // Record context must reject non-item tokens as values (not silent parse).
    // Nested `{ show_banner false }` can still parse as a closure; the
    // refuse_confusing_record suite covers more shapes — this guards the
    // value-token path with an assertion.
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, b"{ a: || }", false);
    assert!(
        !working_set.parse_errors.is_empty(),
        "expected parse error for invalid record value token"
    );
    let err = working_set.parse_errors[0].to_string();
    assert!(
        err.contains("Unexpected token") || err.contains("record"),
        "expected record value token error, got {err}"
    );
}

#[test]
fn empty_and_complete_lines_error_kinds() {
    // Complete inputs should not leave Unclosed/UnexpectedEof hanging; incomplete
    // open blocks should.
    let engine_state = EngineState::new();

    let mut empty = StateWorkingSet::new(&engine_state);
    parse(&mut empty, None, b"", false);
    assert!(
        empty.parse_errors.is_empty(),
        "empty source should not produce parse errors, got {:?}",
        empty.parse_errors
    );

    let mut one = StateWorkingSet::new(&engine_state);
    parse(&mut one, None, b"1", false);
    assert!(
        one.parse_errors.is_empty(),
        "literal `1` should parse cleanly, got {:?}",
        one.parse_errors
    );

    let mut unclosed = StateWorkingSet::new(&engine_state);
    parse(&mut unclosed, None, b"def f [] {", false);
    assert!(
        unclosed
            .parse_errors
            .iter()
            .any(|e| matches!(e, ParseError::Unclosed(..) | ParseError::UnexpectedEof(..))),
        "open block should be Unclosed/UnexpectedEof, got {:?}",
        unclosed.parse_errors
    );
}

#[rstest]
#[case::quoted_name("\"foo\"")]
#[case::backtick_name("`foo`")]
#[case::escaped_name("\"foo\\u{2D}bar\"")]
pub fn parse_name_check_leaves_no_file_in_the_state(#[case] name: &str) {
    // The name check reads the head word of the name, to see whether the call site would read
    // that word as a value. It has to read it without leaving a file in the state it checks.
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));

    let _ = parse(
        &mut working_set,
        None,
        format!("def {name} [] {{}}").as_bytes(),
        false,
    );

    let left = working_set
        .files()
        .filter(|file| file.name.starts_with("command name"))
        .map(|file| file.name.to_string())
        .collect::<Vec<_>>();

    assert!(left.is_empty(), "{name:?} left {left:?} in the state");
}

#[test]
pub fn parse_name_check_leaves_no_block_in_the_state() {
    // A range bound such as `(foo)` is parsed as a subexpression, which adds a block. The name
    // check must not leave that block in the state it checks.
    let blocks_after = |source: &str| {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(Alias));
        working_set.add_decl(Box::new(AttrEcho));
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        working_set.num_blocks()
    };

    assert_eq!(
        blocks_after(r#"alias "x..(foo)" = attr echo"#),
        blocks_after("alias foo = attr echo"),
    );
}

/// A match block's type includes `nothing` unless an arm matches every value. A guarded `_` can
/// still fall through, so it doesn't count.
#[rstest]
#[case::wildcard("_ => 1", "int")]
#[case::variable("$x => 1", "int")]
#[case::guarded_wildcard("_ if false => 1", "oneof<int, nothing>")]
fn match_block_type_with_a_guard(#[case] arm: &str, #[case] ty: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let source = format!("match 1 {{ {arm} }}");
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );

    let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
        panic!("expected a call to `match`");
    };
    let match_block = call.positional_iter().nth(1).expect("a match block");
    assert_eq!(match_block.ty.to_string(), ty);
}

/// A range pattern without a start starts at 0, so it warns: such a pattern once matched every
/// number up to its end. A pattern the range warning already covers, like the empty `..-1.5`,
/// gets only that warning.
#[rstest]
#[case::no_start("..0", &["RangePatternWithoutStart"])]
#[case::no_start_exclusive("..<5", &["RangePatternWithoutStart"])]
#[case::no_start_negative_int_end("..-3", &["RangePatternWithoutStart"])]
#[case::no_start_empty_float("..-1.5", &["RangeCountsDown"])]
#[case::negative_start("-5..0", &[])]
#[case::zero_start("0..5", &[])]
fn range_pattern_without_start_warns(#[case] pattern: &str, #[case] warnings: &[&str]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let source = format!("match 1 {{ {pattern} => 1, _ => 2 }}");
    parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );

    let names: Vec<&str> = working_set
        .parse_warnings
        .iter()
        .map(|warning| match warning {
            ParseWarning::RangePatternWithoutStart { .. } => "RangePatternWithoutStart",
            ParseWarning::RangeCountsDown { .. } => "RangeCountsDown",
            _ => "other",
        })
        .collect();
    assert_eq!(names, warnings);
}

/// `Traverse` reaches the expression in a match guard.
#[test]
fn traverse_reaches_a_match_guard() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let block = parse(
        &mut working_set,
        None,
        b"match 1 { $x if $x > 0 => 1 }",
        false,
    );
    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );

    let is_comparison = |expr: &Expression| matches!(expr.expr, Expr::BinaryOp(..));
    let found = block.find_map(&working_set, &|expr| {
        if is_comparison(expr) {
            ControlFlow::Break(Some(expr.span))
        } else {
            ControlFlow::Continue(())
        }
    });
    let mut all = vec![];
    block.flat_map(
        &working_set,
        &|expr| {
            if is_comparison(expr) {
                vec![expr.span]
            } else {
                vec![]
            }
        },
        &mut all,
    );

    let guard: &[u8] = b"$x > 0";
    assert_eq!(
        found.map(|span| working_set.get_span_contents(span)),
        Some(guard)
    );
    assert_eq!(
        all.iter()
            .map(|span| working_set.get_span_contents(*span))
            .collect::<Vec<_>>(),
        [guard]
    );
}

/// Flattening (what the highlighter colors) covers a match guard, in source order.
#[test]
fn flatten_includes_a_match_guard() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(MatchMocked));
    let block = parse(
        &mut working_set,
        None,
        b"match 1 { $x if $x > 0 => 1 }",
        false,
    );
    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );

    let shapes: Vec<_> = flatten_block(&working_set, &block)
        .into_iter()
        .map(|(span, shape)| {
            (
                String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned(),
                shape.as_str().to_string(),
            )
        })
        .collect();
    let expected = [
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("$x", "shape_vardecl"),
        (" ", "shape_block"),
        ("if", "shape_keyword"),
        (" ", "shape_block"),
        ("$x", "shape_variable"),
        (">", "shape_operator"),
        ("0", "shape_int"),
        (" => ", "shape_block"),
        ("1", "shape_int"),
        (" }", "shape_block"),
    ]
    .map(|(text, shape)| (text.to_string(), shape.to_string()));
    assert_eq!(shapes, expected);
}

/// A keyword without its argument (`else` at the end of `if 1 {} else`) is flattened once,
/// as garbage. It used to get a second `shape_keyword` entry with the same span. An
/// interpolation's shapes cover the whole token, even an empty `$""` or `()`. Match blocks
/// emit `shape_block` for their delimiters, `shape_keyword` for guard `if`, and `shape_garbage`
/// for an incomplete trailing arm.
#[rstest]
#[case(b"if 1 {} else", &[("if", "shape_keyword"), ("1", "shape_int"), ("else", "shape_garbage")])]
#[case(b"if 1 {} else 2", &[("if", "shape_keyword"), ("1", "shape_int"), ("else", "shape_keyword"), ("2", "shape_int")])]
#[case(b"if else", &[("if", "shape_keyword"), (" ", "shape_garbage"), ("else", "shape_garbage")])]
#[case(b"try 1 1 1 catch", &[("try", "shape_keyword"), ("1", "shape_garbage"), ("1", "shape_garbage"), ("1", "shape_garbage"), ("catch", "shape_garbage")])]
#[case(b"try {} catch", &[("try", "shape_keyword"), ("catch", "shape_garbage")])]
#[case(b"if true {} else { 1 + } foo", &[("if", "shape_keyword"), ("true", "shape_bool"), ("else", "shape_keyword"), ("{ ", "shape_block"), ("1", "shape_int"), ("+", "shape_garbage"), ("", "shape_garbage"), (" }", "shape_block"), ("foo", "shape_garbage")])]
#[case(b"if true {} else $ 1 2", &[("if", "shape_keyword"), ("true", "shape_bool"), ("else", "shape_keyword"), ("$", "shape_garbage"), ("1", "shape_garbage"), ("2", "shape_garbage")])]
#[case(b"try {} 1 {}", &[("try", "shape_keyword"), ("1", "shape_garbage"), ("{}", "shape_garbage")])]
#[case(b"try {} 1 2 {}", &[("try", "shape_keyword"), ("1", "shape_garbage"), ("2", "shape_garbage"), ("{}", "shape_garbage")])]
#[case(b"try {} catch {}", &[("try", "shape_keyword"), ("catch", "shape_keyword"), ("{}", "shape_closure")])]
#[case(b"try {} finally {}", &[("try", "shape_keyword"), ("finally", "shape_keyword"), ("{}", "shape_closure")])]
#[case(b"try {} catch {} finally {}", &[("try", "shape_keyword"), ("catch", "shape_keyword"), ("{}", "shape_closure"), ("finally", "shape_keyword"), ("{}", "shape_closure")])]
#[case(b"if 1 {} else { 2 }", &[("if", "shape_keyword"), ("1", "shape_int"), ("else", "shape_keyword"), ("{ ", "shape_block"), ("2", "shape_int"), (" }", "shape_block")])]
#[case::empty_double(br#"$"""#, &[("$\"\"", "shape_string_interpolation")])]
#[case::empty_single(b"$''", &[("$''", "shape_string_interpolation")])]
#[case::empty_subexpressions(
    br#"$"()()()""#,
    &[
        ("$\"", "shape_string_interpolation"),
        ("()", "shape_block"),
        ("()", "shape_block"),
        ("()", "shape_block"),
        ("\"", "shape_string_interpolation"),
    ]
)]
#[case::mixed_content(
    br#"$"a()b""#,
    &[
        ("$\"", "shape_string_interpolation"),
        ("a", "shape_string"),
        ("()", "shape_block"),
        ("b", "shape_string"),
        ("\"", "shape_string_interpolation"),
    ]
)]
#[case::glob(
    br#"g $"()""#,
    &[
        ("g", "shape_internalcall"),
        ("$\"", "shape_glob_interpolation"),
        ("()", "shape_block"),
        ("\"", "shape_glob_interpolation"),
    ]
)]
#[case::match_arms_with_block_and_comma(
    br#"match 1 { 1 | 2 => { "a" }, _ => "b" }"#,
    &[
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("1", "shape_match_pattern"),
        ("2", "shape_match_pattern"),
        (" => ", "shape_block"),
        ("{ ", "shape_block"),
        ("\"a\"", "shape_string"),
        (" }", "shape_block"),
        (", ", "shape_block"),
        ("_", "shape_nothing"),
        (" => ", "shape_block"),
        ("\"b\"", "shape_string"),
        (" }", "shape_block"),
    ]
)]
#[case::match_inside_closure(
    b"def f [] { match 1 { _ => 2 } }",
    &[
        ("def", "shape_internalcall"),
        ("f", "shape_string"),
        ("[]", "shape_signature"),
        ("{ ", "shape_closure"),
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("_", "shape_nothing"),
        (" => ", "shape_block"),
        ("2", "shape_int"),
        (" }", "shape_block"),
        (" }", "shape_closure"),
    ]
)]
#[case::empty_match_block(
    b"match 1 {}",
    &[
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{}", "shape_block"),
    ]
)]
#[case::match_empty_arm_body(
    b"match 1 { 1 => {}, _ => 2 }",
    &[
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("1", "shape_match_pattern"),
        (" => {}, ", "shape_block"),
        ("_", "shape_nothing"),
        (" => ", "shape_block"),
        ("2", "shape_int"),
        (" }", "shape_block"),
    ]
)]
#[case::unclosed_match_block(
    b"match 1 { 1 => 2",
    &[
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("1", "shape_match_pattern"),
        (" => ", "shape_block"),
        ("2", "shape_int"),
    ]
)]
#[case::incomplete_match_arm(
    b"match 1 { [$a, $b] }",
    &[
        ("match", "shape_keyword"),
        ("1", "shape_int"),
        ("{ ", "shape_block"),
        ("[$a, $b]", "shape_garbage"),
        (" }", "shape_block"),
    ]
)]
fn flatten_shapes(#[case] source: &[u8], #[case] expected: &[(&str, &str)]) {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(MatchMocked));
    working_set.add_decl(Box::new(TryMocked));
    let sig = Signature::build("g").required("pattern", SyntaxShape::GlobPattern, "A glob.");
    working_set.add_decl(sig.predeclare());
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, source, false);

    let shapes: Vec<_> = flatten_block(&working_set, &block)
        .into_iter()
        .map(|(span, shape)| {
            (
                String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned(),
                shape.as_str().to_string(),
            )
        })
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|(text, shape)| (text.to_string(), shape.to_string()))
        .collect();
    assert_eq!(shapes, expected);
}

#[rstest]
#[case::between_pipelines(
    b"ls; ls",
    &[
        ("ls", "shape_internalcall", 0, 2),
        (";", "shape_semicolon", 2, 3),
        ("ls", "shape_internalcall", 4, 6),
    ]
)]
#[case::trailing(
    b"ls;",
    &[
        ("ls", "shape_internalcall", 0, 2),
        (";", "shape_semicolon", 2, 3),
    ]
)]
#[case::consecutive(
    b"ls;; ls",
    &[
        ("ls", "shape_internalcall", 0, 2),
        (";", "shape_semicolon", 2, 3),
        (";", "shape_semicolon", 3, 4),
        ("ls", "shape_internalcall", 5, 7),
    ]
)]
#[case::after_leading_pipe(
    b"|; ls",
    &[
        ("|", "shape_garbage", 0, 1),
        (";", "shape_semicolon", 1, 2),
        ("ls", "shape_internalcall", 3, 5),
    ]
)]
#[case::after_assignment(
    b"let x = 1; $x",
    &[
        ("let", "shape_internalcall", 0, 3),
        ("x", "shape_vardecl", 4, 5),
        ("1", "shape_int", 8, 9),
        (";", "shape_semicolon", 9, 10),
        ("$x", "shape_variable", 11, 13),
    ]
)]
#[case::after_attribute(
    b"@echo; def f [] {}",
    &[
        ("echo", "shape_internalcall", 1, 5),
        (";", "shape_semicolon", 5, 6),
        ("def", "shape_internalcall", 7, 10),
        ("f", "shape_string", 11, 12),
        ("[]", "shape_signature", 13, 15),
        ("{}", "shape_closure", 16, 18),
    ]
)]
#[case::inside_blocks_and_empty_semicolon_block(
    b"if true { ls; ls } else { ; }",
    &[
        ("if", "shape_keyword", 0, 2),
        ("true", "shape_bool", 3, 7),
        ("{ ", "shape_block", 8, 10),
        ("ls", "shape_internalcall", 10, 12),
        (";", "shape_semicolon", 12, 13),
        ("ls", "shape_internalcall", 14, 16),
        (" }", "shape_block", 16, 18),
        ("else", "shape_keyword", 19, 23),
        ("{ ", "shape_block", 24, 26),
        (";", "shape_semicolon", 26, 27),
        (" }", "shape_block", 27, 29),
    ]
)]
#[case::inside_closure_and_subexpression(
    b"def f [] { (ls; ls); ls }",
    &[
        ("def", "shape_internalcall", 0, 3),
        ("f", "shape_string", 4, 5),
        ("[]", "shape_signature", 6, 8),
        ("{ ", "shape_closure", 9, 11),
        ("(", "shape_block", 11, 12),
        ("ls", "shape_internalcall", 12, 14),
        (";", "shape_semicolon", 14, 15),
        ("ls", "shape_internalcall", 16, 18),
        (")", "shape_block", 18, 19),
        (";", "shape_semicolon", 19, 20),
        ("ls", "shape_internalcall", 21, 23),
        (" }", "shape_closure", 23, 25),
    ]
)]
#[case::with_in_variable_binding(
    b"$in; $in",
    &[
        ("$in", "shape_variable", 0, 3),
        (";", "shape_semicolon", 3, 4),
        ("$in", "shape_variable", 5, 8),
    ]
)]
#[case::with_same_block_alias(
    b"alias m = mycmd -l; m -a; mycmd",
    &[
        ("alias", "shape_internalcall", 0, 5),
        ("m", "shape_string", 6, 7),
        ("=", "shape_keyword", 8, 9),
        ("mycmd", "shape_internalcall", 10, 15),
        ("-l", "shape_flag", 16, 18),
        (";", "shape_semicolon", 18, 19),
        ("m", "shape_internalcall", 20, 21),
        ("-l", "shape_flag", 16, 18),
        ("-a", "shape_flag", 22, 24),
        (";", "shape_semicolon", 24, 25),
        ("mycmd", "shape_internalcall", 26, 31),
    ]
)]
fn flatten_semicolons(#[case] source: &[u8], #[case] expected: &[(&str, &str, usize, usize)]) {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(AttrEcho));
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(Let));
    working_set.add_decl(Box::new(LsTest));
    let mycmd = Signature::build("mycmd")
        .switch("long", "Long format.", Some('l'))
        .switch("all", "Show all.", Some('a'));
    working_set.add_decl(mycmd.predeclare());
    let _ = engine_state.merge_delta(working_set.render());

    let mut working_set = StateWorkingSet::new(&engine_state);
    let offset = working_set.next_span_start();
    let block = parse(&mut working_set, None, source, false);

    let shapes: Vec<_> = flatten_block(&working_set, &block)
        .into_iter()
        .map(|(span, shape)| {
            (
                String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned(),
                shape.as_str().to_string(),
                span.start - offset,
                span.end - offset,
            )
        })
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|&(text, shape, start, end)| (text.to_string(), shape.to_string(), start, end))
        .collect();
    assert_eq!(shapes, expected);
}

#[test]
fn math_expression_collapses_precedence_before_if_and_match() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(MatchMocked));
    let _ = engine_state.merge_delta(working_set.render());

    // `2 * 3 + if true { 1 } else { 2 }` must parse as `(2 * 3) + (if ...)`, not `2 * (3 + (if ...))`.
    for (source, expected_outer_op) in [
        ("2 * 3 + if true { 1 } else { 2 }", Math::Add),
        ("10 - 3 - if true { 1 } else { 2 }", Math::Subtract),
        ("2 * 3 + match 1 { 1 => 1, _ => 2 }", Math::Add),
    ] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            working_set.parse_errors
        );

        let expr = &block.pipelines[0].elements[0].expr;
        let Expr::BinaryOp(lhs, op, rhs) = &expr.expr else {
            panic!(
                "expected outer BinaryOp for `{source}`, got {:?}",
                expr.expr
            );
        };
        assert_eq!(
            op.expr,
            Expr::Operator(Operator::Math(expected_outer_op)),
            "wrong outer operator for `{source}`"
        );
        assert!(
            matches!(lhs.expr, Expr::BinaryOp(..)),
            "expected collapsed BinaryOp on lhs for `{source}`, got {:?}",
            lhs.expr
        );
        assert!(
            matches!(rhs.expr, Expr::Call(..)),
            "expected Call on rhs for `{source}`, got {:?}",
            rhs.expr
        );
    }
}

#[test]
fn unary_not_accepts_if_and_match_operand() {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(MatchMocked));
    let _ = engine_state.merge_delta(working_set.render());

    for source in [
        "not if true { false } else { true }",
        "not match 1 { 1 => false, _ => true }",
    ] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            working_set.parse_errors
        );
        let expr = &block.pipelines[0].elements[0].expr;
        assert!(
            matches!(&expr.expr, Expr::UnaryNot(inner) if matches!(inner.expr, Expr::Call(..))),
            "expected UnaryNot(Call) for `{source}`, got {:?}",
            expr.expr
        );
    }

    let source = "true and not if true { false } else { true }";
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "unexpected parse errors for `{source}`: {:?}",
        working_set.parse_errors
    );
    let expr = &block.pipelines[0].elements[0].expr;
    assert!(
        matches!(
            &expr.expr,
            Expr::BinaryOp(_, _, rhs)
                if matches!(&rhs.expr, Expr::UnaryNot(inner) if matches!(inner.expr, Expr::Call(..)))
        ),
        "expected BinaryOp(..., UnaryNot(Call)) for `{source}`, got {:?}",
        expr.expr
    );
}

#[test]
fn unclosed_nested_closure_signatures_do_not_blow_up() {
    let engine_state = EngineState::new();

    // Regression test for #13944: repeated unclosed closure signatures used to re-parse the
    // remaining tokens both as the closure signature and again as the closure body, causing
    // exponential time and block-count blowup.
    for lines in [19, 40, 50] {
        let source = "$a = { |\n".repeat(lines);
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);

        assert_eq!(
            working_set.num_blocks(),
            lines + 1,
            "block count should grow linearly with nesting depth"
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "|")),
            "expected an unclosed `|` error, got {:?}",
            working_set.parse_errors
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
            "expected an unclosed `}}` error, got {:?}",
            working_set.parse_errors
        );
    }

    // Single-line nested default values in unclosed closure signatures should also stay linear.
    let depth = 40;
    let source = "{ |x = ".repeat(depth);
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert_eq!(
        working_set.num_blocks(),
        depth,
        "block count should grow linearly with nesting depth"
    );
    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "|")),
        "expected an unclosed `|` error, got {:?}",
        working_set.parse_errors
    );
}

#[test]
fn unclosed_closure_signature_recovers_without_reparsing_body() {
    let engine_state = EngineState::new();

    // `{ |x`: unclosed `}` and `|`, parameter `x` is kept in the signature, body is empty.
    {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, b"{ |x", false);

        assert!(
            working_set.parse_errors.iter().all(
                |err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}" || delim == "|")
            ),
            "expected only unclosed `}}` and `|` errors, got {:?}",
            working_set.parse_errors
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}"))
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "|"))
        );

        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression");
        };
        let closure = working_set.get_block(block_id);
        assert_eq!(closure.signature.required_positional.len(), 1);
        assert_eq!(closure.signature.required_positional[0].name, "x");
        assert!(closure.pipelines.is_empty());
    }

    // `{ |x, y = 1`: should not re-parse `x, y = 1` as a body assignment.
    {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, b"{ |x, y = 1", false);

        assert!(
            working_set.parse_errors.iter().all(
                |err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}" || delim == "|")
            ),
            "expected only unclosed `}}` and `|` errors, got {:?}",
            working_set.parse_errors
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}"))
        );
        assert!(
            working_set
                .parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "|"))
        );
        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression");
        };
        let closure = working_set.get_block(block_id);
        assert_eq!(closure.signature.required_positional.len(), 1);
        assert_eq!(closure.signature.required_positional[0].name, "x");
        assert_eq!(closure.signature.optional_positional.len(), 1);
        assert_eq!(closure.signature.optional_positional[0].name, "y");
        assert!(matches!(
            closure.signature.optional_positional[0].default_value,
            Some(Value::Int { val: 1, .. })
        ));
        assert!(closure.pipelines.is_empty());
    }

    // `{ |x: int }`: closed braces, missing closing `|`.
    {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, b"{ |x: int }", false);

        assert_eq!(
            working_set.parse_errors.len(),
            1,
            "expected only unclosed `|` error, got {:?}",
            working_set.parse_errors
        );
        assert!(matches!(
            &working_set.parse_errors[0],
            ParseError::Unclosed(delim, ..) if delim == "|"
        ));
        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression");
        };
        let closure = working_set.get_block(block_id);
        assert_eq!(closure.signature.required_positional.len(), 1);
        assert_eq!(closure.signature.required_positional[0].name, "x");
        assert_eq!(
            closure.signature.required_positional[0].shape,
            SyntaxShape::Int
        );
        assert!(closure.pipelines.is_empty());
    }

    // `{ |x: int = 1| $x + 1`: signature IS closed, only `}` is missing; body must still parse.
    {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, b"{ |x: int = 1| $x + 1", false);

        assert!(
            !working_set.parse_errors.is_empty()
                && working_set
                    .parse_errors
                    .iter()
                    .all(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
            "expected only unclosed `}}` error, got {:?}",
            working_set.parse_errors
        );
        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression");
        };
        let closure = working_set.get_block(block_id);
        assert_eq!(closure.signature.optional_positional.len(), 1);
        assert_eq!(closure.signature.optional_positional[0].name, "x");
        assert_eq!(closure.pipelines.len(), 1);
    }
}

#[test]
fn valid_closure_signatures_parse_cleanly() {
    let engine_state = EngineState::new();

    // Multi-line closure signature with type annotations and defaults.
    {
        let source = "{ |\n    x: int\n    y: int = 1\n|\n    $x + $y\n}";
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, source.as_bytes(), false);

        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors: {:?}",
            working_set.parse_errors
        );
        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression");
        };
        let closure = working_set.get_block(block_id);
        assert_eq!(closure.signature.required_positional.len(), 1);
        assert_eq!(closure.signature.required_positional[0].name, "x");
        assert_eq!(
            closure.signature.required_positional[0].shape,
            SyntaxShape::Int
        );
        assert_eq!(closure.signature.optional_positional.len(), 1);
        assert_eq!(closure.signature.optional_positional[0].name, "y");
        assert!(matches!(
            closure.signature.optional_positional[0].default_value,
            Some(Value::Int { val: 1, .. })
        ));
        assert_eq!(closure.pipelines.len(), 1);
    }

    for source in ["{ || 1 }", "{ | | 1 }", "{ |x, y: string = 'ok'| $x }"] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            working_set.parse_errors
        );
        let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
            panic!("expected closure expression for `{source}`");
        };
        assert_eq!(working_set.get_block(block_id).pipelines.len(), 1);
    }
}

#[test]
fn oneof_nested_unclosed_and_erroneous_braces_do_not_blow_up() {
    // Use an 8 MiB stack so 50-level nested parsing does not overflow the 1 MiB default
    // thread stack in Windows debug builds.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let mut engine_state = EngineState::new();
            {
                let mut ws = StateWorkingSet::new(&engine_state);
                ws.add_decl(Box::new(IfMocked));
                ws.add_decl(Box::new(MatchMocked));
                ws.add_decl(Box::new(TryMocked));
                engine_state.merge_delta(ws.render()).unwrap();
            }

            // Issue #16535 reproducer: 25 nested `if ... else {` lines with 24 closing `}` (missing one `}`).
            {
                let source = format!(
                    "{}\n  }}\n{}",
                    "if true {1} else {\n".repeat(25),
                    "}".repeat(23)
                );
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= 2 * 25 + 10,
                    "expected linear block count for #16535 repro, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
                    "expected unclosed `}}` error, got {:?}",
                    ws.parse_errors
                );
            }

            // Nested unclosed `if ... else {` at depths 20 and 50.
            for depth in [20, 50] {
                let source = "if true {1} else {\n".repeat(depth);
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= 2 * depth + 10,
                    "if/else unclosed depth {depth}: expected linear blocks, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
                    "expected unclosed `}}` error, got {:?}",
                    ws.parse_errors
                );
            }

            // Nested CLOSED `if ... else { ... }` with a leaf syntax error also used to blow up O(2^n).
            {
                let depth = 50;
                let source = format!(
                    "{}\n1 +\n{}",
                    "if true {1} else {\n".repeat(depth),
                    "}".repeat(depth)
                );
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= 2 * depth + 10,
                    "closed if/else with inner error: expected linear blocks, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::IncompleteMathExpression(..))),
                    "expected IncompleteMathExpression error, got {:?}",
                    ws.parse_errors
                );
            }

            // Nested unclosed `match 1 { _ => {` at depths 20 and 50.
            for depth in [20, 50] {
                let source = "match 1 { _ => {\n".repeat(depth);
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= depth + 10,
                    "match unclosed depth {depth}: expected linear blocks, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
                    "expected unclosed `}}` error, got {:?}",
                    ws.parse_errors
                );
            }

            // Nested unclosed `try {1} catch {`, `try {1} finally {`, and `try {1} catch { |e|`.
            for (label, prefix) in [
                ("try/catch", "try {1} catch {\n"),
                ("try/finally", "try {1} finally {\n"),
                ("try/catch params", "try {1} catch { |e|\n"),
            ] {
                let depth = 50;
                let source = prefix.repeat(depth);
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= 2 * depth + 10,
                    "{label} depth {depth}: expected linear blocks, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
                    "{label}: expected unclosed `}}` error, got {:?}",
                    ws.parse_errors
                );
            }

            // Nested unclosed record-in-OneOf (`RecordOrCellPath`) paths.
            for (label, source, max_blocks) in [
                (
                    "if/else nested record",
                    "if true {1} else { a: {\n".repeat(50),
                    2 * 50 + 10,
                ),
                (
                    "match nested record",
                    "match 1 { _ => { a: {\n".repeat(50),
                    50 + 10,
                ),
                (
                    "match record wrapping nested unclosed else",
                    format!(
                        "match 1 {{ 1 => {{ a: ({}",
                        "if true {1} else {\n".repeat(50)
                    ),
                    2 * 50 + 10,
                ),
            ] {
                let mut ws = StateWorkingSet::new(&engine_state);
                let _ = parse(&mut ws, None, source.as_bytes(), false);
                assert!(
                    ws.num_blocks() <= max_blocks,
                    "{label}: expected <= {max_blocks} blocks, got {}",
                    ws.num_blocks()
                );
                assert!(
                    ws.parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
                    "{label}: expected unclosed `}}` error, got {:?}",
                    ws.parse_errors
                );
            }
        })
        .expect("failed to spawn parser test thread")
        .join()
        .expect("parser test thread panicked");
}

#[test]
fn oneof_preserves_valid_brace_syntax_and_diagnostics() {
    let mut engine_state = EngineState::new();
    {
        let mut ws = StateWorkingSet::new(&engine_state);
        ws.add_decl(Box::new(IfMocked));
        ws.add_decl(Box::new(MatchMocked));
        ws.add_decl(Box::new(TryMocked));
        engine_state.merge_delta(ws.render()).unwrap();
    }

    // Valid `else if`, normal `else { ... }`, nested `else { ... }`, `try/catch/finally`.
    for source in [
        "if true { 1 } else if false { 2 } else { 3 }",
        "if true { 1 } else { 2 }",
        "if true { 1 } else { if false { 2 } else { 3 } }",
        "if true { 1 } else {\n  # comment\n  2\n}",
        "try { 1 } catch { 2 }",
        "try { 1 } catch { |e| $e }",
        "try { 1 } finally { 3 }",
        "try { 1 } catch { |e| $e } finally { 3 }",
    ] {
        let mut ws = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            ws.parse_errors
        );
    }

    // Valid records in `match` arms (`OneOf([Block, Expression])`): bare key, quoted key,
    // leading whitespace/comment, and empty-record cell path `{}.a`.
    for source in [
        "match 1 { 1 => { a: 1 }, _ => { b: 2 } }",
        r#"match 1 { 1 => { "a": 1 }, _ => { 'b': 2 } }"#,
        "match 1 { 1 => {\n  # comment\n  a: 1\n} }",
        "match 1 { 1 => {}.a }",
    ] {
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
            panic!("expected match call for `{source}`");
        };
        let Some(Argument::Positional(match_arg)) = call.arguments.get(1) else {
            panic!("expected match block argument for `{source}`");
        };
        let Expr::MatchBlock(arms) = &match_arg.expr else {
            panic!("expected MatchBlock for `{source}`");
        };
        for arm in arms {
            let Expr::FullCellPath(fcp) = &arm.body.expr else {
                panic!(
                    "expected record/cell-path arm in `{source}`, got {:?}",
                    arm.body.expr
                );
            };
            assert!(
                matches!(fcp.head.expr, Expr::Record(_)),
                "expected Expr::Record head in `{source}`, got {:?}",
                fcp.head.expr
            );
        }
    }

    // Valid closures in `match` arms and `else` (`{ |x| ... }` and `{ || ... }`).
    for source in [
        "match 1 { 1 => { |x| $x + 1 }, 2 => { || 1 } }",
        "if true { 1 } else { |x| $x + 1 }",
        "if true { 1 } else { || 1 }",
    ] {
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
            panic!("expected call for `{source}`");
        };
        if source.starts_with("match") {
            let Some(Argument::Positional(match_arg)) = call.arguments.get(1) else {
                panic!("expected match block");
            };
            let Expr::MatchBlock(arms) = &match_arg.expr else {
                panic!("expected MatchBlock");
            };
            for arm in arms {
                assert!(
                    matches!(arm.body.expr, Expr::Closure(_)),
                    "expected closure arm in `{source}`, got {:?}",
                    arm.body.expr
                );
            }
        } else {
            let Some(Argument::Positional(else_arg)) = call.arguments.get(2) else {
                panic!("expected else arg");
            };
            let Expr::Keyword(kw) = &else_arg.expr else {
                panic!("expected else keyword");
            };
            assert!(
                matches!(kw.expr.expr, Expr::Closure(_)),
                "expected closure in `{source}`, got {:?}",
                kw.expr.expr
            );
        }
    }

    // Empty `{}` in `match` arm and spread record `{ ...$r }` in `oneof<any, closure>`.
    {
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, b"match 1 { 1 => {} }", false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
            panic!("expected match call");
        };
        let Some(Argument::Positional(Expression {
            expr: Expr::MatchBlock(arms),
            ..
        })) = call.arguments.get(1)
        else {
            panic!("expected MatchBlock");
        };
        assert!(matches!(arms[0].body.expr, Expr::Block(_)));
    }
    {
        #[derive(Clone)]
        struct OneOfAnyClosureMocked;

        impl Command for OneOfAnyClosureMocked {
            fn name(&self) -> &str {
                "take-rec"
            }

            fn description(&self) -> &str {
                "Mock command taking oneof<any, closure>."
            }

            fn signature(&self) -> Signature {
                Signature::build("take-rec").required(
                    "arg",
                    SyntaxShape::OneOf(vec![SyntaxShape::Any, SyntaxShape::Closure(None)]),
                    "Record or closure argument.",
                )
            }

            fn run(
                &self,
                _engine_state: &EngineState,
                _stack: &mut Stack,
                _call: &nu_protocol::engine::Call,
                _input: nu_protocol::PipelineData,
            ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
                todo!()
            }
        }

        let mut ws = StateWorkingSet::new(&engine_state);
        ws.add_decl(Box::new(OneOfAnyClosureMocked));
        let block = parse(&mut ws, None, b"take-rec { ...{ a: 1 } }", false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
            panic!("expected take-rec call");
        };
        let Some(Argument::Positional(arg)) = call.arguments.first() else {
            panic!("expected positional argument");
        };
        assert!(
            matches!(arg.expr, Expr::Record(_)),
            "expected spread record to parse as Expr::Record, got {:?}",
            arg.expr
        );
    }

    // Unclosed record in `match` and `if/else` keeps accurate `Unclosed("}")` diagnostic and record AST.
    for source in ["match 1 { 1 => { a: 1", "if true { 1 } else { a: 1"] {
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::Unclosed(delim, ..) if delim == "}")),
            "expected unclosed `}}` error for `{source}`, got {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
            panic!("expected call for `{source}`");
        };
        let body_expr = if source.starts_with("match") {
            let Some(Argument::Positional(Expression {
                expr: Expr::MatchBlock(arms),
                ..
            })) = call.arguments.get(1)
            else {
                panic!("expected MatchBlock for `{source}`");
            };
            &arms[0].body.expr
        } else {
            let Some(Argument::Positional(Expression {
                expr: Expr::Keyword(kw),
                ..
            })) = call.arguments.get(2)
            else {
                panic!("expected else Keyword for `{source}`");
            };
            &kw.expr.expr
        };
        let Expr::FullCellPath(fcp) = body_expr else {
            panic!("expected record cell path for `{source}`, got {body_expr:?}");
        };
        assert!(matches!(fcp.head.expr, Expr::Record(_)));
    }
}

#[test]
fn oneof_else_and_match_bodies_type_check_pipeline_input() {
    #[derive(Clone)]
    struct LetPipelineMocked;

    impl Command for LetPipelineMocked {
        fn name(&self) -> &str {
            "let"
        }

        fn description(&self) -> &str {
            "Mock let command supporting pipeline destructuring."
        }

        fn signature(&self) -> Signature {
            Signature::build("let")
                .input_output_types(vec![(Type::Any, Type::Any)])
                .required("var_name", SyntaxShape::VarWithOptType, "Variable name.")
                .optional(
                    "initial_value",
                    SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::MathExpression)),
                    "Equals sign followed by value.",
                )
        }

        fn command_type(&self) -> nu_protocol::engine::CommandType {
            nu_protocol::engine::CommandType::Keyword
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &nu_protocol::engine::Call,
            _input: nu_protocol::PipelineData,
        ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
            todo!()
        }
    }

    let mut engine_state = EngineState::new();
    {
        let mut ws = StateWorkingSet::new(&engine_state);
        ws.add_decl(Box::new(IfMocked));
        ws.add_decl(Box::new(MatchMocked));
        ws.add_decl(Box::new(LetPipelineMocked));
        engine_state.merge_delta(ws.render()).unwrap();
    }

    // `else` body type-checks against `$in` instead of falling back to `Expr::Closure`.
    {
        let source = "\"a\" | if false { 1 } else { $in + 1 }";
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::OperatorIncompatibleTypes { .. })),
            "expected OperatorIncompatibleTypes for `{source}`, got {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[1].expr.expr else {
            panic!("expected if call");
        };
        let Some(Argument::Positional(Expression {
            expr: Expr::Keyword(kw),
            ..
        })) = call.arguments.get(2)
        else {
            panic!("expected else keyword argument");
        };
        assert!(
            matches!(kw.expr.expr, Expr::Block(_)),
            "expected else body to remain Expr::Block, got {:?}",
            kw.expr.expr
        );
    }

    // `match` arm body type-checks against `$in` instead of falling back to `Expr::Closure`.
    {
        let source = "\"a\" | match 1 { _ => { $in + 1 } }";
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::OperatorIncompatibleTypes { .. })),
            "expected OperatorIncompatibleTypes for `{source}`, got {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[1].expr.expr else {
            panic!("expected match call");
        };
        let Some(Argument::Positional(Expression {
            expr: Expr::MatchBlock(arms),
            ..
        })) = call.arguments.get(1)
        else {
            panic!("expected MatchBlock argument");
        };
        assert!(
            matches!(arms[0].body.expr, Expr::Block(_)),
            "expected match arm body to remain Expr::Block, got {:?}",
            arms[0].body.expr
        );
    }

    // Pipeline destructuring inside an `else` body reports a type mismatch instead of becoming a closure.
    {
        let source = "1 | if false { 2 } else { let {a: $x}; 5 }";
        let mut ws = StateWorkingSet::new(&engine_state);
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors
                .iter()
                .any(|err| matches!(err, ParseError::TypeMismatch(..))),
            "expected TypeMismatch for `{source}`, got {:?}",
            ws.parse_errors
        );
        let Expr::Call(call) = &block.pipelines[0].elements[1].expr.expr else {
            panic!("expected if call");
        };
        let Some(Argument::Positional(Expression {
            expr: Expr::Keyword(kw),
            ..
        })) = call.arguments.get(2)
        else {
            panic!("expected else keyword argument");
        };
        assert!(
            matches!(kw.expr.expr, Expr::Block(_)),
            "expected else body to remain Expr::Block, got {:?}",
            kw.expr.expr
        );
    }
}

#[test]
fn block_captures_have_no_duplicate_vars() {
    use std::collections::HashSet;
    use std::fmt::Write;

    let mut engine_state = EngineState::new();
    {
        let mut ws = StateWorkingSet::new(&engine_state);
        ws.add_decl(Box::new(Let));
        ws.add_decl(Box::new(Def));
        ws.add_decl(Box::new(IfMocked));
        ws.add_decl(Box::new(Where));
        engine_state.merge_delta(ws.render()).unwrap();
    }

    let assert_no_duplicate_captures = |label: &str, source: &str, expected_max: usize| {
        let mut ws = StateWorkingSet::new(&engine_state);
        let top_block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "{label}: unexpected parse errors: {:?}",
            ws.parse_errors
        );

        let mut max_captures = 0;
        for (idx, block) in std::iter::once(&top_block)
            .chain(ws.delta.blocks.iter())
            .enumerate()
        {
            max_captures = max_captures.max(block.captures.len());
            let mut seen = HashSet::new();
            for (var_id, _) in &block.captures {
                assert!(
                    seen.insert(*var_id),
                    "{label}: block {idx} has duplicate capture {var_id:?} in {:?}",
                    block.captures
                );
            }
        }
        assert_eq!(
            max_captures, expected_max,
            "{label}: unexpected max capture count"
        );
    };

    assert_no_duplicate_captures("closure literal", "let x = 1\n{|| $x + $x }", 1);

    assert_no_duplicate_captures(
        "nested blocks",
        "let x = 1\n{|| if true { $x + $x } else { $x + $x } }",
        1,
    );

    assert_no_duplicate_captures(
        "row condition",
        "let x = 1\n[{a: 1}] | where a > $x and a < $x",
        1,
    );

    assert_no_duplicate_captures(
        "recursive def",
        "let x = 1\ndef f [] { if true { $x } else { f } }",
        1,
    );

    // Call chain where each def calls the previous one twice (issue #19891).
    let mut call_chain = String::from("let x = 1\nlet outer = {||\n  def f0 [] { $x }\n");
    for level in 1..=16 {
        writeln!(
            call_chain,
            "  def f{level} [] {{ (f{}) + (f{}) }}",
            level - 1,
            level - 1
        )
        .unwrap();
    }
    call_chain.push_str("  $x\n}\n");
    assert_no_duplicate_captures("call chain", &call_chain, 1);

    // Exceed the linear-scan threshold (32) to exercise the hash-set path.
    let mut many_vars = String::new();
    for i in 0..40 {
        writeln!(many_vars, "let v{i} = {i}").unwrap();
    }
    many_vars.push_str("{|| [");
    for i in 0..40 {
        write!(many_vars, "$v{i} ").unwrap();
    }
    for i in 0..40 {
        write!(many_vars, "$v{i} ").unwrap();
    }
    many_vars.push_str("] }\n");
    assert_no_duplicate_captures("many captured vars", &many_vars, 40);
}

#[test]
fn block_captures_keep_first_span_and_order() {
    let mut engine_state = EngineState::new();
    {
        let mut ws = StateWorkingSet::new(&engine_state);
        ws.add_decl(Box::new(Let));
        engine_state.merge_delta(ws.render()).unwrap();
    }

    let source = "let a = 1\nlet b = 2\n{|| $a + $b + $a + $b }";
    let mut ws = StateWorkingSet::new(&engine_state);
    let top_block = parse(&mut ws, None, source.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);

    let Expr::Closure(block_id) = top_block.pipelines[2].elements[0].expr.expr else {
        panic!("expected closure expression");
    };
    let closure_block = ws.get_block(block_id);
    let file_start = top_block.span.unwrap().start;
    let first_a = source.find("$a").unwrap();
    let first_b = source.find("$b").unwrap();

    assert_eq!(closure_block.captures.len(), 2);
    assert_ne!(closure_block.captures[0].0, closure_block.captures[1].0);
    assert_eq!(
        closure_block.captures[0].1,
        Span::new(file_start + first_a, file_start + first_a + 2)
    );
    assert_eq!(
        closure_block.captures[1].1,
        Span::new(file_start + first_b, file_start + first_b + 2)
    );
}

#[rstest]
#[case::newline(b"if 1 { }\nelse { 2 }")]
#[case::semicolon(b"if 1 { }; else { 2 }")]
#[case::newline_else_if(b"if 1 { }\nelse if 2 { }")]
fn else_on_a_new_line_is_a_parse_error(#[case] source: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(IfMocked));
    let _ = parse(&mut working_set, None, source, false);

    let Some(err) = working_set
        .parse_errors
        .iter()
        .find(|err| matches!(err, ParseError::ElseOnNewLine(_)))
    else {
        panic!(
            "expected an else-on-new-line error for {:?}, got {:?}",
            String::from_utf8_lossy(source),
            working_set.parse_errors
        );
    };
    let ParseError::ElseOnNewLine(span) = err else {
        unreachable!()
    };
    assert_eq!(working_set.get_span_contents(*span), b"else");
}

#[test]
fn caret_else_is_an_external_call() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, b"^else foo", false);

    assert!(
        working_set.parse_errors.is_empty(),
        "unexpected parse errors: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn else_on_a_new_line_inside_parentheses_is_not_an_error() {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(IfMocked));
    let _ = parse(
        &mut working_set,
        None,
        b"(if 1 { 1 }\nelse if 2 { 2 }\nelse { 3 })",
        false,
    );

    assert!(
        !working_set
            .parse_errors
            .iter()
            .any(|err| matches!(err, ParseError::ElseOnNewLine(_))),
        "unexpected else-on-new-line error: {:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::required("def f [p]{ }", 9)]
#[case::typed("def f [p: int]{ }", 14)]
#[case::empty("def f []{ }", 8)]
#[case::paren("def f (p){ }", 9)]
#[case::list_in_body("def f [p]{ [1] }", 9)]
#[case::raw_string_in_interpolation(r#"def f [p]{ $"(r#'x'#)" }"#, 9)]
fn def_signature_missing_space_before_block(#[case] source: &str, #[case] block_start: usize) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        matches!(
            working_set.parse_errors.first(),
            Some(ParseError::MissingSpaceBeforeBlock(span))
                if *span == Span::new(block_start, block_start + 1)
        ),
        "unexpected parse errors for `{source}`: {:?}",
        working_set.parse_errors
    );
    assert!(
        !working_set.parse_errors.iter().any(|error| matches!(
            error,
            ParseError::Unclosed(..) | ParseError::UnknownType(..) | ParseError::Expected(..)
        )),
        "signature should still parse cleanly for `{source}`: {:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::bracket("def f []:\n  nothing -> string { 'hi' }", 8)]
#[case::paren("extern f (x):", 12)]
fn signature_dangling_type_colon(#[case] source: &str, #[case] colon: usize) {
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        matches!(
            working_set.parse_errors.first(),
            Some(ParseError::Expected("a type after ':'", span))
                if *span == Span::new(colon, colon + 1)
        ),
        "unexpected parse errors for `{source}`: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn signature_dangling_type_colon_requires_the_signature_closer() {
    // The `]` belongs to the nested list; the signature itself is still unclosed,
    // so this must not be mistaken for a valid signature followed by a dangling `:`.
    let source = "def f [x = [1 2]:";
    let engine_state = engine_with_def_and_extern();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set
            .parse_errors
            .iter()
            .any(|error| matches!(error, ParseError::Unclosed(..))),
        "expected an unclosed-delimiter error for `{source}`: {:?}",
        working_set.parse_errors
    );
    assert!(
        !working_set
            .parse_errors
            .iter()
            .any(|error| matches!(error, ParseError::Expected("a type after ':'", _))),
        "must not treat the nested list closer as the signature closer for `{source}`: {:?}",
        working_set.parse_errors
    );
}

#[rstest]
#[case::parameter(
    b"def foo [bar-bar: string] { }",
    "`-` is not allowed in a variable name",
    "a variable name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::optional_parameter(
    b"def foo [bar-bar?] { }",
    "`-` is not allowed in a variable name",
    "a variable name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::rest_parameter(
    b"def foo [...bar-bar] { }",
    "`-` is not allowed in a variable name",
    "a variable name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::let_binding(
    b"let bar-bar = 1",
    "`-` is not allowed in a variable name",
    "a variable name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::pattern(
    b"let [$bar-bar] = [1]",
    "`-` is not allowed in a variable name",
    "a variable name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::empty(
    b"def foo [...] { }",
    "expected a non-empty variable name",
    "add a name, such as `x` or `my_var`"
)]
#[case::long_flag(
    b"def foo [--dry.run] { }",
    "`.` is not allowed in a flag name",
    "a flag name cannot contain any of these characters: `. [ ( { + * ^ % / = ! < > & |`"
)]
#[case::short_flag(
    b"def foo [-.] { }",
    "`.` is not allowed in a flag name",
    "a flag name cannot contain any of these characters: `. [ ( { + - * ^ % / = ! < > & |`"
)]
#[case::empty_flag(
    b"def foo [--(-f)] { }",
    "expected a non-empty flag name",
    "add a name, such as `--verbose`"
)]
fn invalid_name_error_label_and_help(
    #[case] source: &[u8],
    #[case] label: &str,
    #[case] help: &str,
) {
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(Let));
    let _ = engine_state.merge_delta(working_set.render());
    let mut working_set = StateWorkingSet::new(&engine_state);

    let _ = parse(&mut working_set, None, source, false);

    let Some(ParseError::InvalidVariableName(_, actual_label, actual_help)) =
        working_set.parse_errors.first()
    else {
        panic!("got {:?}", working_set.parse_errors);
    };
    assert_eq!(actual_label, label);
    assert_eq!(actual_help, help);
}

#[rstest::rstest]
#[case::let_binding("(let x = 10\n$x)", "after the value of `let`")]
#[case::mut_binding("(\n mut x = 10\n $x\n)", "after the value of `mut`")]
#[case::const_binding("(const x = 10\n$x)", "after the value of `const`")]
#[case::if_else_after_binding(
    "(let x = 10\nif true { 1 }\nelse { 2 })",
    "after the value of `let`"
)]
#[case::else_on_new_line("(let x = if false { 1 }\nelse { 2 }; $x)", "ElseOnNewLine")]
#[case::unknown_variable("(let x = $nope\n$x)", "VariableNotFound")]
fn first_error_of_binding_in_subexpression(#[case] source: &str, #[case] expected: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Let));
    working_set.add_decl(Box::new(Mut));
    working_set.add_decl(Box::new(Const));
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    let first = format!("{:?}", working_set.parse_errors.first());
    assert!(
        first.contains(expected),
        "expected the first error to contain {expected}, got {first}"
    );
}

#[rstest::rstest]
#[case::plain(r#"$"a)""#)]
#[case::after_subexpression(r#"$"(1 + 1))""#)]
#[case::after_escaped_backslash(r#"$"a\\)""#)]
#[case::extra_after_escaped_pair(r#"$"\(a))""#)]
#[case::env_shorthand(r#"FOO=$"a)" nu"#)]
#[case::env_shorthand_alone(r#"FOO=$"a)""#)]
fn unescaped_closing_paren_in_interpolated_string_errors(#[case] source: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    let Some(ParseError::LabeledErrorWithHelp { error, help, .. }) =
        working_set.parse_errors.first()
    else {
        panic!(
            "expected an unescaped `)` error, got {:?}",
            working_set.parse_errors
        );
    };
    assert!(error.contains("Unescaped `)`"), "unexpected error: {error}");
    assert!(help.contains("\\)"), "expected an escape hint, got: {help}");
}

#[rstest::rstest]
#[case::escaped(r#"$"a\)""#)]
#[case::single_quoted("$'a)'")]
fn literal_closing_paren_in_interpolated_string_parses(#[case] source: &str) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "unexpected parse errors: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn deeply_nested_input_returns_parse_error_instead_of_overflowing() {
    // Run on a 2 MiB stack so every case hits the stack red zone quickly in both
    // debug and release builds, and verifies smaller worker stacks stay safe too.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut engine_state = EngineState::new();
            let mut setup = StateWorkingSet::new(&engine_state);
            setup.add_decl(Box::new(IfMocked));
            setup.add_decl(Box::new(Let));
            setup.add_decl(Box::new(Def));
            setup.add_decl(Box::new(Where));
            setup.add_decl(Box::new(MatchMocked));
            #[derive(Clone)]
            struct ModuleMocked;
            impl Command for ModuleMocked {
                fn name(&self) -> &str {
                    "module"
                }
                fn description(&self) -> &str {
                    ""
                }
                fn signature(&self) -> Signature {
                    Signature::build("module")
                        .required("module_name", SyntaxShape::String, "")
                        .required("block", SyntaxShape::Block, "")
                }
                fn run(
                    &self,
                    _: &EngineState,
                    _: &mut Stack,
                    _: &nu_protocol::engine::Call,
                    _: nu_protocol::PipelineData,
                ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
                    Ok(nu_protocol::PipelineData::empty())
                }
            }
            setup.add_decl(Box::new(ModuleMocked));
            setup.add_decl(Box::new(TryMocked));
            let _ = engine_state.merge_delta(setup.render());

            let depth = 5000;
            let cases = [
                ("unclosed brace", "{".repeat(depth)),
                ("unclosed bracket", "[".repeat(depth)),
                ("unclosed paren", "(".repeat(depth)),
                (
                    "nested if/else",
                    format!(
                        "{}1{}",
                        "if true { 1 } else { ".repeat(depth),
                        "}".repeat(depth)
                    ),
                ),
                ("flat else if", "if true { 1 } else ".repeat(depth)),
                ("chained bare if", "if ".repeat(depth)),
                (
                    "nested try/catch",
                    format!(
                        "{}1{}",
                        "try { 1 } catch { ".repeat(depth),
                        "}".repeat(depth)
                    ),
                ),
                ("nested closure default", "{ |x = ".repeat(depth)),
                ("nested module", "module a { ".repeat(depth)),
                ("nested match", "match 1 { _ => {\n".repeat(depth)),
                ("nested let", "let x = ".repeat(depth)),
                (
                    "nested list pattern",
                    format!("let {} = 1", "[".repeat(depth)),
                ),
                (
                    "nested record pattern",
                    format!("let {} = 1", "{a: ".repeat(depth)),
                ),
                (
                    "nested type annotation",
                    format!(
                        "def f [x: {}{}] {{}}",
                        "list<".repeat(depth),
                        "int".to_string() + &">".repeat(depth)
                    ),
                ),
                (
                    "nested row condition",
                    "where {|x| ".repeat(depth) + "true" + &"}".repeat(depth),
                ),
                (
                    "nested paren range",
                    format!("{}1{}", "(".repeat(depth), ")..2".repeat(depth)),
                ),
                (
                    "closed parens",
                    format!("{}1{}", "(".repeat(depth), ")".repeat(depth)),
                ),
            ];

            for (label, source) in cases {
                let mut working_set = StateWorkingSet::new(&engine_state);
                parse(&mut working_set, None, source.as_bytes(), false);
                assert!(
                    working_set
                        .parse_errors
                        .iter()
                        .any(|err| matches!(err, ParseError::NestingTooDeep(_))),
                    "{label}: expected NestingTooDeep error, got {:?}",
                    working_set.parse_errors.last()
                );
            }

            // Subsequent normal parses on the same thread still succeed cleanly.
            let mut working_set = StateWorkingSet::new(&engine_state);
            parse(&mut working_set, None, b"[1, {a: [2, 3]}]", false);
            assert!(
                working_set.parse_errors.is_empty(),
                "unexpected parse errors after deep input: {:?}",
                working_set.parse_errors
            );
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked");
}

#[test]
fn deeply_nested_valid_lists_parse_above_old_fixed_limit() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let engine_state = EngineState::new();
            let deep = format!("{}1{}", "[".repeat(160), "]".repeat(160));
            let mut working_set = StateWorkingSet::new(&engine_state);
            parse(&mut working_set, None, deep.as_bytes(), false);
            assert!(
                working_set.parse_errors.is_empty(),
                "expected no errors for 160 nested lists on 8 MiB stack, got {:?}",
                working_set.parse_errors
            );
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked");
}

#[rstest]
#[case::leading_pipe(b"| describe", 0, 1)]
#[case::empty_middle_pipe(b"ls | | length", 5, 6)]
#[case::multiple_empty_middle_pipes(b"[1 2 3] | | | describe", 10, 11)]
#[case::empty_middle_pipe_across_newline(b"[1 2 3] |\n| length", 10, 11)]
#[case::empty_middle_pipe_after_comment(b"[1 2 3] | # comment\n| length", 20, 21)]
#[case::empty_pipe_at_end(b"ls | |", 5, 6)]
fn reject_empty_pipeline_elements(#[case] text: &[u8], #[case] start: usize, #[case] end: usize) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, text, true);
    assert!(
        matches!(
            working_set.parse_errors.first(),
            Some(ParseError::Expected("command", span)) if *span == Span::new(start, end)
        ),
        "unexpected parse_errors for {:?}: {:?}",
        String::from_utf8_lossy(text),
        working_set.parse_errors
    );
}

#[rstest]
#[case::at_eof(b"ls |")]
#[case::before_comment_and_newline(b"ls | # comment\n")]
fn trailing_pipe_is_still_unexpected_eof(#[case] text: &[u8]) {
    let engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, text, true);
    assert!(matches!(
        working_set.parse_errors.first(),
        Some(ParseError::UnexpectedEof(..))
    ));
}

#[test]
fn nested_unclosed_parens_do_not_backtrack_exponentially() {
    let depth = 40;
    let engine_state = EngineState::new();
    let cases = [
        "(".repeat(depth),
        format!("ls {}", "(".repeat(depth)),
        format!("$\"{}", "(".repeat(depth)),
        format!("{} #{}", "(".repeat(depth), ")".repeat(depth)),
    ];

    for source in cases {
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(LsTest));
        parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.num_blocks() <= 2 * depth + 10,
            "input {source:?} produced too many blocks: {}",
            working_set.num_blocks()
        );
        assert!(
            !working_set.parse_errors.is_empty(),
            "input {source:?} should report a parse error"
        );
    }

    // Unclosed trailing paren after a closed leading paren still splits as interpolation.
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, b"(1)+(2", false);
    assert!(!working_set.parse_errors.is_empty());
    let pipeline = &block.pipelines[0];
    assert!(matches!(
        pipeline.elements[0].expr.expr,
        Expr::StringInterpolation(_)
    ));
}

/// Looking up an unknown type builds the signatures of all commands, which is slow. The body of a
/// `def` must not be taken for a type, since that would slow down every start of Nushell.
#[rstest]
#[case::types("def f []: nothing -> string { 'a' }")]
#[case::several_types("def f []: [nothing -> string, int -> string] { 'a' }")]
#[case::no_types("def f [] { 'a' }")]
fn def_does_not_build_all_signatures(#[case] code: &str) {
    let count = Arc::default();
    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Def));
    working_set.add_decl(Box::new(CountsSignatures(Arc::clone(&count))));
    let delta = working_set.render();
    engine_state.merge_delta(delta).expect("merge");

    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(&mut working_set, None, code.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:?}",
        working_set.parse_errors
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
}

fn export_test_engine() -> EngineState {
    use nu_protocol::{Category, PipelineData, ShellError, engine::Call};

    #[derive(Clone)]
    struct SimpleKeyword(&'static str);

    impl Command for SimpleKeyword {
        fn name(&self) -> &str {
            self.0
        }

        fn description(&self) -> &str {
            "Mock keyword command."
        }

        fn signature(&self) -> Signature {
            match self.0 {
                "module" => Signature::build("module")
                    .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                    .required("module", SyntaxShape::String, "Module name or path.")
                    .optional("block", SyntaxShape::Block, "Module body.")
                    .category(Category::Core),
                name => Signature::build(name)
                    .input_output_types(vec![(Type::Nothing, Type::Nothing)])
                    .category(Category::Core),
            }
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &Call,
            _input: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            todo!()
        }
    }

    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(mock::Const));
    working_set.add_decl(Box::new(mock::Def));
    working_set.add_decl(Box::new(mock::Extern));
    working_set.add_decl(Box::new(mock::Alias));
    working_set.add_decl(Box::new(AttrEcho));
    working_set.add_decl(Box::new(LsTest));
    for kw in [
        "module",
        "export",
        "export def",
        "export extern",
        "export alias",
        "export module",
        "export const",
    ] {
        working_set.add_decl(Box::new(SimpleKeyword(kw)));
    }
    engine_state
        .merge_delta(working_set.render())
        .expect("merging mock export commands");
    engine_state
}

#[test]
fn export_errors_do_not_emit_spurious_internal_errors() {
    let engine_state = export_test_engine();

    type ErrorCheck = fn(&ParseError) -> bool;
    let single_error_cases: &[(&[u8], ErrorCheck)] = &[
        (b"module foo { export module missing }", |e| {
            matches!(e, ParseError::ModuleNotFound(..))
        }),
        (b"module foo { export module foo {} }", |e| {
            matches!(e, ParseError::NamedAsModule(..))
        }),
        (b"module foo { export module bar 123 }", |e| {
            matches!(e, ParseError::Expected("block", _))
        }),
        (b"module foo { export alias 123 = ls }", |e| {
            matches!(e, ParseError::AliasNotValid(_))
        }),
        (b"module foo { export const x = (ls) }", |e| {
            !matches!(e, ParseError::InternalError(..))
        }),
        (b"module foo { export const [$a, $b] = (ls) }", |e| {
            !matches!(e, ParseError::InternalError(..))
        }),
        (b"module foo {\n@echo 1\nexport def bar[x] {}\n}", |e| {
            matches!(e, ParseError::LabeledErrorWithHelp { .. })
        }),
        (b"export", |e| {
            matches!(e, ParseError::UnexpectedKeyword(..))
        }),
        (b"export alias 123 = ls", |e| {
            matches!(e, ParseError::AliasNotValid(_))
        }),
    ];

    for (code, check) in single_error_cases {
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(&mut working_set, None, code, false);
        assert_eq!(
            working_set.parse_errors.len(),
            1,
            "expected 1 error for {:?}, got: {:?}",
            String::from_utf8_lossy(code),
            working_set.parse_errors
        );
        assert!(
            check(&working_set.parse_errors[0]),
            "unexpected error for {:?}: {:?}",
            String::from_utf8_lossy(code),
            working_set.parse_errors[0]
        );
    }

    // `--help` inside a module and `skip_module_load` during syntax highlighting should not error.
    for code in [
        b"module foo { export module --help }".as_slice(),
        b"module foo { export alias --help }".as_slice(),
    ] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        parse(&mut working_set, None, code, false);
        assert!(
            working_set.parse_errors.is_empty(),
            "expected no errors for {:?}, got: {:?}",
            String::from_utf8_lossy(code),
            working_set.parse_errors
        );
    }

    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.skip_module_load = true;
    parse(
        &mut working_set,
        None,
        b"module foo { export module missing }",
        false,
    );
    assert!(
        working_set.parse_errors.is_empty(),
        "expected no errors when skip_module_load is true, got: {:?}",
        working_set.parse_errors
    );

    // Failed `export alias` must not export an existing command of the same name.
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(
        &mut working_set,
        None,
        b"module foo { def x [] {}; export alias x = 1 + 2 }",
        false,
    );
    assert_eq!(
        working_set.parse_errors.len(),
        1,
        "unexpected errors: {:?}",
        working_set.parse_errors
    );
    let mod_id = working_set.find_module(b"foo").expect("module foo exists");
    assert!(
        !working_set
            .get_module(mod_id)
            .decls
            .contains_key(b"x".as_slice()),
        "failed export alias should not export private def `x`"
    );

    // Valid module exports still register submodules, aliases, and constants.
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(
        &mut working_set,
        None,
        b"module foo { export module bar { export def baz [] { 1 } }; export alias hi = ls; export const X = 42 }",
        false,
    );
    assert!(
        working_set.parse_errors.is_empty(),
        "unexpected errors: {:?}",
        working_set.parse_errors
    );
    let mod_id = working_set.find_module(b"foo").expect("module foo exists");
    let module = working_set.get_module(mod_id);
    assert!(module.submodules.contains_key(b"bar".as_slice()));
    assert!(module.decls.contains_key(b"hi".as_slice()));
    assert!(module.constants.contains_key(b"X".as_slice()));
}

fn engine_for_missing_space_tests() -> EngineState {
    #[derive(Clone)]
    struct TimeitMocked;

    impl Command for TimeitMocked {
        fn name(&self) -> &str {
            "timeit"
        }

        fn description(&self) -> &str {
            "Mock timeit command."
        }

        fn signature(&self) -> Signature {
            Signature::build("timeit").required(
                "block",
                SyntaxShape::Closure(None),
                "The closure to time.",
            )
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &nu_protocol::engine::Call,
            _input: nu_protocol::PipelineData,
        ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    struct ClosureWithFlagMocked;

    impl Command for ClosureWithFlagMocked {
        fn name(&self) -> &str {
            "with-closure"
        }

        fn description(&self) -> &str {
            "Mock command taking a required closure at index 1 plus optional/flag args."
        }

        fn signature(&self) -> Signature {
            Signature::build("with-closure")
                .required("env", SyntaxShape::Any, "First arg.")
                .required("block", SyntaxShape::Closure(None), "Closure arg.")
                .optional("extra", SyntaxShape::String, "Optional trailing string.")
                .named("glob", SyntaxShape::GlobPattern, "Glob flag.", None)
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &nu_protocol::engine::Call,
            _input: nu_protocol::PipelineData,
        ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
            todo!()
        }
    }

    #[derive(Clone)]
    struct NonBlockKeywordMocked;

    impl Command for NonBlockKeywordMocked {
        fn name(&self) -> &str {
            "use-as"
        }

        fn description(&self) -> &str {
            "Mock command with a non-block keyword clause."
        }

        fn signature(&self) -> Signature {
            Signature::build("use-as")
                .required("name", SyntaxShape::String, "Name.")
                .optional(
                    "as",
                    SyntaxShape::Keyword(b"as".to_vec(), Box::new(SyntaxShape::String)),
                    "Alias.",
                )
        }

        fn run(
            &self,
            _engine_state: &EngineState,
            _stack: &mut Stack,
            _call: &nu_protocol::engine::Call,
            _input: nu_protocol::PipelineData,
        ) -> Result<nu_protocol::PipelineData, nu_protocol::ShellError> {
            todo!()
        }
    }

    let mut engine_state = EngineState::new();
    let mut working_set = StateWorkingSet::new(&engine_state);
    working_set.add_decl(Box::new(Alias));
    working_set.add_decl(Box::new(Let));
    working_set.add_decl(Box::new(IfMocked));
    working_set.add_decl(Box::new(TryMocked));
    working_set.add_decl(Box::new(MatchMocked));
    working_set.add_decl(Box::new(TimeitMocked));
    working_set.add_decl(Box::new(mock::For));
    working_set.add_decl(Box::new(Where));
    working_set.add_decl(Box::new(ClosureWithFlagMocked));
    working_set.add_decl(Box::new(NonBlockKeywordMocked));
    engine_state
        .merge_delta(working_set.render())
        .expect("merge_delta should succeed");
    engine_state
}

fn missing_space_errors_for(source: &str) -> Vec<(String, usize)> {
    let engine_state = engine_for_missing_space_tests();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);

    assert!(
        working_set.parse_errors.iter().all(|err| matches!(
            err,
            ParseError::LabeledErrorWithHelp { label, .. } if label == "expected space"
        )),
        "expected only missing-space errors for `{source}`, got: {:?}",
        working_set.parse_errors
    );

    working_set
        .parse_errors
        .iter()
        .map(|err| match err {
            ParseError::LabeledErrorWithHelp { error, span, .. } => {
                assert_eq!(span.end, span.start + 1);
                (error.clone(), span.start)
            }
            other => unreachable!("unexpected error: {other:?}"),
        })
        .collect()
}

#[rstest::rstest]
#[case::timeit_brace("timeit{ 1 }", &[("no space between `timeit` and block", 6)])]
#[case::try_brace("try{ 1 }", &[("no space between `try` and block", 3)])]
#[case::where_brace("where{ $in > 0 }", &[("no space between `where` and block", 5)])]
#[case::if_cond_brace(
    r#"if true{ "t" } else { "f" }"#,
    &[("no space between condition and block", 7)]
)]
#[case::if_cond_expr_brace(r#"if (true){ "t" }"#, &[("no space between condition and block", 9)])]
#[case::if_cond_binop_brace(r#"if 1 == 1{ "t" }"#, &[("no space between condition and block", 9)])]
#[case::if_cond_record_brace(
    r#"if {a: true}.a{ "t" }"#,
    &[("no space between condition and block", 14)]
)]
#[case::if_cond_prior_record_brace(
    r#"if 1 == {a: 1} and true{ "t" }"#,
    &[("no space between condition and block", 23)]
)]
#[case::if_brace_else(
    r#"if true { "t" }else { "f" }"#,
    &[("no space between block and `else`", 15)]
)]
#[case::if_else_brace(
    r#"if true { "t" } else{ "f" }"#,
    &[("no space between `else` and block", 20)]
)]
#[case::if_brace_else_brace(
    r#"if true { "t" }else{ "f" }"#,
    &[
        ("no space between block and `else`", 15),
        ("no space between `else` and block", 19),
    ]
)]
#[case::if_cond_brace_else_in_source_order(
    r#"if true{ "t" }else { "f" }"#,
    &[
        ("no space between condition and block", 7),
        ("no space between block and `else`", 14),
    ]
)]
#[case::if_all_glued_in_source_order(
    r#"if true{ "t" }else{ "f" }"#,
    &[
        ("no space between condition and block", 7),
        ("no space between block and `else`", 14),
        ("no space between `else` and block", 18),
    ]
)]
#[case::if_else_if_chained_in_source_order(
    r#"if true { "t" }else if false{ "f" }else{ "g" }"#,
    &[
        ("no space between block and `else`", 15),
        ("no space between condition and block", 28),
        ("no space between block and `else`", 35),
        ("no space between `else` and block", 39),
    ]
)]
#[case::try_brace_catch(
    r#"try { 1 }catch { "e" }"#,
    &[("no space between block and `catch`", 9)]
)]
#[case::try_catch_brace(
    r#"try { 1 } catch{ "e" }"#,
    &[("no space between `catch` and block", 15)]
)]
#[case::try_finally_brace(
    r#"try { 1 } finally{ "f" }"#,
    &[("no space between `finally` and block", 17)]
)]
#[case::try_chained_all_glued(
    r#"try { 1 }catch{ "e" }finally{ "f" }"#,
    &[
        ("no space between block and `catch`", 9),
        ("no space between `catch` and block", 14),
        ("no space between block and `finally`", 21),
        ("no space between `finally` and block", 28),
    ]
)]
#[case::match_brace("match 1{ 1 => 2 }", &[("no space before block", 7)])]
#[case::match_record_brace("match {a: 1}{ _ => 2 }", &[("no space before block", 12)])]
#[case::for_brace("for x in 1..5{ $x }", &[("no space before block", 13)])]
#[case::closure_cmd_missing_space("with-closure {a: 1}{ 1 }", &[("no space before block", 19)])]
fn missing_space_before_or_after_block_reports_helpful_error(
    #[case] source: &str,
    #[case] expected: &[(&str, usize)],
) {
    let actual = missing_space_errors_for(source);
    let expected: Vec<(String, usize)> = expected
        .iter()
        .map(|&(msg, pos)| (msg.to_string(), pos))
        .collect();
    assert_eq!(actual, expected, "mismatch for `{source}`");
}

#[rstest::rstest]
#[case::record_field_cond(r#"if {a: true}.a { "t" }"#)]
#[case::interpolated_string_cond(r#"if $"({1})" == "(1)" { "t" }"#)]
#[case::forced_external("^timeit{foo}")]
#[case::normal_if_else_if(r#"if false { "a" } else if true { "b" } else { "c" }"#)]
#[case::normal_try_catch_finally(r#"try { 1 } catch { "e" } finally { "f" }"#)]
#[case::closure_var_with_glob_flag("let cb = {|| 1 }; with-closure foo $cb --glob *.{rs,toml}")]
#[case::closure_var_with_optional_brace_arg("let cb = {|| 1 }; with-closure foo $cb a{b}")]
#[case::alias_with_closure_brace_arg("alias wc = with-closure foo {|| 1 }; wc a{b}")]
#[case::non_block_keyword_not_split("use-as foo{1}as")]
fn missing_space_detection_preserves_valid_code(#[case] source: &str) {
    let engine_state = engine_for_missing_space_tests();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "unexpected parse errors for `{source}`: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn missing_space_does_not_mislabel_non_block_commands_or_unclosed_blocks() {
    let engine_state = engine_for_missing_space_tests();

    // Non-block first argument commands must not report "no space between `<cmd>` and block".
    for source in [
        "let{$a} = {a: 1}",
        "if{a: true}.a { 1 }",
        "with-closure{a: 1} { 1 }",
    ] {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            !working_set.parse_errors.iter().any(|err| matches!(
                err,
                ParseError::LabeledErrorWithHelp { label, .. } if label == "expected space"
            )),
            "unexpected missing-space error for `{source}`: {:?}",
            working_set.parse_errors
        );
    }

    // Unclosed brace keeps `Unclosed("}")` so REPL multiline validation still treats it as incomplete.
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, b"timeit{ 1", false);
    assert!(
        matches!(
            working_set.parse_errors.first(),
            Some(ParseError::Unclosed(delim, ..)) if delim == "}"
        ),
        "expected Unclosed(\"}}\"), got: {:?}",
        working_set.parse_errors
    );
}

#[test]
fn missing_space_works_with_bracket_table_in_large_files() {
    let engine_state = engine_for_missing_space_tests();
    let padding = format!("# {}\n", "x".repeat(1100));

    // Valid nested blocks in a >= 1 KiB file (exercises BracketTable fast path).
    let valid = format!("{padding}if true {{ try {{ 1 }} catch {{ 2 }} }} else {{ 3 }}");
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, Some("large_valid.nu"), valid.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);

    // Glued braces in a >= 1 KiB file produce exact offsets and no secondary errors.
    let invalid = format!(r#"{padding}if true{{ "t" }}else{{ "f" }}"#);
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, Some("large_invalid.nu"), invalid.as_bytes(), false);
    let base = padding.len();
    let actual: Vec<(String, usize)> = ws
        .parse_errors
        .iter()
        .map(|err| match err {
            ParseError::LabeledErrorWithHelp { error, span, .. } => {
                (error.clone(), span.start - base)
            }
            other => panic!("unexpected error: {other:?}"),
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("no space between condition and block".to_string(), 7),
            ("no space between block and `else`".to_string(), 14),
            ("no space between `else` and block".to_string(), 18),
        ]
    );
}

fn engine_for_multiline_type_tests() -> EngineState {
    let mut engine_state = export_test_engine();
    let mut setup_ws = StateWorkingSet::new(&engine_state);
    setup_ws.add_decl(Box::new(mock::Let));
    setup_ws.add_decl(Box::new(mock::Mut));
    setup_ws.add_decl(Box::new(mock::For));
    setup_ws.add_decl(Box::new(mock::Extern));
    engine_state
        .merge_delta(setup_ws.render())
        .expect("merging mock declarations");
    engine_state
}

#[rstest]
// `let` / `mut` / `const` / destructuring
#[case::let_record("let x: record<\n  a: int,\n  b: string\n> = {a: 1, b: \"hi\"}")]
#[case::mut_table("mut x: table<\n  a: int,\n  b: string\n> = [[a b]; [1 \"hi\"]]")]
#[case::const_list("const x: list<\n  int\n> = [1, 2]")]
#[case::let_destructuring("let {$a}: record<\n  a: int\n> = {a: 1}")]
// `def` output, input+output, space before `:`, params, `extern`
#[case::def_output(
    "def f []: nothing -> record<\n  a: int,\n  b: string\n> {\n  {a: 1, b: \"hi\"}\n}"
)]
#[case::def_input_and_output(
    "def f []: record<\n  a: int\n> -> table<\n  b: string\n> {\n  [[b]; [\"ok\"]]\n}"
)]
#[case::def_space_before_colon("def f [] : nothing -> list<\n  int\n> { [1] }")]
#[case::def_with_param_oneof("def f [x: int]: nothing -> oneof<\n  int,\n  string\n> { $x }")]
#[case::extern_output("extern ext []: nothing -> table<\n  name: string,\n  size: filesize\n>")]
// Quoted keys containing angle brackets and redirection-shaped column names
#[case::quoted_keys_with_angle_brackets(
    "let x: record<\n  \"a>b\": int,\n  'c<d': string,\n  `e>>f`: bool\n> = {\"a>b\": 1, 'c<d': \"x\", `e>>f`: true}"
)]
#[case::table_trailing_o_column("let x: table<\n  a,\n  o> = []")]
#[case::table_trailing_e_column("let x: table<\n  a,\n  e> = []")]
#[case::nested_list_table_trailing_o("let x: list<table<\n  a,\n  o>> = []")]
// Nested generic types with comments inside `<...>`
#[case::nested_generics_with_comments(
    "let x: record<\n  # outer comment\n  a: list<\n    record<\n      x: int, # inline\n      y: string\n    >\n  >\n> = {a: [{x: 1, y: \"ok\"}]}"
)]
fn multiline_type_annotations_parse(#[case] source: &str) {
    let engine_state = engine_for_multiline_type_tests();
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, None, source.as_bytes(), false);
    assert!(
        ws.parse_errors.is_empty(),
        "unexpected parse errors for `{source}`: {:?}",
        ws.parse_errors
    );
}

#[test]
fn multiline_type_annotations_preserve_doc_comments() {
    let engine_state = engine_for_multiline_type_tests();
    // Comments inside a multiline type annotation must not overwrite or pollute a command's doc comment.
    let doc_source = "\
# Returns a record
def documented []: nothing -> record<
  # field comment
  a: int, # inline comment
  b: string
> {
  {a: 1, b: \"hi\"}
}";
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, None, doc_source.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    let decl_id = ws
        .find_decl(b"documented")
        .expect("documented command should be declared");
    assert_eq!(ws.get_decl(decl_id).description(), "Returns a record");
}

// Unclosed `<` in unfinished statements reports `Unclosed(">")` first (so REPL continues).
#[rstest]
#[case::let_open("let x: record<")]
#[case::let_multiline("let x: record<\n  a: int,")]
#[case::mut_open("mut x: record<")]
#[case::const_open("const x: record<")]
#[case::for_open("for x: list<")]
#[case::def_output_open("def f []: nothing -> record<")]
#[case::def_input_open("def f []: record<")]
#[case::extern_output_open("extern f []: nothing -> record<")]
fn multiline_type_annotations_unclosed_reports_unclosed_first(#[case] incomplete: &str) {
    let engine_state = engine_for_multiline_type_tests();
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, None, incomplete.as_bytes(), false);
    assert!(
        matches!(
            ws.parse_errors.first(),
            Some(ParseError::Unclosed(delim, ..)) if delim == ">"
        ),
        "expected Unclosed(\">\") first for `{incomplete}`, got {:?}",
        ws.parse_errors
    );
}

// Unclosed `<` before `=`, `in`, or `{` recovers and does not swallow the following statement.
#[rstest]
#[case::before_assignment("let x: record<\n  a: int\n= {a: 1}\nlet y = 2")]
#[case::before_for_in("for x: list<int in [[1]] { }\nlet y = 2")]
#[case::before_def_body("def f []: nothing -> record<\n  a: int\n{ {a: 1} }\nlet y = 2")]
fn multiline_type_annotations_unclosed_recovers_before_next_statement(#[case] recovery_case: &str) {
    let engine_state = engine_for_multiline_type_tests();
    let mut ws = StateWorkingSet::new(&engine_state);
    let block = parse(&mut ws, None, recovery_case.as_bytes(), false);
    assert_eq!(
        block.pipelines.len(),
        2,
        "expected recovery to keep second statement separate for `{recovery_case}`"
    );
    assert!(
        ws.parse_errors
            .iter()
            .any(|e| matches!(e, ParseError::Unclosed(delim, ..) if delim == ">")),
        "expected Unclosed(\">\") for `{recovery_case}`, got {:?}",
        ws.parse_errors
    );
}

#[test]
fn non_type_less_than_at_eol_does_not_absorb_next_line() {
    // Ordinary `<` comparison at EOL in a binding value must not absorb the next line.
    let engine_state = engine_for_multiline_type_tests();
    let mut ws = StateWorkingSet::new(&engine_state);
    let block = parse(&mut ws, None, b"let x = 1 <\nlet y = 2", false);
    assert_eq!(block.pipelines.len(), 2);
}

#[rstest]
#[case::err("e>|", RedirectionSource::Stderr)]
#[case::out_err("o+e>|", RedirectionSource::StdoutAndStderr)]
fn multiline_pipe_redirection_continuation(
    #[case] redir: &str,
    #[case] expected_source: RedirectionSource,
    #[values(
        "git branch {redir}\n    next",
        "git branch {redir}\r\n    next",
        "git branch {redir} # comment\n    # line 2\n    next"
    )]
    layout: &str,
) {
    let source = layout.replace("{redir}", redir);
    let engine_state = EngineState::new();
    let mut ws = StateWorkingSet::new(&engine_state);
    let block = parse(&mut ws, None, source.as_bytes(), true);

    assert!(
        ws.parse_errors.is_empty(),
        "unexpected parse errors for `{source}`: {:?}",
        ws.parse_errors
    );
    assert_eq!(
        block.pipelines.len(),
        1,
        "expected single pipeline for `{source}`"
    );
    let pipeline = &block.pipelines[0];
    assert_eq!(
        pipeline.elements.len(),
        2,
        "expected two pipeline elements for `{source}`"
    );
    assert!(
        pipeline.elements[0].pipe.is_some(),
        "expected pipe span on first element for `{source}`"
    );
    assert!(
        matches!(
            pipeline.elements[0].redirection.as_ref(),
            Some(PipelineRedirection::Single {
                source,
                target: RedirectionTarget::Pipe { .. },
            }) if *source == expected_source
        ),
        "unexpected redirection for `{source}`: {:?}",
        pipeline.elements[0].redirection
    );
}

#[rstest]
#[case::let_out_err("let x = git branch o+e>|\n    next")]
#[case::let_out_err_comment("let x = git branch o+e>| # comment\n    # line 2\n    next")]
#[case::mut_err("mut x = git branch e>|\n    next")]
fn multiline_pipe_redirection_in_assignments(#[case] source: &str) {
    let engine_state = engine_for_multiline_type_tests();
    let mut ws = StateWorkingSet::new(&engine_state);
    let block = parse(&mut ws, None, source.as_bytes(), true);
    assert!(
        ws.parse_errors.is_empty(),
        "unexpected parse errors for `{source}`: {:?}",
        ws.parse_errors
    );
    assert_eq!(block.pipelines.len(), 1);
    assert_eq!(block.pipelines[0].elements.len(), 1);
    let Expr::Call(call) = &block.pipelines[0].elements[0].expr.expr else {
        panic!("expected Call for `{source}`");
    };
    let rvalue = call.positional_iter().nth(1).expect("missing rvalue");
    let rvalue_block = ws.get_block(rvalue.as_block().expect("rvalue block"));
    assert_eq!(rvalue_block.pipelines.len(), 1);
    assert_eq!(rvalue_block.pipelines[0].elements.len(), 2);
    assert!(matches!(
        rvalue_block.pipelines[0].elements[0].redirection.as_ref(),
        Some(PipelineRedirection::Single {
            target: RedirectionTarget::Pipe { .. },
            ..
        })
    ));
}

#[rstest]
#[case::err(b"git branch e>|")]
#[case::out_err(b"git branch o+e>|")]
#[case::before_comment_and_newline(b"git branch o+e>| # comment\n")]
#[case::in_let_assignment(b"let x = git branch o+e>|")]
#[case::in_subexpression(b"(git branch o+e>|)")]
fn trailing_pipe_redirection_is_unexpected_eof(#[case] text: &[u8]) {
    let engine_state = EngineState::new();
    let mut ws = StateWorkingSet::new(&engine_state);
    ws.add_decl(Box::new(Let));
    let _ = parse(&mut ws, None, text, true);
    assert!(
        matches!(ws.parse_errors.first(), Some(ParseError::UnexpectedEof(..))),
        "expected UnexpectedEof for {:?}, got: {:?}",
        String::from_utf8_lossy(text),
        ws.parse_errors
    );
}

#[rstest]
#[case::leading_after_newline_out_err(b"cmd\n    o+e>| next")]
#[case::leading_after_newline_err(b"cmd\n    e>| next")]
#[case::after_semicolon_at_eof(b"cmd; o+e>|")]
#[case::after_pipe_at_eof(b"cmd | e>|")]
fn multiline_pipe_redirection_preserves_unexpected_redirection(#[case] text: &[u8]) {
    let engine_state = EngineState::new();
    let mut ws = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut ws, None, text, true);
    assert!(
        matches!(
            ws.parse_errors.first(),
            Some(ParseError::UnexpectedRedirection { .. })
        ),
        "expected UnexpectedRedirection for {:?}, got: {:?}",
        String::from_utf8_lossy(text),
        ws.parse_errors
    );
}

/// The errors from parsing `source` with the commands of `export_test_engine`.
fn def_parse_errors(source: &str) -> Vec<ParseError> {
    let engine_state = export_test_engine();
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(&mut working_set, None, source.as_bytes(), false);
    working_set.parse_errors
}

#[rstest]
#[case::def("def if [] {}", "if")]
#[case::quoted_name(r#"def "if" [] {}"#, "if")]
#[case::def_flag("def --env if [] {}", "if")]
#[case::extern_flag("extern --strict if []", "if")]
#[case::export_def("export def let [] {}", "let")]
#[case::export_extern("export extern if []", "if")]
#[case::in_module("module m { export def if [] {} }", "if")]
fn def_keyword_name_emits_single_error(#[case] source: &str, #[case] keyword: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(
            errs.as_slice(),
            [ParseError::NameIsKeyword(kw, k, _)] if kw == keyword && k == "command"
        ),
        "{errs:?}"
    );
}

#[rstest]
#[case::def_number(r#"def "123" [] {}"#)]
#[case::def_hash(r#"def "a#b" [] {}"#)]
#[case::def_raw_string("def r#'foo'# [] {}")]
#[case::def_interpolated(r#"def $"a#b" [] {}"#)]
#[case::extern_number(r#"extern "123" []"#)]
#[case::extern_raw_string("extern r#'foo'# []")]
#[case::export_def_number(r#"export def "123" [] {}"#)]
#[case::export_extern_number(r#"export extern "123" []"#)]
fn def_uncallable_name_emits_single_error(#[case] source: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(errs.as_slice(), [ParseError::CommandDefNotValid(_)]),
        "{errs:?}"
    );
}

#[rstest]
#[case::def("def foo [] {}; def foo [] {}")]
#[case::extern_decl("extern foo []; extern foo []")]
#[case::def_and_extern("def foo [] {}; extern foo []")]
#[case::export_def("export def foo [] {}; export def foo [] {}")]
#[case::export_extern("export extern foo []; export extern foo []")]
#[case::in_module("module m { export def foo [] {}; export def foo [] {} }")]
#[case::nested_with_outer_def(
    "def outer [] { def foo [] { 1 }; def foo [] { 2 } }; def caller [] { foo 1 }; def foo [x: int] { $x }"
)]
fn def_duplicate_emits_single_error(#[case] source: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(errs.as_slice(), [ParseError::DuplicateCommandDef(_)]),
        "{errs:?}"
    );
}

// `DuplicateCommandDef` points at the second definition's name span (unquoted `foo`).
#[test]
fn def_duplicate_error_points_at_second_name_span() {
    let engine_state = export_test_engine();
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(
        &mut working_set,
        None,
        br#"def "foo" [] {}; def foo [] {}"#,
        false,
    );
    assert!(
        matches!(
            working_set.parse_errors.as_slice(),
            [ParseError::DuplicateCommandDef(span)]
                if working_set.get_span_contents(*span) == b"foo"
        ),
        "{:?}",
        working_set.parse_errors
    );
}

// Invalid first signature must not consume a later valid definition's predeclaration.
#[rstest]
#[case::def("def foo bad_sig {}; def foo [] {}")]
#[case::extern_decl("extern foo bad_sig; extern foo []")]
fn def_invalid_first_signature_preserves_later_predecl(#[case] source: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(errs.as_slice(), [ParseError::Expected("[ or (", _)]),
        "{errs:?}"
    );
}

// Three duplicates emit two `DuplicateCommandDef` errors (one per extra definition).
#[rstest]
#[case::def("def foo [] { 1 }; def foo [] { 2 }; def foo [] { 3 }")]
#[case::extern_decl("extern foo []; extern foo []; extern foo []")]
fn def_three_duplicates_emit_two_errors(#[case] source: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(
            errs.as_slice(),
            [
                ParseError::DuplicateCommandDef(_),
                ParseError::DuplicateCommandDef(_)
            ]
        ),
        "{errs:?}"
    );
}

// Bare `null` must not add a spurious `UnknownState` or `InternalError`.
#[rstest]
#[case::def("def null [] {}")]
#[case::extern_decl("extern null []")]
fn def_bare_null_name_emits_no_spurious_error(#[case] source: &str) {
    let errs = def_parse_errors(source);
    assert!(
        matches!(errs.first(), Some(ParseError::CommandDefNotValid(_)))
            && errs.iter().all(|e| !matches!(
                e,
                ParseError::UnknownState(..) | ParseError::InternalError(..)
            )),
        "{errs:?}"
    );
}

// Direct calls without `parse_def_predecl` still reject keyword names.
#[rstest]
#[case::def("def if [] {}", false)]
#[case::extern_decl("extern if []", true)]
fn def_direct_parse_rejects_keyword_name(#[case] source: &str, #[case] is_extern: bool) {
    let engine_state = export_test_engine();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let file_id = working_set.add_file("test", source.as_bytes());
    let span = working_set.get_span_for_file(file_id);
    let (tokens, err) = lex(source.as_bytes(), span.start, &[], &[], false);
    assert!(err.is_none());
    let (lite_block, err) = lite_parse(&tokens, &working_set);
    assert!(err.is_none());
    let cmd = &lite_block.block[0].commands[0];
    if is_extern {
        parse_extern(&mut working_set, cmd, None);
    } else {
        parse_def(&mut working_set, cmd, None);
    }
    assert!(
        matches!(
            working_set.parse_errors.as_slice(),
            [ParseError::NameIsKeyword(kw, k, _)] if kw == "if" && k == "command"
        ),
        "{:?}",
        working_set.parse_errors
    );
}
