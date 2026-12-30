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
        // Mid-cluster positions count as past the cluster, matching `flush_engine_state_repl_buffer`.
        let char_pos = repl
            .buffer
            .grapheme_indices(true)
            .take_while(|&(i, _)| i < repl.cursor_pos)
            .count();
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
mod tests {
    use super::*;
    use crate::commands::commandline::CommandlineEdit;
    use nu_protocol::DeclId;
    use nu_protocol::engine::StateWorkingSet;
    use nu_protocol::ir;

    fn setup_engine() -> EngineState {
        let mut engine_state = EngineState::new();
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);
            working_set.add_decl(Box::new(CommandlineEdit));
            working_set.add_decl(Box::new(CommandlineGetCursor));
            working_set.render()
        };
        engine_state.merge_delta(delta).expect("merge delta");
        engine_state
    }

    fn run_edit(engine_state: &EngineState, flag: Option<&str>, text: &str) {
        let mut stack = Stack::new();
        let mut builder = ir::Call::build(DeclId::new(0), Span::test_data());
        builder.add_positional(&mut stack, Span::test_data(), Value::test_string(text));
        if let Some(flag) = flag {
            builder.add_flag(&mut stack, flag, "", Span::test_data());
        }
        let call = builder.finish();
        CommandlineEdit
            .run(engine_state, &mut stack, &call, PipelineData::empty())
            .expect("commandline edit should succeed");
    }

    fn run_get_cursor(engine_state: &EngineState) -> i64 {
        let mut stack = Stack::new();
        let call = ir::Call::build(DeclId::new(0), Span::test_data()).finish();
        let output = CommandlineGetCursor
            .run(engine_state, &mut stack, &call, PipelineData::empty())
            .expect("commandline get-cursor should succeed");
        output
            .into_value(Span::test_data())
            .expect("value")
            .as_int()
            .expect("int cursor")
    }

    #[test]
    fn append_merging_graphemes_keeps_cursor_on_boundary() {
        let engine_state = setup_engine();

        // CR followed by --append LF merges into a single CRLF grapheme cluster.
        run_edit(&engine_state, None, "\r");
        run_edit(&engine_state, Some("append"), "\n");
        assert_eq!(run_get_cursor(&engine_state), 1);
        assert_eq!(engine_state.repl_state.lock().expect("lock").cursor_pos, 1);

        // Base char followed by --append combining mark merges into one grapheme cluster.
        run_edit(&engine_state, None, "e");
        run_edit(&engine_state, Some("append"), "\u{0301}");
        assert_eq!(run_get_cursor(&engine_state), 1);

        // Cursor at byte 0 stays at 0 when appending a combining/merging character.
        run_edit(&engine_state, None, "\r");
        engine_state.repl_state.lock().expect("lock").cursor_pos = 0;
        run_edit(&engine_state, Some("append"), "\n");
        assert_eq!(run_get_cursor(&engine_state), 0);
    }

    #[test]
    fn insert_merging_graphemes_keeps_cursor_on_boundary() {
        let engine_state = setup_engine();

        // Inserting CR before LF at byte offset 0 keeps the exact cursor offset for follow-up inserts.
        run_edit(&engine_state, None, "\n");
        engine_state.repl_state.lock().expect("lock").cursor_pos = 0;
        run_edit(&engine_state, Some("insert"), "\r");
        assert_eq!(run_get_cursor(&engine_state), 1);
        assert_eq!(engine_state.repl_state.lock().expect("lock").cursor_pos, 1);
        run_edit(&engine_state, Some("insert"), "x");
        assert_eq!(
            engine_state.repl_state.lock().expect("lock").buffer,
            "\rx\n"
        );
        assert_eq!(run_get_cursor(&engine_state), 2);

        // Two sequential flag-codepoint inserts before an existing flag do not jump past it.
        run_edit(&engine_state, None, "\u{1F1EC}\u{1F1E7}");
        engine_state.repl_state.lock().expect("lock").cursor_pos = 0;
        run_edit(&engine_state, Some("insert"), "\u{1F1FA}");
        run_edit(&engine_state, Some("insert"), "\u{1F1F8}");
        assert_eq!(
            engine_state.repl_state.lock().expect("lock").buffer,
            "\u{1F1FA}\u{1F1F8}\u{1F1EC}\u{1F1E7}"
        );
        assert_eq!(run_get_cursor(&engine_state), 1);

        // Inserting a combining mark after base char keeps cursor on grapheme boundary.
        run_edit(&engine_state, None, "e");
        run_edit(&engine_state, Some("insert"), "\u{0301}");
        assert_eq!(run_get_cursor(&engine_state), 1);

        // Mid-cluster cursor_pos stays exact; out-of-bounds cursor_pos clamps to buffer end.
        {
            let mut repl = engine_state.repl_state.lock().expect("lock");
            repl.buffer = "\r\n".to_string();
            repl.cursor_pos = 1;
        }
        run_edit(&engine_state, Some("insert"), "a");
        assert_eq!(
            engine_state.repl_state.lock().expect("lock").buffer,
            "\ra\n"
        );
        assert_eq!(run_get_cursor(&engine_state), 2);

        engine_state.repl_state.lock().expect("lock").cursor_pos = 99;
        run_edit(&engine_state, Some("insert"), "b");
        assert_eq!(
            engine_state.repl_state.lock().expect("lock").buffer,
            "\ra\nb"
        );
        assert_eq!(run_get_cursor(&engine_state), 4);
    }

    #[test]
    fn get_cursor_handles_mid_grapheme_and_oob_cursor_without_panicking() {
        let engine_state = setup_engine();

        assert_eq!(run_get_cursor(&engine_state), 0);

        {
            let mut repl = engine_state.repl_state.lock().expect("lock");
            repl.buffer = "\r\n".to_string();
            repl.cursor_pos = 1;
        }
        assert_eq!(run_get_cursor(&engine_state), 1);

        engine_state.repl_state.lock().expect("lock").cursor_pos = 99;
        assert_eq!(run_get_cursor(&engine_state), 1);
    }

    #[test]
    fn edit_handles_mid_utf8_middle_cursor_flags_and_empty_inputs() {
        let engine_state = setup_engine();

        // Empty edits on an empty buffer leave cursor at 0.
        run_edit(&engine_state, Some("append"), "");
        assert_eq!(run_get_cursor(&engine_state), 0);
        run_edit(&engine_state, Some("insert"), "");
        assert_eq!(run_get_cursor(&engine_state), 0);

        // Appending when cursor is in the middle of the buffer leaves it unchanged.
        run_edit(&engine_state, None, "abc");
        engine_state.repl_state.lock().expect("lock").cursor_pos = 1;
        run_edit(&engine_state, Some("append"), "def");
        assert_eq!(run_get_cursor(&engine_state), 1);

        // Stale cursor_pos inside a multi-byte UTF-8 scalar snaps forward to char/grapheme end.
        {
            let mut repl = engine_state.repl_state.lock().expect("lock");
            repl.buffer = "é".to_string();
            repl.cursor_pos = 1;
        }
        run_edit(&engine_state, Some("insert"), "a");
        assert_eq!(engine_state.repl_state.lock().expect("lock").buffer, "éa");
        assert_eq!(run_get_cursor(&engine_state), 2);

        // Merging regional indicators into a flag cluster keeps cursor on a boundary.
        run_edit(&engine_state, None, "\u{1F1FA}");
        run_edit(&engine_state, Some("append"), "\u{1F1F8}");
        assert_eq!(run_get_cursor(&engine_state), 1);
    }
}
