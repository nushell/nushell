use super::{finish_utf8_stream, maybe_fold_case, stream_utf8_chunks};
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, PipelineMetadata, Signals};
use nu_utils::IgnoreCaseExt;
use std::collections::VecDeque;

struct Arguments {
    substring: String,
    cell_paths: Option<Vec<CellPath>>,
    case_insensitive: bool,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct StrEndswith;

impl Command for StrEndswith {
    fn name(&self) -> &str {
        "str ends-with"
    }

    fn signature(&self) -> Signature {
        Signature::build("str ends-with")
            .input_output_types(vec![
                (Type::String, Type::Bool),
                (Type::List(Box::new(Type::String)), Type::List(Box::new(Type::Bool))),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .required("string", SyntaxShape::String, "The string to match.")
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, check strings at the given cell paths, and replace with result.",
            )
            .switch("ignore-case", "Search is case insensitive.", Some('i'))
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Check if an input ends with a string."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["suffix", "match", "find", "search"]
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
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            substring: call.req::<String>(engine_state, stack, 0)?,
            cell_paths,
            case_insensitive: call.has_flag(engine_state, stack, "ignore-case")?,
        };
        run(args, input, call.head, engine_state.signals())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            substring: call.req_const::<String>(stack, 0)?,
            cell_paths,
            case_insensitive: call.has_flag_const(working_set, stack, "ignore-case")?,
        };
        run(args, input, call.head, working_set.permanent().signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Checks if string ends with '.rb'.",
                example: "'my_library.rb' | str ends-with '.rb'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Checks if strings end with '.txt'.",
                example: "['my_library.rb', 'README.txt'] | str ends-with '.txt'",
                result: Some(Value::test_list(vec![
                    Value::test_bool(false),
                    Value::test_bool(true),
                ])),
            },
            Example {
                description: "Checks if string ends with '.RB', case-insensitive.",
                example: "'my_library.rb' | str ends-with --ignore-case '.RB'",
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

fn run(
    args: Arguments,
    input: PipelineData,
    head: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    if args.cell_paths.is_none()
        && let PipelineData::ByteStream(stream, metadata) = input
    {
        return stream_ends_with(
            stream,
            metadata,
            &args.substring,
            args.case_insensitive,
            head,
        );
    }

    operate(action, args, input, head, signals)
}

fn stream_ends_with(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    substring: &str,
    case_insensitive: bool,
    head: Span,
) -> Result<PipelineData, ShellError> {
    let stream_span = stream.span();
    let folded = maybe_fold_case(substring, case_insensitive);
    let pattern = folded.as_bytes();

    if pattern.is_empty() {
        let outcome = stream_utf8_chunks(stream, false, |_| ())?;
        return finish_utf8_stream(outcome, head, stream_span, metadata, || {
            Value::bool(true, head)
        });
    }

    // For `-i`, defer case folding until EOF: keeping the last `4 * pattern.len() + 3` raw UTF-8
    // bytes guarantees at least `pattern.len()` complete Unicode scalar values after skipping up to
    // 3 leading continuation bytes, and each scalar folds to at least 1 UTF-8 byte.
    let cap = if case_insensitive {
        pattern.len().saturating_mul(4).saturating_add(3)
    } else {
        pattern.len()
    };
    let mut tail = VecDeque::<u8>::with_capacity(cap.min(8192));

    let outcome = stream_utf8_chunks(stream, false, |chunk| {
        let bytes = chunk.as_bytes();
        if bytes.len() >= cap {
            tail.clear();
            tail.extend(&bytes[bytes.len() - cap..]);
        } else {
            let excess = tail.len().saturating_add(bytes.len()).saturating_sub(cap);
            if excess > 0 {
                tail.drain(..excess);
            }
            tail.extend(bytes);
        }
    })?;

    finish_utf8_stream(outcome, head, stream_span, metadata, || {
        let slice = tail.make_contiguous();
        let matched = if case_insensitive {
            let start = slice
                .iter()
                .position(|&b| (b & 0xC0) != 0x80)
                .unwrap_or(slice.len());
            std::str::from_utf8(&slice[start..])
                .is_ok_and(|suffix| suffix.to_folded_case().as_bytes().ends_with(pattern))
        } else {
            slice == pattern
        };
        Value::bool(matched, head)
    })
}

fn action(input: &Value, args: &Arguments, head: Span) -> Value {
    match input {
        Value::String { val: s, .. } => {
            let ends_with = if args.case_insensitive {
                s.to_folded_case()
                    .ends_with(&args.substring.to_folded_case())
            } else {
                s.ends_with(&args.substring)
            };
            Value::bool(ends_with, head)
        }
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
    use crate::strings::str_::{
        AlternatingChunkReader, ChunkedReader, SplitReader, Xorshift64, random_unicode_string,
    };
    use nu_protocol::ast::{CellPath, PathMember};
    use nu_protocol::casing::Casing;
    use nu_protocol::{ByteStreamType, DataSource};
    use std::io;
    use std::sync::{Arc, atomic::AtomicBool};

    fn ref_ends_with(haystack: &str, pattern: &str, case_insensitive: bool) -> bool {
        let span = Span::test_data();
        let val = action(
            &Value::string(haystack.to_string(), span),
            &Arguments {
                substring: pattern.to_string(),
                cell_paths: None,
                case_insensitive,
            },
            span,
        );
        match val {
            Value::Bool { val, .. } => val,
            other => panic!("expected bool from action, got {other:?}"),
        }
    }

    fn run_stream(
        reader: impl io::Read + Send + 'static,
        pattern: &str,
        case_insensitive: bool,
        stream_type: ByteStreamType,
    ) -> bool {
        let span = Span::test_data();
        let stream = ByteStream::read(reader, span, Signals::empty(), stream_type);
        let out = stream_ends_with(stream, None, pattern, case_insensitive, span)
            .expect("stream_ends_with should succeed");
        match out.into_value(span).expect("value should not error") {
            Value::Bool { val, .. } => val,
            other => panic!("expected bool, got {other:?}"),
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrEndswith)
    }

    #[test]
    fn stream_ends_with_types_metadata_spans_and_utf8_errors() {
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("unicode.txt".into()),
            content_type: Some("text/plain".into()),
            ..Default::default()
        });

        // Binary stream returns Value::Error(OnlySupportsThisInputType) with preserved metadata and spans.
        for (payload, pat) in [
            (b"hello".as_slice(), "llo"),
            (b"hello".as_slice(), ""),
            (b"\xFFrest".as_slice(), "st"),
        ] {
            let bin = ByteStream::read(
                io::Cursor::new(payload.to_vec()),
                src_span,
                Signals::empty(),
                ByteStreamType::Binary,
            );
            let out = stream_ends_with(bin, md.clone(), pat, false, call_span).unwrap();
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

        // Valid String and Unknown streams preserve metadata and use call_span.
        for stream_type in [ByteStreamType::String, ByteStreamType::Unknown] {
            for (input, pat, ci, expected) in [
                ("", "", false, true),
                ("", "", true, true),
                ("🇯🇵ほげ\r\n", "", false, true),
                ("🇯🇵ほげ\r\n", "げ\r\n", false, true),
                ("groß", "SS", true, true),
                ("groß", "SS", false, false),
            ] {
                let s = ByteStream::read(
                    io::Cursor::new(input.as_bytes().to_vec()),
                    src_span,
                    Signals::empty(),
                    stream_type,
                );
                let out = stream_ends_with(s, md.clone(), pat, ci, call_span).unwrap();
                assert_eq!(out.metadata_ref(), md.as_ref());
                let val = out.into_value(call_span).unwrap();
                assert_eq!(val.span(), call_span);
                assert_eq!(val.as_bool().unwrap(), expected);
            }
        }

        // Invalid UTF-8 cases: invalid byte before matching suffix, after prefix, empty pattern,
        // split mid-sequence, and truncated at EOF.
        let invalid_cases: &[(&[u8], &str)] = &[
            (b"hello\xFFworld", "world"),
            (b"hello\xFFworld", "xyz"),
            (b"hello\xFFworld", ""),
            (&[b'a', 0xE0, 0x80, 0xAF, b'z'], "z"),
            (&[b'a', b'b', 0xE2, 0x82], "b"),
            (&[0xF0, 0x9F, 0x98], ""),
        ];

        for &(bad, pat) in invalid_cases {
            let expected_msg = String::from_utf8(bad.to_vec()).unwrap_err().to_string();
            for chunk_size in [1, 2, 3, 64] {
                let unk = ByteStream::read(
                    ChunkedReader {
                        data: bad.to_vec(),
                        pos: 0,
                        chunk_size,
                    },
                    src_span,
                    Signals::empty(),
                    ByteStreamType::Unknown,
                );
                let out = stream_ends_with(unk, md.clone(), pat, false, call_span).unwrap();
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

                let tagged = ByteStream::read(
                    ChunkedReader {
                        data: bad.to_vec(),
                        pos: 0,
                        chunk_size,
                    },
                    src_span,
                    Signals::empty(),
                    ByteStreamType::String,
                );
                let err = stream_ends_with(tagged, md.clone(), pat, false, call_span).unwrap_err();
                assert!(matches!(
                    err,
                    ShellError::NonUtf8Custom { span, ref msg }
                        if span == src_span && msg == &expected_msg
                ));
            }
        }
    }

    #[test]
    fn stream_ends_with_edge_cases_unicode_and_splits() {
        let cases: &[(&str, &str)] = &[
            ("", ""),
            ("", "a"),
            ("abc", ""),
            ("abc", "abcd"),
            ("abc", "abc"),
            ("aaaaab", "aaab"),
            ("aaab", "aaaaab"),
            ("abababac", "ababac"),
            ("éééa", "ééa"),
            ("ééa", "ééa"),
            ("🇯🇵🇯🇵🇯🇵🇺🇸", "🇯🇵🇯🇵🇺🇸"),
            ("🇯🇵🇯🇵🇺🇸", "🇯🇵🇯🇵🇺🇸"),
            // Unicode -i expansions & contractions (including partial suffix inside expanded scalar)
            ("abcß", "cSS"),
            ("abcß", "s"),
            ("abcSS", "cß"),
            ("abcẞ", "css"),
            ("abcİ", "cI\u{0307}"),
            ("abcİ", "\u{0307}"),
            ("abci\u{0307}", "cİ"),
            ("abcﬁ", "cFI"),
            ("abcﬁ", "I"),
            ("abcFILE", "ﬁle"),
            ("abcﬃ", "FFI"),
            ("abcﬆ", "ST"),
            ("abcΐ", "c\u{03B9}\u{0308}\u{0301}"),
            ("abcΐ", "\u{0308}\u{0301}"),
            ("abc\u{03B9}\u{0308}\u{0301}", "cΐ"),
            // 4-byte emoji padding right before 3-byte contraction `K` -> `k` to stress `4*P+3` boundary
            ("😀😀😀😀K", "k"),
            ("😀😀😀😀KKK", "KKK"),
            ("😀😀😀😀kkk", "KKK"),
            ("😀😀😀😀ſ", "S"),
            ("😀😀😀😀s", "ſ"),
            ("abcΩ", "ω"),
            ("abcΣσς", "σσσ"),
        ];

        for &(haystack, pattern) in cases {
            for case_insensitive in [false, true] {
                let expected = ref_ends_with(haystack, pattern, case_insensitive);
                for chunk_size in [1, 2, 3, 7, 13, 64] {
                    let actual = run_stream(
                        ChunkedReader {
                            data: haystack.as_bytes().to_vec(),
                            pos: 0,
                            chunk_size,
                        },
                        pattern,
                        case_insensitive,
                        ByteStreamType::String,
                    );
                    assert_eq!(
                        actual, expected,
                        "chunk mismatch: haystack={haystack:?} pattern={pattern:?} ci={case_insensitive} chunk={chunk_size}"
                    );
                }

                let bytes = haystack.as_bytes();
                for split_at in 0..=bytes.len() {
                    let actual = run_stream(
                        SplitReader {
                            data: bytes.to_vec(),
                            split_at,
                            stage: 0,
                        },
                        pattern,
                        case_insensitive,
                        ByteStreamType::String,
                    );
                    assert_eq!(
                        actual, expected,
                        "split mismatch: haystack={haystack:?} pattern={pattern:?} ci={case_insensitive} split_at={split_at}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_ends_with_large_pattern_across_small_and_alternating_chunks() {
        let base_pat = format!("{}ßİﬁK{}", "AbCd".repeat(2500), "Zz");
        assert!(base_pat.len() > 8192);
        let match_haystack = format!("prefix-before-pattern-😀{base_pat}");
        let mismatch_haystack = format!("prefix-before-pattern-😀X{}", &base_pat[1..]);
        let ci_pat = format!("{}ssi\u{0307}fik{}", "abcd".repeat(2500), "zz");

        for (haystack, pattern, ci) in [
            (&match_haystack, &base_pat, false),
            (&mismatch_haystack, &base_pat, false),
            (&match_haystack, &ci_pat, true),
            (&mismatch_haystack, &ci_pat, true),
        ] {
            let expected = ref_ends_with(haystack, pattern, ci);
            for sizes in [
                vec![13usize, 1024, 3, 4096, 7],
                vec![512, 17, 9000, 1],
                vec![257],
            ] {
                let actual = run_stream(
                    AlternatingChunkReader {
                        data: haystack.as_bytes().to_vec(),
                        pos: 0,
                        sizes: sizes.clone(),
                        idx: 0,
                    },
                    pattern,
                    ci,
                    ByteStreamType::String,
                );
                assert_eq!(
                    actual, expected,
                    "large pattern mismatch ci={ci} sizes={sizes:?}"
                );
            }
        }
    }

    #[test]
    fn stream_ends_with_cell_path_falls_back_to_operate() {
        let span = Span::test_data();
        let stream = ByteStream::read(
            io::Cursor::new(b"hello".to_vec()),
            span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let cell_path = CellPath {
            members: vec![PathMember::test_string("a", false, Casing::Sensitive)],
        };
        let args = Arguments {
            substring: "lo".into(),
            cell_paths: Some(vec![cell_path]),
            case_insensitive: false,
        };
        let out = run(
            args,
            PipelineData::byte_stream(stream, None),
            span,
            &Signals::empty(),
        )
        .unwrap();
        let err = out.into_value(span).unwrap().unwrap_error().unwrap_err();
        assert!(matches!(err, ShellError::IncompatiblePathAccess { .. }));
    }

    #[test]
    fn stream_ends_with_respects_interrupt_signal() {
        let interrupted = Arc::new(AtomicBool::new(true));
        let signals = Signals::new(interrupted);
        let stream = ByteStream::read(
            io::Cursor::new(b"hello world".to_vec()),
            Span::test_data(),
            signals.clone(),
            ByteStreamType::String,
        );
        let err = stream_ends_with(stream, None, "world", false, Span::test_data()).unwrap_err();
        assert!(matches!(err, ShellError::Interrupted { .. }));
        assert!(signals.interrupted());
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_ends_with_child_trimming_and_exit_precedence() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        // Trailing newline trimming on ChildProcess vs non-external Read.
        for (payload, pattern, expected_child, expected_read) in [
            ("hello\n", "hello", true, false),
            ("hello\n", "\n", false, true),
            ("hello\r\n", "hello", true, false),
            ("hello\r\n", "\r\n", false, true),
            ("hello\r", "hello\r", true, true),
            ("hello\r", "\r", true, true),
            ("hello\n\n", "hello\n", true, false),
            ("hello\n\n", "\n\n", false, true),
            ("hello\r\r\n", "hello\r", true, false),
            ("hello\r\r\n", "\r\n", false, true),
        ] {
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
            let val = stream_ends_with(stream, None, pattern, false, Span::test_data())
                .unwrap()
                .into_value(Span::test_data())
                .unwrap()
                .as_bool()
                .unwrap();
            assert_eq!(
                val, expected_child,
                "child trim mismatch for payload={payload:?} pattern={pattern:?}"
            );

            let read_val = run_stream(
                io::Cursor::new(payload.as_bytes().to_vec()),
                pattern,
                false,
                ByteStreamType::Unknown,
            );
            assert_eq!(
                read_val, expected_read,
                "read trim mismatch for payload={payload:?} pattern={pattern:?}"
            );
        }

        // Non-zero exit code takes precedence over match, invalid UTF-8, Binary, and empty pattern.
        for (payload, ty, pat) in [
            (b"hello".as_slice(), ByteStreamType::Unknown, "llo"),
            (b"hello".as_slice(), ByteStreamType::Unknown, "xyz"),
            (b"hello".as_slice(), ByteStreamType::Unknown, ""),
            (b"hello".as_slice(), ByteStreamType::Binary, "llo"),
            (b"hello".as_slice(), ByteStreamType::Binary, ""),
            (b"\xFFhello".as_slice(), ByteStreamType::String, "llo"),
            (b"\xFFhello".as_slice(), ByteStreamType::Unknown, "llo"),
            (b"\xFFrest".as_slice(), ByteStreamType::String, ""),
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
            let err = stream_ends_with(stream, None, pat, false, Span::test_data()).unwrap_err();
            assert!(matches!(
                err,
                ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
            ));
        }
    }

    #[test]
    fn stream_ends_with_differential_fuzz() {
        let mut rng = Xorshift64::new(0xE1D5_0F17_C0DE_0002);
        for case_idx in 0..240 {
            let haystack = random_unicode_string(&mut rng, 40);
            let char_boundaries: Vec<usize> = haystack
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(haystack.len()))
                .collect();

            let suffix_start = char_boundaries[rng.next_usize(char_boundaries.len())];
            let exact_suffix = haystack[suffix_start..].to_string();
            let upper_suffix = exact_suffix.to_uppercase();
            let perturbed = format!("Z{exact_suffix}");
            let rand_pat = random_unicode_string(&mut rng, 12);

            let patterns = [
                "",
                exact_suffix.as_str(),
                upper_suffix.as_str(),
                perturbed.as_str(),
                rand_pat.as_str(),
                "ss",
                "ß",
                "\u{0307}",
            ];

            for &pat in &patterns {
                for ci in [false, true] {
                    let expected = ref_ends_with(&haystack, pat, ci);
                    let chunk_size = [1, 2, 3, 7, 17, 64][rng.next_usize(6)];
                    let actual = run_stream(
                        ChunkedReader {
                            data: haystack.as_bytes().to_vec(),
                            pos: 0,
                            chunk_size,
                        },
                        pat,
                        ci,
                        ByteStreamType::String,
                    );
                    assert_eq!(
                        actual, expected,
                        "fuzz mismatch case={case_idx} haystack={haystack:?} pat={pat:?} ci={ci} chunk={chunk_size}"
                    );
                }
            }
        }
    }
}
