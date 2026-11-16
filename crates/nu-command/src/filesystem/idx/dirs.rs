use super::state::stream_dirs;
use nu_engine::command_prelude::*;
#[derive(Clone)]
pub struct IdxDirs;

impl Command for IdxDirs {
    fn name(&self) -> &str {
        "idx dirs"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .optional(
                "query",
                SyntaxShape::String,
                "Optional fuzzy query to filter indexed directories.",
            )
            .input_output_types(vec![(Type::Nothing, Type::List(Box::new(Type::record())))])
            .category(Category::FileSystem)
    }

    fn description(&self) -> &str {
        "List indexed directories, or fuzzy-match directories by query."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List all indexed directories",
                example: "idx dirs",
                result: None,
            },
            Example {
                description: "Fuzzy-match indexed directories by query",
                example: "idx dirs src",
                result: None,
            },
            Example {
                description: "Check whether any indexed directory lives under src",
                example: "idx init . --wait; idx dirs | get relative_path | any {|path| $path | str starts-with 'src' }",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stream_dirs(
            call.opt::<String>(engine_state, stack, 0)?,
            call.head,
            engine_state.signals(),
        )
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(IdxDirs)
    }
}
