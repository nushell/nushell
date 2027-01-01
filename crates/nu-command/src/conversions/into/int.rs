use super::filesize::remove_grouping_separators;
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;

use nu_heavy_utils::endian::Endian;
use nu_utils::get_system_locale;

struct Arguments {
    radix: u32,
    cell_paths: Option<Vec<CellPath>>,
    signed: bool,
    endian: Endian,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct IntoInt;

impl Command for IntoInt {
    fn name(&self) -> &str {
        "into int"
    }

    fn signature(&self) -> Signature {
        Signature::build("into int")
            .input_output_types(vec![
                (Type::String, Type::Int),
                (Type::Number, Type::Int),
                (Type::Bool, Type::Int),
                // Unix timestamp in nanoseconds
                (Type::Date, Type::Int),
                (Type::Duration, Type::Int),
                (Type::Filesize, Type::Int),
                (Type::Binary, Type::Int),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::Int)),
                ),
                (
                    Type::List(Box::new(Type::Number)),
                    Type::List(Box::new(Type::Int)),
                ),
                (
                    Type::List(Box::new(Type::Bool)),
                    Type::List(Box::new(Type::Int)),
                ),
                (
                    Type::List(Box::new(Type::Date)),
                    Type::List(Box::new(Type::Int)),
                ),
                (
                    Type::List(Box::new(Type::Duration)),
                    Type::List(Box::new(Type::Int)),
                ),
                (
                    Type::List(Box::new(Type::Filesize)),
                    Type::List(Box::new(Type::Int)),
                ),
                // Relaxed case to support heterogeneous lists
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Int)),
                ),
            ])
            .allow_variants_without_examples(true)
            .named("radix", SyntaxShape::Number, "Radix of integer.", Some('r'))
            .param(Endian::flag())
            .switch(
                "signed",
                "Always treat input number as a signed number.",
                Some('s'),
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, convert data at the given cell paths.",
            )
            .category(Category::Conversions)
    }

    fn description(&self) -> &str {
        "Convert value to an integer."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["convert", "number", "natural"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths = call.rest(engine_state, stack, 0)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);

        let radix = call.get_flag::<Value>(engine_state, stack, "radix")?;
        let radix: u32 = match radix {
            Some(val) => {
                let span = val.span();
                match val {
                    Value::Int { val, .. } => {
                        if !(2..=36).contains(&val) {
                            return Err(ShellError::TypeMismatch {
                                err_message: "Radix must lie in the range [2, 36]".to_string(),
                                span,
                            });
                        }
                        val as u32
                    }
                    _ => 10,
                }
            }
            None => 10,
        };

        let endian = call
            .get_flag::<Endian>(engine_state, stack, "endian")?
            .unwrap_or_default();

        let signed = call.has_flag(engine_state, stack, "signed")?;

        let args = Arguments {
            radix,
            endian,
            signed,
            cell_paths,
        };
        operate(action, args, input, call.head, engine_state.signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert string to int in table.",
                example: "[[num]; ['-5'] [4] [1.5]] | into int num",
                result: None,
            },
            Example {
                description: "Convert string to int.",
                example: "'2' | into int",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Convert float to int.",
                example: "5.9 | into int",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Convert decimal string to int.",
                example: "'5.9' | into int",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Convert file size to int.",
                example: "4KB | into int",
                result: Some(Value::test_int(4000)),
            },
            Example {
                description: "Convert bool to int.",
                example: "[false, true] | into int",
                result: Some(Value::list(
                    vec![Value::test_int(0), Value::test_int(1)],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Convert date to int (Unix nanosecond timestamp).",
                example: "1983-04-13T12:09:14.123456789-05:00 | into int",
                result: Some(Value::test_int(419101754123456789)),
            },
            Example {
                description: "Convert to int from binary data (radix: 2).",
                example: "'1101' | into int --radix 2",
                result: Some(Value::test_int(13)),
            },
            Example {
                description: "Convert to int from hex.",
                example: "'FF' |  into int --radix 16",
                result: Some(Value::test_int(255)),
            },
            Example {
                description: "Convert octal string to int.",
                example: "'0o10132' | into int",
                result: Some(Value::test_int(4186)),
            },
            Example {
                description: "Convert 0 padded string to int.",
                example: "'0010132' | into int",
                result: Some(Value::test_int(10132)),
            },
            Example {
                description: "Convert 0 padded string to int with radix 8.",
                example: "'0010132' | into int --radix 8",
                result: Some(Value::test_int(4186)),
            },
            Example {
                description: "Convert binary value to int.",
                example: "0x[10] | into int",
                result: Some(Value::test_int(16)),
            },
            Example {
                description: "Convert binary value to signed int.",
                example: "0x[a0] | into int --signed",
                result: Some(Value::test_int(-96)),
            },
        ]
    }
}

/// Truncate a float to an `i64`, or `None` if it is NaN, infinite or out of range.
pub(super) fn float_to_i64(val: f64) -> Option<i64> {
    // -2^63 is exactly representable as f64, while 2^63 is the first value above i64::MAX.
    (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
        .contains(&val)
        .then_some(val as i64)
}

fn action(input: &Value, args: &Arguments, head: Span) -> Value {
    let radix = args.radix;
    let signed = args.signed;
    let endian = args.endian;
    let val_span = input.span();

    match input {
        Value::Int { .. } => {
            if radix == 10 {
                input.clone()
            } else {
                convert_int(input, head, radix, "int")
            }
        }
        Value::Filesize { val, .. } => Value::int(val.get(), head),
        Value::Float { val, .. } => match float_to_i64(*val) {
            Some(n) => {
                if radix == 10 {
                    Value::int(n, head)
                } else {
                    convert_int(&Value::int(n, val_span), head, radix, "float")
                }
            }
            None => Value::error(
                ShellError::CantConvert {
                    to_type: "int".to_string(),
                    from_type: "float".to_string(),
                    span: val_span,
                    help: Some(
                        "the float is NaN, infinite, or outside the range of a 64-bit integer"
                            .to_string(),
                    ),
                },
                head,
            ),
        },
        Value::String { val, .. } => {
            if radix == 10 {
                match int_from_string(val, val_span) {
                    Ok(val) => Value::int(val, head),
                    Err(error) => Value::error(error, head),
                }
            } else {
                convert_int(input, head, radix, "string")
            }
        }
        Value::Bool { val, .. } => {
            if *val {
                Value::int(1, head)
            } else {
                Value::int(0, head)
            }
        }
        Value::Date { val, .. } => match i64::try_from(val.unix_nanos()) {
            Ok(nanos) => Value::int(nanos, head),
            Err(_) => Value::error(
                ShellError::IncorrectValue {
                    msg: "DateTime out of range for timestamp: \
                          1677-09-21T00:12:43.145224192Z to 2262-04-11T23:47:16.854775807Z"
                        .into(),
                    val_span,
                    call_span: head,
                },
                head,
            ),
        },
        Value::Duration { val, .. } => Value::int(*val, head),
        Value::Binary { val, .. } => {
            use byteorder::{BigEndian, ByteOrder, LittleEndian};

            let size = val.len();

            if size == 0 {
                return Value::int(0, head);
            }

            if size > 8 {
                return Value::error(
                    ShellError::IncorrectValue {
                        msg: format!("binary input is too large to convert to int ({size} bytes)"),
                        val_span,
                        call_span: head,
                    },
                    head,
                );
            }

            let val = match (endian, signed) {
                (Endian::Little, true) => Ok(LittleEndian::read_int(val, size)),
                (Endian::Big, true) => Ok(BigEndian::read_int(val, size)),
                (Endian::Little, false) => i64::try_from(LittleEndian::read_uint(val, size)),
                (Endian::Big, false) => i64::try_from(BigEndian::read_uint(val, size)),
            };

            match val {
                Ok(val) => Value::int(val, head),
                Err(_) => Value::error(
                    ShellError::IncorrectValue {
                        msg: "unsigned binary input is too large to convert to int".into(),
                        val_span,
                        call_span: head,
                    },
                    head,
                ),
            }
        }
        // Propagate errors by explicitly matching them before the final case.
        Value::Error { .. } => input.clone(),
        other => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "int, float, filesize, date, string, binary, duration, or bool"
                    .into(),
                wrong_type: other.get_type().to_string(),
                dst_span: head,
                src_span: other.span(),
            },
            head,
        ),
    }
}

fn convert_int(input: &Value, head: Span, radix: u32, from_type: &str) -> Value {
    let i = match input {
        Value::Int { val, .. } => val.to_string(),
        Value::String { val, .. } => {
            let val = val.trim();
            // Strip only a prefix that matches the requested radix.
            let digits = match radix {
                2 => val.strip_prefix("0b"),
                8 => val.strip_prefix("0o"),
                16 => val.strip_prefix("0x"),
                _ => None,
            };
            digits
                .map(|digits| digits.replace(get_system_locale().separator(), ""))
                // A sign is valid only at the start of the input.
                .filter(|digits| !digits.starts_with(['+', '-']))
                .unwrap_or_else(|| val.to_owned())
        }
        // Propagate errors by explicitly matching them before the final case.
        Value::Error { .. } => return input.clone(),
        other => {
            return Value::error(
                ShellError::OnlySupportsThisInputType {
                    exp_input_type: "string and int".into(),
                    wrong_type: other.get_type().to_string(),
                    dst_span: head,
                    src_span: other.span(),
                },
                head,
            );
        }
    };
    match i64::from_str_radix(i.trim_end(), radix) {
        Ok(n) => Value::int(n, head),
        Err(reason) => Value::error(
            ShellError::CantConvert {
                to_type: "int".to_string(),
                from_type: from_type.to_string(),
                span: input.span(),
                help: Some(reason.to_string()),
            },
            head,
        ),
    }
}

fn int_from_string(a_string: &str, span: Span) -> Result<i64, ShellError> {
    // Get the Locale so we know what the thousands separator is
    let locale = get_system_locale();

    // Now that we know the locale, get the thousands separator and remove it
    // so strings like 1,123,456 can be parsed as 1123456. Where it is a `.`, as in
    // de_DE, the one in 5.9 doesn't form a group and is a decimal point.
    let a_string = a_string.trim();
    let no_comma_string = if ["0b", "0o", "0x"].iter().any(|p| a_string.starts_with(p)) {
        a_string.replace(locale.separator(), "")
    } else {
        remove_grouping_separators(a_string, &locale).unwrap_or_else(|| a_string.to_owned())
    };

    let trimmed = no_comma_string.as_str();
    match trimmed {
        b if b.starts_with("0b") => {
            let num = match i64::from_str_radix(b.trim_start_matches("0b"), 2) {
                Ok(n) => n,
                Err(_reason) => {
                    return Err(ShellError::CantConvert {
                        to_type: "int".to_string(),
                        from_type: "string".to_string(),
                        span,
                        help: Some(r#"digits following "0b" can only be 0 or 1"#.to_string()),
                    });
                }
            };
            Ok(num)
        }
        h if h.starts_with("0x") => {
            let num =
                match i64::from_str_radix(h.trim_start_matches("0x"), 16) {
                    Ok(n) => n,
                    Err(_reason) => return Err(ShellError::CantConvert {
                        to_type: "int".to_string(),
                        from_type: "string".to_string(),
                        span,
                        help: Some(
                            r#"hexadecimal digits following "0x" should be in 0-9, a-f, or A-F"#
                                .to_string(),
                        ),
                    }),
                };
            Ok(num)
        }
        o if o.starts_with("0o") => {
            let num = match i64::from_str_radix(o.trim_start_matches("0o"), 8) {
                Ok(n) => n,
                Err(_reason) => {
                    return Err(ShellError::CantConvert {
                        to_type: "int".to_string(),
                        from_type: "string".to_string(),
                        span,
                        help: Some(r#"octal digits following "0o" should be in 0-7"#.to_string()),
                    });
                }
            };
            Ok(num)
        }
        _ => match trimmed.parse::<i64>() {
            Ok(n) => Ok(n),
            // Parse a plain decimal's integer digits exactly: f64 rounds values just past i64 onto ±2^63.
            Err(_) => match a_string
                .split_once('.')
                .filter(|(_, frac)| frac.bytes().all(|b| b.is_ascii_digit()))
                .map_or(a_string, |(int, _)| int)
                .parse::<i128>()
                .map(|n| i64::try_from(n).ok())
                .unwrap_or_else(|_| a_string.parse::<f64>().ok().and_then(float_to_i64))
            {
                Some(n) => Ok(n),
                None => Err(ShellError::CantConvert {
                    to_type: "int".to_string(),
                    from_type: "string".to_string(),
                    span,
                    help: Some(format!(
                        r#"string "{trimmed}" does not represent a valid integer"#
                    )),
                }),
            },
        },
    }
}

#[cfg(test)]
mod test {
    use nu_protocol::DateTime;
    use rstest::rstest;

    use super::Value;
    use super::*;
    use nu_protocol::Type::Error;

    #[test]
    #[env(NU_TEST_LOCALE_OVERRIDE = "en_US.utf8")]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(IntoInt)
    }

    #[test]
    fn turns_to_integer() {
        let word = Value::test_string("10");
        let expected = Value::test_int(10);

        let actual = action(
            &word,
            &Arguments {
                radix: 10,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn turns_binary_to_integer() {
        let s = Value::test_string("0b101");
        let actual = action(
            &s,
            &Arguments {
                radix: 10,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );
        assert_eq!(actual, Value::test_int(5));
    }

    #[test]
    fn turns_hex_to_integer() {
        let s = Value::test_string("0xFF");
        let actual = action(
            &s,
            &Arguments {
                radix: 16,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );
        assert_eq!(actual, Value::test_int(255));
    }

    #[test]
    fn communicates_parsing_error_given_an_invalid_integerlike_string() {
        let integer_str = Value::test_string("36anra");

        let actual = action(
            &integer_str,
            &Arguments {
                radix: 10,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );

        assert_eq!(actual.get_type(), Error)
    }

    #[rstest]
    #[case("2262-04-11T23:47:16.854775807+00:00", i64::MAX)]
    #[case("2262-04-11T23:47:16+00:00", 9_223_372_036_000_000_000)]
    #[case("1970-01-01T00:00:00+00:00", 0)]
    #[case("1677-09-21T00:12:44+00:00", -9_223_372_036_000_000_000)]
    #[case("1677-09-21T00:12:43.145224192+00:00", i64::MIN)]
    fn datetime_to_int_values_that_work(#[case] dt_in: DateTime, #[case] int_expected: i64) {
        let s = Value::test_date(dt_in);
        let actual = action(
            &s,
            &Arguments {
                radix: 10,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );
        assert_eq!(actual, Value::test_int(int_expected));
    }

    #[rstest]
    #[case("2262-04-11T23:47:17+00:00")]
    #[case("2262-04-11T23:47:16.854775808+00:00")]
    #[case("1677-09-21T00:12:43.145224191+00:00")]
    #[case("1677-09-21T00:12:43+00:00")]
    fn datetime_to_int_values_that_fail(#[case] dt_in: DateTime) {
        let s = Value::test_date(dt_in);
        let actual = action(
            &s,
            &Arguments {
                radix: 10,
                cell_paths: None,
                signed: false,
                endian: Endian::Big,
            },
            Span::test_data(),
        );
        if let Value::Error { error, .. } = actual {
            if let ShellError::IncorrectValue { msg: e, .. } = *error {
                let err_expected = "DateTime out of range for timestamp";
                assert!(
                    e.contains(err_expected),
                    "{e:?} doesn't contain {err_expected}"
                );
            } else {
                panic!("Unexpected error variant {error:?}")
            }
        } else {
            panic!("Unexpected actual value {actual:?}")
        }
    }
}
