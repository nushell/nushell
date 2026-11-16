use nu_engine::command_prelude::*;
use nu_protocol::OutDest;
use nu_protocol::shell_error::generic::GenericError;

#[derive(Clone)]
pub struct Complete;

impl Command for Complete {
    fn name(&self) -> &str {
        "complete"
    }

    fn signature(&self) -> Signature {
        Signature::build("complete")
            .category(Category::System)
            .input_output_types(vec![(Type::Any, Type::record())])
    }

    fn description(&self) -> &str {
        "Capture the outputs and exit code from an external piped in command in a nushell table."
    }

    fn extra_description(&self) -> &str {
        "In order to capture stdout, stderr, and exit_code, externally piped in commands need to be wrapped with `do`"
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        match input {
            PipelineData::ByteStream(stream, ..) => {
                let Ok(mut child) = stream.into_child() else {
                    return Err(ShellError::Generic(GenericError::new(
                        "Complete only works with external commands",
                        "complete only works on external commands",
                        call.head,
                    )));
                };

                // `complete` reports non-zero status via its `exit_code` field.
                // Mark child status as handled so global `pipefail` does not raise
                // `non_zero_exit_code` after this command has already captured it.
                #[cfg(feature = "os")]
                child.ignore_error(true);

                let output = child.wait_with_output()?;
                let exit_code = output.exit_status.code();
                let mut record = Record::new();

                if let Some(stdout) = output.stdout {
                    record.push(
                        "stdout",
                        match String::from_utf8(stdout) {
                            Ok(str) => Value::string(str, head),
                            Err(err) => Value::binary(err.into_bytes(), head),
                        },
                    );
                }

                if let Some(stderr) = output.stderr {
                    record.push(
                        "stderr",
                        match String::from_utf8(stderr) {
                            Ok(str) => Value::string(str, head),
                            Err(err) => Value::binary(err.into_bytes(), head),
                        },
                    );
                }

                record.push("exit_code", Value::int(exit_code.into(), head));

                Ok(Value::record(record, call.head).into_pipeline_data())
            }
            // bubble up errors from the previous command
            PipelineData::Value(Value::Error { error, .. }, _) => Err(*error),
            _ => Err(ShellError::Generic(GenericError::new(
                "Complete only works with external commands",
                "complete only works on external commands",
                head,
            ))),
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                // `$nu.current-exe` keeps the example portable and avoids depending
                // on which external commands happen to be installed.
                description: "Run an external command to completion and read its stdout.",
                example: "^$nu.current-exe -c 'print hi' | complete | get stdout | str trim",
                #[cfg(test)]
                result: None,
                #[cfg(not(test))]
                result: Some(Value::test_string("hi")),
            },
            Example {
                description: "Read the exit code of a command that fails.",
                example: "^$nu.current-exe -c 'exit 3' | complete | get exit_code",
                #[cfg(test)]
                result: None,
                #[cfg(not(test))]
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "Capture standard error separately from standard output.",
                example: "^$nu.current-exe -c 'print -e oops; exit 2' | complete | get stderr | str trim",
                #[cfg(test)]
                result: None,
                #[cfg(not(test))]
                result: Some(Value::test_string("oops")),
            },
            Example {
                description: "A command that succeeds reports exit code zero.",
                example: "^$nu.current-exe -c 'exit 0' | complete | get exit_code",
                #[cfg(test)]
                result: None,
                #[cfg(not(test))]
                result: Some(Value::test_int(0)),
            },
        ]
    }

    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeSeparate), Some(OutDest::PipeSeparate))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Complete)
    }
}
