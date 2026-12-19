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

        // A background job shares its job table with the shell, so cleaning up here would
        // kill every job. End only this job; the `Exit` error then unwinds through its
        // closure, and the job thread removes its own entry from the table.
        if let Some(job) = &engine_state.current_job.background_thread_job {
            let _ = job.kill();
            return Err(ShellError::Exit {
                code: exit_code,
                abort,
            });
        }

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
        vec![Example {
            description: "Exit the current shell",
            example: "exit",
            result: None,
        }]
    }
}
