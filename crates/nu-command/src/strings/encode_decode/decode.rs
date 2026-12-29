use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use oem_cp::decode_string_complete_table;
use std::sync::LazyLock;

// All supported "Complete" OEM code pages (commented-out code pages are "Incomplete",
// stored as Option<char> rather than &[char; 128]). Kept sorted by code page number.
const OEM_CODE_PAGES: &[(usize, &str, &[char; 128])] = &[
    (437, "437", &oem_cp::code_table::DECODING_TABLE_CP437),
    // (720, "720", &oem_cp::code_table::DECODING_TABLE_CP720),
    (737, "737", &oem_cp::code_table::DECODING_TABLE_CP737),
    (775, "775", &oem_cp::code_table::DECODING_TABLE_CP775),
    (850, "850", &oem_cp::code_table::DECODING_TABLE_CP850),
    (852, "852", &oem_cp::code_table::DECODING_TABLE_CP852),
    (855, "855", &oem_cp::code_table::DECODING_TABLE_CP855),
    // (857, "857", &oem_cp::code_table::DECODING_TABLE_CP857),
    (858, "858", &oem_cp::code_table::DECODING_TABLE_CP858),
    (860, "860", &oem_cp::code_table::DECODING_TABLE_CP860),
    (861, "861", &oem_cp::code_table::DECODING_TABLE_CP861),
    (862, "862", &oem_cp::code_table::DECODING_TABLE_CP862),
    (863, "863", &oem_cp::code_table::DECODING_TABLE_CP863),
    // (864, "864", &oem_cp::code_table::DECODING_TABLE_CP864),
    (865, "865", &oem_cp::code_table::DECODING_TABLE_CP865),
    (866, "866", &oem_cp::code_table::DECODING_TABLE_CP866),
    // (869, "869", &oem_cp::code_table::DECODING_TABLE_CP869),
    // (874, "874", &oem_cp::code_table::DECODING_TABLE_CP874),
];

/// Encoding names completed for `decode`: canonical `encoding_rs` names, bare `utf-16`
/// (decoded as UTF-16LE unless a BOM says otherwise), and supported numeric OEM code pages.
static DECODE_ENCODINGS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut encodings =
        Vec::with_capacity(super::encoding::ENCODE_ENCODINGS.len() + 1 + OEM_CODE_PAGES.len());
    encodings.extend_from_slice(super::encoding::ENCODE_ENCODINGS);
    encodings.push("utf-16");
    encodings.extend(OEM_CODE_PAGES.iter().map(|&(_, name, _)| name));
    encodings.sort_unstable();
    encodings
});

#[derive(Clone)]
pub struct Decode;

impl Command for Decode {
    fn name(&self) -> &str {
        "decode"
    }

    fn description(&self) -> &str {
        "Decode bytes into a string."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["text", "encoding", "decoding"]
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("decode")
            .input_output_types(vec![(Type::Binary, Type::String)])
            .param(
                PositionalArg::new("encoding", SyntaxShape::String)
                    .desc("The text encoding to use.")
                    .completion(Completion::new_list(&DECODE_ENCODINGS))
                    .optional(),
            )
            .category(Category::Strings)
    }

    fn extra_description(&self) -> &str {
        "Multiple encodings are supported; here are a few:
big5, euc-jp, euc-kr, gbk, iso-8859-1, utf-16, cp1252, latin5

For a more complete list of encodings please refer to the encoding_rs
documentation link at https://docs.rs/encoding_rs/latest/encoding_rs/#statics"
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Decode the output of an external command",
                example: "^cat myfile.q | decode utf-8",
                result: None,
            },
            Example {
                description: "Decode an UTF-16 string into nushell UTF-8 string",
                example: "0x[00 53 00 6F 00 6D 00 65 00 20 00 44 00 61 00 74 00 61] | decode utf-16be",
                result: Some(Value::string("Some Data".to_owned(), Span::test_data())),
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
        let encoding: Option<Spanned<String>> = call.opt(engine_state, stack, 0)?;
        run(call, input, encoding)
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let encoding: Option<Spanned<String>> = call.opt_const(stack, 0)?;
        run(call, input, encoding)
    }
}

fn run(
    call: &Call,
    input: PipelineData,
    encoding: Option<Spanned<String>>,
) -> Result<PipelineData, ShellError> {
    let head = call.head;

    match input {
        PipelineData::ByteStream(stream, ..) => {
            let span = stream.span();
            let bytes = stream.into_bytes()?;
            match encoding {
                Some(encoding_name) => detect_and_decode(encoding_name, head, bytes),
                None => super::encoding::detect_encoding_name(head, span, &bytes)
                    .map(|encoding| encoding.decode(&bytes).0.into_owned())
                    .map(|s| Value::string(s, head)),
            }
            .map(|val| val.into_pipeline_data())
        }
        PipelineData::Value(v, ..) => {
            let input_span = v.span();
            match v {
                Value::Binary { val: bytes, .. } => match encoding {
                    Some(encoding_name) => {
                        detect_and_decode(encoding_name, head, bytes.into_owned())
                    }
                    None => super::encoding::detect_encoding_name(head, input_span, &bytes)
                        .map(|encoding| encoding.decode(&bytes).0.into_owned())
                        .map(|s| Value::string(s, head)),
                }
                .map(|val| val.into_pipeline_data()),
                Value::Error { error, .. } => Err(*error),
                _ => Err(ShellError::OnlySupportsThisInputType {
                    exp_input_type: "binary".into(),
                    wrong_type: v.get_type().to_string(),
                    dst_span: head,
                    src_span: v.span(),
                }),
            }
        }
        // This should be more precise, but due to difficulties in getting spans
        // from PipelineData::ListData, this is as it is.
        _ => Err(ShellError::UnsupportedInput {
            msg: "non-binary input".into(),
            input: "value originates from here".into(),
            msg_span: head,
            input_span: input.span().unwrap_or(head),
        }),
    }
}

// Since we have two different decoding mechanisms, we allow oem_cp to be
// specified by only a number like `open file | decode 850`. If this decode
// parameter parses as a usize then we assume it was intentional and use oem_cp
// crate. Otherwise, if it doesn't parse as a usize, we assume it was a string
// and use the encoding_rs crate to try and decode it.
fn detect_and_decode(
    encoding_name: Spanned<String>,
    head: Span,
    bytes: Vec<u8>,
) -> Result<Value, ShellError> {
    let Ok(page) = encoding_name.item.parse::<usize>() else {
        return super::encoding::decode(head, encoding_name, &bytes);
    };
    let Some(&(_, _, table)) = OEM_CODE_PAGES.iter().find(|&&(cp, _, _)| cp == page) else {
        let pages: Vec<_> = OEM_CODE_PAGES.iter().map(|&(_, name, _)| name).collect();
        return Err(ShellError::Generic(
            GenericError::new(
                format!("{page} is not a supported OEM code page"),
                "unsupported code page",
                encoding_name.span,
            )
            .with_help(format!(
                "supported OEM code pages: {}; other encodings go by name, like cp1252",
                pages.join(", ")
            )),
        ));
    };
    Ok(Value::string(
        decode_string_complete_table(&bytes, table),
        head,
    ))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Decode)
    }

    #[test]
    fn unsupported_numeric_code_page_does_not_panic() {
        let name = Spanned {
            item: "1252".into(),
            span: Span::test_data(),
        };
        assert!(detect_and_decode(name, Span::test_data(), vec![0x61]).is_err());
    }

    #[test]
    fn supported_numeric_code_page_still_decodes() {
        let name = Spanned {
            item: "850".into(),
            span: Span::test_data(),
        };
        assert_eq!(
            detect_and_decode(name, Span::test_data(), vec![0x61]).unwrap(),
            Value::test_string("a")
        );
    }

    #[test]
    fn all_decode_completion_encodings_are_accepted() {
        let span = Span::test_data();
        let mut seen = std::collections::HashSet::new();

        for &(cp, name, _) in OEM_CODE_PAGES {
            assert_eq!(name, cp.to_string());
        }

        for &name in DECODE_ENCODINGS.iter() {
            assert!(seen.insert(name), "duplicate encoding completion: {name}");
            let encoding = Spanned {
                item: name.to_owned(),
                span,
            };
            detect_and_decode(encoding, span, vec![0x61, 0x00])
                .unwrap_or_else(|err| panic!("decode failed for {name}: {err}"));
        }
    }
}
