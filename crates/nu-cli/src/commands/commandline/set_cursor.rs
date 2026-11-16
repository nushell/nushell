use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;

use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub struct CommandlineSetCursor;

impl Command for CommandlineSetCursor {
    fn name(&self) -> &str {
        "commandline set-cursor"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .switch(
                "end",
                "Set the current cursor position to the end of the buffer.",
                Some('e'),
            )
            .optional("pos", SyntaxShape::Int, "Cursor position to be set.")
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Set the current cursor position."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["repl", "interactive"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let mut repl = engine_state.repl_state.lock().expect("repl state mutex");
        if let Some(pos) = call.opt::<i64>(engine_state, stack, 0)? {
            repl.cursor_pos = if pos <= 0 {
                0usize
            } else {
                repl.buffer
                    .grapheme_indices(true)
                    .map(|(i, _c)| i)
                    .nth(pos as usize)
                    .unwrap_or(repl.buffer.len())
            };
            repl.selection = None;
            Ok(Value::nothing(call.head).into_pipeline_data())
        } else if call.has_flag(engine_state, stack, "end")? {
            repl.cursor_pos = repl.buffer.len();
            repl.selection = None;
            Ok(Value::nothing(call.head).into_pipeline_data())
        } else {
            Err(ShellError::Generic(GenericError::new_internal(
                "Required a positional argument or a flag",
                "",
            )))
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Move the cursor to a numbered position.",
                example: r#"commandline edit "ls"; commandline set-cursor 1; commandline get-cursor"#,
                result: Some(Value::test_int(1)),
            },
            Example {
                description: "Move the cursor to the end of the buffer.",
                example: r#"commandline edit "abc"; commandline set-cursor --end; commandline get-cursor"#,
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "Move the cursor back to the start.",
                example: r#"commandline edit "abc"; commandline set-cursor 0; commandline get-cursor"#,
                result: Some(Value::test_int(0)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(CommandlineSetCursor)
    }
}
