use nu_engine::command_prelude::*;
use nu_protocol::shell_error::{generic::GenericError, io::IoError};
use std::io::Write;

#[derive(Clone)]
pub struct ToFile;

impl Command for ToFile {
    fn name(&self) -> &str {
        "to file"
    }

    fn signature(&self) -> Signature {
        Signature::build("to file")
            .input_output_types(vec![
                (Type::String, Type::String),
                (Type::Binary, Type::String),
            ])
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Write text or binary data to a temporary file and return its path."
    }

    fn extra_description(&self) -> &str {
        "This is for programs that only read from a file. The file is complete before the program starts.

Nushell deletes the file when the script, the job or the command line at the prompt that made it
is done. To keep a file, use `save`. Convert other data first, for example with `to json`."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "temporary",
            "tempfile",
            "mktemp",
            "process substitution",
            "psub",
        ]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Compare the output of two commands.",
                example: "^diff (^ls dir1 | to file) (^ls dir2 | to file)",
                result: None,
            },
            Example {
                description: "Give a program a config file that is made on the spot.",
                example: "^server --config ({port: 8080} | to json | to file)",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let from_io_error = |err| IoError::new(err, head, None);

        let mut file = tempfile::Builder::new()
            .prefix("nu-")
            .tempfile()
            .map_err(from_io_error)?;
        match input {
            PipelineData::ByteStream(stream, ..) => stream.write_to(&mut file)?,
            PipelineData::Value(Value::String { val, .. }, ..) => {
                file.write_all(val.as_bytes()).map_err(from_io_error)?
            }
            PipelineData::Value(Value::Binary { val, .. }, ..) => {
                file.write_all(&val).map_err(from_io_error)?
            }
            PipelineData::Value(Value::Error { error, .. }, ..) => return Err(*error),
            input => {
                return Err(ShellError::OnlySupportsThisInputType {
                    exp_input_type: "string or binary".into(),
                    wrong_type: input.get_type().to_string(),
                    dst_span: head,
                    src_span: input.span().unwrap_or(head),
                });
            }
        }
        file.flush().map_err(from_io_error)?;

        // Close the file, so that other programs can open it on Windows.
        let path = file
            .into_temp_path()
            .keep()
            .map_err(|err| from_io_error(err.error))?;
        engine_state
            .temp_files
            .add(engine_state.current_job.id, path.clone());
        let path = path.into_os_string().into_string().map_err(|path| {
            ShellError::Generic(GenericError::new(
                "Path is not UTF-8",
                format!("the temporary directory is {}", path.display()),
                head,
            ))
        })?;
        Ok(Value::string(path, head).into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToFile)
    }
}
