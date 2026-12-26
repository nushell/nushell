use std::time::Duration;

use nu_engine::command_prelude::*;
use nu_protocol::{JobId, engine::Job};

#[derive(Clone)]
pub struct JobWait;

const CTRL_C_CHECK_INTERVAL: Duration = Duration::from_millis(100);

impl Command for JobWait {
    fn name(&self) -> &str {
        "job wait"
    }

    fn description(&self) -> &str {
        "Wait for a background job to finish."
    }

    fn extra_description(&self) -> &str {
        "This command blocks the current thread until the job is no longer in the job table, which can be retrieved with `job list`.
It returns right away if the job has already finished or was killed.

The result of the job's closure is not returned. To get data out of a job, send it with `job send` and read it with `job recv`.

Frozen jobs cannot be waited for, as they don't make progress until they are resumed with `job unfreeze`."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("job wait")
            .category(Category::Experimental)
            .required("id", SyntaxShape::Int, "The id of the job to wait for.")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["join", "block", "finish", "complete"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let id_arg: Spanned<usize> = call.req(engine_state, stack, 0)?;
        let id = JobId::new(id_arg.item);
        let span = id_arg.span;

        if id == engine_state.current_job.id {
            return Err(JobError::WaitForSelf { span, id }.into());
        }

        let mut jobs = engine_state.jobs.lock().expect("jobs lock is poisoned!");

        // A job can finish before the caller gets to wait for it, so an id that was handed out
        // but is no longer in the table is not an error.
        if id == JobId::ZERO || id >= jobs.next_id() {
            return Err(JobError::NotFound { span, id }.into());
        }

        let job_removed = jobs.job_removed();

        loop {
            #[cfg(unix)]
            if jobs.lost_wait(id) {
                return Err(ShellError::Io(IoError::new_internal(
                    std::io::Error::other(format!("lost wait ownership of job {}", id.get())),
                    "child exit status unavailable",
                )));
            }
            match jobs.lookup(id) {
                None => return Ok(Value::nothing(head).into_pipeline_data()),
                Some(Job::Frozen(_)) if jobs.is_frozen(id) => {
                    return Err(JobError::AlreadyFrozen { span, id }.into());
                }
                Some(Job::Thread(_) | Job::Frozen(_)) => {}
            }

            engine_state.signals().check(&head)?;

            // This releases the jobs lock while waiting.
            (jobs, _) = job_removed
                .wait_timeout(jobs, CTRL_C_CHECK_INTERVAL)
                .expect("jobs lock is poisoned!");
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "let id = job spawn { sleep 1sec }; job wait $id",
                description: "Wait for a newly spawned job to finish.",
                result: None,
            },
            Example {
                example: "let ids = 1..3 | each { |n| job spawn { sleep ($n * 100ms) } }; for id in $ids { job wait $id }",
                description: "Wait for several jobs to finish.",
                result: None,
            },
            Example {
                example: "let id = job spawn { 'hi' | job send 0 }; job wait $id; job recv",
                description: "Wait for a job to finish, then read the message it sent.",
                result: None,
            },
        ]
    }
}
