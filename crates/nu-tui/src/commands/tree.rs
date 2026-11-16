use super::{
    WidgetKind, border_flag, builder_io_types, push_widget, selectable_flags, title_flag, with_app,
};
use crate::widgets::tree::TreeWidget;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiTree;

impl Command for TuiTree {
    fn name(&self) -> &str {
        "tui tree"
    }

    fn description(&self) -> &str {
        "Add a tree for nested records or a directory walk."
    }

    fn extra_description(&self) -> &str {
        "Up/Down move. Right or l expands, Left or h collapses. Enter submits the selected node; with `--multi`, Space checks nodes, and checked nodes that a collapsed parent or a filter hides are still submitted. `--walk` treats `type == dir` rows as folders and lists them on expand; `--column` names the path column for that walk. A `tui preview` or a `--from` widget next to this tree follows the selected node."
    }

    fn signature(&self) -> Signature {
        selectable_flags(
            border_flag(title_flag(Signature::build("tui tree")))
                .category(Category::Viewers)
                .optional(
                    "source",
                    SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    "Closure over the highlighted row of --from, or of the nearest other table, tree, or select, whose output is this tree's data.",
                )
                .switch(
                    "walk",
                    "Expand directories on disk when a node is opened.",
                    None,
                )
                .named(
                    "column",
                    SyntaxShape::String,
                    "Path/name column (default name).",
                    None,
                ),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Nested record as a tree; the top-level keys show collapsed",
                example: "{a: {b: 1, c: 2}, d: [3, 4]} | tui tree | tui debug | get screen | str contains a",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Directory walk next to a preview",
                example: "ls | tui split [(tui tree --walk) (tui preview)] | tui run",
                result: None,
            },
            Example {
                description: "Expand a node and read a nested value (headless)",
                example: "{a: {b: 1}, c: 2} | tui tree | tui debug --keys [right right] | get screen | str contains b",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "A titled, bordered tree with its own data, a path column, an id, focus, multi-select, and an on-select hook",
                example: "tui tree --data {a: {b: 1}} --title dirs --border rounded --column name --id tree --focus --multi --on-select {|s| null} | tui debug --keys [right enter] | get selected | first | get b",
                result: Some(Value::test_int(1)),
            },
            Example {
                description: "Follow the highlighted row of a table by id",
                example: "[a b] | tui table --id t | tui tree --from t --title tree --border rounded --column name --id tr | tui debug | get widgets.1.id",
                result: Some(Value::test_string("tr")),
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
        with_app(call, input, |app| {
            let widget = TreeWidget {
                walk: call.has_flag(engine_state, stack, "walk")?,
                column: call
                    .get_flag(engine_state, stack, "column")?
                    .unwrap_or_else(|| "name".into()),
                multi: call.has_flag(engine_state, stack, "multi")?,
            };
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::Tree(widget),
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
        nu_test_support::test().examples(TuiTree)
    }
}
