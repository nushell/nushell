use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Idx;

impl Command for Idx {
    fn name(&self) -> &str {
        "idx"
    }

    fn signature(&self) -> Signature {
        Signature::build("idx")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .category(Category::FileSystem)
    }

    fn description(&self) -> &str {
        "Manage in-memory file index state."
    }

    fn extra_description(&self) -> &str {
        "Use one of the subcommands: init, status, find, search, watch, drop, dirs, files. \
By default `idx init` enables filesystem watching so the index updates as files change; pass `--no-watch` for a static index. \
Use `idx watch` to stream change events from that live index into a pipeline."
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
                description: "Initialize the index for the current directory and check its status.",
                example: "idx init . --wait; idx status | get initialized",
                result: None,
            },
            Example {
                description: "Fuzzy-find paths in the index after building it.",
                example: "idx init . --wait; idx find main --limit 5",
                result: None,
            },
            Example {
                description: "Release the in-memory index when it is no longer needed.",
                example: "idx init .; idx drop",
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
        nu_test_support::test().examples(Idx)
    }
}
