use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Job;

impl Command for Job {
    fn name(&self) -> &str {
        "job"
    }

    fn signature(&self) -> Signature {
        Signature::build("job")
            .category(Category::Experimental)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with background jobs."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example::plain(
                "Spawn a background job and get its id.",
                "job spawn { sleep 10sec }",
            ),
            Example::plain("List the currently running background jobs.", "job list"),
            Example::plain(
                "Send a message to a job and then read it back.",
                "let id = job spawn { job recv }; 'hello' | job send $id; job recv",
            ),
        ]
    }
}
