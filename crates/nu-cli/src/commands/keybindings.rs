use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Keybindings;

impl Command for Keybindings {
    fn name(&self) -> &str {
        "keybindings"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Keybindings related commands."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message.

For more information on input and keybindings, check:
  https://www.nushell.sh/book/line_editor.html"
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["shortcut", "hotkey"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Find out what Ctrl+L does by default.",
                example: r#"keybindings default | where mode == emacs | where modifier == "KeyModifiers(CONTROL)" | where code == "Char('l')" | get event | first"#,
                result: Some(Value::test_string("ClearScreen")),
            },
            Example {
                description: "See the fields of one default binding.",
                example: "keybindings default | first",
                result: Some(Value::test_record(record! {
                    "mode" => Value::test_string("emacs"),
                    "modifier" => Value::test_string("KeyModifiers(0x0)"),
                    "code" => Value::test_string("Backspace"),
                    "event" => Value::test_string("Edit([Backspace])"),
                })),
            },
            Example {
                description: "Count the modifier names that `keybindings list` offers.",
                example: "keybindings list --modifiers | length",
                result: Some(Value::test_int(12)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Keybindings)
    }
}
