#![doc = include_str!("../README.md")]
mod from;
mod to;

pub use from::from_nuon;
pub use to::ToNuonConfig;
pub use to::ToStyle;
pub use to::to_nuon;

#[cfg(test)]
mod tests {
    use nu_protocol::{
        BlockId, DateTime, IntRange, Range, Span, Value,
        ast::{CellPath, PathMember, RangeInclusion},
        casing::Casing,
        engine::{Closure, EngineState},
        record,
    };

    use crate::{ToNuonConfig, ToStyle, from_nuon, to_nuon};

    /// test something of the form
    /// ```nushell
    /// $v | from nuon | to nuon | $in == $v
    /// ```
    ///
    /// an optional "middle" value can be given to test what the value is between `from nuon` and
    /// `to nuon`.
    fn nuon_end_to_end(input: &str, middle: Option<Value>) {
        let engine_state = EngineState::new();
        let val = from_nuon(input, None).unwrap();
        if let Some(m) = middle {
            assert_eq!(val, m);
        }
        assert_eq!(
            to_nuon(&engine_state, &val, ToNuonConfig::default()).unwrap(),
            input
        );
    }

    #[test]
    fn list_of_numbers() {
        nuon_end_to_end(
            "[1, 2, 3]",
            Some(Value::test_list(vec![
                Value::test_int(1),
                Value::test_int(2),
                Value::test_int(3),
            ])),
        );
    }

    #[test]
    fn list_of_strings() {
        nuon_end_to_end(
            "[abc, xyz, def]",
            Some(Value::test_list(vec![
                Value::test_string("abc"),
                Value::test_string("xyz"),
                Value::test_string("def"),
            ])),
        );
    }

    #[test]
    fn redirection_words_in_lists_round_trip() {
        let engine_state = EngineState::new();
        for word in [
            "o>", "out>>", "o>|", "e>", "err>>", "e>|", "out+err>", "e+o>>", "o+e>|", "2>", "2>&1",
        ] {
            let list = Value::test_list(vec![
                Value::test_string("before"),
                Value::test_string(word),
                Value::test_string("after"),
            ]);
            let bare = format!("[before {word} after]");
            assert_eq!(from_nuon(&bare, None).unwrap(), list, "{bare}");
            let text = to_nuon(&engine_state, &list, ToNuonConfig::default()).unwrap();
            assert_eq!(from_nuon(&text, None).unwrap(), list, "{text}");
        }
    }

    #[test]
    fn redirection_words_in_table_headers_and_cells() {
        nuon_end_to_end(
            "[[name, out>, target]; [cmd, e>>, log]]",
            Some(Value::test_list(vec![Value::test_record(record!(
                "name" => Value::test_string("cmd"),
                "out>" => Value::test_string("e>>"),
                "target" => Value::test_string("log"),
            ))])),
        );
    }

    #[test]
    fn table() {
        nuon_end_to_end(
            "[[my, columns]; [abc, xyz], [def, ijk]]",
            Some(Value::test_list(vec![
                Value::test_record(record!(
                    "my" => Value::test_string("abc"),
                    "columns" => Value::test_string("xyz")
                )),
                Value::test_record(record!(
                    "my" => Value::test_string("def"),
                    "columns" => Value::test_string("ijk")
                )),
            ])),
        );
    }

    #[test]
    fn from_nuon_illegal_table() {
        assert!(
            from_nuon("[[repeated repeated]; [abc, xyz], [def, ijk]]", None)
                .unwrap_err()
                .to_string()
                .contains("Record field or table column used twice: repeated")
        );
    }

    #[test]
    fn bool() {
        nuon_end_to_end("false", Some(Value::test_bool(false)));
    }

    #[test]
    fn escaping() {
        nuon_end_to_end(r#""hello\"world""#, None);
    }

    #[test]
    fn escaping2() {
        nuon_end_to_end(r#""hello\\world""#, None);
    }

    #[test]
    fn escaping3() {
        nuon_end_to_end(
            r#"[hello\\world]"#,
            Some(Value::test_list(vec![Value::test_string(
                r#"hello\\world"#,
            )])),
        );
    }

    #[test]
    fn escaping4() {
        nuon_end_to_end(r#"["hello\"world"]"#, None);
    }

    #[test]
    fn escaping5() {
        nuon_end_to_end(r#"{s: "hello\"world"}"#, None);
    }

    #[test]
    fn negative_int() {
        nuon_end_to_end("-1", Some(Value::test_int(-1)));
    }

    #[test]
    fn records() {
        nuon_end_to_end(
            r#"{name: "foo bar", age: 100, height: 10}"#,
            Some(Value::test_record(record!(
                    "name" => Value::test_string("foo bar"),
                    "age" => Value::test_int(100),
                    "height" => Value::test_int(10),
            ))),
        );
    }

    #[test]
    fn range() {
        nuon_end_to_end(
            "1..42",
            Some(Value::test_range(Range::IntRange(
                IntRange::new(
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(42),
                    RangeInclusion::Inclusive,
                    Span::test_data(),
                )
                .unwrap(),
            ))),
        );
    }

    #[test]
    fn filesize() {
        nuon_end_to_end("1024b", Some(Value::test_filesize(1024)));
        nuon_end_to_end("-1000b", Some(Value::test_filesize(-1000)));
        assert_eq!(from_nuon("1kib", None).unwrap(), Value::test_filesize(1024));
    }

    #[test]
    fn duration() {
        nuon_end_to_end("60000000000ns", Some(Value::test_duration(60_000_000_000)));
    }

    #[test]
    fn to_nuon_datetime() {
        nuon_end_to_end(
            "1970-01-01T00:00:00+00:00",
            Some(Value::test_date(DateTime::UNIX_EPOCH)),
        );
    }

    #[test]
    fn to_nuon_datetime_with_a_zone() {
        let text = "2025-03-29T12:33:00.500-04:00[America/New_York]";
        let date = DateTime::parse_rfc9557(text).expect("date");
        nuon_end_to_end(text, Some(Value::test_date(date)));
        let value = from_nuon(&format!("{{at: {text}}}"), None).expect("nuon parses");
        let Value::Date { val, .. } = value.get_data_by_key("at").expect("at") else {
            panic!("not a date: {value:?}");
        };
        assert_eq!(val.time_zone_name(), Some("America/New_York"));
        // A local-mean-time offset is written exactly, so the wall clock and instant survive.
        nuon_end_to_end("1850-06-01T07:03:58-04:56:02[America/New_York]", None);
    }

    /// Dates without a zone are written exactly as before: RFC 3339, the offset rounded to the
    /// minute and the wall clock moved with it.
    #[test]
    fn to_nuon_datetime_without_a_zone_is_unchanged() {
        let engine_state = EngineState::new();
        for (date, expected) in [
            (
                "2001-02-03T04:05:06.1+05:30",
                "2001-02-03T04:05:06.100+05:30",
            ),
            ("2001-02-03T04:05:06Z", "2001-02-03T04:05:06+00:00"),
            ("1850-06-01T07:03:58-04:56:02", "1850-06-01T07:04:00-04:56"),
            ("1968-06-01T11:15:30-00:44:30", "1968-06-01T11:15:00-00:45"),
        ] {
            let date = DateTime::parse_rfc3339(date).expect("date");
            assert_eq!(
                to_nuon(
                    &engine_state,
                    &Value::test_date(date),
                    ToNuonConfig::default()
                )
                .expect("to nuon"),
                expected
            );
        }
    }

    /// Times without the colon or the minutes, which ISO 8601 allows, stay strings.
    #[test]
    fn compact_times_are_strings() {
        for text in ["2024-01-15T10", "2024-01-15T1030", "2024-01-15T103000"] {
            let value = from_nuon(&format!("[{text}]"), None).expect("nuon parses");
            assert_eq!(value, Value::test_list(vec![Value::test_string(text)]));
        }
    }

    #[test]
    #[ignore]
    fn to_nuon_errs_on_closure() {
        let engine_state = EngineState::new();

        assert!(
            to_nuon(
                &engine_state,
                &Value::test_closure(Closure {
                    block_id: BlockId::new(0),
                    captures: vec![]
                }),
                ToNuonConfig::default(),
            )
            .unwrap_err()
            .to_string()
            .contains("Unsupported input")
        );
    }

    #[test]
    fn binary() {
        nuon_end_to_end(
            "0x[ABCDEF]",
            Some(Value::test_binary(vec![0xab, 0xcd, 0xef])),
        );
    }

    #[test]
    fn binary_roundtrip() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &from_nuon("0x[1f ff]", None).unwrap(),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "0x[1FFF]"
        );
    }

    #[test]
    fn read_sample_data() {
        assert_eq!(
            from_nuon(
                include_str!("../../../tests/fixtures/formats/sample.nuon"),
                None,
            )
            .unwrap(),
            Value::test_list(vec![
                Value::test_list(vec![
                    Value::test_record(record!(
                        "a" => Value::test_int(1),
                        "nuon" => Value::test_int(2),
                        "table" => Value::test_int(3)
                    )),
                    Value::test_record(record!(
                        "a" => Value::test_int(4),
                        "nuon" => Value::test_int(5),
                        "table" => Value::test_int(6)
                    )),
                ]),
                Value::test_filesize(100 * 1024),
                Value::test_duration(100 * 1_000_000_000),
                Value::test_bool(true),
                Value::test_record(record!(
                    "name" => Value::test_string("Bobby"),
                    "age" => Value::test_int(99)
                ),),
                Value::test_binary(vec![0x11, 0xff, 0xee, 0x1f]),
            ])
        );
    }

    #[test]
    fn float_doesnt_become_int() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_float(1.0),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "1.0"
        );
    }

    #[test]
    fn float_inf_parsed_properly() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_float(f64::INFINITY),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "inf"
        );
    }

    #[test]
    fn float_neg_inf_parsed_properly() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_float(f64::NEG_INFINITY),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "-inf"
        );
    }

    #[test]
    fn float_nan_parsed_properly() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_float(-f64::NAN),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "NaN"
        );
    }

    #[test]
    fn to_nuon_converts_columns_with_spaces() {
        let engine_state = EngineState::new();

        assert!(
            from_nuon(
                &to_nuon(
                    &engine_state,
                    &Value::test_list(vec![
                        Value::test_record(record!(
                            "a" => Value::test_int(1),
                            "b" => Value::test_int(2),
                            "c d" => Value::test_int(3)
                        )),
                        Value::test_record(record!(
                            "a" => Value::test_int(4),
                            "b" => Value::test_int(5),
                            "c d" => Value::test_int(6)
                        ))
                    ]),
                    ToNuonConfig::default(),
                )
                .unwrap(),
                None,
            )
            .is_ok()
        );
    }

    #[test]
    fn to_nuon_quotes_empty_string() {
        let engine_state = EngineState::new();

        let res = to_nuon(
            &engine_state,
            &Value::test_string(""),
            ToNuonConfig::default(),
        );
        assert!(res.is_ok());
        assert_eq!(res.unwrap(), r#""""#);
    }

    #[test]
    fn to_nuon_quotes_empty_string_in_list() {
        nuon_end_to_end(
            r#"[""]"#,
            Some(Value::test_list(vec![Value::test_string("")])),
        );
    }

    #[test]
    fn to_nuon_quotes_empty_string_in_table() {
        nuon_end_to_end(
            "[[a, b]; [\"\", la], [le, lu]]",
            Some(Value::test_list(vec![
                Value::test_record(record!(
                    "a" => Value::test_string(""),
                    "b" => Value::test_string("la"),
                )),
                Value::test_record(record!(
                    "a" => Value::test_string("le"),
                    "b" => Value::test_string("lu"),
                )),
            ])),
        );
    }

    #[test]
    fn cell_path() {
        nuon_end_to_end(
            "$.foo.bar.0",
            Some(Value::test_cell_path(CellPath {
                members: vec![
                    PathMember::string(
                        "foo".to_string(),
                        false,
                        Casing::Sensitive,
                        Span::new(2, 5),
                    ),
                    PathMember::string(
                        "bar".to_string(),
                        false,
                        Casing::Sensitive,
                        Span::new(6, 9),
                    ),
                    PathMember::int(0, false, Span::new(10, 11)),
                ],
            })),
        );
    }

    #[test]
    fn does_not_quote_strings_unnecessarily() {
        let engine_state = EngineState::new();

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_list(vec![
                    Value::test_record(record!(
                        "a" => Value::test_int(1),
                        "b" => Value::test_int(2),
                        "c d" => Value::test_int(3)
                    )),
                    Value::test_record(record!(
                        "a" => Value::test_int(4),
                        "b" => Value::test_int(5),
                        "c d" => Value::test_int(6)
                    ))
                ]),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "[[a, b, \"c d\"]; [1, 2, 3], [4, 5, 6]]"
        );

        assert_eq!(
            to_nuon(
                &engine_state,
                &Value::test_record(record!(
                    "ro name" => Value::test_string("sam"),
                    "rank" => Value::test_int(10)
                )),
                ToNuonConfig::default(),
            )
            .unwrap(),
            "{\"ro name\": sam, rank: 10}"
        );
    }

    #[test]
    fn quotes_some_strings_necessarily() {
        nuon_end_to_end(
            r#"["true", "false", "null", "NaN", "NAN", "nan", "+nan", "-nan", "inf", "+inf", "-inf", "INF", "Infinity", "+Infinity", "-Infinity", "INFINITY", "+19.99", "-19.99", "19.99b", "19.99kb", "19.99mb", "19.99gb", "19.99tb", "19.99pb", "19.99eb", "19.99zb", "19.99kib", "19.99mib", "19.99gib", "19.99tib", "19.99pib", "19.99eib", "19.99zib", "19ns", "19us", "19ms", "19sec", "19min", "19hr", "19day", "19wk", "-11.0..-15.0", "11.0..-15.0", "-11.0..15.0", "-11.0..<-15.0", "11.0..<-15.0", "-11.0..<15.0", "-11.0..", "11.0..", "..15.0", "..-15.0", "..<15.0", "..<-15.0", "2000-01-01", "2022-02-02T14:30:00", "2022-02-02T14:30:00+05:00", ", ", "", "&&"]"#,
            None,
        );
    }

    #[test]
    // NOTE: this test could be stronger, but the output of [`from_nuon`] on the content of `../../../tests/fixtures/formats/code.nu` is
    // not the same in the CI and locally...
    //
    // ## locally
    // ```
    // OutsideSpannedLabeledError {
    //     src: "register",
    //     error: "Error when loading",
    //     msg: "calls not supported in nuon",
    //     span: Span { start: 0, end: 8 }
    // }
    // ```
    //
    // ## in the CI
    // ```
    // GenericError {
    //     error: "error when parsing nuon text",
    //     msg: "could not parse nuon text",
    //     span: None,
    //     help: None,
    //     inner: [OutsideSpannedLabeledError {
    //         src: "register",
    //         error: "error when parsing",
    //         msg: "Unknown state.",
    //         span: Span { start: 0, end: 8 }
    //     }]
    // }
    // ```
    fn read_code_should_fail_rather_than_panic() {
        assert!(
            from_nuon(
                include_str!("../../../tests/fixtures/formats/code.nu"),
                None,
            )
            .is_err()
        );
    }

    // Raw string tests

    #[test]
    fn raw_string_parses_correctly() {
        // Verify raw strings are parsed correctly
        let input = r#"r#'hello "world"'#"#;
        let val = from_nuon(input, None).unwrap();
        assert_eq!(val, Value::test_string(r#"hello "world""#));
    }

    #[test]
    fn raw_string_parses_backslash() {
        // Raw string with backslash parses correctly
        let input = r"r#'path\to\file'#";
        let val = from_nuon(input, None).unwrap();
        assert_eq!(val, Value::test_string(r"path\to\file"));
    }

    #[test]
    fn raw_string_parses_with_hashes() {
        // String containing '# parses correctly with more hashes
        let input = "r##'contains '# in middle'##";
        let val = from_nuon(input, None).unwrap();
        assert_eq!(val, Value::test_string("contains '# in middle"));
    }

    #[test]
    fn raw_strings_option_generates_raw() {
        let engine_state = EngineState::new();
        let val = Value::test_string(r#"hello "world""#);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        // Nushell requires at least one # in raw strings
        assert_eq!(result, r#"r#'hello "world"'#"#);
    }

    #[test]
    fn raw_strings_option_with_backslash() {
        let engine_state = EngineState::new();
        let val = Value::test_string(r"path\to\file");
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        // Nushell requires at least one # in raw strings
        assert_eq!(result, r"r#'path\to\file'#");
    }

    #[test]
    fn raw_strings_option_no_raw_when_not_needed() {
        // Should use regular quoting when no escaping needed
        let engine_state = EngineState::new();
        let val = Value::test_string("hello world");
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        assert_eq!(result, r#""hello world""#);
    }

    #[test]
    fn raw_strings_fall_through_to_escaping_when_the_value_has_a_control_character() {
        // A raw string carries its content verbatim, so a control character inside
        // `r#'...'#` is that raw byte in the output. `as_raw_string` only opts a value in
        // when it holds a quote or a backslash, so `a\0"b` took the raw path and the
        // escape added for bare control characters never ran.
        let engine_state = EngineState::new();
        // Every C0 control plus DEL, once in a value that would otherwise take the raw
        // path (a quote or a backslash beside the character) and once on its own.
        for c in ('\0'..='\u{1f}').chain(['\u{7f}']) {
            for value in [
                format!("a{c}\"b"),
                format!("\"{c}"),
                format!("a\\b{c}"),
                c.to_string(),
            ] {
                let result = to_nuon(
                    &engine_state,
                    &Value::test_string(&value),
                    ToNuonConfig::default().raw_strings(true),
                )
                .unwrap();
                assert_eq!(
                    from_nuon(&result, None).unwrap(),
                    Value::test_string(&value),
                    "the written form has to read back as the same value for {value:?}"
                );
                // The whitespace controls are the exception: they stay verbatim inside
                // quotes, so a raw string may carry them and still read back unchanged.
                if !matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r') {
                    assert!(
                        !result.contains(c),
                        "--raw-strings wrote a raw {c:?} for {value:?}: {result:?}"
                    );
                    assert!(
                        result.starts_with('"'),
                        "--raw-strings must fall back to escaping for {value:?}, got {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn raw_strings_still_use_raw_syntax_when_no_nul_is_present() {
        // The control: the fallback above must not turn every raw string into a quoted
        // one, which would silently change the output shape for all existing callers.
        let engine_state = EngineState::new();
        let result = to_nuon(
            &engine_state,
            &Value::test_string(r#"hello "world""#),
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        assert_eq!(result, r#"r#'hello "world"'#"#);
    }

    #[test]
    fn control_characters_in_a_key_and_in_a_list_element_round_trips() {
        // A value nested in a container is written by `needs_quoting`, so the key and the
        // element each need a quoted form that reads back as the same string, not merely
        // as something that parses.
        let engine_state = EngineState::new();
        for c in ('\0'..='\u{1f}').chain(['\u{7f}']) {
            let key = format!("a{c}b");
            let element = format!("c{c}d");
            let val = Value::test_record(record!(
                key => Value::test_list(vec![
                    Value::test_string(element),
                    Value::test_string("plain"),
                ]),
            ));

            for raw_strings in [false, true] {
                let result = to_nuon(
                    &engine_state,
                    &val,
                    ToNuonConfig::default().raw_strings(raw_strings),
                )
                .unwrap();
                assert_eq!(
                    from_nuon(&result, None).unwrap(),
                    val,
                    "the {c:?} record has to read back the same (raw_strings: {raw_strings})"
                );
                // The whitespace controls are the only ones the writer leaves inside the
                // quotes; every other one is escaped, so its raw byte must not reach the
                // output.
                if !matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r') {
                    assert!(
                        !result.contains(c),
                        "a raw {c:?} reached the output: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_top_level_control_character_string_round_trips() {
        // The headline claim of the change is the round trip, so assert it where the writer
        // is called directly rather than only on a raw-strings configuration.
        let engine_state = EngineState::new();
        for c in ('\0'..='\u{1f}').chain(['\u{7f}']) {
            let val = Value::test_string(format!("a{c}b"));
            let result = to_nuon(&engine_state, &val, ToNuonConfig::default()).unwrap();
            assert_eq!(
                from_nuon(&result, None).unwrap(),
                val,
                "{c:?} did not round trip: {result:?}"
            );
            // The whitespace controls are the only ones the writer leaves inside the
            // quotes; every other one is escaped, so its raw byte must not reach the
            // output.
            if !matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r') {
                assert!(
                    !result.contains(c),
                    "the writer emitted a raw {c:?}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn raw_strings_option_in_list() {
        let engine_state = EngineState::new();
        let val = Value::test_list(vec![Value::test_string(r#"a "b" c"#)]);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        assert_eq!(result, r#"[r#'a "b" c'#]"#);
    }

    #[test]
    fn raw_strings_option_in_record() {
        let engine_state = EngineState::new();
        let val = Value::test_record(record!(
            "key" => Value::test_string(r#"value "quoted""#)
        ));
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        assert_eq!(result, r#"{key: r#'value "quoted"'#}"#);
    }

    #[test]
    fn raw_strings_combined_with_raw_style() {
        // Test that raw_strings works with ToStyle::Raw (no whitespace)
        let engine_state = EngineState::new();
        let val = Value::test_record(record!(
            "a" => Value::test_string(r#"hello "world""#),
            "b" => Value::test_int(42)
        ));
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default()
                .style(ToStyle::Raw)
                .raw_strings(true),
        )
        .unwrap();
        assert_eq!(result, r#"{a:r#'hello "world"'#,b:42}"#);
    }

    #[test]
    fn raw_strings_roundtrip_with_raw_strings_option() {
        // Verify roundtrip: Value -> raw NUON -> Value
        let engine_state = EngineState::new();
        let original = Value::test_string(r#"path\to\"file""#);
        let nuon = to_nuon(
            &engine_state,
            &original,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        let parsed = from_nuon(&nuon, None).unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn raw_strings_needs_more_hashes_when_content_has_quote_hash() {
        // Content with '# AND a quote/backslash needs at least two hashes
        let engine_state = EngineState::new();
        let val = Value::test_string(r#"contains '# and "quote""#);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();
        // Has '# so needs r##'...'##
        assert_eq!(result, r#"r##'contains '# and "quote"'##"#);
    }

    #[test]
    fn raw_strings_need_more_hashes_when_content_starts_with_hash() {
        let engine_state = EngineState::new();
        let val = Value::test_string("# example.toml\nname = \"my-app\"\nversion = \"1.0.0\"\n");
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().raw_strings(true),
        )
        .unwrap();

        assert_eq!(
            result,
            r##"r##'# example.toml
name = "my-app"
version = "1.0.0"
'##"##
        );
    }

    #[test]
    fn raw_strings_roundtrip_when_content_starts_with_hash() {
        let input = r##"r##'# example.toml
name = "my-app"
version = "1.0.0"
'##"##;
        let parsed = from_nuon(input, None).unwrap();

        assert_eq!(
            parsed,
            Value::test_string("# example.toml\nname = \"my-app\"\nversion = \"1.0.0\"\n")
        );
    }

    #[test]
    fn table_column_alignment_with_indent() {
        let engine_state = EngineState::new();
        let val = Value::test_list(vec![
            Value::test_record(record!(
                "name" => Value::test_string("alice"),
                "age" => Value::test_int(22),
                "active" => Value::test_bool(true)
            )),
            Value::test_record(record!(
                "name" => Value::test_string("bob"),
                "age" => Value::test_int(20),
                "active" => Value::test_bool(false)
            )),
            Value::test_record(record!(
                "name" => Value::test_string("charlie"),
                "age" => Value::test_int(20),
                "active" => Value::test_bool(false)
            )),
        ]);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().style(ToStyle::Spaces(2)),
        )
        .unwrap();
        assert_eq!(
            result,
            "[\n  [name,    age, active];\n  [alice,   22,  true],\n  [bob,     20,  false],\n  [charlie, 20,  false]\n]"
        );
        // roundtrip: aligned output parses back to the same value
        assert_eq!(val, from_nuon(&result, None).unwrap());
    }

    #[test]
    fn table_column_alignment_with_non_ascii_cells() {
        let engine_state = EngineState::new();
        let val = Value::test_list(vec![
            Value::test_record(record!(
                "a" => Value::test_string("日本"),
                "b" => Value::test_int(1)
            )),
            Value::test_record(record!(
                "a" => Value::test_string("abcde"),
                "b" => Value::test_int(2)
            )),
        ]);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().style(ToStyle::Spaces(2)),
        )
        .unwrap();

        assert_eq!(result, "[\n  [a,     b];\n  [日本,  1],\n  [abcde, 2]\n]");
        // roundtrip: aligned output still parses back to the same value
        assert_eq!(val, from_nuon(&result, None).unwrap());
    }

    #[test]
    fn table_column_alignment_with_multibyte_single_rune_cells() {
        // `…` is one rune but three bytes, the other direction of the same mismatch.
        let engine_state = EngineState::new();
        let val = Value::test_list(vec![
            Value::test_record(record!(
                "a" => Value::test_string("…"),
                "b" => Value::test_int(1)
            )),
            Value::test_record(record!(
                "a" => Value::test_string("abcde"),
                "b" => Value::test_int(2)
            )),
        ]);
        let result = to_nuon(
            &engine_state,
            &val,
            ToNuonConfig::default().style(ToStyle::Spaces(2)),
        )
        .unwrap();

        assert_eq!(result, "[\n  [a,     b];\n  […,     1],\n  [abcde, 2]\n]");
        assert_eq!(val, from_nuon(&result, None).unwrap());
    }

    #[test]
    fn empty_containers_have_no_blank_line() {
        // An empty list or record is `[]` or `{}`, so indentation leaves no blank line inside it.
        let val = Value::test_record(record! {
            "a" => Value::test_record(record! {}),
            "b" => Value::test_list(vec![Value::test_list(vec![])]),
        });
        let config = ToNuonConfig::default().style(ToStyle::Spaces(2));
        let result = to_nuon(&EngineState::new(), &val, config).unwrap();
        assert_eq!(result, "{\n  a: {},\n  b: [\n    []\n  ]\n}");
        assert_eq!(val, from_nuon(&result, None).unwrap());
    }

    #[test]
    fn zero_indent_and_tabs_without_commas_round_trip() {
        let engine_state = EngineState::new();
        let list = Value::test_list(vec![
            Value::test_int(1),
            Value::test_int(2),
            Value::test_int(3),
        ]);
        let rec = Value::test_record(record! {
            "a" => Value::test_int(1),
            "b" => Value::test_int(2),
        });
        let table = Value::test_list(vec![Value::test_record(record! {
            "name" => Value::test_string("Alice"),
            "age" => Value::test_int(30),
        })]);

        for style in [ToStyle::Spaces(0), ToStyle::Tabs(0)] {
            let cfg = ToNuonConfig::default().style(style).use_commas(false);

            let out_list = to_nuon(&engine_state, &list, cfg.clone()).unwrap();
            assert_eq!(out_list, "[\n1\n2\n3\n]");
            assert_eq!(from_nuon(&out_list, None).unwrap(), list);

            let out_rec = to_nuon(&engine_state, &rec, cfg.clone()).unwrap();
            assert_eq!(out_rec, "{\na: 1\nb: 2\n}");
            assert_eq!(from_nuon(&out_rec, None).unwrap(), rec);

            let out_table = to_nuon(&engine_state, &table, cfg.clone()).unwrap();
            assert_eq!(out_table, "[\n[name   age];\n[Alice  30]\n]");
            assert_eq!(from_nuon(&out_table, None).unwrap(), table);

            let out_lor = to_nuon(&engine_state, &table, cfg.list_of_records(true)).unwrap();
            assert_eq!(out_lor, "[\n{name: Alice age: 30}\n]");
            assert_eq!(from_nuon(&out_lor, None).unwrap(), table);
        }

        let err = to_nuon(
            &engine_state,
            &list,
            ToNuonConfig::default()
                .style(ToStyle::Raw)
                .use_commas(false),
        )
        .expect_err("Raw style without commas must be rejected");
        assert!(matches!(
            err,
            nu_protocol::ShellError::IncompatibleParameters { .. }
        ));
    }
}
