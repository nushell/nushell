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
            Example {
                description: "Spawn a background job and get its id.",
                example: "job spawn { sleep 10sec }",
                result: None,
            },
            Example {
                description: "List the currently running background jobs.",
                example: "job list",
                result: None,
            },
            Example {
                description: "Send a message to a job and then read it back.",
                example: "let id = job spawn { job recv }; 'hello' | job send $id; job recv",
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
        nu_test_support::test().examples(Job)
    }
}
