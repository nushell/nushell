use super::{LineBuffer, Utf8StreamOutcome, binary_type_error, stream_utf8_chunks};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, PipelineMetadata};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone)]
pub struct StrStats;

impl Command for StrStats {
    fn name(&self) -> &str {
        "str stats"
    }

    fn signature(&self) -> Signature {
        Signature::build("str stats")
            .category(Category::Strings)
            .input_output_types(vec![(Type::String, Type::record())])
    }

    fn description(&self) -> &str {
        "Gather word count statistics on the text."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["count", "word", "character", "unicode", "wc"]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stats(engine_state, call, input)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stats(working_set.permanent(), call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Count the number of words in a string.",
                example: r#""There are seven words in this sentence" | str stats"#,
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(7),
                        "bytes" =>     Value::test_int(38),
                        "chars" =>     Value::test_int(38),
                        "graphemes" => Value::test_int(38),
                        "unicode-width" => Value::test_int(38),
                })),
            },
            Example {
                description: "Counts unicode characters.",
                example: "'今天天气真好' | str stats",
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(6),
                        "bytes" =>     Value::test_int(18),
                        "chars" =>     Value::test_int(6),
                        "graphemes" => Value::test_int(6),
                        "unicode-width" => Value::test_int(12),
                })),
            },
            Example {
                description: "Counts Unicode characters correctly in a string.",
                example: r#""Amélie Amelie" | str stats"#,
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(2),
                        "bytes" =>     Value::test_int(15),
                        "chars" =>     Value::test_int(14),
                        "graphemes" => Value::test_int(13),
                        "unicode-width" => Value::test_int(13),
                })),
            },
        ]
    }
}

fn stats(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    // This doesn't match explicit nulls
    if let PipelineData::Empty = input {
        return Err(ShellError::PipelineEmpty { dst_span: span });
    }
    if let PipelineData::ByteStream(stream, metadata) = input {
        return stream_stats(stream, metadata, span);
    }
    input.map(
        move |v| {
            let value_span = v.span();
            let type_ = v.get_type();
            // First, obtain the span. If this fails, propagate the error that results.
            if let Value::Error { error, .. } = v {
                return Value::error(*error, span);
            }
            // Now, check if it's a string.
            match v.coerce_into_string() {
                Ok(s) => counter(&s, span),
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

fn count_line_endings(s: &str) -> (u64, bool) {
    if s.is_ascii() {
        let bytes = s.as_bytes();
        let mut endings = 0u64;
        let mut prev_was_cr = false;
        for &b in bytes {
            match b {
                b'\r' => {
                    endings += 1;
                    prev_was_cr = true;
                }
                b'\n' => {
                    if !prev_was_cr {
                        endings += 1;
                    }
                    prev_was_cr = false;
                }
                b'\x0C' => {
                    endings += 1;
                    prev_was_cr = false;
                }
                _ => prev_was_cr = false,
            }
        }
        let ended_with_line_ending = matches!(bytes.last(), Some(b'\n' | b'\r' | b'\x0C'));
        (endings, ended_with_line_ending)
    } else {
        let mut endings = 0u64;
        let mut prev_was_cr = false;
        let mut ended_with_line_ending = false;
        for ch in s.chars() {
            match ch {
                '\r' => {
                    endings += 1;
                    prev_was_cr = true;
                    ended_with_line_ending = true;
                }
                '\n' => {
                    if !prev_was_cr {
                        endings += 1;
                    }
                    prev_was_cr = false;
                    ended_with_line_ending = true;
                }
                '\u{0085}' | '\u{000C}' | '\u{2028}' | '\u{2029}' => {
                    endings += 1;
                    prev_was_cr = false;
                    ended_with_line_ending = true;
                }
                _ => {
                    prev_was_cr = false;
                    ended_with_line_ending = false;
                }
            }
        }
        (endings, ended_with_line_ending)
    }
}

fn count_lines(s: &str) -> u64 {
    if s.is_empty() {
        return 0;
    }
    let (endings, ended_with_line_ending) = count_line_endings(s);
    if ended_with_line_ending {
        endings
    } else {
        endings + 1
    }
}

fn stats_record(
    lines: u64,
    words: u64,
    bytes: u64,
    chars: u64,
    graphemes: u64,
    unicode_width: u64,
    span: Span,
) -> Value {
    let record = record! {
        "lines" => Value::int(lines as i64, span),
        "words" => Value::int(words as i64, span),
        "bytes" => Value::int(bytes as i64, span),
        "chars" => Value::int(chars as i64, span),
        "graphemes" => Value::int(graphemes as i64, span),
        "unicode-width" => Value::int(unicode_width as i64, span),
    };
    Value::record(record, span)
}

fn counter(contents: &str, span: Span) -> Value {
    stats_record(
        count_lines(contents),
        contents.unicode_words().count() as u64,
        contents.len() as u64,
        contents.chars().count() as u64,
        contents.graphemes(true).count() as u64,
        UnicodeWidthStr::width(contents) as u64,
        span,
    )
}

/// Line-buffered streaming accumulator for all six `str stats` counters.
///
/// Each piece passed to `push_piece` comes from [`LineBuffer`], so every non-final
/// piece ends with `\n`, which terminates `\r\n`, grapheme clusters, Unicode words,
/// and `unicode-width` state.
#[derive(Default)]
struct StatsAccumulator {
    line_endings: u64,
    ended_with_line_ending: bool,
    is_empty: bool,
    words: u64,
    bytes: u64,
    chars: u64,
    graphemes: u64,
    unicode_width: u64,
}

impl StatsAccumulator {
    fn new() -> Self {
        Self {
            is_empty: true,
            ..Self::default()
        }
    }

    fn push_piece(&mut self, piece: &str) {
        if piece.is_empty() {
            return;
        }
        self.is_empty = false;
        let (endings, ended_nl) = count_line_endings(piece);
        self.line_endings += endings;
        self.ended_with_line_ending = ended_nl;
        self.words += piece.unicode_words().count() as u64;
        self.bytes += piece.len() as u64;
        self.chars += piece.chars().count() as u64;
        self.graphemes += piece.graphemes(true).count() as u64;
        self.unicode_width += UnicodeWidthStr::width(piece) as u64;
    }

    fn finish(self, span: Span) -> Value {
        let lines = if self.is_empty {
            0
        } else if self.ended_with_line_ending {
            self.line_endings
        } else {
            self.line_endings + 1
        };
        stats_record(
            lines,
            self.words,
            self.bytes,
            self.chars,
            self.graphemes,
            self.unicode_width,
            span,
        )
    }
}

fn stream_stats(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    span: Span,
) -> Result<PipelineData, ShellError> {
    let stream_span = stream.span();
    let mut acc = StatsAccumulator::new();
    let mut buf = LineBuffer::default();

    // `allow_binary = true` matches legacy `Value::Binary::coerce_into_string`, which
    // UTF-8 decodes binary streams without trimming trailing newlines.
    let outcome = stream_utf8_chunks(stream, true, |chunk| {
        buf.push(chunk, |lines| acc.push_piece(lines));
    })?;

    match outcome {
        Utf8StreamOutcome::Valid => {
            buf.finish(|rest| acc.push_piece(rest));
            Ok(acc.finish(span).into_pipeline_data_with_metadata(metadata))
        }
        Utf8StreamOutcome::TypeMismatchBinary => Ok(binary_type_error(span, stream_span, metadata)),
        Utf8StreamOutcome::InvalidTaggedString(failure) => {
            Err(failure.into_shell_error(stream_span))
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::strings::str_::ChunkedReader;
    use nu_protocol::{ByteStreamType, DataSource, Signals};
    use std::io;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrStats)
    }

    #[test]
    fn test_one_newline() {
        assert_eq!(
            counter("\n", Span::test_data()),
            Value::test_record(record! {
                "lines" => Value::test_int(1),
                "words" => Value::test_int(0),
                "bytes" => Value::test_int(1),
                "chars" => Value::test_int(1),
                "graphemes" => Value::test_int(1),
                "unicode-width" => Value::test_int(1),
            })
        );
    }

    #[test]
    fn test_count_counts_lines() {
        const NEL: &str = "\u{0085}";
        const FF: &str = "\u{000C}";
        const LS: &str = "\u{2028}";
        const PS: &str = "\u{2029}";

        let mut s = String::from("foo\r\nbar\n\nbaz");
        s += NEL;
        s += "quux";
        s += FF;
        s += LS;
        s += "xi";
        s += PS;
        s += "\n";

        assert_eq!(
            counter(&s, Span::test_data()),
            Value::test_record(record! {
                "lines" => Value::test_int(8),
                "words" => Value::test_int(5),
                "bytes" => Value::test_int(29),
                "chars" => Value::test_int(24),
                "graphemes" => Value::test_int(23),
                "unicode-width" => Value::test_int(23),
            })
        );
    }

    #[test]
    fn test_count_counts_words() {
        let s = "Μπορῶ νὰ φάω σπασμένα γυαλιὰ χωρὶς νὰ πάθω τίποτα.";
        assert_eq!(
            counter(s, Span::test_data()),
            Value::test_record(record! {
                "lines" => Value::test_int(1),
                "words" => Value::test_int(9),
                "bytes" => Value::test_int(s.len() as i64),
                "chars" => Value::test_int(50),
                "graphemes" => Value::test_int(50),
                "unicode-width" => Value::test_int(50),
            })
        );
    }

    #[test]
    fn test_count_counts_codepoints() {
        let one = "é";
        let two = "e\u{0301}";
        let rec1 = counter(one, Span::test_data()).into_record().unwrap();
        let rec2 = counter(two, Span::test_data()).into_record().unwrap();
        assert_eq!(rec1.get("chars").unwrap().as_int().unwrap(), 1);
        assert_eq!(rec2.get("chars").unwrap().as_int().unwrap(), 2);
    }

    #[test]
    fn streaming_stats_matches_counter_across_chunk_sizes() {
        let samples = [
            "",
            "\n",
            "\r",
            "\r\n",
            "\r\r\n",
            "\n\r\n",
            "hello world",
            "foo\r\nbar\n\nbaz\u{0085}quux\u{000C}\u{2028}xi\u{2029}\n",
            "don't 3.14 1,000 1;2 foo:bar foo_bar a-b c/d \"quoted\" (paren) {a:1,b:2}",
            "Ame\u{0301}lie Amelie a\u{0301}\u{0302} \u{0345}  \u{0345} zero\u{200B}width",
            "👨‍👩‍👧‍👦 🇯🇵🇺🇸🇯 👋🏽 1\u{FE0F}\u{20E3} #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} 🏳️\u{200D}🌈",
            "لا لآ لٟٞأ א\u{200D}ל ខ្ញុំ \u{17D2}\u{034F}\u{1780}\nꓹꓼ ⵏ⵿ⴾ 今天天气真好 हिन्दी",
            "Μπορῶ νὰ φάω σπασμένα γυαλιὰ χωρὶς νὰ πάθω τίποτα.",
            "a\r\nb\r\nc\rd\ne\u{0085}f\u{000C}g\u{2028}h\u{2029}i",
        ];

        let span = Span::test_data();
        for sample in samples {
            let expected = counter(sample, span);
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let reader = ChunkedReader {
                    data: sample.as_bytes().to_vec(),
                    pos: 0,
                    chunk_size,
                };
                let stream =
                    ByteStream::read(reader, span, Signals::empty(), ByteStreamType::String);
                let out = stream_stats(stream, None, span).unwrap();
                assert_eq!(
                    out.into_value(span).unwrap(),
                    expected,
                    "mismatch for sample {sample:?} with chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn randomized_differential_streaming_stats() {
        let alphabet: &[&str] = &[
            "a", "b", "0", "9", "#", "'", "\"", ":", ".", ",", "_", " ", "\r", "\n", "!", "א", "ב",
            "ל", "ل", "ا", "\u{0301}", "\u{034F}", "\u{200C}", "\u{200D}", "\u{FE0E}", "\u{FE0F}",
            "\u{20E3}", "\u{1780}", "\u{17D2}", "🇺", "🇯", "👨", "👩", "ア", "中",
        ];

        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let span = Span::test_data();
        for case_idx in 0..120 {
            let len = 1 + (next_u64() as usize % 80);
            let mut s = String::new();
            for _ in 0..len {
                s.push_str(alphabet[next_u64() as usize % alphabet.len()]);
            }
            let expected = counter(&s, span);

            for chunk_size in [1, 2, 3, 7, 19] {
                let reader = ChunkedReader {
                    data: s.as_bytes().to_vec(),
                    pos: 0,
                    chunk_size,
                };
                let stream =
                    ByteStream::read(reader, span, Signals::empty(), ByteStreamType::String);
                let out = stream_stats(stream, None, span).unwrap();
                assert_eq!(
                    out.into_value(span).unwrap(),
                    expected,
                    "fuzz case {case_idx} mismatch (chunk_size={chunk_size}, s={s:?})"
                );
            }
        }
    }

    #[test]
    fn stream_stats_decodes_binary_and_preserves_metadata_and_diagnostics() {
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("data.bin".into()),
            content_type: Some("application/octet-stream".into()),
            ..Default::default()
        });

        // Valid UTF-8 Binary stream succeeds and preserves metadata.
        let bin_valid = ByteStream::read(
            io::Cursor::new(b"hello world\r\n".to_vec()),
            src_span,
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let out = stream_stats(bin_valid, md.clone(), call_span).unwrap();
        assert_eq!(out.metadata_ref(), md.as_ref());
        let rec = out.into_value(call_span).unwrap().into_record().unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 13);
        assert_eq!(rec.get("words").unwrap().as_int().unwrap(), 2);
        assert_eq!(rec.get("lines").unwrap().as_int().unwrap(), 1);

        // Malformed UTF-8 Binary and Unknown streams return Value::Error(OnlySupportsThisInputType { wrong_type: "binary" }) with metadata.
        let bad = vec![b'a', 0xE0, 0x80, 0xAF];
        for stream_type in [ByteStreamType::Binary, ByteStreamType::Unknown] {
            let stream = ByteStream::read(
                io::Cursor::new(bad.clone()),
                src_span,
                Signals::empty(),
                stream_type,
            );
            let out = stream_stats(stream, md.clone(), call_span).unwrap();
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
        }

        // Malformed UTF-8 tagged String stream returns direct Err(NonUtf8Custom) with exact std message.
        let expected_msg = String::from_utf8(bad.clone()).unwrap_err().to_string();
        let str_bad = ByteStream::read(
            io::Cursor::new(bad),
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err = stream_stats(str_bad, md, call_span).unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_stats_child_binary_keeps_crlf_and_child_exit_precedes_errors() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        let make_child_stream = |payload: &[u8], exit_code: i32, ty: ByteStreamType| {
            let (reader, mut writer) = os_pipe::pipe().unwrap();
            writer.write_all(payload).unwrap();
            drop(writer);
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(ExitStatus::Exited(exit_code))).unwrap();
            let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
            ByteStream::new(
                ByteStreamSource::Child(Box::new(child)),
                Span::test_data(),
                Signals::empty(),
                ty,
            )
        };

        // Binary-tagged child keeps trailing CRLF (never trimmed).
        let bin_crlf = make_child_stream(b"hello world\r\n", 0, ByteStreamType::Binary);
        let out = stream_stats(bin_crlf, None, Span::test_data()).unwrap();
        let rec = out
            .into_value(Span::test_data())
            .unwrap()
            .into_record()
            .unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 13);
        assert_eq!(rec.get("lines").unwrap().as_int().unwrap(), 1);
        assert_eq!(rec.get("words").unwrap().as_int().unwrap(), 2);

        // String/Unknown child trims one trailing CRLF.
        let unk_crlf = make_child_stream(b"hello world\r\n", 0, ByteStreamType::Unknown);
        let out = stream_stats(unk_crlf, None, Span::test_data()).unwrap();
        let rec = out
            .into_value(Span::test_data())
            .unwrap()
            .into_record()
            .unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 11);

        // Failing child (exit 7) with invalid UTF-8 reports NonZeroExitCode for all stream types.
        for ty in [
            ByteStreamType::Binary,
            ByteStreamType::String,
            ByteStreamType::Unknown,
        ] {
            let bad_child = make_child_stream(b"\xFFtrailing", 7, ty);
            let err = stream_stats(bad_child, None, Span::test_data()).unwrap_err();
            assert!(matches!(
                err,
                ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
            ));
        }
    }
}
