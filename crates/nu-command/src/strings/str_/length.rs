use super::{GraphemeCounter, Utf8StreamOutcome, stream_utf8_chunks};
use crate::{grapheme_flags, grapheme_flags_const};
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, PipelineMetadata, Signals};

use unicode_segmentation::UnicodeSegmentation;

struct Arguments {
    cell_paths: Option<Vec<CellPath>>,
    graphemes: bool,
    chars: bool,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct StrLength;

impl Command for StrLength {
    fn name(&self) -> &str {
        "str length"
    }

    fn signature(&self) -> Signature {
        Signature::build("str length")
            .input_output_types(vec![
                (Type::String, Type::Int),
                (Type::List(Box::new(Type::String)), Type::List(Box::new(Type::Int))),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .switch(
                "grapheme-clusters",
                "Count length in grapheme clusters (all visible chars have length 1).",
                Some('g'),
            )
            .switch(
                "utf-8-bytes",
                "Count length in UTF-8 bytes (default; all non-ASCII chars have length 2+).",
                Some('b'),
            )
            .switch(
                "chars",
                "Count length in chars.",
                Some('c'),
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, replace strings at the given cell paths with their length.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Output the length of any strings in the pipeline."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["size", "count"]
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
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 0)?;
        let chars = call.has_flag(engine_state, stack, "chars")?;
        run(
            cell_paths,
            engine_state,
            call,
            input,
            grapheme_flags(engine_state, stack, call)?,
            chars,
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 0)?;
        let chars = call.has_flag_const(working_set, stack, "chars")?;
        run(
            cell_paths,
            working_set.permanent(),
            call,
            input,
            grapheme_flags_const(working_set, stack, call)?,
            chars,
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Return the lengths of a string in bytes.",
                example: "'hello' | str length",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Count length of a string in grapheme clusters.",
                example: "'🇯🇵ほげ ふが ぴよ' | str length  --grapheme-clusters",
                result: Some(Value::test_int(9)),
            },
            Example {
                description: "Return the lengths of multiple strings in bytes.",
                example: "['hi' 'there'] | str length",
                result: Some(Value::list(
                    vec![Value::test_int(2), Value::test_int(5)],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Return the lengths of a string in chars.",
                example: "'hällo' | str length --chars",
                result: Some(Value::test_int(5)),
            },
        ]
    }
}

fn run(
    cell_paths: Vec<CellPath>,
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
    graphemes: bool,
    chars: bool,
) -> Result<PipelineData, ShellError> {
    if cell_paths.is_empty()
        && let PipelineData::ByteStream(stream, metadata) = input
    {
        return stream_str_len(
            stream,
            metadata,
            call.head,
            engine_state.signals(),
            graphemes,
            chars,
        );
    }

    let args = Arguments {
        cell_paths: (!cell_paths.is_empty()).then_some(cell_paths),
        graphemes,
        chars,
    };
    operate(action, args, input, call.head, engine_state.signals())
}

fn overflow_err(span: Span) -> ShellError {
    ShellError::OperatorOverflow {
        msg: "string stream length exceeds maximum int value".into(),
        span,
        help: None,
    }
}

fn binary_type_error(
    head: Span,
    src_span: Span,
    metadata: Option<PipelineMetadata>,
) -> PipelineData {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "string".into(),
            wrong_type: "binary".into(),
            dst_span: head,
            src_span,
        },
        head,
    )
    .into_pipeline_data_with_metadata(metadata)
}

/// Count string length in bytes, chars, or grapheme clusters by streaming a [`ByteStream`],
/// preserving legacy `PipelineData::map` + `ByteStream::into_value()` error precedence,
/// diagnostics, metadata, and O(1) memory bounds.
fn stream_str_len(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    head: Span,
    signals: &Signals,
    graphemes: bool,
    chars: bool,
) -> Result<PipelineData, ShellError> {
    let stream_span = stream.span();

    let (outcome, total) = if graphemes {
        let mut counter = GraphemeCounter::new();
        let outcome =
            stream_utf8_chunks(stream, signals, false, |chunk| counter.push(chunk, head))?;
        (outcome, counter.count())
    } else if chars {
        let mut total: u64 = 0;
        let outcome = stream_utf8_chunks(stream, signals, false, |chunk| {
            total = total
                .checked_add(chunk.chars().count() as u64)
                .ok_or_else(|| overflow_err(head))?;
            Ok(())
        })?;
        (outcome, total)
    } else {
        let mut total: u64 = 0;
        let outcome = stream_utf8_chunks(stream, signals, false, |chunk| {
            total = total
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| overflow_err(head))?;
            Ok(())
        })?;
        (outcome, total)
    };

    match outcome {
        Utf8StreamOutcome::Valid => {
            let len = i64::try_from(total).map_err(|_| overflow_err(head))?;
            Ok(Value::int(len, head).into_pipeline_data_with_metadata(metadata))
        }
        Utf8StreamOutcome::TypeMismatchBinary => Ok(binary_type_error(head, stream_span, metadata)),
        Utf8StreamOutcome::InvalidTaggedString(failure) => {
            Err(failure.into_shell_error(stream_span))
        }
        Utf8StreamOutcome::ConsumerError(err) => Err(err),
    }
}

fn action(input: &Value, arg: &Arguments, head: Span) -> Value {
    match input {
        Value::String { val, .. } => Value::int(
            if arg.graphemes {
                val.graphemes(true).count()
            } else if arg.chars {
                val.chars().count()
            } else {
                val.len()
            } as i64,
            head,
        ),
        Value::Error { .. } => input.clone(),
        _ => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "string".into(),
                wrong_type: input.get_type().to_string(),
                dst_span: head,
                src_span: input.span(),
            },
            head,
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::strings::str_::stream_utf8_reader;
    use nu_protocol::{ByteStreamType, DataSource};
    use std::io::{self, Read};

    struct ChunkedReader<'a> {
        data: &'a [u8],
        chunk_size: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.data.is_empty() {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk_size).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    #[test]
    fn use_utf8_bytes() {
        let word = Value::string(String::from("🇯🇵ほげ ふが ぴよ"), Span::test_data());

        let options = Arguments {
            cell_paths: None,
            graphemes: false,
            chars: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(28));
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrLength)
    }

    #[test]
    fn streaming_grapheme_counter_matches_full_string_across_chunk_sizes() {
        let samples = [
            "",
            "hello",
            "a\r\nb\r\r\nc\n\u{0301}",
            "e\u{0301} Ame\u{0301}lie a\u{0301}\u{0302}",
            "🇯🇵ほげ ふが ぴよ",
            "👨‍👩‍👧‍👦👨‍👩‍👧‍👦 🏳️\u{200D}🌈 👋🏽",
            "🇯🇵🇺🇸🇫🇷🇷🇸🇮🇴",
            "🇯🇵🇯",
            "🇯🇵\u{0301}🇺🇸",
            "हिन्दी क्\u{200D}ष क\u{094D}\u{0903}ष क\u{094D}\u{200D}👨",
            "👨\u{094D}\u{200D}👨",
            "1\u{FE0F}\u{20E3}#\u{FE0F}\u{20E3}",
            "\u{1100}\u{1161}\u{11A8}\u{0600}a",
        ];

        for sample in samples {
            let expected = sample.graphemes(true).count() as u64;
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let mut reader = ChunkedReader {
                    data: sample.as_bytes(),
                    chunk_size,
                };
                let mut counter = GraphemeCounter::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| counter.push(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    counter.count(),
                    expected,
                    "grapheme mismatch for {sample:?} with chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn streaming_grapheme_counter_handles_giant_single_clusters_in_o1_memory() {
        let giant_combining = format!("a{}", "\u{0301}".repeat(100_000));
        let giant_indic = format!("क{}", "\u{094D}ष".repeat(25_000));
        let giant_zwj = format!("👨{}", "\u{200D}👩".repeat(25_000));

        for sample in [&giant_combining, &giant_indic, &giant_zwj] {
            let expected = sample.graphemes(true).count() as u64;
            assert_eq!(expected, 1);
            for chunk_size in [13, 4096] {
                let mut reader = ChunkedReader {
                    data: sample.as_bytes(),
                    chunk_size,
                };
                let mut counter = GraphemeCounter::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| counter.push(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(counter.count(), 1);
            }
        }
    }

    #[test]
    fn stream_str_len_handles_types_metadata_spans_and_errors() {
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("unicode.txt".into()),
            content_type: Some("text/plain".into()),
            ..Default::default()
        });

        // Binary stream returns Ok(Value::Error(OnlySupportsThisInputType { wrong_type: "binary" })) with metadata.
        let bin = ByteStream::read(
            io::Cursor::new(b"hello".to_vec()),
            src_span,
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let out =
            stream_str_len(bin, md.clone(), call_span, &Signals::empty(), false, false).unwrap();
        assert_eq!(out.metadata_ref(), md.as_ref());
        match out {
            PipelineData::Value(Value::Error { error, .. }, _) => {
                assert!(matches!(
                    *error,
                    ShellError::OnlySupportsThisInputType {
                        ref exp_input_type,
                        ref wrong_type,
                        dst_span,
                        src_span: s,
                    } if exp_input_type == "string"
                        && wrong_type == "binary"
                        && dst_span == call_span
                        && s == src_span
                ));
            }
            other => panic!("expected Value::Error, got {other:?}"),
        }

        // Valid String and Unknown streams preserve metadata and use call_span.
        for stream_type in [ByteStreamType::String, ByteStreamType::Unknown] {
            let data = "🇯🇵ほげ\r\n".as_bytes().to_vec();
            for (graphemes, chars, expected) in [
                (false, false, data.len() as i64),
                (false, true, "🇯🇵ほげ\r\n".chars().count() as i64),
                (true, false, "🇯🇵ほげ\r\n".graphemes(true).count() as i64),
            ] {
                let s = ByteStream::read(
                    io::Cursor::new(data.clone()),
                    src_span,
                    Signals::empty(),
                    stream_type,
                );
                let out = stream_str_len(
                    s,
                    md.clone(),
                    call_span,
                    &Signals::empty(),
                    graphemes,
                    chars,
                )
                .unwrap();
                assert_eq!(out.metadata_ref(), md.as_ref());
                let val = out.into_value(call_span).unwrap();
                assert_eq!(val.span(), call_span);
                assert_eq!(val.as_int().unwrap(), expected);
            }
        }

        // Empty stream returns 0 across all modes.
        for (graphemes, chars) in [(false, false), (false, true), (true, false)] {
            let empty = ByteStream::read(
                io::empty(),
                src_span,
                Signals::empty(),
                ByteStreamType::String,
            );
            let val = stream_str_len(empty, None, call_span, &Signals::empty(), graphemes, chars)
                .unwrap()
                .into_value(call_span)
                .unwrap();
            assert_eq!(val.as_int().unwrap(), 0);
        }

        // Invalid UTF-8 on Unknown stream returns Value::Error(OnlySupportsThisInputType { wrong_type: "binary" }).
        let bad = vec![b'a', 0xE0, 0x80, 0xAF];
        let unk_bad = ByteStream::read(
            io::Cursor::new(bad.clone()),
            src_span,
            Signals::empty(),
            ByteStreamType::Unknown,
        );
        let out = stream_str_len(
            unk_bad,
            md.clone(),
            call_span,
            &Signals::empty(),
            false,
            false,
        )
        .unwrap();
        assert_eq!(out.metadata_ref(), md.as_ref());
        match out {
            PipelineData::Value(Value::Error { error, .. }, _) => {
                assert!(matches!(
                    *error,
                    ShellError::OnlySupportsThisInputType {
                        ref exp_input_type,
                        ref wrong_type,
                        dst_span,
                        src_span: s,
                    } if exp_input_type == "string"
                        && wrong_type == "binary"
                        && dst_span == call_span
                        && s == src_span
                ));
            }
            other => panic!("expected Value::Error, got {other:?}"),
        }

        // Invalid UTF-8 on tagged String stream returns direct Err(NonUtf8Custom) with exact std message.
        let expected_msg = String::from_utf8(bad.clone()).unwrap_err().to_string();
        let str_bad = ByteStream::read(
            io::Cursor::new(bad),
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err =
            stream_str_len(str_bad, md, call_span, &Signals::empty(), false, false).unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_str_len_child_exit_precedes_binary_and_utf8_errors() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        for (payload, ty) in [
            (b"hello".as_slice(), ByteStreamType::Binary),
            (b"\xFFrest".as_slice(), ByteStreamType::String),
            (b"\xFFrest".as_slice(), ByteStreamType::Unknown),
        ] {
            let (reader, mut writer) = os_pipe::pipe().unwrap();
            writer.write_all(payload).unwrap();
            drop(writer);
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(ExitStatus::Exited(7))).unwrap();
            let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
            let stream = ByteStream::new(
                ByteStreamSource::Child(Box::new(child)),
                Span::test_data(),
                Signals::empty(),
                ty,
            );
            let err = stream_str_len(
                stream,
                None,
                Span::test_data(),
                &Signals::empty(),
                false,
                false,
            )
            .unwrap_err();
            assert!(matches!(
                err,
                ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
            ));
        }
    }
}
