use std::ops::Bound;

use super::Matcher;
use crate::{grapheme_flags, grapheme_flags_const};
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{IntRange, engine::StateWorkingSet, shell_error::generic::GenericError};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

struct Arguments {
    end: bool,
    matcher: Matcher,
    range: Option<Spanned<IntRange>>,
    cell_paths: Option<Vec<CellPath>>,
    graphemes: bool,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct StrIndexOf;

impl Command for StrIndexOf {
    fn name(&self) -> &str {
        "str index-of"
    }

    fn signature(&self) -> Signature {
        Signature::build("str index-of")
            .input_output_types(vec![
                (Type::String, Type::Int),
                (Type::List(Box::new(Type::String)), Type::List(Box::new(Type::Int))),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .required("string", SyntaxShape::String, "The string to find in the input.")
            .switch(
                "regex",
                "Treat the string as a regular expression. With --end, return the last non-overlapping match.",
                None,
            )
            .switch(
                "grapheme-clusters",
                "Count indexes using grapheme clusters (all visible chars have length 1).",
                Some('g'),
            )
            .switch(
                "utf-8-bytes",
                "Count indexes using UTF-8 bytes (default; non-ASCII chars have length 2+).",
                Some('b'),
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, search strings at the given cell paths, and replace with result.",
            )
            .named(
                "range",
                SyntaxShape::Range,
                "Optional start and/or end index. With --regex, text before the start stays visible and the range end acts as the end of the string.",
                Some('r'),
            )
            .switch("end", "Search from the end of the input.", Some('e'))
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Returns start index of first occurrence of string in input, or -1 if no match."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["match", "find", "search"]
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
        let regex = call.has_flag(engine_state, stack, "regex")?;
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            matcher: index_matcher(engine_state, substring, regex)?,
            range: call.get_flag(engine_state, stack, "range")?,
            end: call.has_flag(engine_state, stack, "end")?,
            cell_paths,
            graphemes: grapheme_flags(engine_state, stack, call)?,
        };
        operate(action, args, input, call.head, engine_state.signals())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let substring: Spanned<String> = call.req_const(stack, 0)?;
        let regex = call.has_flag_const(working_set, stack, "regex")?;
        let cell_paths: Vec<CellPath> = call.rest_const(stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);
        let args = Arguments {
            matcher: index_matcher(working_set.permanent(), substring, regex)?,
            range: call.get_flag_const(stack, "range")?,
            end: call.has_flag_const(working_set, stack, "end")?,
            cell_paths,
            graphemes: grapheme_flags_const(working_set, stack, call)?,
        };
        operate(
            action,
            args,
            input,
            call.head,
            working_set.permanent().signals(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Returns index of string in input.",
                example: " 'my_library.rb' | str index-of '.rb'",
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Find the first run of digits using a regular expression.",
                example: r"'part-123.txt' | str index-of --regex '\d+'",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Count length using grapheme clusters.",
                example: "'🇯🇵ほげ ふが ぴよ' | str index-of --grapheme-clusters 'ふが'",
                result: Some(Value::test_int(4)),
            },
            Example {
                description: "A match that falls inside a grapheme cluster is reported as not found.",
                example: "'🇯🇵' | str index-of --grapheme-clusters '🇵'",
                result: Some(Value::test_int(-1)),
            },
            Example {
                description: "Returns index of string in input within a`rhs open range`.",
                example: " '.rb.rb' | str index-of '.rb' --range 1..",
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "Returns index of string in input within a lhs open range.",
                example: " '123456' | str index-of '6' --range ..4",
                result: Some(Value::test_int(-1)),
            },
            Example {
                description: "Returns index of string in input within a range.",
                example: " '123456' | str index-of '3' --range 1..4",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Returns index of string in input.",
                example: " '/this/is/some/path/file.txt' | str index-of '/' -e",
                result: Some(Value::test_int(18)),
            },
            Example {
                description: "Return the index counted in UTF-8 bytes.",
                example: "'🇯🇵ほげ' | str index-of --utf-8-bytes 'ほ'",
                result: Some(Value::test_int(8)),
            },
        ]
    }
}

fn index_matcher(
    engine_state: &EngineState,
    find: Spanned<String>,
    regex: bool,
) -> Result<Matcher, ShellError> {
    if !regex || !find.item.contains(r"\G") {
        return Matcher::new(engine_state, find, regex, false);
    }

    // A restart at a grapheme boundary must be able to suppress \G.
    fancy_regex::RegexBuilder::new(&find.item)
        .allow_input_assertion_overrides(true)
        .build()
        .map(Matcher::Regex)
        .map_err(|err| nu_protocol::engine::invalid_regex_value(&find.item, err, find.span))
}

fn action(
    input: &Value,
    Arguments {
        matcher,
        range,
        end,
        graphemes,
        ..
    }: &Arguments,
    head: Span,
) -> Value {
    match input {
        Value::String { val: s, .. } => {
            let (search_str, start_index) = if let Some(spanned_range) = range {
                let range_span = spanned_range.span;
                let range = &spanned_range.item;

                let window = range.slice_window(s.len());
                if !window.is_contiguous() {
                    return Value::error(
                        ShellError::IncorrectValue {
                            msg: "A stepped range picks separate bytes, and --range needs one \
                                  stretch of the string"
                                .into(),
                            val_span: range_span,
                            call_span: head,
                        },
                        head,
                    );
                }
                // A window that selects nothing has no position, so search the empty stretch
                // where the range starts, kept within the string: `''` is found there.
                let window = if window.span.is_empty() {
                    let start = usize::try_from(range.start().unsigned_abs()).unwrap_or(usize::MAX);
                    let start = if range.start() < 0 {
                        s.len().saturating_sub(start)
                    } else {
                        s.len().min(start)
                    };
                    start..start
                } else {
                    window.span
                };
                let start = window.start;
                let s = s.get(window);

                let s = match s {
                    Some(s) => s,
                    None => {
                        return Value::error(
                            ShellError::OutOfBounds {
                                left_flank: start.to_string(),
                                right_flank: match range.end() {
                                    Bound::Unbounded => "".to_string(),
                                    Bound::Included(end) => format!("={end}"),
                                    Bound::Excluded(end) => format!("<{end}"),
                                },
                                span: range_span,
                            },
                            head,
                        );
                    }
                };
                (s, start)
            } else {
                (s.as_str(), 0)
            };

            let range = start_index..start_index + search_str.len();
            let index = match matcher {
                Matcher::Literal(needle) => {
                    let hit = if *end {
                        search_str.rfind(&needle.item)
                    } else {
                        search_str.find(&needle.item)
                    };
                    hit.map(|i| start_index + i).and_then(|offset| {
                        if *graphemes {
                            grapheme_index(s, &needle.item, range, offset, *end)
                        } else {
                            Some(offset)
                        }
                    })
                }
                Matcher::Regex(regex) => match regex_index(s, regex, range, *end, *graphemes) {
                    Ok(index) => index,
                    Err(err) => {
                        return Value::error(
                            ShellError::Generic(GenericError::new(
                                "Error executing regular expression",
                                err.to_string(),
                                input.span(),
                            )),
                            head,
                        );
                    }
                },
            };
            Value::int(index.map_or(-1, |i| i as i64), head)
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

// Walk graphemes in the full input, even when --range cuts through a cluster.
fn regex_index(
    input: &str,
    regex: &fancy_regex::Regex,
    range: std::ops::Range<usize>,
    from_end: bool,
    graphemes: bool,
) -> Result<Option<usize>, fancy_regex::Error> {
    // Keep the prefix for lookbehind, but stop greedy matches at the range end.
    let haystack = &input[..range.end];
    let mut boundaries = input.grapheme_indices(true).map(|(i, _)| i).peekable();
    let mut index = 0;
    let mut hit = None;
    let mut start = range.start;
    let mut last_end = None;
    let mut continued = true;
    while start <= range.end {
        // Limit the whole match, including any start reset by \K in a lookbehind.
        let search = fancy_regex::RegexInput::new(haystack)
            .range(start..range.end)
            .continue_from_previous_match_end(continued);
        let Some(found) = regex.find_input(search)? else {
            break;
        };
        let offset = found.start();
        let mut valid = true;
        if graphemes {
            while boundaries.next_if(|&i| i < offset).is_some() {
                index += 1;
            }
            let boundary = boundaries.peek().copied().unwrap_or(input.len());
            if boundary != offset {
                // A rejected match may overlap a valid start at the next boundary.
                if boundary <= found.end() {
                    start = boundary;
                    continued = false;
                    continue;
                }
                valid = false;
            }
        }
        let empty = offset == found.end();
        // Like find_iter, skip empty matches immediately following a match.
        if valid && (!empty || last_end != Some(offset)) {
            hit = Some(if graphemes { index } else { offset });
            if !from_end {
                break;
            }
        }
        // Neither a rejected match nor an empty match at the search start moves \G.
        continued = valid && (!empty || offset != start);
        start = found.end();
        last_end = Some(start);
        if empty {
            let Some(c) = input[start..range.end].chars().next() else {
                break;
            };
            start += c.len_utf8();
        }
    }
    Ok(hit)
}

// The first (or last) byte match is already a bound on valid starts. Only
// walk other boundaries if it starts inside a cluster. Use the full input
// for segmentation even when the search range cuts through a cluster.
fn grapheme_index(
    input: &str,
    needle: &str,
    range: std::ops::Range<usize>,
    mut offset: usize,
    from_end: bool,
) -> Option<usize> {
    let mut cursor = GraphemeCursor::new(offset, input.len(), true);
    if !cursor.is_boundary(input, 0).ok()? {
        loop {
            let next = if from_end {
                cursor.prev_boundary(input, 0)
            } else {
                cursor.next_boundary(input, 0)
            };
            offset = next.ok()??;
            if offset < range.start || offset > range.end {
                return None;
            }
            if input[offset..range.end].starts_with(needle) {
                break;
            }
        }
    }
    Some(input[..offset].graphemes(true).count())
}

#[cfg(test)]
mod tests {
    use nu_protocol::ast::RangeInclusion;

    use super::*;
    use super::{Arguments, StrIndexOf, action};

    fn literal(needle: &str) -> Matcher {
        Matcher::Literal(needle.to_owned().into_spanned(Span::test_data()))
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrIndexOf)
    }

    #[test]
    fn returns_index_of_substring() {
        let word = Value::test_string("Cargo.tomL");

        let options = Arguments {
            matcher: literal(".tomL"),
            range: None,
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());

        assert_eq!(actual, Value::test_int(5));
    }
    #[test]
    fn index_of_does_not_exist_in_string() {
        let word = Value::test_string("Cargo.tomL");

        let options = Arguments {
            matcher: literal("Lm"),
            range: None,
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());

        assert_eq!(actual, Value::test_int(-1));
    }

    #[test]
    fn returns_index_of_next_substring() {
        let word = Value::test_string("Cargo.Cargo");
        let range = IntRange::new(
            Value::int(1, Span::test_data()),
            Value::nothing(Span::test_data()),
            Value::nothing(Span::test_data()),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal("Cargo"),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(6));
    }

    #[test]
    fn index_does_not_exist_due_to_end_index() {
        let word = Value::test_string("Cargo.Banana");
        let range = IntRange::new(
            Value::nothing(Span::test_data()),
            Value::nothing(Span::test_data()),
            Value::int(5, Span::test_data()),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal("Banana"),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(-1));
    }

    #[test]
    fn returns_index_of_nums_in_middle_due_to_index_limit_from_both_ends() {
        let word = Value::test_string("123123123");
        let range = IntRange::new(
            Value::int(2, Span::test_data()),
            Value::nothing(Span::test_data()),
            Value::int(6, Span::test_data()),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal("123"),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(3));
    }

    #[test]
    fn index_does_not_exists_due_to_strict_bounds() {
        let word = Value::test_string("123456");
        let range = IntRange::new(
            Value::int(2, Span::test_data()),
            Value::nothing(Span::test_data()),
            Value::int(5, Span::test_data()),
            RangeInclusion::RightExclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal("1"),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(-1));
    }

    #[test]
    fn use_utf8_bytes() {
        let word = Value::string(String::from("🇯🇵ほげ ふが ぴよ"), Span::test_data());

        let options = Arguments {
            matcher: literal("ふが"),
            range: None,
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(15));
    }

    #[test]
    fn index_is_not_a_char_boundary() {
        let word = Value::string(String::from("💛"), Span::test_data());

        let range = IntRange::new(
            Value::int(0, Span::test_data()),
            Value::int(1, Span::test_data()),
            Value::int(2, Span::test_data()),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal(""),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert!(actual.is_error());
    }

    #[test]
    fn index_is_out_of_bounds() {
        let word = Value::string(String::from("hello"), Span::test_data());

        let range = IntRange::new(
            Value::int(-1, Span::test_data()),
            Value::int(1, Span::test_data()),
            Value::int(3, Span::test_data()),
            RangeInclusion::Inclusive,
            Span::test_data(),
        )
        .expect("valid range");

        let spanned_range = Spanned {
            item: range,
            span: Span::test_data(),
        };

        let options = Arguments {
            matcher: literal("h"),

            range: Some(spanned_range),
            cell_paths: None,
            end: false,
            graphemes: false,
        };

        let actual = action(&word, &options, Span::test_data());
        assert_eq!(actual, Value::test_int(-1));
    }
}
