use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub struct CommandlineGetCursor;

impl Command for CommandlineGetCursor {
    fn name(&self) -> &str {
        "commandline get-cursor"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Nothing, Type::Int)])
            .allow_variants_without_examples(true)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Get the current cursor position."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["repl", "interactive"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let repl = engine_state.repl_state.lock().expect("repl state mutex");
        let char_pos = repl
            .buffer
            .grapheme_indices(true)
            .chain(std::iter::once((repl.buffer.len(), "")))
            .position(|(i, _c)| i == repl.cursor_pos)
            .expect("Cursor position isn't on a grapheme boundary");
        match i64::try_from(char_pos) {
            Ok(pos) => Ok(Value::int(pos, call.head).into_pipeline_data()),
            Err(e) => Err(ShellError::Generic(GenericError::new_internal(
                "Failed to convert cursor position to int",
                e.to_string(),
            ))),
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Get the cursor position after moving it.",
                example: r#"commandline edit "ls"; commandline set-cursor 1; commandline get-cursor"#,
                result: Some(Value::test_int(1)),
            },
            Example {
                description: "The cursor is at the end after replacing the buffer.",
                example: r#"commandline edit "ls -l"; commandline get-cursor"#,
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Move the cursor to the end and read its position.",
                example: r#"commandline edit "abc"; commandline set-cursor --end; commandline get-cursor"#,
                result: Some(Value::test_int(3)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(CommandlineGetCursor)
    }
}
