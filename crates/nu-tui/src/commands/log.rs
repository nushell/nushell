use super::{
    WidgetKind, border_flag, builder_io_types, data_flags, push_widget, title_flag, with_app,
};
use crate::widgets::log::LogWidget;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiLog;

impl Command for TuiLog {
    fn name(&self) -> &str {
        "tui log"
    }

    fn description(&self) -> &str {
        "Add an append-only log view. Streamed rows appear at the bottom."
    }

    fn extra_description(&self) -> &str {
        "Follows the tail as new items arrive. Mouse wheel and Up/Down scroll; scrolling up pauses follow until you hit the bottom again. `--max-lines` keeps that many newest lines in the view. Each item is one line: line breaks in it show as spaces. A stream keeps its newest 100,000 rows, or `--max-lines` if that is more.\n\
         \n\
         With a closure the log shows the closure's output for the highlighted row of a table, tree, or select instead of the piped data, e.g. `tui log --from table-0 {|row| open $row.name | lines }`. It follows the one named by `--from`, else the focused one, else the nearest, which may be on another tab page. A closure with no table, tree, or select to follow is an error when the TUI starts; to show a stream, pipe it in without a closure."
    }

    fn signature(&self) -> Signature {
        data_flags(
            border_flag(title_flag(Signature::build("tui log")))
                .category(Category::Viewers)
                .optional(
                    "source",
                    SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    "Closure over the highlighted row of --from, or of the nearest table, tree, or select, whose output is shown.",
                )
                .named(
                    "max-lines",
                    SyntaxShape::Int,
                    "Keep only the last N lines (default 10000).",
                    None,
                ),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Live log of a slow stream",
                example: r#"1.. | each {|n| sleep 100ms; $"tick ($n)"} | tui label --titlebar "ticks" | tui log | tui run"#,
                result: None,
            },
            Example {
                description: "Log the newest lines of a finite stream (headless)",
                example: "[a b c] | tui log | tui debug | get screen | str contains c",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Follow the highlighted row of a table with a closure",
                example: "[{name: a} {name: b}] | tui table | tui log --from table-0 {|row| $row.name } | tui run",
                result: None,
            },
            Example {
                description: "A bordered, titled log with its own rows, a line cap, and an id (headless)",
                example: "tui log --data [1 2 3] --max-lines 20 --border rounded --title tail --id log --focus | tui debug | get widgets.0.border",
                result: Some(Value::test_string("rounded")),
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
            let max_lines = call
                .get_flag::<i64>(engine_state, stack, "max-lines")?
                .unwrap_or(10_000)
                .clamp(10, 1_000_000) as usize;
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::Log(LogWidget { max_lines }),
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
        nu_test_support::test().examples(TuiLog)
    }
}
