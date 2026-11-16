use super::state::drop_runtime;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct IdxDrop;

impl Command for IdxDrop {
    fn name(&self) -> &str {
        "idx drop"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Nothing, Type::record())])
            .category(Category::FileSystem)
    }

    fn description(&self) -> &str {
        "Drop the current idx runtime from memory."
    }

    fn extra_description(&self) -> &str {
        "Use this when you want to free the in-memory index completely before reinitializing it."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::value(drop_runtime(call.head)?, None))
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Drop the in-memory index after initializing it.",
                example: "idx init .; idx drop",
                result: None,
            },
            Example {
                description: "Rebuild the index from scratch by dropping it first.",
                example: "idx drop; idx init . --wait",
                result: None,
            },
            Example {
                description: "Drop the runtime and confirm it reports as uninitialized.",
                example: "idx init .; idx drop; idx status | get initialized",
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
        nu_test_support::test().examples(IdxDrop)
    }
}
