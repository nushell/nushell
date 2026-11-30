use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;
use nu_protocol::{Effect, Follows, Handed};

#[derive(Clone)]
pub struct Collect;

impl Command for Collect {
    fn name(&self) -> &str {
        "collect"
    }

    fn signature(&self) -> Signature {
        Signature::build("collect")
            .effect(Effect::Const)
            .follows(Follows::Closure)
            .handed(Handed::Whole)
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
        _call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        // This is compiled specially by the IR compiler. The code here is never used when
        // running in IR mode.
        eprintln!(
            "Tried to execute 'run' for the 'collect' command: this code path should never be reached in IR mode"
        );
        unreachable!();
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Use the second value in the stream.",
                example: "[1 2 3] | collect { |x| $x.1 }",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Sum a stream by collecting it into one value.",
                example: "[1 2 3 4] | collect { |x| $x | math sum }",
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Join a stream's items with a separator.",
                example: r#"[a b c] | collect { |x| $x | str join "-" }"#,
                result: Some(Value::test_string("a-b-c")),
            },
            Example {
                description: "Read and write to the same file.",
                example: "open file.txt | collect | save -f file.txt",
                result: None,
            },
            Example {
                description: "Collect a stream into a list, then sort the whole list.",
                example: "[3 1 2] | collect { |x| $x | sort }",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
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
