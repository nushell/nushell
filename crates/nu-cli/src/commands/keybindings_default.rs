use nu_engine::command_prelude::*;
use reedline::get_reedline_default_keybindings;

#[derive(Clone)]
pub struct KeybindingsDefault;

impl Command for KeybindingsDefault {
    fn name(&self) -> &str {
        "keybindings default"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::table())])
    }

    fn description(&self) -> &str {
        "List default keybindings."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Find out what Ctrl+L does in emacs mode.",
                example: r#"keybindings default | where mode == emacs | where modifier == "KeyModifiers(CONTROL)" | where code == "Char('l')" | get event | first"#,
                result: Some(Value::test_string("ClearScreen")),
            },
            Example {
                description: "See the columns of the default keybindings.",
                example: "keybindings default | columns",
                result: Some(Value::test_list(vec![
                    Value::test_string("mode"),
                    Value::test_string("modifier"),
                    Value::test_string("code"),
                    Value::test_string("event"),
                ])),
            },
            Example {
                description: "List the edit modes that have default bindings.",
                example: "keybindings default | get mode | uniq | sort",
                result: Some(Value::test_list(vec![
                    Value::test_string("emacs"),
                    Value::test_string("helix_insert"),
                    Value::test_string("helix_normal"),
                    Value::test_string("vi_insert"),
                    Value::test_string("vi_normal"),
                ])),
            },
        ]
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let records = get_reedline_default_keybindings()
            .into_iter()
            .map(|(mode, modifier, code, event)| {
                Value::record(
                    record! {
                        "mode" => Value::string(mode, call.head),
                        "modifier" => Value::string(modifier, call.head),
                        "code" => Value::string(code, call.head),
                        "event" => Value::string(event, call.head),
                    },
                    call.head,
                )
            })
            .collect();

        Ok(Value::list(records, call.head).into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(KeybindingsDefault)
    }
}
