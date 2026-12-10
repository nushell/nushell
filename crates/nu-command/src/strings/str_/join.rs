use nu_engine::command_prelude::*;
use nu_protocol::{Config, Signals, shell_error::io::IoError};
use std::sync::Arc;

use std::io::Write;

#[derive(Clone)]
pub struct StrJoin;

impl Command for StrJoin {
    fn name(&self) -> &str {
        "str join"
    }

    fn signature(&self) -> Signature {
        Signature::build("str join")
            .input_output_types(vec![
                (Type::List(Box::new(Type::Any)), Type::String),
                (Type::String, Type::String),
            ])
            .optional(
                "separator",
                SyntaxShape::String,
                "Optional separator to use when creating string.",
            )
            .allow_variants_without_examples(true)
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Concatenate multiple strings into a single string, with an optional separator between each."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["collect", "concatenate"]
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
        let separator: Option<String> = call.opt(engine_state, stack, 0)?;
        run(call, input, separator, stack.get_config(engine_state))
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let separator: Option<String> = call.opt_const(stack, 0)?;
        run(
            call,
            input,
            separator,
            working_set.permanent().get_config().clone(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Create a string from input.",
                example: "['nu', 'shell'] | str join",
                result: Some(Value::test_string("nushell")),
            },
            Example {
                description: "Create a string from input with a separator.",
                example: "['nu', 'shell'] | str join '-'",
                result: Some(Value::test_string("nu-shell")),
            },
        ]
    }
}

fn run(
    call: &Call,
    mut input: PipelineData,
    separator: Option<String>,
    config: Arc<Config>,
) -> Result<PipelineData, ShellError> {
    let span = call.head;

    let metadata = input.take_metadata();
    let mut iter = input.into_iter();
    let mut first = true;

    let output = ByteStream::from_fn(
        span,
        Signals::empty(),
        ByteStreamType::String,
        move |buffer| {
            let from_io_error = IoError::factory(span, None);

            // Write each input to the buffer
            if let Some(value) = iter.next() {
                // Write the separator if this is not the first
                if first {
                    first = false;
                } else if let Some(separator) = &separator {
                    write!(buffer, "{separator}").map_err(&from_io_error)?;
                }

                match value {
                    Value::Error { error, .. } => {
                        return Err(*error);
                    }
                    Value::Date { val, .. } => {
                        let date_str = if val.year() >= 0 && val.year() <= 9999 {
                            val.to_rfc2822()
                        } else {
                            val.to_rfc3339()
                        };
                        write!(buffer, "{date_str}").map_err(&from_io_error)?
                    }
                    value => write!(buffer, "{}", value.to_expanded_string("\n", &config))
                        .map_err(&from_io_error)?,
                }
                Ok(true)
            } else {
                Ok(false)
            }
        },
    );

    Ok(PipelineData::byte_stream(output, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_test_support::prelude::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrJoin)
    }

    #[test]
    fn str_join_respects_runtime_filesize_precision() -> nu_test_support::Result {
        nu_test_support::test()
            .run("$env.config.filesize.precision = 3; [10.1234MB] | str join")
            .expect_value_eq("10.123 MB")
    }
}
