use std::sync::Arc;

use crate::formats::to::delimited::to_delimited_data;
use nu_engine::command_prelude::*;
use nu_protocol::{Config, engine::named_flags::call_has_flag};

use super::delimited::{ToDelimitedDataArgs, parse_single_char_flag};

#[derive(Clone)]
pub struct ToTsv;

impl Command for ToTsv {
    fn name(&self) -> &str {
        "to tsv"
    }

    fn signature(&self) -> Signature {
        Signature::build("to tsv")
            .input_output_types(vec![
                (Type::record(), Type::String),
                (Type::table(), Type::String),
            ])
            .switch(
                "noheaders",
                "Do not output the column names as the first row.",
                Some('n'),
            )
            .named(
                "quote",
                SyntaxShape::String,
                "A quote character to wrap fields that need quoting, defaults to '\"'.",
                Some('q'),
            )
            .named(
                "escape",
                SyntaxShape::String,
                "An escape character for fields containing the quote character, instead of the default doubled-quote escaping.",
                Some('e'),
            )
            .named(
                "columns",
                SyntaxShape::List(SyntaxShape::String.into()),
                "The names (in order) of the columns to use.",
                None,
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert table into .tsv text."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs a TSV string representing the contents of this table.",
                example: "[[foo bar]; [1 2]] | to tsv",
                result: Some(Value::test_string("foo\tbar\n1\t2\n")),
            },
            Example {
                description: "Outputs a TSV string representing the contents of this record.",
                example: "{a: 1 b: 2} | to tsv",
                result: Some(Value::test_string("a\tb\n1\t2\n")),
            },
            Example {
                description: "Outputs a TSV stream with column names pre-determined.",
                example: "[[foo bar baz]; [1 2 3]] | to tsv --columns [baz foo]",
                result: Some(Value::test_string("baz\tfoo\n3\t1\n")),
            },
            Example {
                description: "Outputs a TSV string, escaping quotes in fields with a custom character instead of doubling them.",
                example: r#"[[foo]; ['say "hi"']] | to tsv --escape '\'"#,
                result: Some(Value::test_string("foo\n\"say \\\"hi\\\"\"\n")),
            },
            Example {
                description: "Outputs a TSV string, quoting fields with a custom character.",
                example: r#"[[foo]; ["a\tb"]] | to tsv --quote '|'"#,
                result: Some(Value::test_string("foo\n|a\tb|\n")),
            },
            Example {
                description: "Omit the column names from the first row.",
                example: "[[foo bar]; [1 2]] | to tsv --noheaders",
                result: Some(Value::test_string("1\t2\n")),
            },
        ]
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
        let head = call.head;
        let noheaders = call_has_flag(call, stack, self, "noheaders")?;
        let quote = call
            .get_flag(engine_state, stack, "quote")?
            .map(|v: Value| parse_single_char_flag(v, "quote"))
            .transpose()?
            .unwrap_or(Spanned {
                item: '"',
                span: head,
            });
        let escape = call
            .get_flag(engine_state, stack, "escape")?
            .map(|v: Value| parse_single_char_flag(v, "escape"))
            .transpose()?;
        let columns: Option<Vec<String>> = call.get_flag(engine_state, stack, "columns")?;
        let config = stack.get_config(engine_state);
        to_tsv(input, noheaders, quote, escape, columns, head, config)
    }
}

fn to_tsv(
    input: PipelineData,
    noheaders: bool,
    quote: Spanned<char>,
    escape: Option<Spanned<char>>,
    columns: Option<Vec<String>>,
    head: Span,
    config: Arc<Config>,
) -> Result<PipelineData, ShellError> {
    let sep = Spanned {
        item: '\t',
        span: head,
    };
    to_delimited_data(
        ToDelimitedDataArgs {
            noheaders,
            separator: sep,
            quote,
            escape,
            columns,
            format_name: "TSV",
            input,
            head,
            content_type: Some(mime::TEXT_TAB_SEPARATED_VALUES.to_string()),
        },
        config,
    )
}

#[cfg(test)]
mod test {
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;

    use crate::{Get, Metadata};

    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToTsv)
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            // Base functions that are needed for testing
            // Try to keep this working set small to keep tests running as fast as possible
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToTsv {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(Get {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{a: 1 b: 2} | to tsv | metadata | get content_type | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_string("text/tab-separated-values"),
            result.expect("There should be a result")
        );
    }
}
