use super::{finish_utf8_stream, maybe_fold_case, stream_utf8_chunks};
use memchr::memmem;
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, PipelineMetadata, Signals};
use nu_utils::IgnoreCaseExt;

#[derive(Clone)]
pub struct StrContains;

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

impl Command for StrContains {
    fn name(&self) -> &str {
        "str contains"
    }

    fn signature(&self) -> Signature {
        Signature::build("str contains")
            .input_output_types(vec![
                (Type::String, Type::Bool),
                // TODO figure out cell-path type behavior
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
                (Type::List(Box::new(Type::String)), Type::List(Box::new(Type::Bool)))
            ])
            .required("string", SyntaxShape::String, "The substring to find.")
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, check strings at the given cell paths, and replace with result.",
            )
            .switch("ignore-case", "Search is case insensitive.", Some('i'))
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Checks if string input contains a substring."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["substring", "match", "find", "search"]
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
                description: "Check if input contains string.",
                example: "'my_library.rb' | str contains '.rb'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Check if input contains string case insensitive.",
                example: "'my_library.rb' | str contains --ignore-case '.RB'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Check if input contains string in a record.",
                example: "{ ColA: test, ColB: 100 } | str contains 'e' ColA",
                result: Some(Value::test_record(record! {
                    "ColA" => Value::test_bool(true),
                    "ColB" => Value::test_int(100),
                })),
            },
            Example {
                description: "Check if input contains string in a table.",
                example: " [[ColA ColB]; [test 100]] | str contains --ignore-case 'E' ColA",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_bool(true),
                    "ColB" => Value::test_int(100),
                })])),
            },
            Example {
                description: "Check if input contains string in a table.",
                example: " [[ColA ColB]; [test hello]] | str contains 'e' ColA ColB",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_bool(true),
                    "ColB" => Value::test_bool(true),
                })])),
            },
            Example {
                description: "Check if input string contains 'banana'.",
                example: "'hello' | str contains 'banana'",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "Check if list contains string.",
                example: "[one two three] | str contains o",
                result: Some(Value::test_list(vec![
                    Value::test_bool(true),
                    Value::test_bool(true),
                    Value::test_bool(false),
                ])),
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
        return stream_contains(
            stream,
            metadata,
            &args.substring,
            args.case_insensitive,
            head,
        );
    }

    operate(action, args, input, head, signals)
}

/// Amortized O(n)-time, O(pattern.len())-memory streaming substring matcher.
struct StreamContainsMatcher<'a> {
    finder: memmem::Finder<'a>,
    pattern_len: usize,
    overlap_len: usize,
    compact_threshold: usize,
    tail: Vec<u8>,
    found: bool,
}

impl<'a> StreamContainsMatcher<'a> {
    fn new(pattern: &'a [u8]) -> Self {
        let pattern_len = pattern.len();
        Self {
            finder: memmem::Finder::new(pattern),
            pattern_len,
            overlap_len: pattern_len.saturating_sub(1),
            compact_threshold: pattern_len.saturating_mul(2),
            tail: Vec::new(),
            found: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.found || bytes.is_empty() {
            return;
        }
        if bytes.len() >= self.pattern_len {
            if !self.tail.is_empty() {
                self.tail.extend_from_slice(&bytes[..self.overlap_len]);
                if self.finder.find(&self.tail).is_some() {
                    self.found = true;
                    self.tail.clear();
                    return;
                }
            }
            if self.finder.find(bytes).is_some() {
                self.found = true;
                self.tail.clear();
                return;
            }
            self.tail.clear();
            if self.overlap_len > 0 {
                self.tail
                    .extend_from_slice(&bytes[bytes.len() - self.overlap_len..]);
            }
        } else {
            self.tail.extend_from_slice(bytes);
            if self.tail.len() >= self.compact_threshold {
                if self.finder.find(&self.tail).is_some() {
                    self.found = true;
                    self.tail.clear();
                    return;
                }
                let keep_from = self.tail.len() - self.overlap_len;
                self.tail.copy_within(keep_from.., 0);
                self.tail.truncate(self.overlap_len);
            }
        }
    }

    fn finish(self) -> bool {
        self.found
            || (self.tail.len() >= self.pattern_len && self.finder.find(&self.tail).is_some())
    }
}

pub(super) fn stream_contains(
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

    let mut matcher = StreamContainsMatcher::new(pattern);
    let mut fold_buf = String::new();

    let outcome = stream_utf8_chunks(stream, false, |chunk| {
        if matcher.found || chunk.is_empty() {
            return;
        }
        if !case_insensitive {
            matcher.feed(chunk.as_bytes());
        } else if chunk.is_ascii() {
            fold_buf.clear();
            fold_buf.push_str(chunk);
            fold_buf.make_ascii_lowercase();
            matcher.feed(fold_buf.as_bytes());
        } else {
            let folded_chunk = chunk.to_folded_case();
            matcher.feed(folded_chunk.as_bytes());
        }
    })?;

    finish_utf8_stream(outcome, head, stream_span, metadata, || {
        Value::bool(matcher.finish(), head)
    })
}

fn action(
    input: &Value,
    Arguments {
        case_insensitive,
        substring,
        ..
    }: &Arguments,
    head: Span,
) -> Value {
    match input {
        Value::String { val, .. } => Value::bool(
            if *case_insensitive {
                val.to_folded_case()
                    .contains(substring.to_folded_case().as_str())
            } else {
                val.contains(substring)
            },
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
    use crate::strings::str_::{
        AlternatingChunkReader, ChunkedReader, SplitReader, Xorshift64, random_unicode_string,
    };
    use nu_protocol::ByteStreamType;
    use std::io;

    fn ref_contains(haystack: &str, pattern: &str, case_insensitive: bool) -> bool {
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
        let out = stream_contains(stream, None, pattern, case_insensitive, span)
            .expect("stream_contains should succeed");
        match out.into_value(span).expect("value should not error") {
            Value::Bool { val, .. } => val,
            other => panic!("expected bool, got {other:?}"),
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrContains)
    }

    #[test]
    fn stream_contains_edge_cases_unicode_and_splits() {
        let cases: &[(&str, &str)] = &[
            ("", ""),
            ("", "a"),
            ("abc", ""),
            ("abc", "abcd"),
            ("abc", "abc"),
            ("abc", "b"),
            ("aaaaab", "aaab"),
            ("aaab", "aaaaab"),
            ("abababac", "ababac"),
            ("xxabababacyy", "ababac"),
            ("éééa", "ééa"),
            ("xxéééayy", "ééa"),
            ("🇯🇵🇯🇵🇯🇵🇺🇸", "🇯🇵🇯🇵🇺🇸"),
            ("a🇯🇵🇯🇵🇯🇵🇺🇸b", "🇯🇵🇯🇵🇺🇸"),
            // Unicode -i expansions & contractions
            ("xßy", "SS"),
            ("xßy", "sy"),
            ("xSSy", "ß"),
            ("xẞy", "ss"),
            ("xİy", "i\u{0307}"),
            ("xİy", "\u{0307}Y"),
            ("xi\u{0307}y", "İ"),
            ("xﬁy", "FI"),
            ("xﬁo", "IO"),
            ("xFIo", "ﬁ"),
            ("xﬃy", "FFI"),
            ("xﬆy", "ST"),
            ("xΐy", "\u{03B9}\u{0308}\u{0301}"),
            ("xΐy", "\u{0308}\u{0301}Y"),
            ("x\u{03B9}\u{0308}\u{0301}y", "ΐ"),
            ("xKy", "k"),
            ("xky", "K"),
            ("xſy", "S"),
            ("xsy", "ſ"),
            ("xΩy", "ω"),
            ("xΣσςy", "σσσ"),
        ];

        for &(haystack, pattern) in cases {
            for case_insensitive in [false, true] {
                let expected = ref_contains(haystack, pattern, case_insensitive);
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
    fn stream_contains_large_pattern_compaction_and_alternating_chunks() {
        let base_pat = format!("{}ßİﬁK{}", "AbCd".repeat(2500), "Zz");
        assert!(base_pat.len() > 8192);
        let pad = "0123456789".repeat(3000); // 30 KiB padding to force multiple compactions
        let match_mid = format!("{pad}{base_pat}{pad}");
        let match_end = format!("{pad}{base_pat}");
        let mismatch = format!(
            "{pad}{}X{}{pad}",
            &base_pat[..base_pat.len() / 2],
            &base_pat[base_pat.len() / 2 + 1..]
        );
        let ci_pat = format!("{}ssi\u{0307}fik{}", "abcd".repeat(2500), "zz");

        for (haystack, pattern, ci) in [
            (&match_mid, &base_pat, false),
            (&match_end, &base_pat, false),
            (&mismatch, &base_pat, false),
            (&match_mid, &ci_pat, true),
            (&match_end, &ci_pat, true),
            (&mismatch, &ci_pat, true),
        ] {
            let expected = ref_contains(haystack, pattern, ci);
            for sizes in [
                vec![512usize, 1024, 2048, 307],
                vec![3000, 12000, 777, 15000, 19],
                vec![4096, 17, 4096, 11000],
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

        // Explicitly exercise the matcher transition from unsearched small-chunk tail
        // (`pattern_len <= tail.len() < 2 * pattern_len`) directly into a `>= pattern_len` chunk.
        let mut matcher = StreamContainsMatcher::new(b"abcdef");
        matcher.feed(b"xxab"); // tail len 4 < 6
        matcher.feed(b"cdefyy"); // bytes.len() == 6 >= pattern_len, match spans tail+bytes
        assert!(matcher.finish());

        let mut matcher2 = StreamContainsMatcher::new(b"abcdef");
        matcher2.feed(b"xxabc"); // tail len 5
        matcher2.feed(b"def"); // tail len 8 (6 <= 8 < 12), not compacted yet
        matcher2.feed(b"0123456789"); // bytes.len() >= 6, match sits completely inside old tail
        assert!(matcher2.finish());
    }

    #[test]
    fn stream_contains_differential_fuzz() {
        let mut rng = Xorshift64::new(0xC017_A115_C0DE_0003);
        for case_idx in 0..240 {
            let haystack = random_unicode_string(&mut rng, 45);
            let char_boundaries: Vec<usize> = haystack
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(haystack.len()))
                .collect();

            let i1 = rng.next_usize(char_boundaries.len());
            let i2 = rng.next_usize(char_boundaries.len());
            let (start, end) = if i1 <= i2 {
                (char_boundaries[i1], char_boundaries[i2])
            } else {
                (char_boundaries[i2], char_boundaries[i1])
            };
            let exact_slice = haystack[start..end].to_string();
            let upper_slice = exact_slice.to_uppercase();
            let perturbed = format!("{exact_slice}Z");
            let rand_pat = random_unicode_string(&mut rng, 10);

            let patterns = [
                "",
                exact_slice.as_str(),
                upper_slice.as_str(),
                perturbed.as_str(),
                rand_pat.as_str(),
                "ss",
                "ß",
                "i\u{0307}",
            ];

            for &pat in &patterns {
                for ci in [false, true] {
                    let expected = ref_contains(&haystack, pat, ci);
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
