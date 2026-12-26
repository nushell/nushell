use nu_engine::command_prelude::*;
use nu_protocol::{JobId, engine::Job, process::check_ok, shell_error::generic::GenericError};

#[derive(Clone)]
pub struct JobUnfreeze;

impl Command for JobUnfreeze {
    fn name(&self) -> &str {
        "job unfreeze"
    }

    fn description(&self) -> &str {
        "Unfreeze a frozen process job in foreground."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("job unfreeze")
            .category(Category::Experimental)
            .optional("id", SyntaxShape::Int, "The process id to unfreeze.")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["fg"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        stack.require_stdin(head)?;

        let mut jobs = engine_state.jobs.lock().expect("jobs lock is poisoned!");

        let id: Option<usize> = call.opt(engine_state, stack, 0)?;
        let id = id
            .map(JobId::new)
            .or_else(|| jobs.most_recent_frozen_job_id())
            .ok_or(JobError::NoneToUnfreeze { span: head })?;

        match jobs.lookup(id) {
            None => return Err(JobError::NotFound { span: head, id }.into()),
            Some(Job::Thread(_)) => return Err(JobError::CannotUnfreeze { span: head, id }.into()),
            Some(Job::Frozen(_)) => {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let failure = |err: std::io::Error| {
            // Job-control refusals carry a reason, not an OS error code.
            // Preserve it without passing Other through the I/O kind conversion.
            if err.kind() == std::io::ErrorKind::Other {
                return ShellError::Generic(GenericError::new(
                    err.to_string(),
                    "Failed to unfreeze foreground process",
                    head,
                ));
            }
            ShellError::Io(IoError::new_internal(
                err,
                "Failed to unfreeze foreground process",
            ))
        };
        let guard = jobs
            .resume_group(
                id,
                engine_state
                    .is_interactive
                    .then_some(&engine_state.pipeline_externals_state),
                engine_state.current_thread_job().cloned(),
                tx,
            )
            .map_err(failure)?;
        drop(jobs);
        let result = loop {
            use std::sync::mpsc::RecvTimeoutError;
            match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(std::io::Error::other("resume cancelled"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    engine_state
                        .jobs
                        .lock()
                        .expect("jobs lock is poisoned!")
                        .retry_resume_checks();
                }
            }
        };
        if result.is_err()
            && let Some(guard) = &guard
        {
            // A late joiner may release the last lease after we return.
            // Never block on Jobs while holding the foreground lock.
            let table = std::sync::Arc::downgrade(&engine_state.jobs);
            guard.on_cancel(move |selected| {
                let table = table
                    .upgrade()
                    .ok_or_else(|| std::io::Error::other("jobs unavailable"))?;
                let jobs = table
                    .lock()
                    .map_err(|_| std::io::Error::other("jobs lock poisoned"))?;
                jobs.return_cancelled_terminal(selected)
            });
        }
        drop(guard);
        let (result, mut members) = result.map_err(failure)?;
        if engine_state.is_interactive && !members.is_empty() {
            // A waiter may have published CONT or exit since completion.
            // Never hold Jobs while writing to the terminal.
            let jobs = engine_state.jobs.lock().expect("jobs lock is poisoned!");
            members.retain(|&member| jobs.is_frozen(member));
            drop(jobs);
            for member in members {
                println!("\nJob {} is re-frozen", member.get());
            }
        }
        if let Some(status) = result {
            check_ok(status, false, head)?;
        }

        Ok(Value::nothing(head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "job unfreeze",
                description: "Unfreeze the latest frozen job.",
                result: None,
            },
            Example {
                example: "job unfreeze 4",
                description: "Unfreeze a specific frozen job by its PID.",
                result: None,
            },
        ]
    }

    fn extra_description(&self) -> &str {
        "When a running process is frozen (with the SIGTSTP signal or with the Ctrl-Z key on unix),
a background job gets registered for this process, which can then be resumed using this command."
    }
}
