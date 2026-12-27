use fancy_regex::{Regex, escape};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::bridge::ShellErrorBridge;
use std::collections::HashMap;
use std::io::BufRead;

use super::split;

#[derive(Clone)]
pub struct SplitColumn;

impl Command for SplitColumn {
    fn name(&self) -> &str {
        "split column"
    }

    fn signature(&self) -> Signature {
        Signature::build("split column")
            .input_output_types(vec![
                (Type::String, Type::table()),
                (
                    // TODO: no test coverage (is this behavior a bug or a feature?)
                    Type::List(Box::new(Type::String)),
                    Type::table(),
                ),
            ])
            .required(
                "separator",
                SyntaxShape::String,
                "The character or string that denotes what separates columns.",
            )
            .switch("collapse-empty", "Remove empty columns.", Some('c'))
            .named(
                "number",
                SyntaxShape::Int,
                "Split into maximum number of columns.",
                Some('n'),
            )
            .switch(
                "right",
                "When `--number` is used, collect the remainder in the leftmost column.",
                None,
            )
            .switch("regex", "Separator is a regular expression.", Some('r'))
            .rest(
                "rest",
                SyntaxShape::String,
                "Column names to give the new columns.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Split a string into multiple columns using a separator."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["separate", "divide", "regex"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split a string into columns by the specified separator.",
                example: "'a--b--c' | split column '--'",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_string("b"),
                        "column2" => Value::test_string("c"),
                })])),
            },
            Example {
                description: "Split a string into columns of char and remove the empty columns.",
                example: "'abc' | split column --collapse-empty ''",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_string("b"),
                        "column2" => Value::test_string("c"),
                })])),
            },
            Example {
                description: "Split a list of strings into a table.",
                example: "['a-b' 'c-d'] | split column -",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_string("b"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("c"),
                        "column1" => Value::test_string("d"),
                    }),
                ])),
            },
            Example {
                description: "Split a list of strings into a table, ignoring padding.",
                example: r"['a -  b' 'c  -    d'] | split column --regex '\s*-\s*'",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("a"),
                        "column1" => Value::test_string("b"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("c"),
                        "column1" => Value::test_string("d"),
                    }),
                ])),
            },
            Example {
                description: "Split into columns, last column may contain the delimiter.",
                example: "['author: Salina Yoon' r#'title: Where's Ellie?: A Hide-and-Seek Book'#] | split column --number 2 ': ' key value",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "key" => Value::test_string("author"),
                        "value" => Value::test_string("Salina Yoon"),
                    }),
                    Value::test_record(record! {
                        "key" => Value::test_string("title"),
                        "value" => Value::test_string("Where's Ellie?: A Hide-and-Seek Book"),
                    }),
                ])),
            },
            Example {
                description: "Split into columns, first column may contain the delimiter.",
                example: "['some-package-1.2.3' 'pkg2-1.0' 'do-smart-things-0.9.1'] | split column --number 2 --right '-' name version",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "name" => Value::test_string("some-package"),
                        "version" => Value::test_string("1.2.3"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("pkg2"),
                        "version" => Value::test_string("1.0"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("do-smart-things"),
                        "version" => Value::test_string("0.9.1"),
                    }),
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
        let separator: Spanned<String> = call.req(engine_state, stack, 0)?;
        let rest: Vec<Spanned<String>> = call.rest(engine_state, stack, 1)?;
        let collapse_empty = call.has_flag(engine_state, stack, "collapse-empty")?;
        let max_split: Option<usize> = call.get_flag(engine_state, stack, "number")?;
        let split_from_right = call.has_flag(engine_state, stack, "right")?;
        let has_regex = call.has_flag(engine_state, stack, "regex")?;

        let args = Arguments {
            separator,
            rest,
            collapse_empty,
            max_split,
            split_from_right,
            has_regex,
        };
        split_column(engine_state, call, input, args)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let separator: Spanned<String> = call.req_const(stack, 0)?;
        let rest: Vec<Spanned<String>> = call.rest_const(stack, 1)?;
        let collapse_empty = call.has_flag_const(working_set, stack, "collapse-empty")?;
        let max_split: Option<usize> = call.get_flag_const(stack, "number")?;
        let split_from_right = call.has_flag_const(working_set, stack, "right")?;
        let has_regex = call.has_flag_const(working_set, stack, "regex")?;

        let args = Arguments {
            separator,
            rest,
            collapse_empty,
            max_split,
            split_from_right,
            has_regex,
        };
        split_column(working_set.permanent(), call, input, args)
    }
}

struct Arguments {
    separator: Spanned<String>,
    rest: Vec<Spanned<String>>,
    collapse_empty: bool,
    max_split: Option<usize>,
    split_from_right: bool,
    has_regex: bool,
}

fn split_column(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
    args: Arguments,
) -> Result<PipelineData, ShellError> {
    check_duplicate_columns(&args.rest)?;
    let name_span = call.head;
    // Named columns bound the number of fields we keep before we know that
    // the entire stream is UTF-8. Preserve flat_map's child process exit checks.
    let separator = args.separator.item.as_bytes();
    let input = match (input, separator.last()) {
        (PipelineData::ByteStream(stream, metadata), Some(&last))
            if !stream.source().is_external()
                && !args.rest.is_empty()
                && !args.has_regex
                && args.max_split.is_none()
                && !matches!(last, b'\r' | b'\n') =>
        {
            let span = stream.span();
            let Some(mut reader) = stream.reader() else {
                return Ok(PipelineData::empty());
            };
            let mut record = Record::new();
            let mut buf = Vec::new();
            let io_error = |err| ShellErrorBridge::unpack(err, span);
            let row = loop {
                // Only a separator's last byte can complete a match, even across reads.
                let n = reader.read_until(last, &mut buf).map_err(io_error)?;
                // A nonempty tail without the requested byte also ends the stream.
                let eof = n == 0 || buf.last() != Some(&last);
                if !eof {
                    if !buf.ends_with(separator) {
                        continue;
                    }
                    buf.truncate(buf.len() - separator.len());
                }
                let Ok(mut field) = str::from_utf8(&buf) else {
                    // Drain the rest, including any later I/O error, as flat_map does.
                    if !eof {
                        std::io::copy(&mut reader, &mut std::io::sink()).map_err(io_error)?;
                    }
                    break non_string_error(Type::Binary, span, name_span);
                };
                if eof {
                    field = field.trim_end_matches(['\r', '\n']);
                }
                if !(args.collapse_empty && field.is_empty())
                    && let Some(name) = args.rest.get(record.len())
                {
                    record.push(name.item.clone(), Value::string(field, name_span));
                }
                if eof {
                    break Value::record(record, name_span);
                }
                buf.clear();
            };
            return Ok(std::iter::once(row).into_pipeline_data_with_metadata(
                span,
                engine_state.signals().clone(),
                metadata,
            ));
        }
        (input, _) => input,
    };
    let pattern = if args.has_regex {
        std::borrow::Cow::Borrowed(args.separator.item.as_str())
    } else {
        escape(&args.separator.item)
    };
    let regex = engine_state.compile_regex(&pattern, args.separator.span)?;

    input.flat_map(
        move |x| {
            split_column_helper(
                &x,
                &regex,
                &args.rest,
                args.collapse_empty,
                args.max_split,
                args.split_from_right,
                name_span,
            )
        },
        engine_state.signals(),
    )
}

fn split_column_helper(
    v: &Value,
    separator: &Regex,
    rest: &[Spanned<String>],
    collapse_empty: bool,
    max_split: Option<usize>,
    split_from_right: bool,
    head: Span,
) -> Vec<Value> {
    if let Ok(s) = v.as_str() {
        let split_result: Vec<_> = match (max_split, split_from_right) {
            (Some(0), _) => vec![],
            (Some(max_split), true) => {
                let sep_bounds: Vec<_> = separator
                    .find_iter(s)
                    .filter_map(|x| x.ok())
                    .map(|x| (x.start(), x.end()))
                    .collect();
                // get the last `max_split` separators and split `s` with them
                split(s, sep_bounds.into_iter().rev().take(max_split - 1).rev())
                    .filter(|x| !(collapse_empty && x.is_empty()))
                    .collect()
            }
            (Some(max_split), false) => separator
                .splitn(s, max_split)
                .filter_map(|x| x.ok())
                .filter(|x| !(collapse_empty && x.is_empty()))
                .collect(),
            (None, _) => separator
                .split(s)
                .filter_map(|x| x.ok())
                .filter(|x| !(collapse_empty && x.is_empty()))
                .collect(),
        };
        // If they didn't provide column names, make up our own
        let record = if rest.is_empty() {
            let mut record = Record::with_capacity(split_result.len());
            for (i, &k) in split_result.iter().enumerate() {
                record.push(format!("column{i}"), Value::string(k, head));
            }
            record
        } else {
            let mut record = Record::with_capacity(split_result.len().min(rest.len()));
            for (&k, v) in split_result.iter().zip(rest) {
                record.push(v.item.clone(), Value::string(k, head));
            }
            record
        };
        vec![Value::record(record, head)]
    } else {
        match v {
            Value::Error { error, .. } => {
                vec![Value::error(*error.clone(), head)]
            }
            v => vec![non_string_error(v.get_type(), v.span(), head)],
        }
    }
}

fn non_string_error(ty: Type, span: Span, head: Span) -> Value {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "string".into(),
            wrong_type: ty.to_string(),
            dst_span: head,
            src_span: span,
        },
        span,
    )
}

/// Reject repeated column names, pointing at both uses.
fn check_duplicate_columns(rest: &[Spanned<String>]) -> Result<(), ShellError> {
    let mut seen = HashMap::new();
    for col in rest {
        if let Some(prev_span) = seen.insert(&col.item, col.span) {
            return Err(ShellError::ColumnDefinedTwice {
                col_name: col.item.clone(),
                second_use: col.span,
                first_use: prev_span,
                help: None,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SplitColumn)
    }
}
