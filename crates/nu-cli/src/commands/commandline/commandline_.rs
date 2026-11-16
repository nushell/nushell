use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct Commandline;

impl Command for Commandline {
    fn name(&self) -> &str {
        "commandline"
    }

    fn signature(&self) -> Signature {
        Signature::build("commandline")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "View the current command line input buffer."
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
        Ok(Value::string(repl.buffer.clone(), call.head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Read the current command line buffer.",
                example: "commandline",
                result: Some(Value::test_string("")),
            },
            Example {
                description: "Edit the buffer and read it back.",
                example: r#"commandline edit "ls -l"; commandline"#,
                result: Some(Value::test_string("ls -l")),
            },
            Example {
                description: "Measure the length of the current buffer.",
                example: r#"commandline edit "ls -l"; commandline | str length"#,
                result: Some(Value::test_int(5)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Commandline)
    }
}
