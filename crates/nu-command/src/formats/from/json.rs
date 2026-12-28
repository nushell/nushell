use std::io::{BufRead, Cursor};

use serde::de::DeserializeSeed;

use nu_engine::command_prelude::*;
use nu_json::{LargeIntegers, NuValueSeed};
use nu_protocol::{
    DEFAULT_ERROR_CONTEXT, ListStream, Signals,
    engine::named_flags::call_has_flag,
    shell_error::{bridge::ShellErrorBridge, generic::GenericError},
    truncated_source_window,
};

#[derive(Clone)]
pub struct FromJson;

impl Command for FromJson {
    fn name(&self) -> &str {
        "from json"
    }

    fn description(&self) -> &str {
        "Convert JSON text into structured data."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("from json")
            .input_output_types(vec![(Type::String, Type::Any)])
            .switch("objects", "Treat each line as a separate value.", Some('o'))
            .switch(
                "strict",
                "Follow the json specification exactly.",
                Some('s'),
            )
            .switch(
                "large-ints-as-strings",
                "Read integers that don't fit in an `int` as strings, with all digits.",
                Some('l'),
            )
            .category(Category::Formats)
    }

    fn extra_description(&self) -> &str {
        "An integer outside the 64-bit range of `int` becomes a float if that doesn't change it, and an
error otherwise. With `--large-ints-as-strings`, every such integer becomes a string with all digits."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: r#"'{ "a": 1 }' | from json"#,
                description: "Converts json formatted string to table.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(1),
                })),
            },
            Example {
                example: r#"'{ "a": 1, "b": [1, 2] }' | from json"#,
                description: "Converts json formatted string to table.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(1),
                    "b" => Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
                })),
            },
            Example {
                example: r#"'{ "a": 1, "b": 2 }' | from json -s"#,
                description: "Parse json strictly which will error on comments and trailing commas.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(1),
                    "b" => Value::test_int(2),
                })),
            },
            Example {
                example: r#"'{ "id": 18446744073709551615 }' | from json --large-ints-as-strings"#,
                description: "Keep all digits of an integer that is too large for `int`.",
                result: Some(Value::test_record(record! {
                    "id" => Value::test_string("18446744073709551615"),
                })),
            },
            Example {
                example: r#"'{ "a": 1 }
{ "b": 2 }' | from json --objects"#,
                description: "Parse a stream of line-delimited JSON values.",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {"a" => Value::test_int(1)}),
                    Value::test_record(record! {"b" => Value::test_int(2)}),
                ])),
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;

        let strict = call_has_flag(call, stack, self, "strict")?;
        let large_ints = match call_has_flag(call, stack, self, "large-ints-as-strings")? {
            true => LargeIntegers::String,
            false => LargeIntegers::Error,
        };
        let metadata = input.take_metadata().map(|md| md.with_content_type(None));

        // TODO: turn this into a structured underline of the nu_json error
        if call_has_flag(call, stack, self, "objects")? {
            // Return a stream of JSON values, one for each non-empty line
            match input {
                PipelineData::Value(Value::String { val, .. }, ..) => {
                    Ok(PipelineData::list_stream(
                        read_json_lines(
                            Cursor::new(val),
                            span,
                            strict,
                            large_ints,
                            engine_state.signals().clone(),
                        ),
                        metadata,
                    ))
                }
                PipelineData::ByteStream(stream, ..)
                    if stream.type_() != ByteStreamType::Binary =>
                {
                    if let Some(reader) = stream.reader() {
                        Ok(PipelineData::list_stream(
                            read_json_lines(
                                reader,
                                span,
                                strict,
                                large_ints,
                                engine_state.signals().clone(),
                            ),
                            metadata,
                        ))
                    } else {
                        Ok(PipelineData::empty())
                    }
                }
                _ => Err(ShellError::OnlySupportsThisInputType {
                    exp_input_type: "string".into(),
                    wrong_type: input.get_type().to_string(),
                    dst_span: call.head,
                    src_span: input.span().unwrap_or(call.head),
                }),
            }
        } else {
            // Return a single JSON value
            let (string_input, span, ..) = input.collect_string_strict(span)?;

            if string_input
                .strip_prefix('\u{feff}')
                .unwrap_or(&string_input)
                .is_empty()
            {
                return Ok(Value::nothing(span).into_pipeline_data_with_metadata(metadata));
            }

            Ok(str_to_value(
                &string_input,
                span,
                strict,
                large_ints,
                engine_state.signals(),
            )?
            .into_pipeline_data_with_metadata(metadata))
        }
    }
}

/// Create a stream of values from a reader that produces line-delimited JSON
fn read_json_lines(
    input: impl BufRead + Send + 'static,
    span: Span,
    strict: bool,
    large_ints: LargeIntegers,
    signals: Signals,
) -> ListStream {
    let iter_signals = signals.clone();
    let iter = input
        .lines()
        .filter(|line| {
            line.as_ref().is_ok_and(|line| {
                !line
                    .strip_prefix('\u{feff}')
                    .unwrap_or(line)
                    .trim()
                    .is_empty()
            }) || line.is_err()
        })
        .map(move |line| {
            let line = line.map_err(|err| ShellErrorBridge::unpack(err, span))?;
            str_to_value(&line, span, strict, large_ints, &iter_signals)
        })
        .map(move |result| result.unwrap_or_else(|err| Value::error(err, span)));

    ListStream::new(iter, span, signals)
}

pub fn try_str_to_value(
    input: &str,
    span: Span,
    strict: bool,
    signals: &Signals,
) -> Result<Value, ShellError> {
    str_to_value(input, span, strict, LargeIntegers::default(), signals)
}

fn str_to_value(
    input: &str,
    span: Span,
    strict: bool,
    large_integers: LargeIntegers,
    signals: &Signals,
) -> Result<Value, ShellError> {
    // Windows editors and PowerShell's `Out-File` write a UTF-8 BOM, which RFC 8259 lets a
    // parser ignore. Strip exactly one leading one: `U+FEFF` anywhere else is content.
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    // Both parsers build nushell values directly, with no JSON value tree in between.
    let seed = NuValueSeed {
        span,
        large_integers,
    };
    if strict {
        let value = try_str_to_value_impl(
            input,
            span,
            signals,
            |s| {
                let mut de = serde_json::Deserializer::from_str(s);
                let value = seed.deserialize(&mut de)?;
                de.end().map(|()| value)
            },
            |err| err.is_syntax().then_some((err.line(), err.column())),
        )?;
        // `serde_json` turns large integers into floats and doesn't pass on the digits. Every
        // JSON text is also valid for `nu_json`, so read it again with that.
        if !has_large_float(&value) {
            return Ok(value);
        }
    }
    try_str_to_value_impl(
        input,
        span,
        signals,
        |s| seed.read(s),
        |err| match err {
            nu_json::Error::Syntax(_, row, col) => Some((*row, *col)),
            _ => None,
        },
    )
}

/// Whether there is a float outside the range of `int` anywhere in `value`.
fn has_large_float(value: &Value) -> bool {
    match value {
        Value::Float { val, .. } => val.abs() >= i64::MAX as f64,
        Value::List { vals, .. } => vals.iter().any(has_large_float),
        Value::Record { val, .. } => val.values().any(has_large_float),
        _ => false,
    }
}

#[inline]
fn try_str_to_value_impl<E: std::error::Error>(
    input: &str,
    span: Span,
    signals: &Signals,
    parser: impl Fn(&str) -> Result<Value, E>,
    on_syntax_err: impl Fn(&E) -> Option<(usize, usize)>,
) -> Result<Value, ShellError> {
    match parser(input) {
        Ok(value) => Ok(value),
        Err(err) => match on_syntax_err(&err) {
            Some((row, col)) => {
                let label = err.to_string();
                let byte_span = Span::try_from_row_column(row, col, input, &span, signals)?;
                let (src, label_span) =
                    truncated_source_window(input, byte_span, DEFAULT_ERROR_CONTEXT);
                Err(ShellError::Generic(
                    GenericError::new(
                        "Error while parsing JSON text",
                        "error parsing JSON text",
                        span,
                    )
                    .with_inner([ShellError::OutsideSpannedLabeledError {
                        src,
                        error: "Error while parsing JSON text".into(),
                        msg: label,
                        span: label_span,
                    }]),
                ))
            }
            None => Err(ShellError::CantConvert {
                to_type: format!("structured json data ({err})"),
                from_type: "string".into(),
                span,
                help: None,
            }),
        },
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromJson)
    }

    #[test]
    fn json_error_source_is_bounded() {
        // Build a large string (~100KB) with an error near the end
        let mut valid_part = String::new();
        valid_part.push('[');
        for i in 0..2000 {
            use std::fmt::Write;
            write!(&mut valid_part, r#""line {i}","#).unwrap();
        }
        // Malformed at the end
        valid_part.push_str("broken]"); // no closing quote

        let signals = Signals::empty();
        let result = try_str_to_value(&valid_part, Span::test_data(), true, &signals);
        assert!(result.is_err(), "should fail to parse");

        let err = result.unwrap_err();
        match &err {
            ShellError::Generic(GenericError { inner, .. }) => {
                let inner_err = inner.first().expect("should have inner error");
                match inner_err {
                    ShellError::OutsideSpannedLabeledError { src, .. } => {
                        // src should be bounded well under the 100KB input
                        assert!(
                            src.len() < 20_000,
                            "error source should be bounded, got {} bytes",
                            src.len()
                        );
                    }
                    other => panic!("expected OutsideSpannedLabeledError, got {other:?}"),
                }
            }
            other => panic!("expected Generic error, got {other:?}"),
        }
    }

    #[test]
    fn json_error_source_not_entire_file() {
        // With a ~50KB input, the error src should be far smaller
        let mut input = String::with_capacity(50_000);
        input.push('[');
        input.push_str(&"0,".repeat(10_000));
        input.push_str(":]"); // syntax error: `:]` instead of `]`

        let signals = Signals::empty();
        let result = try_str_to_value(&input, Span::test_data(), true, &signals);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match &err {
            ShellError::Generic(GenericError { inner, .. }) => {
                let inner_err = inner.first().expect("should have inner error");
                match inner_err {
                    ShellError::OutsideSpannedLabeledError { src, .. } => {
                        // src should be a window around the error, not the whole 50KB
                        assert!(
                            src.len() < 20_000,
                            "error source should be bounded, got {} bytes",
                            src.len()
                        );
                    }
                    other => panic!("expected OutsideSpannedLabeledError, got {other:?}"),
                }
            }
            other => panic!("expected Generic error, got {other:?}"),
        }
    }

    #[test]
    fn json_parse_strips_one_leading_bom() {
        let signals = Signals::empty();
        for strict in [false, true] {
            for input in ["\u{feff}{\"a\": 1}", "\u{feff}[1, 2]", "\u{feff}1"] {
                let with_bom = try_str_to_value(input, Span::test_data(), strict, &signals);
                let without_bom = try_str_to_value(
                    input.trim_start_matches('\u{feff}'),
                    Span::test_data(),
                    strict,
                    &signals,
                );
                assert_eq!(
                    with_bom.expect("a leading bom should be stripped"),
                    without_bom.expect("should parse"),
                    "strict: {strict}, input: {input:?}"
                );
            }
        }
    }

    #[test]
    fn json_parse_keeps_inner_bom() {
        let signals = Signals::empty();
        for strict in [false, true] {
            let value = try_str_to_value("[\"\u{feff}\"]", Span::test_data(), strict, &signals)
                .expect("should parse");
            assert_eq!(
                value,
                Value::test_list(vec![Value::test_string("\u{feff}")])
            );
        }
    }

    #[test]
    fn json_parse_strips_only_one_bom() {
        let signals = Signals::empty();
        for strict in [false, true] {
            let result = try_str_to_value("\u{feff}\u{feff}1", Span::test_data(), strict, &signals);
            assert_ne!(result.ok(), Some(Value::test_int(1)), "strict: {strict}");
        }
    }

    #[test]
    fn json_lines_skip_bom_only_line() {
        let input = std::io::Cursor::new("\u{feff}\n{\"a\": 1}\n".as_bytes().to_vec());
        let values: Vec<Value> = read_json_lines(
            input,
            Span::test_data(),
            false,
            LargeIntegers::Error,
            Signals::empty(),
        )
        .into_iter()
        .collect();
        assert_eq!(
            values,
            vec![Value::test_record(record! { "a" => Value::test_int(1) })]
        );
    }

    #[test]
    fn json_lines_strip_bom_on_first_record() {
        let input = std::io::Cursor::new("\u{feff}{\"a\": 1}\n{\"a\": 2}\n".as_bytes().to_vec());
        let values: Vec<Value> = read_json_lines(
            input,
            Span::test_data(),
            true,
            LargeIntegers::Error,
            Signals::empty(),
        )
        .into_iter()
        .collect();
        assert_eq!(
            values,
            vec![
                Value::test_record(record! { "a" => Value::test_int(1) }),
                Value::test_record(record! { "a" => Value::test_int(2) }),
            ]
        );
    }

    #[test]
    fn json_parse_success_not_affected() {
        let input = r#"{"a": 1, "b": [2, 3]}"#;
        let signals = Signals::empty();
        let result = try_str_to_value(input, Span::test_data(), true, &signals);
        assert!(result.is_ok(), "valid JSON should still parse");
    }
}
