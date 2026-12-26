use nu_engine::command_prelude::*;
use nu_protocol::engine::named_flags::call_has_flag;

#[derive(Clone)]
pub struct ToNuon;

impl Command for ToNuon {
    fn name(&self) -> &str {
        "to nuon"
    }

    fn signature(&self) -> Signature {
        Signature::build("to nuon")
            .input_output_types(vec![(Type::Any, Type::String)])
            .switch(
                "raw",
                "Remove all of the whitespace (overwrites -i, -t, and -p).",
                Some('r'),
            )
            .named(
                "indent",
                SyntaxShape::Number,
                "Specify indentation width.",
                Some('i'),
            )
            .named(
                "tabs",
                SyntaxShape::Number,
                "Specify indentation tab quantity.",
                Some('t'),
            )
            .switch(
                "serialize",
                "Serialize nushell types that cannot be deserialized.",
                Some('s'),
            )
            .switch(
                "raw-strings",
                "Use raw string syntax (r#'...'#) for strings with quotes or backslashes.",
                Some('R'),
            )
            .switch(
                "list-of-records",
                "Serialize table values as list-of-records instead of table syntax.",
                Some('l'),
            )
            .switch(
                "no-commas",
                "Do not use commas between items in tables and lists.",
                Some('c'),
            )
            .switch(
                "pretty",
                "Format output with indentation and aligned table columns.",
                Some('p'),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Converts table data into Nuon (Nushell Object Notation) text."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // The serializer can only see permanent blocks. Resolve closures from
        // this parse while their source is still in the working set.
        let new_blocks = working_set.permanent().num_blocks()..working_set.num_blocks();
        if !new_blocks.is_empty() && call.has_flag_const(working_set, stack, "serialize")? {
            let metadata = input.take_metadata();
            let mut value = input.into_value(call.head)?;
            value.recurse_mut(&mut |item| {
                if let Value::Closure { val, .. } = item
                    && new_blocks.contains(&val.block_id.get())
                    && let Some(span) = working_set.get_block(val.block_id).span
                {
                    let source = String::from_utf8_lossy(working_set.get_span_contents(span));
                    *item = Value::string(source, item.span());
                }
                Ok::<_, ShellError>(())
            })?;
            input = value.into_pipeline_data_with_metadata(metadata);
        }

        // A failed conversion must fail the declaration even if the constant is never read.
        match self.run(working_set.permanent(), stack, call, input)? {
            PipelineData::Value(Value::Error { error, .. }, _) => Err(*error),
            data => Ok(data),
        }
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // An embedder can register ToNuon in the working set before merging it.
        // Looking up its declaration in the permanent engine would panic in that case.
        let has_flag = |name| call_has_flag(call, stack, self, name);
        let serialize_types = has_flag("serialize")?;
        let raw_strings = has_flag("raw-strings")?;
        let list_of_records = has_flag("list-of-records")?;
        let no_commas = has_flag("no-commas")?;
        let pretty = has_flag("pretty")?;
        // `--raw` (and zero-width `--indent 0` / `--tabs 0`, which the NUON spec defines as
        // `--raw`) drops the space after the comma and `--no-commas` drops the comma, so the
        // two compose by subtraction into no separator at all: `[1 2 3]` is written `[123]`
        // and reads back as one integer, and a table loses its column boundaries. The
        // written form is still valid nuon, so nothing downstream can detect the loss.
        // Rejecting the pair costs nothing, because emitting a space instead would produce
        // output the same size as `--raw` alone.
        let raw = has_flag("raw")?;
        let style = if raw {
            nuon::ToStyle::Raw
        } else if let Some(t) = call.get_flag(engine_state, stack, "tabs")? {
            nuon::ToStyle::Tabs(t)
        } else if let Some(i) = call.get_flag(engine_state, stack, "indent")? {
            nuon::ToStyle::Spaces(i)
        } else if pretty {
            nuon::ToStyle::Spaces(2)
        } else {
            nuon::ToStyle::Default
        };
        if no_commas
            && let Some((flag_name, flag_label)) = match style {
                nuon::ToStyle::Raw => Some(("raw", "`--raw`")),
                nuon::ToStyle::Tabs(0) => Some(("tabs", "`--tabs 0`")),
                nuon::ToStyle::Spaces(0) => Some(("indent", "`--indent 0`")),
                _ => None,
            }
        {
            return Err(ShellError::IncompatibleParameters {
                left_message: "this with".into(),
                left_span: call.get_flag_span(stack, flag_name).unwrap_or(call.head),
                right_message: format!(
                    "`--no-commas` drops the separator {flag_label} keeps, so the pair writes no separator at all"
                ),
                right_span: call.get_flag_span(stack, "no-commas").unwrap_or(call.head),
            });
        }

        let span = call.head;
        let metadata = input
            .take_metadata()
            .unwrap_or_default()
            .with_content_type(Some("application/x-nuon".into()));

        let value = input.into_value(span)?;

        let config = nuon::ToNuonConfig::default()
            .style(style)
            .span(Some(span))
            .serialize_types(serialize_types)
            .raw_strings(raw_strings)
            .list_of_records(list_of_records)
            .use_commas(!no_commas);

        match nuon::to_nuon(engine_state, &value, config) {
            Ok(serde_nuon_string) => Ok(Value::string(serde_nuon_string, span)
                .into_pipeline_data_with_metadata(Some(metadata))),
            Err(error) => {
                Ok(Value::error(error, span).into_pipeline_data_with_metadata(Some(metadata)))
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs a NUON string representing the contents of this list, compact by default.",
                example: "[1 2 3] | to nuon",
                result: Some(Value::test_string("[1, 2, 3]")),
            },
            Example {
                description: "Outputs a NUON array of ints, with pretty indentation.",
                example: "[1 2 3] | to nuon --indent 2",
                result: Some(Value::test_string("[\n  1,\n  2,\n  3\n]")),
            },
            Example {
                description: "Overwrite any set option with --raw.",
                example: "[1 2 3] | to nuon --indent 2 --raw",
                result: Some(Value::test_string("[1,2,3]")),
            },
            Example {
                description: "A more complex record with multiple data types.",
                example: "{date: 2000-01-01, data: [1 [2 3] 4.56]} | to nuon --indent 2",
                result: Some(Value::test_string(
                    "{\n  date: 2000-01-01T00:00:00+00:00,\n  data: [\n    1,\n    [\n      2,\n      3\n    ],\n    4.56\n  ]\n}",
                )),
            },
            Example {
                description: "A more complex record with --raw.",
                example: "{date: 2000-01-01, data: [1 [2 3] 4.56]} | to nuon --raw",
                result: Some(Value::test_string(
                    "{date:2000-01-01T00:00:00+00:00,data:[1,[2,3],4.56]}",
                )),
            },
            Example {
                description: "Use raw string syntax for strings with quotes or backslashes.",
                example: r#"'hello "world"' | to nuon --raw-strings"#,
                result: Some(Value::test_string(r#"r#'hello "world"'#"#)),
            },
            Example {
                description: "Serialize table values as a list of records instead of table syntax.",
                example: "[[a, b]; [1, 2], [3, 4]] | to nuon --list-of-records",
                result: Some(Value::test_string("[{a: 1, b: 2}, {a: 3, b: 4}]")),
            },
            Example {
                description: "Serialize table values as list of records with pretty indentation.",
                example: "[[a, b]; [1, 2], [3, 4]] | to nuon --list-of-records --indent 2",
                result: Some(Value::test_string("[\n  {a: 1, b: 2},\n  {a: 3, b: 4}\n]")),
            },
            Example {
                description: "Output a list without commas between items.",
                example: "[1 2 3] | to nuon --no-commas",
                result: Some(Value::test_string("[1 2 3]")),
            },
            Example {
                description: "Output a record without commas between fields.",
                example: "{a: 1, b: 2} | to nuon --no-commas",
                result: Some(Value::test_string("{a: 1 b: 2}")),
            },
            Example {
                description: "Format output with pretty indentation and aligned table columns.",
                example: "[[name, age]; [Alice, 30], [Bob, 25]] | to nuon --pretty",
                result: Some(Value::test_string(
                    "[\n  [name,  age];\n  [Alice, 30],\n  [Bob,   25]\n]",
                )),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;

    use crate::{Get, Metadata};

    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::ToNuon;
        nu_test_support::test().examples(ToNuon)
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            // Base functions that are needed for testing
            // Try to keep this working set small to keep tests running as fast as possible
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToNuon {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(Get {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{a: 1 b: 2} | to nuon | metadata | get content_type | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_string("application/x-nuon"),
            result.expect("There should be a result")
        );
    }
}
