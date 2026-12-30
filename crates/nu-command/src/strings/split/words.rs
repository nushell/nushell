use super::TextReader;
use crate::{grapheme_flags, grapheme_flags_const};
use fancy_regex::Regex;
use nu_engine::command_prelude::*;
use nu_protocol::ListStream;
use std::sync::LazyLock;

use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub struct SplitWords;

impl Command for SplitWords {
    fn name(&self) -> &str {
        "split words"
    }

    fn signature(&self) -> Signature {
        Signature::build("split words")
            .input_output_types(vec![
                (Type::String, Type::List(Box::new(Type::String))),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::List(Box::new(Type::String))))
                ),
            ])
            .allow_variants_without_examples(true)
            .category(Category::Strings)
            // .switch(
            //     "ignore-hyphenated",
            //     "ignore hyphenated words, splitting at the hyphen",
            //     Some('i'),
            // )
            // .switch(
            //     "ignore-apostrophes",
            //     "ignore apostrophes in words by removing them",
            //     Some('a'),
            // )
            // .switch(
            //     "ignore-punctuation",
            //     "ignore punctuation around words by removing them",
            //     Some('p'),
            // )
            .named(
                "min-word-length",
                SyntaxShape::Int,
                "The minimum word length.",
                Some('l'),
            )
            .switch(
                "grapheme-clusters",
                "Measure word length in grapheme clusters (requires -l).",
                Some('g'),
            )
            .switch(
                "utf-8-bytes",
                "Measure word length in UTF-8 bytes (default; requires -l; non-ASCII chars are length 2+).",
                Some('b'),
            )
    }

    fn description(&self) -> &str {
        "Split a string's words into separate rows."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["separate", "divide"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split the string's words into separate rows.",
                example: "'hello world' | split words",
                result: Some(Value::list(
                    vec![Value::test_string("hello"), Value::test_string("world")],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Split the string's words, of at least 3 characters, into separate rows.",
                example: "'hello to the world' | split words --min-word-length 3",
                result: Some(Value::list(
                    vec![
                        Value::test_string("hello"),
                        Value::test_string("the"),
                        Value::test_string("world"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "A real-world example of splitting words.",
                example: "http get https://www.gutenberg.org/files/11/11-0.txt | str downcase | split words --min-word-length 2 | uniq --count | sort-by count --reverse | first 10",
                result: None,
            },
            Example {
                description: "Measure the minimum word length in grapheme clusters, so a wide character counts once.",
                example: "'漢字 test' | split words --min-word-length 4 --grapheme-clusters",
                result: Some(Value::test_list(vec![Value::test_string("test")])),
            },
            Example {
                description: "Measure the minimum word length in UTF-8 bytes, so a wide character counts more.",
                example: "'漢字 test' | split words --min-word-length 4 --utf-8-bytes",
                result: Some(Value::test_list(vec![
                    Value::test_string("漢字"),
                    Value::test_string("test"),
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
        let word_length: Option<usize> = call.get_flag(engine_state, stack, "min-word-length")?;
        let has_grapheme = call.has_flag(engine_state, stack, "grapheme-clusters")?;
        let has_utf8 = call.has_flag(engine_state, stack, "utf-8-bytes")?;
        let graphemes = grapheme_flags(engine_state, stack, call)?;

        let args = Arguments {
            word_length,
            has_grapheme,
            has_utf8,
            graphemes,
        };
        split_words(engine_state, call, input, args)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let word_length: Option<usize> = call.get_flag_const(stack, "min-word-length")?;
        let has_grapheme = call.has_flag_const(working_set, stack, "grapheme-clusters")?;
        let has_utf8 = call.has_flag_const(working_set, stack, "utf-8-bytes")?;
        let graphemes = grapheme_flags_const(working_set, stack, call)?;

        let args = Arguments {
            word_length,
            has_grapheme,
            has_utf8,
            graphemes,
        };
        split_words(working_set.permanent(), call, input, args)
    }
}

struct Arguments {
    word_length: Option<usize>,
    has_grapheme: bool,
    has_utf8: bool,
    graphemes: bool,
}

fn split_words(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
    args: Arguments,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    // let ignore_hyphenated = call.has_flag(engine_state, stack, "ignore-hyphenated")?;
    // let ignore_apostrophes = call.has_flag(engine_state, stack, "ignore-apostrophes")?;
    // let ignore_punctuation = call.has_flag(engine_state, stack, "ignore-punctuation")?;

    if args.word_length.is_none() {
        if args.has_grapheme {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: "--grapheme-clusters (-g) requires --min-word-length (-l)".to_string(),
                span,
            });
        }
        if args.has_utf8 {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: "--utf-8-bytes (-b) requires --min-word-length (-l)".to_string(),
                span,
            });
        }
    }

    if let PipelineData::ByteStream(stream, metadata) = input {
        let src_span = stream.span();
        let iter = StreamWords {
            reader: TextReader::new(stream, span),
            pending_text: String::new(),
            words: Vec::new().into_iter(),
            word_length: args.word_length,
            graphemes: args.graphemes,
            done: false,
        };
        return Ok(PipelineData::list_stream(
            ListStream::new(iter, src_span, engine_state.signals().clone()),
            metadata,
        ));
    }

    input.map(
        move |x| split_words_helper(&x, args.word_length, span, args.graphemes),
        engine_state.signals(),
    )
}

/// Matches every character that is not a Unicode letter, number or apostrophe.
/// `[^A-Za-z\']` and `[^[:alpha:]\']` would only keep ASCII letters.
/// Compiled once because compiling a Unicode class costs about 200 µs.
static NON_WORD_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}\']").expect("regular expression error"));

/// Splits a byte stream into words without collecting it first.
struct StreamWords {
    reader: TextReader,
    /// The start of a word that the next chunk may continue.
    pending_text: String,
    /// Words from the last chunk that weren't returned yet.
    words: std::vec::IntoIter<Value>,
    word_length: Option<usize>,
    graphemes: bool,
    done: bool,
}

impl StreamWords {
    fn read_words(&mut self) -> Result<(), Value> {
        let searched = self.pending_text.len();
        self.done = !self.reader.read_into(&mut self.pending_text)?;

        // Text up to the last separator can't change anymore. The text before `searched` has none.
        let ready_end = if self.done {
            self.pending_text.len()
        } else {
            let new_text = &self.pending_text[searched..];
            new_text
                .char_indices()
                .rev()
                .map(|(idx, ch)| idx..idx + ch.len_utf8())
                .find(|range| {
                    NON_WORD_CHARS
                        .is_match(&new_text[range.clone()])
                        .unwrap_or(false)
                })
                .map_or(0, |range| searched + range.end)
        };
        self.words = words(
            &self.pending_text[..ready_end],
            self.word_length,
            self.graphemes,
            self.reader.src_span,
        )
        .into_iter();
        self.pending_text.drain(..ready_end);
        Ok(())
    }
}

impl Iterator for StreamWords {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(word) = self.words.next() {
                return Some(word);
            }
            if self.done {
                return None;
            }
            if let Err(err) = self.read_words() {
                self.done = true;
                return Some(err);
            }
        }
    }
}

/// Returns the words in `text` that are at least `word_length` bytes or graphemes long.
fn words(text: &str, word_length: Option<usize>, graphemes: bool, span: Span) -> Vec<Value> {
    NON_WORD_CHARS
        .replace_all(text, " ")
        .split(' ')
        .filter(|word| !word.is_empty())
        .filter(|word| {
            word_length.is_none_or(|min| {
                let len = if graphemes {
                    word.graphemes(true).count()
                } else {
                    word.len()
                };
                len >= min
            })
        })
        .map(|word| Value::string(word, span))
        .collect()
}

fn split_words_helper(v: &Value, word_length: Option<usize>, span: Span, graphemes: bool) -> Value {
    let v_span = v.span();

    match v {
        Value::Error { error, .. } => Value::error(*error.clone(), v_span),
        v => {
            let v_span = v.span();
            if let Ok(s) = v.as_str() {
                Value::list(words(s, word_length, graphemes, v_span), v_span)
            } else {
                Value::error(
                    ShellError::OnlySupportsThisInputType {
                        exp_input_type: "string".into(),
                        wrong_type: v.get_type().to_string(),
                        dst_span: span,
                        src_span: v_span,
                    },
                    v_span,
                )
            }
        }
    }
}

// original at least 1 char long
// curl -sL "https://www.gutenberg.org/files/11/11-0.txt" | tr '[:upper:]' '[:lower:]' | grep -oE "[a-z\']{1,}" | ^sort | ^uniq -c | ^sort -nr | head -n 10
// benchmark INCLUDING DOWNLOAD: 1sec 253ms 91µs 511ns
//    1839 the
//     942 and
//     811 to
//     695 a
//     638 of
//     610 it
//     553 she
//     546 i
//     486 you
//     462 said

// original at least 2 chars long
// curl -sL "https://www.gutenberg.org/files/11/11-0.txt" | tr '[:upper:]' '[:lower:]' | grep -oE "[a-z\']{2,}" | ^sort | ^uniq -c | ^sort -nr | head -n 10
//    1839 the
//     942 and
//     811 to
//     638 of
//     610 it
//     553 she
//     486 you
//     462 said
//     435 in
//     403 alice

// regex means, replace everything that is not A-Z or a-z or ' with a space
// ❯ $contents | str replace "[^A-Za-z\']" " " -a | split row ' ' | where ($it | str length) > 1 | uniq -i -c | sort-by count --reverse | first 10
// benchmark: 1sec 775ms 471µs 600ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1839 │
// │ 1 │ and   │   942 │
// │ 2 │ to    │   811 │
// │ 3 │ of    │   638 │
// │ 4 │ it    │   610 │
// │ 5 │ she   │   553 │
// │ 6 │ you   │   486 │
// │ 7 │ said  │   462 │
// │ 8 │ in    │   435 │
// │ 9 │ alice │   403 │
// ╰───┴───────┴───────╯

// $alice |str replace "[^A-Za-z\']" " " -a | split row ' ' | uniq -i -c | sort-by count --reverse | first 10
// benchmark: 1sec 518ms 701µs 200ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1839 │
// │ 1 │ and   │   942 │
// │ 2 │ to    │   811 │
// │ 3 │ a     │   695 │
// │ 4 │ of    │   638 │
// │ 5 │ it    │   610 │
// │ 6 │ she   │   553 │
// │ 7 │ i     │   546 │
// │ 8 │ you   │   486 │
// │ 9 │ said  │   462 │
// ├───┼───────┼───────┤
// │ # │ value │ count │
// ╰───┴───────┴───────╯

// s.unicode_words()
// $alice | str downcase | split words | sort | uniq -c | sort-by count | reverse | first 10
// benchmark: 4sec 965ms 285µs 800ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1839 │
// │ 1 │ and   │   941 │
// │ 2 │ to    │   811 │
// │ 3 │ a     │   695 │
// │ 4 │ of    │   638 │
// │ 5 │ it    │   542 │
// │ 6 │ she   │   538 │
// │ 7 │ said  │   460 │
// │ 8 │ in    │   434 │
// │ 9 │ you   │   426 │
// ├───┼───────┼───────┤
// │ # │ value │ count │
// ╰───┴───────┴───────╯

// trim_to_words
// benchmark: 5sec 992ms 76µs 200ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1829 │
// │ 1 │ and   │   918 │
// │ 2 │ to    │   801 │
// │ 3 │ a     │   689 │
// │ 4 │ of    │   632 │
// │ 5 │ she   │   537 │
// │ 6 │ it    │   493 │
// │ 7 │ said  │   457 │
// │ 8 │ in    │   430 │
// │ 9 │ you   │   413 │
// ├───┼───────┼───────┤
// │ # │ value │ count │
// ╰───┴───────┴───────╯

// fn trim_to_words(content: String) -> std::vec::Vec<std::string::String> {
//     let content: Vec<String> = content
//         .to_lowercase()
//         .replace(&['-'][..], " ")
//         //should 's be replaced?
//         .replace("'s", "")
//         .replace(
//             &[
//                 '(', ')', ',', '\"', '.', ';', ':', '=', '[', ']', '{', '}', '-', '_', '/', '\'',
//                 '’', '?', '!', '“', '‘',
//             ][..],
//             "",
//         )
//         .split_whitespace()
//         .map(String::from)
//         .collect::<Vec<String>>();
//     content
// }

// split_whitespace()
// benchmark: 9sec 379ms 790µs 900ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1683 │
// │ 1 │ and   │   783 │
// │ 2 │ to    │   778 │
// │ 3 │ a     │   667 │
// │ 4 │ of    │   605 │
// │ 5 │ she   │   485 │
// │ 6 │ said  │   416 │
// │ 7 │ in    │   406 │
// │ 8 │ it    │   357 │
// │ 9 │ was   │   329 │
// ├───┼───────┼───────┤
// │ # │ value │ count │
// ╰───┴───────┴───────╯

// current
// $alice | str downcase | split words | uniq -c | sort-by count --reverse | first 10
// benchmark: 1sec 481ms 604µs 700ns
// ╭───┬───────┬───────╮
// │ # │ value │ count │
// ├───┼───────┼───────┤
// │ 0 │ the   │  1839 │
// │ 1 │ and   │   942 │
// │ 2 │ to    │   811 │
// │ 3 │ a     │   695 │
// │ 4 │ of    │   638 │
// │ 5 │ it    │   610 │
// │ 6 │ she   │   553 │
// │ 7 │ i     │   546 │
// │ 8 │ you   │   486 │
// │ 9 │ said  │   462 │
// ├───┼───────┼───────┤
// │ # │ value │ count │
// ╰───┴───────┴───────╯

#[cfg(test)]
mod test {
    use super::*;
    use crate::strings::str_::ChunkedReader;
    use nu_protocol::{ByteStream, ByteStreamType, Signals};
    use nu_test_support::prelude::{Result, *};
    use std::io::Read;

    #[test]
    fn test_incompat_flags() -> Result {
        test()
            .run("'a' | split words -bg -l 2")
            .expect_error_code_eq("nu::shell::incompatible_parameters")
    }

    #[test]
    fn test_incompat_flags_2() -> Result {
        test()
            .run("'a' | split words -g")
            .expect_error_code_eq("nu::shell::incompatible_parameters")
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SplitWords)
    }
    #[test]
    fn list_of_strings() -> Result {
        test()
            .run("['a-b c1' \"it's ok\"] | split words")
            .expect_value_eq([vec!["a", "b", "c1"], vec!["it's", "ok"]])
    }

    #[test]
    fn mixed_letter_number() -> Result {
        test()
            .run(r#"echo "a1 b2 c3" | split words"#)
            .expect_value_eq(["a1", "b2", "c3"])
    }
    fn stream(reader: impl std::io::Read + Send + 'static) -> PipelineData {
        let stream = ByteStream::read(
            reader,
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::Unknown,
        );
        PipelineData::byte_stream(stream, None)
    }

    #[test]
    fn stream_matches_string_across_chunk_sizes() -> Result {
        let samples = [
            "",
            "hello",
            "  a-b c1\r\nit's ok\n",
            "ほげ ふが、ぴよ",
            "e\u{301}a \u{1112}\u{1161}\u{11ab} 👋🏽x",
        ];
        for code in [
            "split words",
            "split words -l 2",
            "split words -g -l 2",
            "split words -b -l 4",
        ] {
            for sample in samples {
                let expected: Value = test().run_with_data(code, sample)?;
                for chunk_size in [1, 2, 3, 7, 64] {
                    let reader = ChunkedReader {
                        data: sample.as_bytes().to_vec(),
                        pos: 0,
                        chunk_size,
                    };
                    let actual = test()
                        .run_raw_with_data(code, stream(reader))?
                        .body
                        .into_value(Span::test_data())?;
                    assert_eq!(
                        actual, expected,
                        "{code}, {sample:?}, chunk size {chunk_size}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn stream_returns_words_before_the_end() -> Result {
        // Reading past the first words fails, so collecting the stream first would too.
        let reader = "a b c".as_bytes().chain(FailingReader);
        let words = test()
            .run_raw_with_data("split words | first 2", stream(reader))?
            .body
            .into_value(Span::test_data())?;
        assert_eq!(
            words,
            Value::test_list(vec![Value::test_string("a"), Value::test_string("b")])
        );
        Ok(())
    }

    #[test]
    fn stream_non_utf8() -> Result {
        let err = test()
            .run_raw_with_data("split words", stream(b"a b \xff c".as_slice()))
            .and_then(|data| Ok(data.body.into_value(Span::test_data())?))
            .expect_shell_error()?;
        assert!(matches!(err, ShellError::OnlySupportsThisInputType { .. }));
        Ok(())
    }

    struct FailingReader;

    impl std::io::Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("read too far"))
        }
    }
}
