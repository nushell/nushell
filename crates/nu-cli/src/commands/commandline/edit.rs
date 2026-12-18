use nu_engine::command_prelude::*;
use unicode_segmentation::UnicodeSegmentation;

/// Snap `byte_pos` onto a valid extended grapheme cluster boundary in `buffer`.
///
/// Any mid-UTF-8, mid-cluster, or out-of-bounds position advances forward to the
/// end of the enclosing grapheme cluster (or `buffer.len()`).
fn snap_to_grapheme_boundary(buffer: &str, byte_pos: usize) -> usize {
    if byte_pos >= buffer.len() {
        return buffer.len();
    }
    for (idx, grapheme) in buffer.grapheme_indices(true) {
        if byte_pos == idx {
            return idx;
        }
        let end = idx + grapheme.len();
        if byte_pos < end {
            return end;
        }
    }
    buffer.len()
}

#[derive(Clone)]
pub struct CommandlineEdit;

impl Command for CommandlineEdit {
    fn name(&self) -> &str {
        "commandline edit"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .switch(
                "append",
                "Appends the string to the end of the buffer.",
                Some('a'),
            )
            .switch(
                "insert",
                "Inserts the string into the buffer at the cursor position.",
                Some('i'),
            )
            .switch(
                "replace",
                "Replaces the current contents of the buffer (default).",
                Some('r'),
            )
            .switch(
                "accept",
                "Immediately executes the result after edit.",
                Some('A'),
            )
            .required(
                "str",
                SyntaxShape::String,
                "The string to perform the operation with.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Modify the current command line input buffer."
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
        let str: String = call.req(engine_state, stack, 0)?;
        let mut repl = engine_state.repl_state.lock().expect("repl state mutex");
        if call.has_flag(engine_state, stack, "append")? {
            repl.buffer.push_str(&str);
            // Appending at the end can merge with a trailing char (e.g. `\r` + `\n`).
            repl.cursor_pos = snap_to_grapheme_boundary(&repl.buffer, repl.cursor_pos);
        } else if call.has_flag(engine_state, stack, "insert")? {
            let cursor_pos = snap_to_grapheme_boundary(&repl.buffer, repl.cursor_pos);
            repl.buffer.insert_str(cursor_pos, &str);
            repl.cursor_pos = snap_to_grapheme_boundary(&repl.buffer, cursor_pos + str.len());
        } else {
            repl.buffer = str;
            repl.cursor_pos = repl.buffer.len();
        }

        repl.accept = call.has_flag(engine_state, stack, "accept")?;
        repl.selection = None;

        Ok(Value::nothing(call.head).into_pipeline_data())
    }
}
