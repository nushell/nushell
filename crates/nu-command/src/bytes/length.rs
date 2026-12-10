use crate::strings::{Utf8Validator, for_each_byte_stream_chunk};
use nu_cmd_base::input_handler::{CellPathOnlyArgs, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, ByteStreamType, PipelineMetadata, Signals};

#[derive(Clone)]
pub struct BytesLen;

impl Command for BytesLen {
    fn name(&self) -> &str {
        "bytes length"
    }

    fn signature(&self) -> Signature {
        Signature::build("bytes length")
            .input_output_types(vec![
                (Type::Binary, Type::Int),
                (
                    Type::List(Box::new(Type::Binary)),
                    Type::List(Box::new(Type::Int)),
                ),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, find the length of data at the given cell paths.",
            )
            .category(Category::Bytes)
    }

    fn description(&self) -> &str {
        "Output the length of any bytes in the pipeline."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["size", "count"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 0)?;
        run(cell_paths, input, call.head, engine_state.signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Return the length of a binary.",
                example: "0x[1F FF AA AB] | bytes length",
                result: Some(Value::test_int(4)),
            },
            Example {
                description: "Return the lengths of multiple binaries.",
                example: "[0x[1F FF AA AB] 0x[1F]] | bytes length",
                result: Some(Value::list(
                    vec![Value::test_int(4), Value::test_int(1)],
                    Span::test_data(),
                )),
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
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 0)?;
        run(
            cell_paths,
            input,
            call.head,
            working_set.permanent().signals(),
        )
    }
}

fn run(
    cell_paths: Vec<CellPath>,
    input: PipelineData,
    head: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    if cell_paths.is_empty()
        && let PipelineData::ByteStream(stream, metadata) = input
    {
        return stream_byte_len(stream, metadata, head, signals);
    }

    let arg = CellPathOnlyArgs::from(cell_paths);
    operate(length, arg, input, head, signals)
}

fn overflow_err(span: Span) -> ShellError {
    ShellError::OperatorOverflow {
        msg: "byte stream has more bytes than an int can hold".into(),
        span,
        help: None,
    }
}

fn string_type_error(
    head: Span,
    src_span: Span,
    metadata: Option<PipelineMetadata>,
) -> PipelineData {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "binary".into(),
            wrong_type: "string".into(),
            dst_span: head,
            src_span,
        },
        head,
    )
    .into_pipeline_data_with_metadata(metadata)
}

/// Count bytes in a [`ByteStream`] without buffering the full payload in memory,
/// matching legacy `PipelineData::map` + `ByteStream::into_value()` classification,
/// spans, metadata, and child-wait error precedence.
fn stream_byte_len(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    head: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    let span = stream.span();
    let stream_type = stream.type_();

    match stream_type {
        ByteStreamType::Binary => {
            let mut total: u64 = 0;
            let mut overflowed = false;
            for_each_byte_stream_chunk(stream, signals, |bytes| {
                if !overflowed {
                    match total.checked_add(bytes.len() as u64) {
                        Some(next) => total = next,
                        None => overflowed = true,
                    }
                }
                Ok(())
            })?;
            if overflowed {
                return Err(overflow_err(head));
            }
            let len = i64::try_from(total).map_err(|_| overflow_err(head))?;
            Ok(Value::int(len, span).into_pipeline_data_with_metadata(metadata))
        }
        ByteStreamType::String => {
            let mut validator = Utf8Validator::new();
            for_each_byte_stream_chunk(stream, signals, |bytes| validator.feed(bytes, |_| Ok(())))?;
            match validator.finish() {
                Ok(()) => Ok(string_type_error(head, span, metadata)),
                Err(failure) => Err(failure.into_shell_error(span)),
            }
        }
        ByteStreamType::Unknown => {
            let mut total: u64 = 0;
            let mut overflowed = false;
            let mut validator = Utf8Validator::new();
            for_each_byte_stream_chunk(stream, signals, |bytes| {
                if !overflowed {
                    match total.checked_add(bytes.len() as u64) {
                        Some(next) => total = next,
                        None => overflowed = true,
                    }
                }
                validator.feed(bytes, |_| Ok(()))
            })?;
            match validator.finish() {
                Ok(()) => Ok(string_type_error(head, span, metadata)),
                Err(_) => {
                    if overflowed {
                        return Err(overflow_err(head));
                    }
                    let len = i64::try_from(total).map_err(|_| overflow_err(head))?;
                    Ok(Value::int(len, span).into_pipeline_data_with_metadata(metadata))
                }
            }
        }
    }
}

fn length(val: &Value, _args: &CellPathOnlyArgs, span: Span) -> Value {
    let val_span = val.span();
    match val {
        Value::Binary { val, .. } => Value::int(val.len() as i64, val_span),
        // Propagate errors by explicitly matching them before the final case.
        Value::Error { .. } => val.clone(),
        other => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "binary".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: span,
                src_span: other.span(),
            },
            span,
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::DataSource;
    use std::io::{self, Read};
    use std::sync::{Arc, atomic::AtomicBool};

    struct ChunkedReader {
        data: Vec<u8>,
        pos: usize,
        chunk_size: usize,
    }

    impl Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let rem = self.data.len().saturating_sub(self.pos);
            if rem == 0 {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk_size).min(rem);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(BytesLen)
    }

    #[test]
    fn stream_byte_len_binary_and_non_utf8_unknown_across_chunk_sizes() {
        let payload: Vec<u8> = (0u8..=255).cycle().take(20_000).collect();
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("sample.bin".into()),
            content_type: Some("application/octet-stream".into()),
            ..Default::default()
        });

        for stream_type in [ByteStreamType::Binary, ByteStreamType::Unknown] {
            for chunk_size in [1, 3, 7, 64, 8192] {
                let reader = ChunkedReader {
                    data: payload.clone(),
                    pos: 0,
                    chunk_size,
                };
                let stream = ByteStream::read(reader, src_span, Signals::empty(), stream_type);
                let out =
                    stream_byte_len(stream, md.clone(), call_span, &Signals::empty()).unwrap();
                assert_eq!(out.metadata_ref(), md.as_ref());
                let val = out.into_value(call_span).unwrap();
                assert_eq!(val.span(), src_span);
                assert_eq!(val.as_int().unwrap(), payload.len() as i64);
            }
        }
    }

    #[test]
    fn stream_byte_len_empty_binary_vs_empty_unknown() {
        let src_span = Span::new(5, 10);
        let call_span = Span::new(15, 20);

        let bin = ByteStream::read(
            io::empty(),
            src_span,
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let out = stream_byte_len(bin, None, call_span, &Signals::empty()).unwrap();
        let val = out.into_value(call_span).unwrap();
        assert_eq!(val.span(), src_span);
        assert_eq!(val.as_int().unwrap(), 0);

        // Empty Unknown stream is valid UTF-8, so it coerces to string and fails type check.
        let unk = ByteStream::read(
            io::empty(),
            src_span,
            Signals::empty(),
            ByteStreamType::Unknown,
        );
        let out = stream_byte_len(unk, None, call_span, &Signals::empty()).unwrap();
        match out {
            PipelineData::Value(Value::Error { error, .. }, _) => {
                assert!(matches!(
                    *error,
                    ShellError::OnlySupportsThisInputType {
                        ref exp_input_type,
                        ref wrong_type,
                        dst_span,
                        src_span: s,
                    } if exp_input_type == "binary"
                        && wrong_type == "string"
                        && dst_span == call_span
                        && s == src_span
                ));
            }
            other => panic!("expected Value::Error, got {other:?}"),
        }
    }

    #[test]
    fn stream_byte_len_rejects_valid_utf8_string_and_unknown_and_errors_on_invalid_string() {
        let src_span = Span::new(1, 2);
        let call_span = Span::new(3, 4);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("text.txt".into()),
            content_type: Some("text/plain".into()),
            ..Default::default()
        });

        for stream_type in [ByteStreamType::String, ByteStreamType::Unknown] {
            let stream = ByteStream::read(
                io::Cursor::new(b"hello".to_vec()),
                src_span,
                Signals::empty(),
                stream_type,
            );
            let out = stream_byte_len(stream, md.clone(), call_span, &Signals::empty()).unwrap();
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
                        } if exp_input_type == "binary"
                            && wrong_type == "string"
                            && dst_span == call_span
                            && s == src_span
                    ));
                }
                other => panic!("expected Value::Error, got {other:?}"),
            }
        }

        // Invalid UTF-8 in a tagged String stream returns direct Err(NonUtf8Custom).
        let bad = vec![b'a', 0xE0, 0x80, 0xAF];
        let expected_msg = String::from_utf8(bad.clone()).unwrap_err().to_string();
        let stream = ByteStream::read(
            ChunkedReader {
                data: bad,
                pos: 0,
                chunk_size: 1,
            },
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err = stream_byte_len(stream, md, call_span, &Signals::empty()).unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));
    }

    #[test]
    fn stream_byte_len_respects_interrupt_signal() {
        let interrupted = Arc::new(AtomicBool::new(true));
        let signals = Signals::new(interrupted);
        let stream = ByteStream::read(
            io::Cursor::new(vec![0u8; 64]),
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let err = stream_byte_len(stream, None, Span::test_data(), &signals).unwrap_err();
        assert!(matches!(err, ShellError::Interrupted { .. }));
        assert!(signals.interrupted());
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_byte_len_child_exit_precedes_type_and_utf8_errors() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        for (payload, ty) in [
            (b"hello".as_slice(), ByteStreamType::String),
            (b"\xFFrest".as_slice(), ByteStreamType::String),
            (b"hello".as_slice(), ByteStreamType::Unknown),
            (b"\xFFrest".as_slice(), ByteStreamType::Binary),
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
            let err =
                stream_byte_len(stream, None, Span::test_data(), &Signals::empty()).unwrap_err();
            assert!(matches!(
                err,
                ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
            ));
        }
    }
}
