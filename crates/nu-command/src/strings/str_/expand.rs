use bracoxide::{ExpansionError, expand_with};
use nu_engine::command_prelude::*;
use nu_protocol::Purity;
use nu_protocol::{Signals, shell_error::generic::GenericError};

#[derive(Clone)]
pub struct StrExpand;

impl Command for StrExpand {
    fn name(&self) -> &str {
        "str expand"
    }

    fn description(&self) -> &str {
        "Generates all possible combinations defined in brace expansion syntax."
    }

    fn extra_description(&self) -> &str {
        "This syntax may seem familiar with `glob {A,B}.C`. The difference is glob relies on filesystem, but str expand is not. Inside braces, we put variants. Then basically we're creating all possible outcomes."
    }

    fn signature(&self) -> Signature {
        Signature::build("str expand")
            .purity(Purity::Const)
            .input_output_types(vec![
                (Type::String, Type::List(Box::new(Type::String))),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::List(Box::new(Type::String)))),
                ),
            ])
            .switch(
                "path",
                "Replaces all backslashes with double backslashes, useful for Path.",
                None,
            )
            .allow_variants_without_examples(true)
            .category(Category::Strings)
    }

    fn examples(&self) -> Vec<nu_protocol::Example<'_>> {
        vec![
            Example {
                description: "Define a range inside braces to produce a list of string.",
                example: "\"{3..5}\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("3"),
                        Value::test_string("4"),
                        Value::test_string("5"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Ignore the next character after the backslash ('\\').",
                example: "'A{B\\,,C}' | str expand",
                result: Some(Value::list(
                    vec![Value::test_string("AB,"), Value::test_string("AC")],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Commas that are not inside any braces need to be skipped.",
                example: "'Welcome\\, {home,mon ami}!' | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("Welcome, home!"),
                        Value::test_string("Welcome, mon ami!"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Use double backslashes to add a backslash.",
                example: "'A{B\\\\,C}' | str expand",
                result: Some(Value::list(
                    vec![Value::test_string("AB\\"), Value::test_string("AC")],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Export comma separated values inside braces (`{}`) to a string list.",
                example: "\"{apple,banana,cherry}\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("apple"),
                        Value::test_string("banana"),
                        Value::test_string("cherry"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "If the piped data is path, you may want to use --path flag, or else manually replace the backslashes with double backslashes.",
                example: "'C:\\{Users,Windows}' | str expand --path",
                result: Some(Value::list(
                    vec![
                        Value::test_string("C:\\Users"),
                        Value::test_string("C:\\Windows"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Brace expressions can be used one after another.",
                example: "\"A{b,c}D{e,f}G\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("AbDeG"),
                        Value::test_string("AbDfG"),
                        Value::test_string("AcDeG"),
                        Value::test_string("AcDfG"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Collection may include an empty item. It can be put at the start of the list.",
                example: "\"A{,B,C}\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("A"),
                        Value::test_string("AB"),
                        Value::test_string("AC"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Empty item can be at the end of the collection.",
                example: "\"A{B,C,}\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("AB"),
                        Value::test_string("AC"),
                        Value::test_string("A"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Empty item can be in the middle of the collection.",
                example: "\"A{B,,C}\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("AB"),
                        Value::test_string("A"),
                        Value::test_string("AC"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Also, it is possible to use one inside another. Here is a real-world example, that creates files.",
                example: "\"A{B{1,3},C{2,5}}D\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("AB1D"),
                        Value::test_string("AB3D"),
                        Value::test_string("AC2D"),
                        Value::test_string("AC5D"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Supports zero padding in numeric ranges.",
                example: "\"A{08..10}B{11..013}C\" | str expand",
                result: Some(Value::list(
                    vec![
                        Value::test_string("A08B011C"),
                        Value::test_string("A08B012C"),
                        Value::test_string("A08B013C"),
                        Value::test_string("A09B011C"),
                        Value::test_string("A09B012C"),
                        Value::test_string("A09B013C"),
                        Value::test_string("A10B011C"),
                        Value::test_string("A10B012C"),
                        Value::test_string("A10B013C"),
                    ],
                    Span::test_data(),
                )),
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let is_path = call.has_flag(engine_state, stack, "path")?;
        run(call, input, is_path, engine_state)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let is_path = call.has_flag_const(working_set, stack, "path")?;
        run(call, input, is_path, working_set.permanent())
    }
}

fn run(
    call: &Call,
    input: PipelineData,
    is_path: bool,
    engine_state: &EngineState,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    if let PipelineData::Empty = input {
        return Err(ShellError::PipelineEmpty { dst_span: span });
    }
    let signals = engine_state.signals().clone();
    input.map(
        move |v| {
            let value_span = v.span();
            let type_ = v.get_type();
            match v.coerce_into_string() {
                Ok(s) => {
                    let contents = if is_path { s.replace('\\', "\\\\") } else { s };
                    str_expand(&contents, span, value_span, &signals)
                }
                Err(_) => Value::error(
                    ShellError::OnlySupportsThisInputType {
                        exp_input_type: "string".into(),
                        wrong_type: type_.to_string(),
                        dst_span: span,
                        src_span: value_span,
                    },
                    span,
                ),
            }
        },
        engine_state.signals(),
    )
}

/// Expands the brace pattern `contents` into a list of strings. The expansion
/// stops with `ShellError::Interrupted` once `signals` is interrupted, since a
/// short pattern such as `{1..4000000000}` can make billions of strings.
fn str_expand(contents: &str, span: Span, value_span: Span, signals: &Signals) -> Value {
    use bracoxide::{
        parser::{ParsingError, parse},
        tokenizer::{TokenizationError, tokenize},
    };
    match tokenize(contents) {
        Ok(tokens) => {
            match parse(&tokens) {
                Ok(node) => {
                    match expand_with(&node, &mut || signals.interrupted()) {
                        Ok(possibilities) => {
                            Value::list(possibilities.into_iter().map(|e| Value::string(e, span)).collect(), span)
                        },
                        Err(e) => match e {
                            ExpansionError::Interrupted => {
                                Value::error(ShellError::Interrupted { span }, span)
                            }
                            ExpansionError::NumConversionFailed(s) => Value::error(
                                ShellError::Generic(
                                    GenericError::new(
                                        "Number Conversion Failed",
                                        format!("Number conversion failed at {s}."),
                                        value_span,
                                    )
                                    .with_help(format!("Range limits must be whole numbers from 0 to {}. Range format is `{{M..N}}`, where M and N are the starting and ending limits.", usize::MAX)),
                                ),
                                span,
                            ),
                            // `ExpansionError` is `#[non_exhaustive]`, so a later
                            // bracoxide may add errors that this match doesn't name.
                            other => Value::error(
                                ShellError::Generic(GenericError::new(
                                    "Expansion Failed",
                                    other.to_string(),
                                    value_span,
                                )),
                                span,
                            ),
                        },
                    }
                },
                Err(e) => Value::error(
                    match e {
                        ParsingError::NoTokens => ShellError::PipelineEmpty { dst_span: value_span },
                        ParsingError::OBraExpected(s) => ShellError::Generic(
                            GenericError::new(
                                "Opening Brace Expected",
                                format!("Opening brace is expected at {s}."),
                                value_span,
                            )
                            .with_help("In brace syntax, we use equal amount of opening (`{`) and closing (`}`). Please, take a look at the examples."),
                        ),
                        ParsingError::CBraExpected(s) => ShellError::Generic(
                            GenericError::new(
                                "Closing Brace Expected",
                                format!("Closing brace is expected at {s}."),
                                value_span,
                            )
                            .with_help("In brace syntax, we use equal amount of opening (`{`) and closing (`}`). Please, see the examples."),
                        ),
                        ParsingError::RangeStartLimitExpected(s) => ShellError::Generic(
                            GenericError::new(
                                "Range Start Expected",
                                format!("Range start limit is missing, expected at {s}."),
                                value_span,
                            )
                            .with_help("In brace syntax, Range is defined like `{X..Y}`, where X and Y are a number. X is the start, Y is the end. Please, inspect the examples for more information."),
                        ),
                        ParsingError::RangeEndLimitExpected(s) => ShellError::Generic(
                            GenericError::new(
                                "Range End Expected",
                                format!("Range end limit is missing, expected at {s}."),
                                value_span,
                            )
                            .with_help("In brace syntax, Range is defined like `{X..Y}`, where X and Y are a number. X is the start, Y is the end. Please see the examples, for more information."),
                        ),
                        ParsingError::ExpectedText(s) => ShellError::Generic(
                            GenericError::new(
                                "Expected Text",
                                format!("Expected text at {s}."),
                                value_span,
                            )
                            .with_help("Texts are only allowed before opening brace (`{`), after closing brace (`}`), or inside `{}`. Please take a look at the examples."),
                        ),
                        ParsingError::InvalidCommaUsage(s) => ShellError::Generic(
                            GenericError::new(
                                "Invalid Comma Usage",
                                format!("Found comma at {s}. Commas are only valid inside collection (`{{X,Y}}`)."),
                                value_span,
                            )
                            .with_help("To escape comma use backslash `\\,`."),
                        ),
                        ParsingError::RangeCantHaveText(s) => ShellError::Generic(
                            GenericError::new(
                                "Range Can not Have Text",
                                format!(
                                    "Expecting, brace, number, or range operator, but found text at {s}."
                                ),
                                value_span,
                            )
                            .with_help("Please use the format {M..N} for ranges in brace expansion, where M and N are numeric values representing the starting and ending limits of the sequence, respectively."),
                        ),
                        ParsingError::ExtraRangeOperator(s) => ShellError::Generic(
                            GenericError::new(
                                "Extra Range Operator",
                                format!("Found additional, range operator at {s}."),
                                value_span,
                            )
                            .with_help("Please, use the format `{M..N}` where M and N are numeric values representing the starting and ending limits of the range."),
                        ),
                        ParsingError::ExtraCBra(s) => ShellError::Generic(
                            GenericError::new(
                                "Extra Closing Brace",
                                format!("Used extra closing brace at {s}."),
                                value_span,
                            )
                            .with_help("To escape closing brace use backslash, e.g. `\\}`"),
                        ),
                        ParsingError::ExtraOBra(s) => ShellError::Generic(
                            GenericError::new(
                                "Extra Opening Brace",
                                format!("Used extra opening brace at {s}."),
                                value_span,
                            )
                            .with_help("To escape opening brace use backslash, e.g. `\\{`"),
                        ),
                        ParsingError::NothingInBraces(s) => ShellError::Generic(
                            GenericError::new(
                                "Nothing In Braces",
                                format!("Nothing found inside braces at {s}."),
                                value_span,
                            )
                            .with_help("Please provide valid content within the braces. Additionally, you can safely remove it, not needed."),
                        ),
                    }
                ,
                span,
                )
            }
        },
        Err(e) => match e {
            TokenizationError::EmptyContent => Value::error(
                ShellError::PipelineEmpty { dst_span: value_span },
                value_span,
            ),
            TokenizationError::FormatNotSupported => Value::error(
                ShellError::Generic(
                    GenericError::new(
                        "Format Not Supported",
                        "Usage of only `{` or `}`. Brace Expansion syntax, needs to have equal amount of opening (`{`) and closing (`}`)",
                        value_span,
                    )
                    .with_help("In brace expansion syntax, it is important to have an equal number of opening (`{`) and closing (`}`) braces. Please ensure that you provide a balanced pair of braces in your brace expansion pattern."),
                ),
                value_span,
            ),
            TokenizationError::NoBraces => Value::error(
                ShellError::Generic(
                    GenericError::new(
                        "No Braces",
                        "At least one `{}` brace expansion expected.",
                        value_span,
                    )
                    .with_help("Please, examine the examples."),
                ),
                value_span,
            )
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};

    #[test]
    fn test_zero_padding_actual_zero() {
        assert_eq!(
            str_expand(
                "{0..10}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("0"), Span::test_data(),),
                    Value::string(String::from("1"), Span::test_data(),),
                    Value::string(String::from("2"), Span::test_data(),),
                    Value::string(String::from("3"), Span::test_data(),),
                    Value::string(String::from("4"), Span::test_data(),),
                    Value::string(String::from("5"), Span::test_data(),),
                    Value::string(String::from("6"), Span::test_data(),),
                    Value::string(String::from("7"), Span::test_data(),),
                    Value::string(String::from("8"), Span::test_data(),),
                    Value::string(String::from("9"), Span::test_data(),),
                    Value::string(String::from("10"), Span::test_data(),),
                ],
                Span::test_data(),
            )
        );
        assert_eq!(
            str_expand(
                "{00..10}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("00"), Span::test_data(),),
                    Value::string(String::from("01"), Span::test_data(),),
                    Value::string(String::from("02"), Span::test_data(),),
                    Value::string(String::from("03"), Span::test_data(),),
                    Value::string(String::from("04"), Span::test_data(),),
                    Value::string(String::from("05"), Span::test_data(),),
                    Value::string(String::from("06"), Span::test_data(),),
                    Value::string(String::from("07"), Span::test_data(),),
                    Value::string(String::from("08"), Span::test_data(),),
                    Value::string(String::from("09"), Span::test_data(),),
                    Value::string(String::from("10"), Span::test_data(),),
                ],
                Span::test_data(),
            )
        );
    }

    #[test]
    fn test_double_dots_outside_curly() {
        assert_eq!(
            str_expand(
                "..{a,b}..",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("..a.."), Span::test_data(),),
                    Value::string(String::from("..b.."), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
    }

    #[test]
    fn test_outer_single_item() {
        assert_eq!(
            str_expand(
                "{W{x,y}}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("Wx"), Span::test_data(),),
                    Value::string(String::from("Wy"), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
    }

    #[test]
    fn dots() {
        assert_eq!(
            str_expand(
                "{a.b.c,d}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("a.b.c"), Span::test_data(),),
                    Value::string(String::from("d"), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
        assert_eq!(
            str_expand(
                "{1.2.3,a}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("1.2.3"), Span::test_data(),),
                    Value::string(String::from("a"), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
        assert_eq!(
            str_expand(
                "{a-1.2,b}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("a-1.2"), Span::test_data(),),
                    Value::string(String::from("b"), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
    }

    #[test]
    fn test_numbers_proceeding_escape_char_not_ignored() {
        assert_eq!(
            str_expand(
                "1\\\\{a,b}",
                Span::test_data(),
                Span::test_data(),
                &Signals::empty()
            ),
            Value::list(
                vec![
                    Value::string(String::from("1\\a"), Span::test_data(),),
                    Value::string(String::from("1\\b"), Span::test_data(),)
                ],
                Span::test_data(),
            )
        );
    }

    /// An interrupt stops the expansion, even of a pattern that would finish at once.
    #[test]
    fn interrupted_expansion_is_an_error() {
        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let value = str_expand("{1..3}", Span::test_data(), Span::test_data(), &signals);
        assert!(
            matches!(&value, Value::Error { error, .. } if matches!(**error, ShellError::Interrupted { .. })),
            "expected an interrupted error, got {value:?}"
        );
    }

    /// A range limit too large for a `usize` is a "Number Conversion Failed" error.
    #[test]
    fn overflowing_range_is_an_error() {
        let value = str_expand(
            "{1..99999999999999999999999}",
            Span::test_data(),
            Span::test_data(),
            &Signals::empty(),
        );
        assert!(
            matches!(&value, Value::Error { error, .. } if matches!(&**error, ShellError::Generic(e) if e.error == "Number Conversion Failed")),
            "expected a number conversion error, got {value:?}"
        );
    }

    /// A range with no end limit names the end, not the start.
    #[test]
    fn missing_range_end_is_an_error() {
        let value = str_expand(
            "{1..}",
            Span::test_data(),
            Span::test_data(),
            &Signals::empty(),
        );
        assert!(
            matches!(&value, Value::Error { error, .. } if matches!(&**error, ShellError::Generic(e) if e.error == "Range End Expected")),
            "expected a range end error, got {value:?}"
        );
    }

    /// `expand_with` checks `should_stop` while it counts through a range and
    /// while it joins the parts of a brace expansion, so neither runs to the end.
    #[test]
    fn expand_with_stops_while_expanding() {
        use bracoxide::{parser::parse, tokenizer::tokenize};

        let range = bracoxide::parser::Node::Range {
            from: Arc::new("1".into()),
            to: Arc::new("100000".into()),
            start: 0,
            end: 0,
        };
        // The two ranges and the inner join take 3,000 checks; the outer join
        // would then make a million strings.
        let joined = parse(&tokenize("{1..1000}{1..1000}").expect("pattern tokenizes"))
            .expect("pattern parses");
        for node in [range, joined] {
            let mut checks = 0;
            let expanded = expand_with(&node, &mut || {
                checks += 1;
                checks > 5000
            });
            assert_eq!(expanded, Err(ExpansionError::Interrupted), "{node:?}");
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrExpand)
    }
}
