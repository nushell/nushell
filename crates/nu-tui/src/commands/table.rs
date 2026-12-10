use super::{
    WidgetKind, border_flag, builder_io_types, flag_sizes, flag_strings, push_widget,
    selectable_flags, title_flag, with_app,
};
use crate::widgets::table::TableWidget;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiTable;

impl Command for TuiTable {
    fn name(&self) -> &str {
        "tui table"
    }

    fn description(&self) -> &str {
        "Add a navigable table. Pipeline rows become the rows; scalars show as one `item` column."
    }

    fn extra_description(&self) -> &str {
        "Up/Down, j/k, PageUp/PageDown, Home/End, and mouse wheel move the selection. Enter submits the current row (`--index` submits its index in the input, as `values.<id>.index` holds it). With `--multi`, Space checks rows and the selection is the checked rows. A `tui search` widget filters rows as you type; the highlight and checks stay on their rows, and checked rows the filter hides are still submitted. Streams append while the TUI runs; a stream keeps its newest 100,000 rows.\n\
         \n\
         `--data` gives this table its own rows; a closure makes it a detail view of the highlighted row of another table, tree, or select (the one named by `--from`, else the focused one, else the nearest, which may be on another tab page): `tui table --from tree-0 {|node| ls $node.name }`. A closure with no other table, tree, or select to follow is an error when the TUI starts. `--on-select` runs a hook whenever the highlight moves.\n\
         \n\
         `--capture-keys` turns a chord pressed on the focused table (for example Ctrl+R) into the filter query, so a keybinding table filters to bindings that match that chord. Rows with `modifier`/`keycode` fields match reedline-style chords."
    }

    fn signature(&self) -> Signature {
        selectable_flags(
            border_flag(title_flag(Signature::build("tui table")))
                .category(Category::Viewers)
                .optional(
                    "source",
                    SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    "Closure over the highlighted row of --from, or of the nearest other table, tree, or select, whose output is this table's rows.",
                )
                .named(
                    "columns",
                    SyntaxShape::List(Box::new(SyntaxShape::String)),
                    "Columns to show. Defaults to the columns of the input table.",
                    None,
                )
                .named(
                    "column-sizes",
                    SyntaxShape::List(Box::new(SyntaxShape::Any)),
                    "One width per shown column, as in `tui split --sizes`; missing entries are \"1fr\".",
                    None,
                )
                .switch(
                    "capture-keys",
                    "A chord pressed on the focused table becomes the filter query.",
                    None,
                )
                .switch("index", "Select row indexes instead of rows.", Some('i'))
                .switch(
                    "icons",
                    "Put each path cell's file icon before it, as `table --icons` does (needs a Nerd Font).",
                    Some('o'),
                )
                .named(
                    "path-columns",
                    SyntaxShape::List(Box::new(SyntaxShape::String)),
                    "Columns to color and icon as paths (`LS_COLORS`, under the rules of `$env.config.tui.file_styles`), as `metadata set --path-columns` marks them: for a column of bare names beside the data's own `name`.",
                    None,
                ),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List files with their icons, the names shown bare but colored and iconed as paths",
                example: "ls | insert file { $in.name | path basename } | tui table --columns [file size] --icons --path-columns [file] | tui run",
                result: None,
            },
            Example {
                description: "Show a small table and pick a row",
                example: "[{name: foo, size: 1}, {name: bar, size: 2}] | tui table --columns [name size] | tui debug --keys down,enter | get selected.name",
                result: Some(Value::test_string("bar")),
            },
            Example {
                description: "Rename the border title; the row count stays",
                example: "[[name]; [a] [b]] | tui table --title files | tui debug | get screen | str contains \"files (2)\"",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "A narrow first column; the second takes the rest",
                example: "[{time: '12:34:56', entry: 'A very long entry'}] | tui table --column-sizes [10 1fr] | tui debug | get screen",
                result: None,
            },
            Example {
                description: "Check several rows and submit them",
                example: "[a b c] | tui table --multi | tui debug --keys [space down space enter] | get selected",
                result: Some(Value::test_list(vec![
                    Value::test_string("a"),
                    Value::test_string("b"),
                ])),
            },
            Example {
                description: "A detail table driven by a tree",
                example: "ls | tui split [(tui tree --walk) (tui table --from tree-0 {|node| ls $node.name })] | tui run",
                result: None,
            },
            Example {
                description: "Keybinding explorer: press a chord to filter",
                example: "[{name: save, modifier: control, keycode: char_s}] | tui table --capture-keys --columns [name modifier keycode] | tui run",
                result: None,
            },
            Example {
                description: "A bordered table with its own rows, an id, focus, an on-select hook, and index selection",
                example: "tui table --data [{name: a} {name: b}] --border rounded --index --id rows --focus --on-select {|s| null} | tui debug --keys [down enter] | get selected",
                result: Some(Value::test_int(1)),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let source = call.opt(engine_state, stack, 0)?;
        let column_sizes = flag_sizes(engine_state, stack, call, "column-sizes")?;
        with_app(call, input, |app| {
            let widget = TableWidget {
                columns: flag_strings(engine_state, stack, call, "columns")?,
                column_sizes,
                capture_keys: call.has_flag(engine_state, stack, "capture-keys")?,
                multi: call.has_flag(engine_state, stack, "multi")?,
                index: call.has_flag(engine_state, stack, "index")?,
                icons: call.has_flag(engine_state, stack, "icons")?,
                path_columns: flag_strings(engine_state, stack, call, "path-columns")?,
            };
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::Table(widget),
                Vec::new(),
                source,
                None,
            )
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(TuiTable)
    }
}
