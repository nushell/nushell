use super::delimited::{
    DelimitedReaderConfig, INFER_EXTRA_DESC, INFER_FLAG_DESC, NO_INFER_FLAG_DESC, ascii_byte_flag,
    from_delimited_data, infer_from_flags, no_infer_deprecation, trim_from_str,
};
use nu_engine::command_prelude::*;
use nu_protocol::{DeprecationEntry, engine::named_flags::call_has_flag};

#[derive(Clone)]
pub struct FromTsv;

impl Command for FromTsv {
    fn name(&self) -> &str {
        "from tsv"
    }

    fn signature(&self) -> Signature {
        Signature::build("from tsv")
            .input_output_types(vec![(Type::String, Type::table())])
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
                        "Drop leading and trailing whitespaces around headers names and/or field values.",
                    )
                    .completion(Completion::new_list(&["all", "fields", "headers", "none"])),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Parse text as .tsv and create table."
    }

    fn extra_description(&self) -> &str {
        INFER_EXTRA_DESC
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        no_infer_deprecation()
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        from_tsv(self, engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert tab-separated data to a table. Every field is a string.",
                example: "\"ColA\tColB\n1\t2\" | from tsv",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" =>  Value::test_string("1"),
                    "ColB" =>  Value::test_string("2"),
                })])),
            },
            Example {
                description: "Convert tab-separated data to a table, turning fields that parse as numbers into ints and floats.",
                example: "\"ColA\tColB\n1\t2.5\" | from tsv --infer",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" =>  Value::test_int(1),
                    "ColB" =>  Value::test_float(2.5),
                })])),
            },
            Example {
                description: "Open a TSV file and turn fields that parse as numbers into ints and floats. `open data.tsv` alone keeps every field a string.",
                example: "open --raw data.tsv | from tsv --infer",
                result: None,
            },
            Example {
                description: "Convert tab-separated data to a table, allowing a variable number of columns per row and ignoring headers.",
                example: "\"value 1\nvalue 2\tdescription 2\" | from tsv --flexible --noheaders",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "column0" => Value::test_string("value 1"),
                    }),
                    Value::test_record(record! {
                        "column0" => Value::test_string("value 2"),
                        "column1" => Value::test_string("description 2"),
                    }),
                ])),
            },
            Example {
                description: "Read headerless data, naming the columns column0, column1, and so on.",
                example: "\"Alice\t42\nBob\t37\" | from tsv --noheaders",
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
                description: "Trim padding around both header names and field values.",
                example: "\" name \t score \n amy \t 10 \" | from tsv --trim all",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string("amy"),
                    "score" => Value::test_string("10"),
                })])),
            },
            Example {
                description: "Trim only the header names and keep the padding inside a field.",
                example: "\" name \t note \n amy \t  two words \" | from tsv --trim headers",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "name" => Value::test_string(" amy "),
                    "note" => Value::test_string("  two words "),
                })])),
            },
            Example {
                description: "Convert tab-separated data to a table, ignoring lines starting with '#'.",
                example: r##""# note\nColA\tColB\n1\t2" | from tsv --comment '#'"##,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_string("1"),
                    "ColB" => Value::test_string("2"),
                })])),
            },
            Example {
                description: "Parse single-quoted fields that escape quotes with a backslash.",
                example: r#""ColA\tColB\n'x\\'y'\t2" | from tsv --quote "'" --escape '\'"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_string("x'y"),
                    "ColB" => Value::test_string("2"),
                })])),
            },
        ]
    }
}

fn from_tsv(
    cmd: &dyn Command,
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let name = call.head;

    let comment = ascii_byte_flag(engine_state, stack, call, "comment")?;
    let quote = ascii_byte_flag(engine_state, stack, call, "quote")?.unwrap_or(b'"');
    let escape = ascii_byte_flag(engine_state, stack, call, "escape")?;
    let infer = infer_from_flags(cmd, stack, call)?;
    let noheaders = call_has_flag(call, stack, cmd, "noheaders")?;
    let flexible = call_has_flag(call, stack, cmd, "flexible")?;
    let trim = trim_from_str(call.get_flag(engine_state, stack, "trim")?)?;

    let config = DelimitedReaderConfig {
        separator: b'\t',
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

    use crate::Reject;
    use crate::{Metadata, MetadataSet};

    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromTsv)
    }

    #[test]
    fn test_duplicate_headers_are_renamed() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""name\tname\nAlice\tBob" | from tsv | to nuon"#)
            .expect_value_eq(r#"[[name, "name_1"]; [Alice, Bob]]"#)
    }

    #[test]
    fn test_fields_are_strings_by_default() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""code\n0123\n1E5" | from tsv | get code | to nuon"#)
            .expect_value_eq(r#"["0123", "1E5"]"#)
    }

    #[test]
    fn test_infer_turns_numeric_fields_into_numbers() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""a\tb\tc\n1\t2.5\tx" | from tsv --infer | get 0 | values | each { describe } | to nuon"#)
            .expect_value_eq("[int, float, string]")
    }

    #[test]
    fn test_no_infer_flag_is_deprecated() -> nu_test_support::Result {
        nu_test_support::test()
            .run("scope commands | where name == 'from tsv' | get 0.deprecation_info.flag.0")
            .expect_value_eq("no-infer")
    }

    #[test]
    fn test_non_ascii_delimiter_flag_is_rejected() -> nu_test_support::Result {
        nu_test_support::test()
            .run(r#""a\tb\n開\tx\nc\td" | from tsv --comment "é""#)
            .expect_error_code_eq("nu::shell::incorrect_value")
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(FromTsv {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(MetadataSet {}));
            working_set.add_decl(Box::new(Reject {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = r#""a\tb\n1\t2" | metadata set --content-type 'text/tab-separated-values' --path-columns [name] | from tsv | metadata | reject span | $in"#;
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
