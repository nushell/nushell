use super::{finish_utf8_stream, maybe_fold_case, stream_utf8_chunks};
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, PipelineMetadata, Signals};
use nu_utils::IgnoreCaseExt;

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

pub struct StrStartsWith;

impl Command for StrStartsWith {
    fn name(&self) -> &str {
        "str starts-with"
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::Nothing
    }

    fn signature(&self) -> Signature {
        Signature::build("str starts-with")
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
        "Check if an input starts with a string."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["prefix", "match", "find", "search"]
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
        let substring: Spanned<String> = call.req(engine_state, stack, 0)?;
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            substring: substring.item,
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
        let substring: Spanned<String> = call.req_const(stack, 0)?;
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            substring: substring.item,
            cell_paths,
            case_insensitive: call.has_flag_const(working_set, stack, "ignore-case")?,
        };
        run(args, input, call.head, working_set.permanent().signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Checks if input string starts with 'my'.",
                example: "'my_library.rb' | str starts-with 'my'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Checks if input string starts with 'Car'.",
                example: "'Cargo.toml' | str starts-with 'Car'",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Checks if input string starts with '.toml'.",
                example: "'Cargo.toml' | str starts-with '.toml'",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "Checks if input string starts with 'cargo', case-insensitive.",
                example: "'Cargo.toml' | str starts-with --ignore-case 'cargo'",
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
        return stream_starts_with(
            stream,
            metadata,
            &args.substring,
            args.case_insensitive,
            head,
        );
    }

    operate(action, args, input, head, signals)
}

pub(super) fn stream_starts_with(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    substring: &str,
    case_insensitive: bool,
    head: Span,
) -> Result<PipelineData, ShellError> {
    let stream_span = stream.span();
    let folded = maybe_fold_case(substring, case_insensitive);
    let pattern = folded.as_bytes();

    let mut matched = 0usize;
    let mut decided = pattern.is_empty().then_some(true);

    let outcome = stream_utf8_chunks(stream, false, |chunk| {
        if decided.is_some() {
            return;
        }
        // Every char folds to at least one byte, so the next `rest.len()` chars are enough to decide.
        let rest = &pattern[matched..];
        let end = chunk
            .char_indices()
            .nth(rest.len())
            .map_or(chunk.len(), |(i, _)| i);
        let piece = maybe_fold_case(&chunk[..end], case_insensitive);
        let piece = piece.as_bytes();
        if piece.len() >= rest.len() {
            decided = Some(piece.starts_with(rest));
        } else if rest.starts_with(piece) {
            matched += piece.len();
        } else {
            decided = Some(false);
        }
    })?;

    finish_utf8_stream(outcome, head, stream_span, metadata, || {
        Value::bool(decided.unwrap_or(false), head)
    })
}

fn action(
    input: &Value,
    Arguments {
        substring,
        case_insensitive,
        ..
    }: &Arguments,
    head: Span,
) -> Value {
    match input {
        Value::String { val: s, .. } => {
            let starts_with = if *case_insensitive {
                s.to_folded_case().starts_with(&substring.to_folded_case())
            } else {
                s.starts_with(substring)
            };
            Value::bool(starts_with, head)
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
mod tests {
    use super::*;
    use crate::strings::str_::{
        AlternatingChunkReader, ChunkedReader, check_chunks_and_splits, next_usize,
        random_unicode_string, run_stream_predicate,
    };
    use rand_chacha::{ChaCha8Rng, rand_core::SeedableRng};

    fn ref_starts_with(haystack: &str, pattern: &str, case_insensitive: bool) -> bool {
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

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrStartsWith)
    }

    #[test]
    fn stream_starts_with_edge_cases_unicode_and_splits() {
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
            // Unicode -i expansions & contractions
            ("ßabc", "SSa"),
            ("ßabc", "s"),
            ("SSabc", "ßa"),
            ("ẞabc", "ssa"),
            ("İabc", "i\u{0307}A"),
            ("İabc", "i"),
            ("i\u{0307}abc", "İa"),
            ("ﬁle", "FIl"),
            ("ﬁle", "f"),
            ("FILE", "ﬁl"),
            ("ﬃx", "FFIx"),
            ("ﬆop", "STo"),
            ("ΐx", "\u{03B9}\u{0308}\u{0301}X"),
            ("ΐx", "\u{03B9}\u{0308}"),
            ("\u{03B9}\u{0308}\u{0301}x", "ΐX"),
            ("Kelvin", "ke"),
            ("kelvin", "KE"),
            ("ſtop", "ST"),
            ("stop", "ſT"),
            ("Ωmega", "ωm"),
            ("Σσς", "σσσ"),
        ];

        check_chunks_and_splits(stream_starts_with, ref_starts_with, cases);
    }

    #[test]
    fn stream_starts_with_large_pattern_across_small_and_alternating_chunks() {
        let base_pat = format!("{}ßİﬁK{}", "AbCd".repeat(2500), "Zz");
        assert!(base_pat.len() > 8192);
        let match_haystack = format!("{base_pat}trailing-data-after-pattern");
        let mismatch_haystack = format!("{}Xtrailing", &base_pat[..base_pat.len() - 1]);
        let ci_pat = format!("{}ssi\u{0307}fik{}", "abcd".repeat(2500), "zz");

        for (haystack, pattern, ci) in [
            (&match_haystack, &base_pat, false),
            (&mismatch_haystack, &base_pat, false),
            (&match_haystack, &ci_pat, true),
            (&mismatch_haystack, &ci_pat, true),
        ] {
            let expected = ref_starts_with(haystack, pattern, ci);
            for sizes in [
                vec![13usize, 1024, 3, 4096, 7],
                vec![512, 17, 9000, 1],
                vec![257],
            ] {
                let actual = run_stream_predicate(
                    stream_starts_with,
                    AlternatingChunkReader {
                        data: std::io::Cursor::new(haystack.as_bytes().to_vec()),
                        sizes: sizes.clone().into_iter().cycle(),
                    },
                    pattern,
                    ci,
                );
                assert_eq!(
                    actual, expected,
                    "large pattern mismatch ci={ci} sizes={sizes:?}"
                );
            }
        }
    }

    #[test]
    fn stream_starts_with_differential_fuzz() {
        let mut rng = ChaCha8Rng::seed_from_u64(0x57A1_7517_C0DE_0001);
        for case_idx in 0..240 {
            let haystack = random_unicode_string(&mut rng, 40);
            let char_boundaries: Vec<usize> = haystack
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(haystack.len()))
                .collect();

            let prefix_end = char_boundaries[next_usize(&mut rng, char_boundaries.len())];
            let exact_prefix = haystack[..prefix_end].to_string();
            let upper_prefix = exact_prefix.to_uppercase();
            let perturbed = format!("{exact_prefix}Z");
            let rand_pat = random_unicode_string(&mut rng, 12);

            let patterns = [
                "",
                exact_prefix.as_str(),
                upper_prefix.as_str(),
                perturbed.as_str(),
                rand_pat.as_str(),
                "ss",
                "ß",
                "i\u{0307}",
            ];

            for &pat in &patterns {
                for ci in [false, true] {
                    let expected = ref_starts_with(&haystack, pat, ci);
                    let chunk_size = [1, 2, 3, 7, 17, 64][next_usize(&mut rng, 6)];
                    let actual = run_stream_predicate(
                        stream_starts_with,
                        ChunkedReader {
                            data: haystack.as_bytes().to_vec(),
                            pos: 0,
                            chunk_size,
                        },
                        pat,
                        ci,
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
