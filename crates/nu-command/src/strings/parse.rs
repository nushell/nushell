use fancy_regex::{Captures, Regex, RegexBuilder};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use nu_protocol::{DataSource, ListStream, PipelineMetadata, Signals, engine::StateWorkingSet};
use std::collections::VecDeque;

#[derive(Clone)]
pub struct Parse;

impl Command for Parse {
    fn name(&self) -> &str {
        "parse"
    }

    fn description(&self) -> &str {
        "Parse columns from string data using a simple pattern or a supplied regular expression."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["pattern", "match", "regex", "str extract"]
    }

    fn extra_description(&self) -> &str {
        "The parse command always uses regular expressions even when you use a simple pattern. If a simple pattern is supplied, parse will transform that pattern into a regular expression."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("parse")
            .required("pattern", SyntaxShape::String, "The pattern to match.")
            .input_output_types(vec![
                (Type::String, Type::table()),
                (Type::List(Box::new(Type::Any)), Type::table()),
            ])
            .switch("regex", "Use full regex syntax for patterns.", Some('r'))
            .named(
                "backtrack",
                SyntaxShape::Int,
                "Set the max backtrack limit for regex.",
                Some('b'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Strings)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Parse a string into two named columns.",
                example: r#""hi there" | parse "{foo} {bar}""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "foo" => Value::test_string("hi"),
                    "bar" => Value::test_string("there"),
                })])),
            },
            Example {
                description: "Parse a string, ignoring a column with _.",
                example: r#""hello world" | parse "{foo} {_}""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "foo" => Value::test_string("hello"),
                })])),
            },
            Example {
                description: "This is how the first example is interpreted in the source code.",
                example: r#""hi there" | parse --regex '(?s)\A(?P<foo>.*?) (?P<bar>.*?)\z'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "foo" => Value::test_string("hi"),
                    "bar" => Value::test_string("there"),
                })])),
            },
            Example {
                description: "Parse a string using fancy-regex named capture group pattern.",
                example: r#""foo bar." | parse --regex '\s*(?<name>\w+)(?=\.)'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("bar"),
                })])),
            },
            Example {
                description: "Parse a string using fancy-regex capture group pattern.",
                example: r#""foo! bar." | parse --regex '(\w+)(?=\.)|(\w+)(?=!)'"#,
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "capture1" => Value::test_nothing(),
                        "capture2" => Value::test_string("foo"),
                    }),
                    Value::test_record(record! {
                        "capture1" => Value::test_string("bar"),
                        "capture2" => Value::test_nothing(),
                    }),
                ])),
            },
            Example {
                description: "Parse a string using fancy-regex look behind pattern.",
                example: r#"" @another(foo bar)   " | parse --regex '\s*(?<=[() ])(@\w+)(\([^)]*\))?\s*'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "capture1" => Value::test_string("@another"),
                    "capture2" => Value::test_string("(foo bar)"),
                })])),
            },
            Example {
                description: "Parse a string using fancy-regex look ahead atomic group pattern.",
                example: r#""abcd" | parse --regex '^a(bc(?=d)|b)cd$'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "capture1" => Value::test_string("b"),
                })])),
            },
            Example {
                description: "Parse a string with a manually set fancy-regex backtrack limit.",
                example: r#""hi there" | parse --backtrack 1500000 "{foo} {bar}""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "foo" => Value::test_string("hi"),
                    "bar" => Value::test_string("there"),
                })])),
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
        let pattern: Spanned<String> = call.req(engine_state, stack, 0)?;
        let regex: bool = call.has_flag(engine_state, stack, "regex")?;
        let backtrack_limit: usize = call
            .get_flag(engine_state, stack, "backtrack")?
            .unwrap_or(1_000_000); // 1_000_000 is fancy_regex default
        operate(engine_state, pattern, regex, backtrack_limit, call, input)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let pattern: Spanned<String> = call.req_const(stack, 0)?;
        let regex: bool = call.has_flag_const(working_set, stack, "regex")?;
        let backtrack_limit: usize = call
            .get_flag_const(stack, "backtrack")?
            .unwrap_or(1_000_000);
        operate(
            working_set.permanent(),
            pattern,
            regex,
            backtrack_limit,
            call,
            input,
        )
    }
}

fn operate(
    engine_state: &EngineState,
    pattern: Spanned<String>,
    regex: bool,
    backtrack_limit: usize,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let head = call.head;

    let pattern_item = pattern.item;
    let pattern_span = pattern.span;

    let item_to_parse = if regex {
        pattern_item
    } else {
        build_regex(&pattern_item, pattern_span)?
    };

    // Default backtrack limit matches fancy_regex / Regex::new, so those
    // compilations can share the EngineState LRU cache. Custom limits must
    // bypass the cache because the key is only the pattern string.
    const DEFAULT_BACKTRACK_LIMIT: usize = 1_000_000;
    let regex = if backtrack_limit == DEFAULT_BACKTRACK_LIMIT {
        engine_state.compile_regex(&item_to_parse, pattern_span)?
    } else {
        RegexBuilder::new(&item_to_parse)
            .backtrack_limit(backtrack_limit)
            .build()
            .map_err(|e| {
                nu_protocol::engine::invalid_regex_value(&item_to_parse, e, pattern_span)
            })?
    };

    let columns = regex
        .capture_names()
        .skip(1)
        .enumerate()
        .map(|(i, name)| {
            name.map(String::from)
                .unwrap_or_else(|| format!("capture{}", i + 1))
        })
        .collect::<Vec<_>>();

    match input {
        PipelineData::Empty => Ok(PipelineData::empty()),
        PipelineData::Value(value, metadata) => match value {
            Value::String { val, .. } => {
                let captures = regex
                    .captures_iter(val.as_str())
                    .map(|captures| captures_to_value(captures, &columns, head))
                    .collect::<Result<_, _>>()?;

                Ok(Value::list(captures, head)
                    .into_pipeline_data_with_metadata(parsed_metadata(metadata, true)))
            }
            Value::List { vals, .. } => {
                let iter = vals.into_iter().map(move |val| {
                    let span = val.span();
                    let type_ = val.get_type();
                    val.into_string()
                        .map_err(|_| ShellError::OnlySupportsThisInputType {
                            exp_input_type: "string".into(),
                            wrong_type: type_.to_string(),
                            dst_span: head,
                            src_span: span,
                        })
                });

                let iter = ParseIter {
                    captures: VecDeque::new(),
                    regex,
                    columns,
                    iter,
                    span: head,
                    signals: engine_state.signals().clone(),
                };

                Ok(PipelineData::list_stream(
                    ListStream::new(iter, head, Signals::empty()),
                    parsed_metadata(metadata, true),
                ))
            }
            value => Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "string".into(),
                wrong_type: value.get_type().to_string(),
                dst_span: head,
                src_span: value.span(),
            }),
        },
        PipelineData::ListStream(stream, metadata) => Ok(PipelineData::list_stream(
            stream.modify(|stream| {
                let iter = stream.map(move |val| {
                    let span = val.span();
                    val.into_string().map_err(|_| ShellError::PipelineMismatch {
                        exp_input_type: "string".into(),
                        dst_span: head,
                        src_span: span,
                    })
                });

                ParseIter {
                    captures: VecDeque::new(),
                    regex,
                    columns,
                    iter,
                    span: head,
                    signals: engine_state.signals().clone(),
                }
            }),
            parsed_metadata(metadata, false),
        )),
        PipelineData::ByteStream(stream, metadata) => {
            let val = stream.into_string()?;

            let captures = regex
                .captures_iter(val.as_str())
                .map(|captures| captures_to_value(captures, &columns, head))
                .collect::<Result<_, _>>()?;

            Ok(Value::list(captures, head)
                .into_pipeline_data_with_metadata(parsed_metadata(metadata, true)))
        }
    }
}

/// Keep pipeline metadata across `parse`, dropping fields that no longer describe the parsed rows.
///
/// For lazy `ListStream` inputs (`collected == false`), `DataSource::FilePath` is preserved so
/// downstream `save` can still detect writes back to the file being read. For inputs already read
/// into memory (`collected == true`), `for_collect` clears `FilePath` so in-place saves succeed.
fn parsed_metadata(
    metadata: Option<PipelineMetadata>,
    collected: bool,
) -> Option<PipelineMetadata> {
    let mut metadata = metadata?
        .with_content_type(None)
        .with_path_columns(Vec::new());
    metadata.clear_search_highlight();
    // Parsed rows aren't KDL node rows, so `to kdl` mustn't write them as such.
    crate::formats::kdl::KdlMetadata::clear(&mut metadata);
    if collected {
        metadata.for_collect()
    } else if matches!(metadata.data_source, DataSource::None) && metadata.custom.is_empty() {
        None
    } else {
        Some(metadata)
    }
}

fn build_regex(input: &str, span: Span) -> Result<String, ShellError> {
    let mut output = r#"(?s)\A"#.to_string();

    // Single-pass scanner keeps parsing state explicit and avoids byte-offset bookkeeping.
    let mut loop_input = input.char_indices().peekable();
    let mut before = String::new();
    let mut column = String::new();
    let mut in_column = false;

    while let Some((_, c)) = loop_input.next() {
        if !in_column {
            if c == '{' {
                // If '{{', still creating a plaintext parse command, but just for a single '{' char.
                let mut literal_lbrace = false;
                if let Some((next_idx, '{')) = loop_input.peek().copied() {
                    // Don't consume the second `{` if it starts a trailing capture like `{{name}`.
                    let after = &input[next_idx + 1..];
                    literal_lbrace = true;

                    if !is_trailing_capture(after) {
                        loop_input.next();
                    }
                }

                if literal_lbrace {
                    before.push(c);
                    continue;
                }

                if !before.is_empty() {
                    output.push_str(&fancy_regex::escape(&before));
                    before.clear();
                }

                in_column = true;
                continue;
            }

            before.push(c);
            continue;
        }

        if c == '}' {
            if !column.is_empty() {
                output.push_str("(?");
                if column == "_" {
                    // discard placeholder column(s)
                    output.push(':');
                } else {
                    // create capture group for column
                    output.push_str("P<");
                    output.push_str(&column);
                    output.push('>');
                }
                output.push_str(".*?)");
                column.clear();
            }

            in_column = false;
            continue;
        }

        column.push(c);
    }

    if in_column {
        return Err(ShellError::DelimiterError {
            msg: "Found opening `{` without an associated closing `}`".to_owned(),
            span,
        });
    }

    if !before.is_empty() {
        output.push_str(&fancy_regex::escape(&before));
    }

    output.push_str(r#"\z"#);
    Ok(output)
}

/// Returns true when the remainder after the second `{` in `{{` forms a trailing capture.
///
/// For example, this returns true for `name}` in `{{name}` and false for `name}x{tail}`.
fn is_trailing_capture(after: &str) -> bool {
    after
        .find(['}', '{'])
        .is_some_and(|pos| after.as_bytes()[pos] == b'}' && pos + 1 == after.len())
}

struct ParseIter<I: Iterator<Item = Result<String, ShellError>>> {
    captures: VecDeque<Value>,
    regex: Regex,
    columns: Vec<String>,
    iter: I,
    span: Span,
    signals: Signals,
}

impl<I: Iterator<Item = Result<String, ShellError>>> ParseIter<I> {
    fn populate_captures(&mut self, str: &str) -> Result<(), ShellError> {
        for captures in self.regex.captures_iter(str) {
            self.captures
                .push_back(captures_to_value(captures, &self.columns, self.span)?);
        }
        Ok(())
    }
}

impl<I: Iterator<Item = Result<String, ShellError>>> Iterator for ParseIter<I> {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        loop {
            if self.signals.interrupted() {
                return None;
            }

            if let Some(val) = self.captures.pop_front() {
                return Some(val);
            }

            let result = self
                .iter
                .next()?
                .and_then(|str| self.populate_captures(&str));

            if let Err(err) = result {
                return Some(Value::error(err, self.span));
            }
        }
    }
}

fn captures_to_value(
    captures: Result<Captures<'_, str>, fancy_regex::Error>,
    columns: &[String],
    span: Span,
) -> Result<Value, ShellError> {
    let captures = captures.map_err(|err| {
        ShellError::Generic(GenericError::new(
            "Error with regular expression captures",
            err.to_string(),
            span,
        ))
    })?;

    let record = columns
        .iter()
        .zip(captures.iter().skip(1))
        .map(|(column, match_)| {
            let match_value = match_
                .map(|m| Value::string(m.as_str(), span))
                .unwrap_or(Value::nothing(span));
            (column.clone(), match_value)
        })
        .collect();

    Ok(Value::record(record, span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Parse)
    }
}
