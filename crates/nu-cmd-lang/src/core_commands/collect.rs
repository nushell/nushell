use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct Collect;

impl Command for Collect {
    fn name(&self) -> &str {
        "collect"
    }

    fn signature(&self) -> Signature {
        Signature::build("collect")
            .handed(Handed::Whole)
            .follows(Follows::Closure)
            .input_output_types(vec![(Type::Any, Type::Any)])
            .optional(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "The closure to run once the stream is collected.",
            )
            // NOTE: `--keep-env` is declared but not implemented in this branch. The IR
            // compiler ignores it, so no example below uses it; doing so would claim
            // behavior that does not exist yet.
            .switch(
                "keep-env",
                "Let the closure affect environment variables.",
                None,
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Collect a stream into a value."
    }

    fn extra_description(&self) -> &str {
        "If provided, run a closure with the collected value as input.

The entire stream will be collected into one value in memory, so if the stream
is particularly large, this can cause high memory usage."
    }

    fn command_type(&self) -> CommandType {
        CommandType::Keyword
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Err(super::indirect_keyword_call(self.name(), call.head))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Use the second value in the stream.",
                example: "[1 2 3] | collect { |x| $x.1 }",
                result: Some(Value::test_int(2)),
            },
            Example::with_result(
                "Sum a stream by collecting it into one value.",
                "[1 2 3 4] | collect { |x| $x | math sum }",
                10,
            ),
            Example::with_result(
                "Join a stream's items with a separator.",
                r#"[a b c] | collect { |x| $x | str join "-" }"#,
                "a-b-c",
            ),
            Example {
                description: "Read and write to the same file.",
                example: "open file.txt | collect | save -f file.txt",
                result: None,
            },
            Example::with_result(
                "Collect a stream into a list, then sort the whole list.",
                "[3 1 2] | collect { |x| $x | sort }",
                [1, 2, 3],
            ),
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Collect)
    }
}
