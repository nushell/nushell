use nu_engine::{command_prelude::*, exit::cleanup};

#[derive(Clone)]
pub struct Exit;

impl Command for Exit {
    fn name(&self) -> &str {
        "exit"
    }

    fn signature(&self) -> Signature {
        Signature::build("exit")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .optional(
                "exit_code",
                SyntaxShape::Int,
                "Exit code to return immediately with.",
            )
            .switch("abort", "Exit by abort.", None)
            .category(Category::Shells)
    }

    fn description(&self) -> &str {
        "Exit Nu."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["quit", "close", "exit_code", "error_code", "logout"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let exit_code: Option<i64> = call.opt(engine_state, stack, 0)?;

        let abort = call.has_flag(engine_state, stack, "abort")?;
        let exit_code = exit_code.map_or(0, |it| it as i32);

        if abort {
            if cleanup((), engine_state).is_some() {
                Ok(Value::nothing(call.head).into_pipeline_data())
            } else {
                Err(ShellError::Exit {
                    code: exit_code,
                    abort: true,
                })
            }
        } else if cleanup((), engine_state).is_some() {
            Ok(Value::nothing(call.head).into_pipeline_data())
        } else {
            Err(ShellError::Exit {
                code: exit_code,
                abort: false,
            })
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Exit the current shell",
                example: "exit",
                result: None,
            },
            Example {
                description: "Exit the current shell with a successful status code",
                example: "exit 0",
                result: None,
            },
            Example {
                description: "Exit the current shell with a failure status code",
                example: "exit 1",
                result: None,
            },
            Example {
                description: "Exit by abort, as a process that failed a debug assertion does",
                example: "exit --abort",
                result: None,
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Exit)
    }
}
