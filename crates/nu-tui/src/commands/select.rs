use super::{
    WidgetKind, border_flag, builder_io_types, push_widget, selectable_flags, title_flag, with_app,
};
use crate::widgets::select::{Display, SelectWidget};
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiSelect;

impl Command for TuiSelect {
    fn name(&self) -> &str {
        "tui select"
    }

    fn description(&self) -> &str {
        "Add a radio list of items, or a checkbox list with --multi."
    }

    fn extra_description(&self) -> &str {
        "Items come from the list argument, from `--data`, or from the pipeline. Up/Down move, Space checks (with `--multi`), Enter submits the chosen item(s); `--index` submits their positions in the unfiltered items instead.\n\
         \n\
         `--display` picks the text shown for each item: a column name for records, or a closure over the item. The original item is what gets selected, as with `input list --display`."
    }

    fn signature(&self) -> Signature {
        selectable_flags(
            border_flag(title_flag(Signature::build("tui select")))
                .category(Category::Viewers)
                .optional(
                    "items",
                    SyntaxShape::List(Box::new(SyntaxShape::Any)),
                    "Items to choose from. Defaults to the widget's data rows.",
                )
                .named(
                    "display",
                    SyntaxShape::OneOf(vec![
                        SyntaxShape::String,
                        SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    ]),
                    "Column or closure that produces each item's label.",
                    Some('d'),
                )
                .switch("index", "Select item indexes instead of items.", Some('i')),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Pick one of three options",
                example: "tui select [small medium large] | tui debug --keys [down enter] | get selected",
                result: Some(Value::test_string("medium")),
            },
            Example {
                description: "Check several rows by name",
                example: "[{name: a} {name: b}] | tui select --multi --display name | tui run | get selected.name",
                result: None,
            },
            Example {
                description: "Render the options and look for one (headless)",
                example: "tui select [small medium large] | tui debug | get screen | str contains medium",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "A titled, bordered list with its own data that starts focused and submits indexes",
                example: "tui select --data [{name: a} {name: b}] --title pick --border double --index --id s --focus --on-select {|s| null} | tui debug --keys [down enter] | get selected",
                result: Some(Value::test_int(1)),
            },
            Example {
                description: "Follow the highlighted row of a table instead of a fixed item list",
                example: "[{name: a} {name: b}] | tui table --id t | tui select --from t | tui debug --keys [down enter] | get selected.name",
                result: Some(Value::test_string("b")),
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
        let items: Vec<Value> = call.opt(engine_state, stack, 0)?.unwrap_or_default();
        let display = match call.get_flag::<Value>(engine_state, stack, "display")? {
            None => None,
            Some(Value::String { val, .. }) => Some(Display::Column(val)),
            Some(Value::Closure { val, .. }) => Some(Display::Closure(*val)),
            Some(other) => {
                return Err(ShellError::TypeMismatch {
                    err_message: format!(
                        "expected a column name or closure, found {}",
                        other.get_type()
                    ),
                    span: other.span(),
                });
            }
        };
        with_app(call, input, |app| {
            let widget = SelectWidget {
                items,
                multi: call.has_flag(engine_state, stack, "multi")?,
                index: call.has_flag(engine_state, stack, "index")?,
                display,
            };
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::Select(widget),
                Vec::new(),
                None,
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
        nu_test_support::test().examples(TuiSelect)
    }
}
