use super::delimited::{
    DelimitedReaderConfig, INFER_EXTRA_DESC, INFER_FLAG_DESC, NO_INFER_FLAG_DESC,
    from_delimited_data, infer_from_flags, no_infer_deprecation, trim_from_str,
};
use nu_engine::command_prelude::*;
use nu_protocol::DeprecationEntry;
use nu_protocol::Effect;

#[derive(Clone)]
pub struct FromCsv;

impl Command for FromCsv {
    fn name(&self) -> &str {
        "from csv"
    }

    fn signature(&self) -> Signature {
        Signature::build("from csv")
            .effect(Effect::Const)
            .input_output_types(vec![
                (Type::String, Type::table()),
            ])
            .named(
                "separator",
                SyntaxShape::String,
                "A character to separate columns (either single char or 4 byte unicode sequence), defaults to ','.",
                Some('s'),
            )
            .named(
                "comment",
                SyntaxShape::String,
                "A comment character to ignore lines starting with it.",
                Some('c'),
            )
            .named(
                "quote",
                SyntaxShape::String,
                "A quote character to ignore separators in strings, defaults to '\"'.",
                Some('q'),
            )
            .named(
                "escape",
                SyntaxShape::String,
                "An escape character for strings containing the quote character.",
                Some('e'),
            )
            .switch(
                "noheaders",
                "Don't treat the first row as column names.",
                Some('n'),
            )
            .switch(
                "flexible",
                "Allow the number of fields in records to be variable.",
                None,
            )
            .switch("infer", INFER_FLAG_DESC, None)
            .switch("no-infer", NO_INFER_FLAG_DESC, None)
            .param(
                Flag::new("trim")
                    .short('t')
                    .arg(SyntaxShape::String)
                    .desc(
                        "drop leading and trailing whitespaces around headers names and/or field \
                         values",
                    )
                    .completion(Completion::new_list(&["all", "fields", "headers", "none"])),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Parse text as .csv and create table."
    }

    fn extra_description(&self) -> &str {
        INFER_EXTRA_DESC
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        no_infer_deprecation()
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        from_csv(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert comma-separated data to a table. Every field is a string.",
                example: "\"ColA,ColB\n1,2\" | from csv",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_string("1"),
                    "ColB" => Value::test_string("2"),
                })])),
            },
            Example {
                description: "Convert comma-separated data to a table, turning fields that parse as numbers into ints and floats.",
                example: "\"ColA,ColB\n1,2.5\" | from csv --infer",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_int(1),
                    "ColB" => Value::test_float(2.5),
                })])),
            },
            Example {
                description: "Open a CSV file and turn fields that parse as numbers into ints and floats. `open data.csv` alone keeps every field a string.",
                example: "open --raw data.csv | from csv --infer",
                result: None,
            },
            Example {
                description: "Convert comma-separated data to a table, allowing variable number of columns per row.",
                example: "\"ColA,ColB\n1,2\n3,4,5\n6\" | from csv --flexible",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "ColA" => Value::test_string("1"),
                        "ColB" => Value::test_string("2"),
                    }),
                    Value::test_record(record! {
                        "ColA" => Value::test_string("3"),
                        "ColB" => Value::test_string("4"),
                        "column2" => Value::test_string("5"),
                    }),
                    Value::test_record(record! {
                        "ColA" => Value::test_string("6"),
                    }),
                ])),
            },
            Example {
                description: "Read headerless data, naming the columns column0, column1, and so on.",
                example: "\"Alice,42\nBob,37\" | from csv --noheaders",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("Alice"),
                        "column1" => Value::test_string("42"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("Bob"),
                        "column1" => Value::test_string("37"),
                    }),
                ])),
            },
            Example {
                description: "Parse a European export that uses semicolons between fields.",
                example: "\"name;price\nwidget;9.99\" | from csv --separator ';'",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("widget"),
                    "price" => Value::test_string("9.99"),
                })])),
            },
            Example {
                description: "Skip comment lines produced by a generator.",
                example: "\"# generated 2026-01-01\nname,score\namy,10\" | from csv --comment '#'",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("amy"),
                    "score" => Value::test_string("10"),
                })])),
            },
            Example {
                description: "Trim padding around both header names and field values.",
                example: "\" name , score \n amy , 10 \" | from csv --trim all",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("amy"),
                    "score" => Value::test_string("10"),
                })])),
            },
            Example {
                description: "Trim only the header names and keep the padding inside a field.",
                example: "\" name , note \n amy ,  two words \" | from csv --trim headers",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string(" amy "),
                    "note" => Value::test_string("  two words "),
                })])),
            },
            Example {
                description: "Trim only the field values, keeping the header names as they appear.",
                example: "\" name , note \n amy ,  two words \" | from csv --trim fields",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    " name " => Value::test_string("amy"),
                    " note " => Value::test_string("two words"),
                })])),
            },
            Example {
                description: "Parse single-quoted fields that escape quotes with a backslash.",
                example: r#""ColA,ColB\n'x\\'y',2" | from csv --quote "'" --escape '\'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_string("x'y"),
                    "ColB" => Value::test_string("2"),
                })])),
            },
        ]
    }
}

fn from_csv(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let name = call.head;
    if let PipelineData::Value(Value::List { .. }, _) = input {
        return Err(ShellError::TypeMismatch {
            err_message: "received list stream, did you forget to open file with --raw flag?"
                .into(),
            span: name,
        });
    }

    let separator = match call.get_flag::<String>(engine_state, stack, "separator")? {
        Some(sep) => {
            if sep.len() == 1 {
                sep.chars().next().unwrap_or(',')
            } else if sep.len() == 4 {
                let unicode_sep = u32::from_str_radix(&sep, 16);
                char::from_u32(unicode_sep.unwrap_or(b'\x1f' as u32)).unwrap_or(',')
            } else {
                return Err(ShellError::NonUtf8Custom {
                    msg: "separator should be a single char or a 4-byte unicode".into(),
                    span: call.span(),
                });
            }
        }
        None => ',',
    };
    let comment = call
        .get_flag(engine_state, stack, "comment")?
        .map(|v: Value| v.as_char())
        .transpose()?;
    let quote = call
        .get_flag(engine_state, stack, "quote")?
        .map(|v: Value| v.as_char())
        .transpose()?
        .unwrap_or('"');
    let escape = call
        .get_flag(engine_state, stack, "escape")?
        .map(|v: Value| v.as_char())
        .transpose()?;
    let infer = infer_from_flags(engine_state, stack, call)?;
    let noheaders = call.has_flag(engine_state, stack, "noheaders")?;
    let flexible = call.has_flag(engine_state, stack, "flexible")?;
    let trim = trim_from_str(call.get_flag(engine_state, stack, "trim")?)?;

    let config = DelimitedReaderConfig {
        separator,
        comment,
        quote,
        escape,
        noheaders,
        flexible,
        infer,
        trim,
    };

    from_delimited_data(config, input, name)
}

#[cfg(test)]
mod test {
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;
    use nu_test_support::TestResultExt;

    use super::*;

    use crate::Reject;
    use crate::{Metadata, MetadataSet};

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromCsv)
    }

    #[test]
    fn test_duplicate_headers_are_renamed() -> nu_test_support::Result {
        // Repeated names get a `_N` suffix so no column is shadowed.
        nu_test_support::test()
            .run(r#""name,name\nAlice,Bob" | from csv | to nuon"#)
            .expect_value_eq(r#"[[name, "name_1"]; [Alice, Bob]]"#)
    }

    #[test]
    fn test_duplicate_header_suffix_skips_existing_names() -> nu_test_support::Result {
        // A real `name_1` column keeps its name; the repeat moves past it.
        nu_test_support::test()
            .run(r#""name,name,name_1\n1,2,3" | from csv | to nuon"#)
            .expect_value_eq(r#"[[name, "name_2", "name_1"]; ["1", "2", "3"]]"#)
    }

    #[test]
    fn test_duplicate_headers_with_flexible() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""a,a\n1,2,3" | from csv --flexible | to nuon"#)
            .expect_value_eq(r#"[[a, "a_1", "column2"]; ["1", "2", "3"]]"#)
    }

    #[test]
    fn test_blank_headers_are_named_by_position() -> nu_test_support::Result {
        // Several unlabeled header cells must not count as duplicates.
        nu_test_support::test()
            .run(r#""a,b,,\n1,2,3,4" | from csv | to nuon"#)
            .expect_value_eq(r#"[[a, b, "column2", "column3"]; ["1", "2", "3", "4"]]"#)
    }

    #[test]
    fn test_fields_are_strings_by_default() -> nu_test_support::Result {
        // Leading zeros, exponents and `NaN` are kept as written: CSV has no
        // types, and turning these into numbers loses the original text.
        nu_test_support::test()
            .run(r#""code\n0123\n28E37262\n942371E0\nNaN\n1.0" | from csv | get code | to nuon"#)
            .expect_value_eq(r#"["0123", "28E37262", "942371E0", "NaN", "1.0"]"#)
    }

    #[test]
    fn test_infer_turns_numeric_fields_into_numbers() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""a,b,c\n1,2.5,x" | from csv --infer | get 0 | values | each { describe } | to nuon"#)
            .expect_value_eq("[int, float, string]")
    }

    #[test]
    fn test_no_infer_is_accepted_and_keeps_strings() -> nu_test_support::Result {
        // The deprecated flag still parses and asks for what is now the default.
        nu_test_support::test()
            .run(r#""a\n0123" | from csv --no-infer | get 0.a"#)
            .expect_value_eq("0123")
    }

    #[test]
    fn test_no_infer_flag_is_deprecated() -> nu_test_support::Result {
        nu_test_support::test()
            .run("scope commands | where name == 'from csv' | get 0.deprecation_info.flag.0")
            .expect_value_eq("no-infer")
    }

    #[test]
    fn test_infer_and_no_infer_together_is_an_error() -> nu_test_support::Result {
        let err = nu_test_support::test()
            .run(r#""a\n1" | from csv --infer --no-infer"#)
            .expect_shell_error()?;
        assert!(
            matches!(err, ShellError::IncompatibleParameters { .. }),
            "expected IncompatibleParameters, got {err:?}"
        );
        Ok(())
    }

    #[test]
    fn test_noheaders_keeps_repeated_columns() -> nu_test_support::Result {
        // With --noheaders the first row is data, so every column of every
        // row survives instead of being shadowed.
        nu_test_support::test()
            .run(r#""name,name\nAlice,Bob" | from csv --noheaders | to nuon"#)
            .expect_value_eq(r#"[["column0", "column1"]; [name, name], [Alice, Bob]]"#)
    }

    #[test]
    fn test_flexible_filler_names_skip_header_columns() -> nu_test_support::Result {
        // The header already contains a `column2`, so the filler name for the
        // extra field must move past it instead of repeating it.
        nu_test_support::test()
            .run(r#""a,column2\n1,2,3" | from csv --flexible | to nuon"#)
            .expect_value_eq(r#"[[a, "column2", "column3"]; ["1", "2", "3"]]"#)
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(FromCsv {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(MetadataSet {}));
            working_set.add_decl(Box::new(Reject {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = r#""a,b\n1,2" | metadata set --content-type 'text/csv' --path-columns [name] | from csv | metadata | reject span | $in"#;
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_record(
                record!("path_columns" => Value::test_list(vec![Value::test_string("name")]))
            ),
            result.expect("There should be a result")
        )
    }
}
