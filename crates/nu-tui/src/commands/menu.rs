use super::{WidgetKind, border_flag, builder_io_types, common_flags, push_widget, with_app};
use crate::widgets::menu::{MenuItem, MenuWidget};
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct TuiMenu;

impl Command for TuiMenu {
    fn name(&self) -> &str {
        "tui menu"
    }

    fn description(&self) -> &str {
        "Add a menu bar with mnemonics, dropdown items, and actions."
    }

    fn extra_description(&self) -> &str {
        "Each entry is a string, or a record `{name, items?, action?}`. `items` is a list of the same shape and opens as a dropdown; `action` is a hook closure.\n\
         \n\
         Mnemonics: `&` before a letter in a name picks it (`\"&File\"` shows as File with F underlined); otherwise the first letter is used. Alt+letter opens that bar item from anywhere except a text field. Inside an open dropdown, the letter alone picks the item. Left/Right (or h/l) move along the bar, Down/Enter open a dropdown, Up/Down move inside it, Esc closes it.\n\
         \n\
         Activating an item with an `action` runs it as a hook: it receives the state record, a returned value replaces the data list, `{action: submit|quit}` ends the TUI, and an error goes to the status bar. Activating an item without an action submits it: `selected` is `{menu: \"File\", item: \"Open\", row: <highlighted row>}` for a dropdown entry, or the bar item's name.\n\
         \n\
         The menu is top-level chrome and cannot be nested in `tui split` or `tui box`. `--border` sets the lines around its dropdowns."
    }

    fn signature(&self) -> Signature {
        common_flags(
            border_flag(Signature::build("tui menu"))
                .category(Category::Viewers)
                .required(
                    "items",
                    SyntaxShape::List(Box::new(SyntaxShape::Any)),
                    "Bar entries: strings or {name, items?, action?} records.",
                ),
        )
        .input_output_types(builder_io_types())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "A plain bar; Enter submits the item name",
                example: r#"tui label --titlebar "Editor" | tui menu ["&File" "&Edit" "&View"] | tui table | tui debug --keys "alt+e,enter" | get selected"#,
                result: Some(Value::test_string("Edit")),
            },
            Example {
                description: "Dropdowns with actions that reload the table, and a Quit entry that submits",
                example: r#"[{name: a, size: 2} {name: b, size: 1}] | tui menu [{name: "&File", items: [{name: "&Reload", action: {|| [{name: a, size: 2} {name: b, size: 1}] }} "&Quit"]} {name: "&View", items: [{name: "&By size", action: {|| [{name: b, size: 1} {name: a, size: 2}] }}]}] | tui table | tui run"#,
                result: None,
            },
            Example {
                description: "Open a menu with its mnemonic and read the selection (headless)",
                example: r#"tui menu ["&File" "&Edit"] | tui debug --keys "alt+f" | get selected"#,
                result: Some(Value::test_string("File")),
            },
            Example {
                description: "A bordered menu with an id that starts focused; Alt+E opens Edit",
                example: r#"tui menu --border double --id bar --focus ["&File" "&Edit"] | tui debug --keys "alt+e" | get selected"#,
                result: Some(Value::test_string("Edit")),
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
        let items = menu_items(call.req(engine_state, stack, 0)?)?;
        with_app(call, input, |app| {
            push_widget(
                engine_state,
                stack,
                call,
                app,
                WidgetKind::Menu(MenuWidget { items }),
                Vec::new(),
                None,
                None,
            )
        })
    }
}

/// `[name | {name, items?, action?}]` → menu items, recursively.
fn menu_items(value: Value) -> Result<Vec<MenuItem>, ShellError> {
    let span = value.span();
    let entries = match value {
        Value::List { vals, .. } => vals,
        other => {
            return Err(ShellError::TypeMismatch {
                err_message: format!("expected a list of menu items, found {}", other.get_type()),
                span: other.span(),
            });
        }
    };
    entries
        .into_iter()
        .map(|entry| match entry {
            Value::String { val, .. } => Ok(MenuItem::new(&val, Vec::new(), None)),
            Value::Record { val, .. } => {
                let name = val
                    .get("name")
                    .and_then(|v| v.as_str().ok())
                    .ok_or_else(|| ShellError::MissingParameter {
                        param_name: "name".into(),
                        span,
                    })?;
                let items = match val.get("items") {
                    Some(items) => menu_items(items.clone())?,
                    None => Vec::new(),
                };
                let action = match val.get("action") {
                    None => None,
                    Some(Value::Closure { val, .. }) => Some(*val.clone()),
                    Some(other) => {
                        return Err(ShellError::TypeMismatch {
                            err_message: format!(
                                "menu action must be a closure, found {}",
                                other.get_type()
                            ),
                            span: other.span(),
                        });
                    }
                };
                Ok(MenuItem::new(name, items, action))
            }
            other => Err(ShellError::TypeMismatch {
                err_message: format!(
                    "menu items are strings or {{name, items, action}} records, found {}",
                    other.get_type()
                ),
                span: other.span(),
            }),
        })
        .collect()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(TuiMenu)
    }
}
