use crate::strings::str_::{PendingNewline, Utf8Failure, Utf8Validator, emit_with_trim};
use crate::{grapheme_flags, grapheme_flags_const};
use nu_engine::command_prelude::*;
use nu_protocol::{
    ByteStream, ByteStreamType, ListStream, PipelineMetadata, Signals,
    byte_stream::Reader as ByteStreamReader, shell_error::bridge::ShellErrorBridge,
};
#[cfg(feature = "os")]
use nu_protocol::{
    ByteStreamSource,
    process::{ExitStatusGuard, check_exit_status_future},
};
use std::io::{self, Read};

use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub struct SplitChars;

impl Command for SplitChars {
    fn name(&self) -> &str {
        "split chars"
    }

    fn signature(&self) -> Signature {
        Signature::build("split chars")
            .input_output_types(vec![
                (Type::String, Type::List(Box::new(Type::String))),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::List(Box::new(Type::String)))),
                ),
            ])
            .allow_variants_without_examples(true)
            .switch(
                "grapheme-clusters",
                "Split on grapheme clusters.",
                Some('g'),
            )
            .switch(
                "code-points",
                "Split on code points (default; splits combined characters).",
                Some('c'),
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Split a string into a list of characters."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["character", "separate", "divide"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split the string into a list of characters.",
                example: "'hello' | split chars",
                result: Some(Value::list(
                    vec![
                        Value::test_string("h"),
                        Value::test_string("e"),
                        Value::test_string("l"),
                        Value::test_string("l"),
                        Value::test_string("o"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Split on grapheme clusters.",
                example: "'🇯🇵ほげ' | split chars --grapheme-clusters",
                result: Some(Value::list(
                    vec![
                        Value::test_string("🇯🇵"),
                        Value::test_string("ほ"),
                        Value::test_string("げ"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Split multiple strings into lists of characters.",
                example: "['hello', 'world'] | split chars",
                result: Some(Value::test_list(vec![
                    Value::test_list(vec![
                        Value::test_string("h"),
                        Value::test_string("e"),
                        Value::test_string("l"),
                        Value::test_string("l"),
                        Value::test_string("o"),
                    ]),
                    Value::test_list(vec![
                        Value::test_string("w"),
                        Value::test_string("o"),
                        Value::test_string("r"),
                        Value::test_string("l"),
                        Value::test_string("d"),
                    ]),
                ])),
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
        let graphemes = grapheme_flags(engine_state, stack, call)?;
        split_chars(engine_state, call, input, graphemes)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let graphemes = grapheme_flags_const(working_set, stack, call)?;
        split_chars(working_set.permanent(), call, input, graphemes)
    }
}

fn split_chars(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
    graphemes: bool,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    if let PipelineData::ByteStream(stream, metadata) = input {
        return stream_split_chars(stream, metadata, span, graphemes, engine_state.signals());
    }
    input.map(
        move |x| split_chars_helper(&x, span, graphemes),
        engine_state.signals(),
    )
}

fn stream_split_chars(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    call_span: Span,
    graphemes: bool,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    let src_span = stream.span();
    let stream_type = stream.type_();

    if stream_type == ByteStreamType::Binary {
        // Drain to EOF and wait on any child process before reporting type mismatch.
        stream.write_to(io::sink())?;
        return Ok(
            binary_type_error(call_span, src_span).into_pipeline_data_with_metadata(metadata)
        );
    }

    let trim_trailing_newline = stream.source().is_external();
    #[cfg(feature = "os")]
    let exit_status = match stream.source() {
        ByteStreamSource::Child(child) => Some(
            ExitStatusGuard::new(child.clone_exit_status_future(), child.clone_ignore_error())
                .with_span(child.span()),
        ),
        _ => None,
    };
    let reader = stream.reader();

    let iter = StreamChars {
        reader,
        #[cfg(feature = "os")]
        exit_status,
        stream_type,
        trim_trailing_newline,
        graphemes,
        src_span,
        call_span,
        validator: Utf8Validator::new(),
        pending_nl: PendingNewline::None,
        pending_text: String::new(),
        cursor: 0,
        ready_end: 0,
        eof: false,
        done: false,
    };

    Ok(PipelineData::list_stream(
        ListStream::new(iter, src_span, signals.clone()),
        metadata,
    ))
}

fn binary_type_error(call_span: Span, src_span: Span) -> Value {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "string".into(),
            wrong_type: "binary".into(),
            dst_span: call_span,
            src_span,
        },
        call_span,
    )
}

fn read_chunk(reader: &mut ByteStreamReader, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buf) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// Incrementally decodes a [`ByteStream`] into individual Unicode scalar values or
/// extended grapheme clusters without collecting the entire input in memory.
struct StreamChars {
    reader: Option<ByteStreamReader>,
    #[cfg(feature = "os")]
    exit_status: Option<ExitStatusGuard>,
    stream_type: ByteStreamType,
    trim_trailing_newline: bool,
    graphemes: bool,
    src_span: Span,
    call_span: Span,
    validator: Utf8Validator,
    pending_nl: PendingNewline,
    /// Decoded UTF-8 text waiting to be emitted. In grapheme mode, the last
    /// grapheme cluster is retained until the next chunk or EOF so clusters
    /// spanning chunk boundaries stay intact.
    pending_text: String,
    cursor: usize,
    ready_end: usize,
    eof: bool,
    done: bool,
}

impl StreamChars {
    fn take_ready(&mut self) -> Option<Value> {
        if self.cursor >= self.ready_end {
            return None;
        }
        let slice = &self.pending_text[self.cursor..self.ready_end];
        if self.graphemes {
            let g = slice.graphemes(true).next()?;
            self.cursor += g.len();
            Some(Value::string(g, self.src_span))
        } else {
            let ch = slice.chars().next()?;
            self.cursor += ch.len_utf8();
            Some(Value::string(ch.to_string(), self.src_span))
        }
    }

    fn check_exit_status(&mut self) -> Option<ShellError> {
        #[cfg(feature = "os")]
        if let Some(status) = self.exit_status.take() {
            return check_exit_status_future(vec![Some(status)]).err();
        }
        None
    }

    fn utf8_error_value(&self, failure: Utf8Failure) -> Value {
        match self.stream_type {
            ByteStreamType::String => {
                Value::error(failure.into_shell_error(self.src_span), self.src_span)
            }
            ByteStreamType::Unknown | ByteStreamType::Binary => {
                binary_type_error(self.call_span, self.src_span)
            }
        }
    }

    fn clear_pending(&mut self) {
        self.pending_text.clear();
        self.cursor = 0;
        self.ready_end = 0;
    }

    fn fill_next(&mut self) -> Option<Value> {
        if self.cursor > 0 {
            self.pending_text.drain(..self.cursor);
            self.ready_end -= self.cursor;
            self.cursor = 0;
        }

        let mut buf = [0u8; 8192];
        let read_result = match self.reader.as_mut() {
            Some(reader) => read_chunk(reader, &mut buf),
            None => Ok(0),
        };

        match read_result {
            Err(err) => {
                self.reader = None;
                // A failed read / stdin feed takes precedence over the child exit status.
                #[cfg(feature = "os")]
                {
                    self.exit_status = None;
                }
                Some(Value::error(
                    ShellErrorBridge::unpack(err, self.src_span),
                    self.src_span,
                ))
            }
            Ok(0) => {
                self.reader = None;
                self.eof = true;
                let utf8_res = std::mem::take(&mut self.validator).finish();
                if let Some(exit_err) = self.check_exit_status() {
                    self.clear_pending();
                    return Some(Value::error(exit_err, self.src_span));
                }
                if let Err(failure) = utf8_res {
                    self.clear_pending();
                    return Some(self.utf8_error_value(failure));
                }
                if self.trim_trailing_newline && self.pending_nl == PendingNewline::Cr {
                    self.pending_text.push('\r');
                    self.pending_nl = PendingNewline::None;
                }
                self.ready_end = self.pending_text.len();
                None
            }
            Ok(n) => {
                let trim = self.trim_trailing_newline;
                let pending_nl = &mut self.pending_nl;
                let pending_text = &mut self.pending_text;
                self.validator.feed(&buf[..n], |valid| {
                    if trim {
                        emit_with_trim(pending_nl, valid, &mut |s| pending_text.push_str(s));
                    } else {
                        pending_text.push_str(valid);
                    }
                });

                if self.validator.has_failure() {
                    self.clear_pending();
                    // Drain to EOF and check child exit status before reporting UTF-8 errors.
                    if let Some(mut reader) = self.reader.take() {
                        loop {
                            match read_chunk(&mut reader, &mut buf) {
                                Ok(0) => break,
                                Ok(_) => continue,
                                Err(err) => {
                                    #[cfg(feature = "os")]
                                    {
                                        self.exit_status = None;
                                    }
                                    return Some(Value::error(
                                        ShellErrorBridge::unpack(err, self.src_span),
                                        self.src_span,
                                    ));
                                }
                            }
                        }
                    }
                    if let Some(exit_err) = self.check_exit_status() {
                        return Some(Value::error(exit_err, self.src_span));
                    }
                    if let Err(failure) = std::mem::take(&mut self.validator).finish() {
                        return Some(self.utf8_error_value(failure));
                    }
                }

                self.ready_end = if self.graphemes {
                    self.pending_text
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(idx, _)| idx)
                } else {
                    self.pending_text.len()
                };
                None
            }
        }
    }
}

impl Iterator for StreamChars {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(val) = self.take_ready() {
                return Some(val);
            }
            if self.done {
                return None;
            }
            if self.eof {
                self.done = true;
                return None;
            }
            if let Some(err_val) = self.fill_next() {
                self.done = true;
                return Some(err_val);
            }
        }
    }
}

fn split_chars_helper(v: &Value, name: Span, graphemes: bool) -> Value {
    let span = v.span();
    match v {
        Value::Error { error, .. } => Value::error(*error.clone(), span),
        v => {
            let v_span = v.span();
            if let Ok(s) = v.as_str() {
                Value::list(
                    if graphemes {
                        s.graphemes(true)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .map(move |x| Value::string(x, v_span))
                            .collect()
                    } else {
                        s.chars()
                            .collect::<Vec<_>>()
                            .into_iter()
                            .map(move |x| Value::string(x, v_span))
                            .collect()
                    },
                    v_span,
                )
            } else {
                Value::error(
                    ShellError::OnlySupportsThisInputType {
                        exp_input_type: "string".into(),
                        wrong_type: v.get_type().to_string(),
                        dst_span: name,
                        src_span: v_span,
                    },
                    name,
                )
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::strings::str_::ChunkedReader;
    use nu_protocol::DataSource;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SplitChars)
    }

    #[test]
    fn streaming_split_chars_matches_full_string_across_chunk_sizes() {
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
            "\u{17D2}\u{034F}\u{1780}\n\u{17D2}\u{034F}\u{1780}",
            "1\u{FE0F}\u{20E3}#\u{FE0F}\u{20E3}",
            "\u{1100}\u{1161}\u{11A8}\u{0600}a",
        ];

        let span = Span::test_data();
        for sample in samples {
            let expected_chars: Vec<String> = sample.chars().map(|c| c.to_string()).collect();
            let expected_graphemes: Vec<String> =
                sample.graphemes(true).map(str::to_owned).collect();

            for (graphemes, expected) in [(false, &expected_chars), (true, &expected_graphemes)] {
                for chunk_size in [1, 2, 3, 7, 13, 64] {
                    let reader = ChunkedReader {
                        data: sample.as_bytes().to_vec(),
                        pos: 0,
                        chunk_size,
                    };
                    let stream =
                        ByteStream::read(reader, span, Signals::empty(), ByteStreamType::String);
                    let out = stream_split_chars(stream, None, span, graphemes, &Signals::empty())
                        .unwrap();
                    let val = out.into_value(span).unwrap();
                    let actual: Vec<String> = val
                        .into_list()
                        .unwrap()
                        .into_iter()
                        .map(|v| v.coerce_into_string().unwrap())
                        .collect();
                    assert_eq!(
                        &actual, expected,
                        "mismatch for {sample:?} (graphemes={graphemes}, chunk_size={chunk_size})"
                    );
                }
            }
        }
    }

    #[test]
    fn streaming_split_chars_is_lazy_on_infinite_stream() {
        struct CountingRepeat {
            reads: Arc<AtomicUsize>,
        }

        impl Read for CountingRepeat {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.reads.fetch_add(1, Ordering::Relaxed);
                let chunk = b"ab";
                let n = buf.len().min(chunk.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
        }

        let span = Span::test_data();
        for graphemes in [false, true] {
            let reads = Arc::new(AtomicUsize::new(0));
            let stream = ByteStream::read(
                CountingRepeat {
                    reads: reads.clone(),
                },
                span,
                Signals::empty(),
                ByteStreamType::String,
            );
            let out = stream_split_chars(stream, None, span, graphemes, &Signals::empty()).unwrap();
            let PipelineData::ListStream(list_stream, _) = out else {
                panic!("expected ListStream for ByteStream input");
            };
            let first_five: Vec<String> = list_stream
                .into_iter()
                .take(5)
                .map(|v| v.coerce_into_string().unwrap())
                .collect();
            assert_eq!(first_five, vec!["a", "b", "a", "b", "a"]);
            assert!(
                reads.load(Ordering::Relaxed) < 100,
                "expected bounded reads for lazy stream"
            );
        }
    }

    #[test]
    fn streaming_split_chars_handles_types_metadata_spans_and_errors() {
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
        let out = stream_split_chars(bin, md.clone(), call_span, false, &Signals::empty()).unwrap();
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

        // Valid String and Unknown streams preserve metadata and item spans.
        for stream_type in [ByteStreamType::String, ByteStreamType::Unknown] {
            let s = ByteStream::read(
                io::Cursor::new("🇯🇵a".as_bytes().to_vec()),
                src_span,
                Signals::empty(),
                stream_type,
            );
            let out =
                stream_split_chars(s, md.clone(), call_span, true, &Signals::empty()).unwrap();
            assert_eq!(out.metadata_ref(), md.as_ref());
            let vals = out.into_value(call_span).unwrap().into_list().unwrap();
            assert_eq!(vals.len(), 2);
            assert_eq!(vals[0].span(), src_span);
            assert_eq!(vals[0].as_str().unwrap(), "🇯🇵");
            assert_eq!(vals[1].as_str().unwrap(), "a");
        }

        // Invalid UTF-8 on Unknown stream surfaces OnlySupportsThisInputType { wrong_type: "binary" }.
        let bad = vec![b'a', 0xE0, 0x80, 0xAF];
        let unk_bad = ByteStream::read(
            io::Cursor::new(bad.clone()),
            src_span,
            Signals::empty(),
            ByteStreamType::Unknown,
        );
        let out =
            stream_split_chars(unk_bad, md.clone(), call_span, false, &Signals::empty()).unwrap();
        assert_eq!(out.metadata_ref(), md.as_ref());
        let err = out.into_value(call_span).unwrap_err();
        assert!(matches!(
            err,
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

        // Invalid UTF-8 on tagged String stream surfaces exact NonUtf8Custom message.
        let expected_msg = String::from_utf8(bad.clone()).unwrap_err().to_string();
        let str_bad = ByteStream::read(
            io::Cursor::new(bad),
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err = stream_split_chars(str_bad, md, call_span, false, &Signals::empty())
            .unwrap()
            .into_value(call_span)
            .unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));

        // Truncated UTF-8 sequence at EOF on tagged String stream surfaces incomplete error.
        let truncated = vec![b'a', 0xE2, 0x82];
        let expected_trunc_msg = String::from_utf8(truncated.clone())
            .unwrap_err()
            .to_string();
        let str_trunc = ByteStream::read(
            io::Cursor::new(truncated),
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err = stream_split_chars(str_trunc, None, call_span, true, &Signals::empty())
            .unwrap()
            .into_value(call_span)
            .unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_trunc_msg
        ));

        // Interrupted stream signals stop cleanly with Interrupted error.
        let interrupted = Signals::new(Arc::new(AtomicBool::new(true)));
        let s = ByteStream::read(
            io::Cursor::new(b"hello".to_vec()),
            src_span,
            interrupted,
            ByteStreamType::String,
        );
        let err = stream_split_chars(s, None, call_span, false, &Signals::empty())
            .unwrap()
            .into_value(call_span)
            .unwrap_err();
        assert!(matches!(err, ShellError::Interrupted { .. }));
    }

    #[cfg(feature = "os")]
    #[test]
    fn streaming_split_chars_child_trimming_and_exit_precedence() {
        use nu_protocol::process::ChildProcess;
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        // Trailing newline trimming on ChildProcess (one trailing \n or \r\n) vs non-external Read.
        for payload in ["", "\n", "\r\n", "\r", "a\n", "a\r\n", "a\r", "a\r\n\r\n"] {
            let trimmed = payload
                .strip_suffix("\r\n")
                .or_else(|| payload.strip_suffix('\n'))
                .unwrap_or(payload);
            for graphemes in [false, true] {
                let expected_child: Vec<String> = if graphemes {
                    trimmed.graphemes(true).map(str::to_owned).collect()
                } else {
                    trimmed.chars().map(|c| c.to_string()).collect()
                };
                let expected_read: Vec<String> = if graphemes {
                    payload.graphemes(true).map(str::to_owned).collect()
                } else {
                    payload.chars().map(|c| c.to_string()).collect()
                };

                let (reader, mut writer) = os_pipe::pipe().unwrap();
                writer.write_all(payload.as_bytes()).unwrap();
                drop(writer);
                let (tx, rx) = mpsc::channel();
                tx.send(Ok(ExitStatus::Exited(0))).unwrap();
                let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
                let stream = ByteStream::new(
                    ByteStreamSource::Child(Box::new(child)),
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::Unknown,
                );
                let actual_child: Vec<String> = stream_split_chars(
                    stream,
                    None,
                    Span::test_data(),
                    graphemes,
                    &Signals::empty(),
                )
                .unwrap()
                .into_value(Span::test_data())
                .unwrap()
                .into_list()
                .unwrap()
                .into_iter()
                .map(|v| v.coerce_into_string().unwrap())
                .collect();
                assert_eq!(
                    actual_child, expected_child,
                    "child trim mismatch for payload={payload:?} graphemes={graphemes}"
                );

                let read_stream = ByteStream::read(
                    io::Cursor::new(payload.as_bytes().to_vec()),
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::Unknown,
                );
                let actual_read: Vec<String> = stream_split_chars(
                    read_stream,
                    None,
                    Span::test_data(),
                    graphemes,
                    &Signals::empty(),
                )
                .unwrap()
                .into_value(Span::test_data())
                .unwrap()
                .into_list()
                .unwrap()
                .into_iter()
                .map(|v| v.coerce_into_string().unwrap())
                .collect();
                assert_eq!(
                    actual_read, expected_read,
                    "read trim mismatch for payload={payload:?} graphemes={graphemes}"
                );
            }
        }

        // Non-zero exit code takes precedence over valid output, Binary, and invalid UTF-8.
        for (payload, ty) in [
            (b"hello".as_slice(), ByteStreamType::Unknown),
            (b"hello".as_slice(), ByteStreamType::Binary),
            (b"ab\xFFrest".as_slice(), ByteStreamType::String),
            (b"ab\xFFrest".as_slice(), ByteStreamType::Unknown),
            (b"a\xE2\x82".as_slice(), ByteStreamType::String),
        ] {
            for graphemes in [false, true] {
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
                let res = stream_split_chars(
                    stream,
                    None,
                    Span::test_data(),
                    graphemes,
                    &Signals::empty(),
                )
                .and_then(|data| data.into_value(Span::test_data()));
                let err = res.unwrap_err();
                assert!(
                    matches!(err, ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7),
                    "expected NonZeroExitCode(7) for payload={payload:?} ty={ty:?} graphemes={graphemes}, got {err:?}"
                );
            }
        }
    }

    #[test]
    fn streaming_split_chars_trim_newline_across_chunk_sizes() {
        let span = Span::test_data();
        for payload in [
            "",
            "\n",
            "\r\n",
            "\r",
            "\n\n",
            "\r\r\n",
            "\r\n\n",
            "a\r\n",
            "a\r\n\r\n",
            "🇯🇵\r\n",
            "e\u{0301}\n",
        ] {
            let trimmed = payload
                .strip_suffix("\r\n")
                .or_else(|| payload.strip_suffix('\n'))
                .unwrap_or(payload);
            for graphemes in [false, true] {
                let expected: Vec<String> = if graphemes {
                    trimmed.graphemes(true).map(str::to_owned).collect()
                } else {
                    trimmed.chars().map(|c| c.to_string()).collect()
                };
                for chunk_size in [1, 2, 3, 7] {
                    let reader = ChunkedReader {
                        data: payload.as_bytes().to_vec(),
                        pos: 0,
                        chunk_size,
                    };
                    let stream =
                        ByteStream::read(reader, span, Signals::empty(), ByteStreamType::String);
                    let iter = StreamChars {
                        reader: stream.reader(),
                        #[cfg(feature = "os")]
                        exit_status: None,
                        stream_type: ByteStreamType::String,
                        trim_trailing_newline: true,
                        graphemes,
                        src_span: span,
                        call_span: span,
                        validator: Utf8Validator::new(),
                        pending_nl: PendingNewline::None,
                        pending_text: String::new(),
                        cursor: 0,
                        ready_end: 0,
                        eof: false,
                        done: false,
                    };
                    let actual: Vec<String> =
                        iter.map(|v| v.coerce_into_string().unwrap()).collect();
                    assert_eq!(
                        actual, expected,
                        "trim mismatch for payload={payload:?} graphemes={graphemes} chunk_size={chunk_size}"
                    );
                }
            }
        }
    }
}
