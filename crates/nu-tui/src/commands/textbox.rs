use super::{
    WidgetKind, border_flag, builder_io_types, common_flags, push_widget, title_flag, with_app,
};
use crate::widgets::textbox::TextBoxWidget;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiTextBox;

impl Command for TuiTextBox {
    fn name(&self) -> &str {
        "tui textbox"
    }

    fn description(&self) -> &str {
        "Add an editable text field. Tab to focus it, then type."
    }

    fn extra_description(&self) -> &str {
        "While focused, q is a character, Esc leaves the field, Enter submits the TUI with the text as `selected`. The text is also returned under `values` keyed by widget id."
    }

    fn signature(&self) -> Signature {
        common_flags(
            border_flag(title_flag(Signature::build("tui textbox")))
                .category(Category::Viewers)
                .named(
                    "placeholder",
                    SyntaxShape::String,
                    "Shown when empty.",
                    None,
                )
                .named("value", SyntaxShape::String, "Initial text.", None),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Type into a text box and submit (headless)",
                example: r#"tui textbox --placeholder "name" | tui debug --keys "type:Ada,enter" | get selected"#,
                result: Some(Value::test_string("Ada")),
            },
            Example {
                description: "Submit the initial value without typing",
                example: "tui textbox --value Ada | tui debug --keys enter | get selected",
                result: Some(Value::test_string("Ada")),
            },
            Example {
                description: "Read typed text back by widget id (headless)",
                example: r#"tui textbox --placeholder search --id q | tui debug --keys "type:nu" | get values.q"#,
                result: Some(Value::test_string("nu")),
            },
            Example {
                description: "A titled, bordered text box that starts focused",
                example: r#"tui textbox --title name --border double --focus --placeholder "your name" | tui debug --keys "type:Ada,enter" | get selected"#,
                result: Some(Value::test_string("Ada")),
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
        with_app(call, input, |app| {
            let widget = TextBoxWidget {
                placeholder: call
                    .get_flag(engine_state, stack, "placeholder")?
                    .unwrap_or_default(),
                value: call
                    .get_flag(engine_state, stack, "value")?
                    .unwrap_or_default(),
            };
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::TextBox(widget),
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
        nu_test_support::test().examples(TuiTextBox)
    }
}
