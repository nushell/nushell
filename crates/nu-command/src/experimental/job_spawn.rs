use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32},
        mpsc,
    },
    thread,
};

use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{
    OutDest, Signals,
    engine::{Closure, CurrentJob, Job, Mailbox, Redirection, ThreadJob},
    report_shell_error,
};

#[derive(Clone)]
pub struct JobSpawn;

impl Command for JobSpawn {
    fn name(&self) -> &str {
        "job spawn"
    }

    fn description(&self) -> &str {
        "Spawn a background job and retrieve its ID."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("job spawn")
            .category(Category::Experimental)
            .input_output_types(vec![(Type::Nothing, Type::Int)])
            .named(
                "description",
                SyntaxShape::String,
                "An optional description for this job.",
                Some('d'),
            )
            .switch(
                "auto-kill",
                "Kill this job on `exit` without warning that it is still running.",
                Some('k'),
            )
            .required(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "The closure to run in another thread.",
            )
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["background", "bg", "&"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let closure: Closure = call.req(engine_state, stack, 0)?;

        // The job thread's engine state is a clone of this one, so an unavailable
        // block can be reported here, where the caller's `try`/`catch` sees it,
        // instead of from the background thread after the job was registered.
        engine_state.get_closure_block(&closure, head)?;

        let description: Option<String> = call.get_flag(engine_state, stack, "description")?;
        let auto_kill = call.has_flag(engine_state, stack, "auto-kill")?;
        let job_stack = stack.clone();

        let mut job_state = engine_state.clone();
        job_state.is_interactive = false;
        // A background job never returns to the prompt, even when spawned by the REPL.
        job_state.is_repl = false;

        // the new job should have its ctrl-c independent of foreground
        let job_signals = Signals::new(Arc::new(AtomicBool::new(false)));
        job_state.set_signals(job_signals.clone());

        // the new job has a separate process group state for its processes
        job_state.pipeline_externals_state = Arc::new((AtomicU32::new(0), AtomicU32::new(0)));

        job_state.exit_warning_given = Arc::new(AtomicBool::new(false));

        let jobs = job_state.jobs.clone();
        let mut jobs = jobs.lock().expect("jobs lock is poisoned!");

        let (send, recv) = mpsc::channel();

        let id = {
            let thread_job = ThreadJob::new(job_signals, description, auto_kill, send);

            let id = jobs.add_job(Job::Thread(thread_job.clone()));

            job_state.current_job = CurrentJob {
                id,
                root: if engine_state.is_background_job() {
                    engine_state.current_job.root
                } else {
                    id
                },
                background_thread_job: Some(thread_job),
                mailbox: Arc::new(Mutex::new(Mailbox::new(recv))),
            };

            id
        };

        // Counted from before the thread starts until it returns, so the line editor keeps
        // checking for the job's output, even after `job kill` took the job out of the table.
        let running = job_state.job_output.job_running();

        let result = thread::Builder::new()
            .name(format!("background job {}", id.get()))
            .spawn(move || {
                // Bound before the guard below, so it drops after it: the job counts as running
                // until its thread returns.
                let _running = running;

                // This also runs when the closure panics, so it recovers a poisoned jobs lock
                // instead of panicking: a panic while unwinding would abort the shell.
                scopeguard::defer! {
                    let mut jobs = job_state
                        .jobs
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());

                    jobs.remove_job(id);

                    // The REPL's repainter lets job threads repaint the prompt, and while it is
                    // installed the line editor polls for input instead of blocking. Once the
                    // last job thread ends nothing can repaint, so drop it. This runs under the
                    // jobs lock, which the REPL also holds while it installs the repainter.
                    // Check even when `remove_job` found nothing: `job kill` takes a job out of
                    // the table before its thread ends.
                    if !jobs.has_thread_jobs() {
                        job_state.prompt_state.set_repainter(None);
                    }
                }

                let mut stack = job_stack.reset_pipes();
                let stack = stack.push_redirection(
                    Some(Redirection::Pipe(OutDest::Null)),
                    Some(Redirection::Pipe(OutDest::Null)),
                );
                ClosureEvalOnce::try_new_preserve_out_dest(&job_state, &stack, closure, head)
                    .and_then(|eval| eval.run_with_input(PipelineData::Empty))
                    .and_then(|data| data.drain())
                    .unwrap_or_else(|err| {
                        if !job_state.signals().interrupted() {
                            report_shell_error(None, &job_state, &err);
                        }
                    });
            });

        match result {
            Ok(_) => Ok(Value::int(id.get() as i64, head).into_pipeline_data()),
            Err(err) => {
                jobs.remove_job(id);
                Err(ShellError::Io(IoError::new_with_additional_context(
                    err,
                    call.head,
                    None,
                    "Failed to spawn thread for job",
                )))
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "job spawn { sleep 5sec; rm evidence.pdf }",
                description: "Spawn a background job to do some time consuming work.",
                result: None,
            },
            Example {
                example: "job spawn --auto-kill { loop { sleep 1sec } }",
                description: "Spawn a job that `exit` kills without warning about it.",
                result: None,
            },
            Example {
                example: "job spawn -d 'waiting for input' { job recv }",
                description: "Spawn a described job that waits for a message.",
                result: None,
            },
        ]
    }

    fn extra_description(&self) -> &str {
        "Executes the provided closure in a background thread
and registers this task in the background job table, which can be retrieved with `job list`.

This command returns the job id of the newly created job.

The --auto-kill flag applies to the spawned thread job. If an external process
inside it is suspended and registered as a separate frozen job, it would still
trigger the exit warning.
            "
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(JobSpawn)
    }
}
