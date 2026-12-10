use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Roll;

impl Command for Roll {
    fn name(&self) -> &str {
        "roll"
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["rotate", "shift", "move"]
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Filters)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Rolling commands for tables."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Roll the rows of a table up.",
                "[[a]; [1] [2] [3]] | roll up",
                vec![
                    test_record! { "a" => 2 },
                    test_record! { "a" => 3 },
                    test_record! { "a" => 1 },
                ],
            ),
            Example::with_result(
                "Roll the rows of a table down.",
                "[[a]; [1] [2] [3]] | roll down",
                vec![
                    test_record! { "a" => 3 },
                    test_record! { "a" => 1 },
                    test_record! { "a" => 2 },
                ],
            ),
            Example::with_result(
                "Roll the columns of a table left.",
                "[[a b]; [1 2] [3 4]] | roll left",
                vec![
                    test_record! { "b" => 2, "a" => 1 },
                    test_record! { "b" => 4, "a" => 3 },
                ],
            ),
        ]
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
}
