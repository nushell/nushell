use super::{VerticalDirection, vertical_rotate_value};
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct RollUp;

impl Command for RollUp {
    fn name(&self) -> &str {
        "roll up"
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["rotate", "shift", "move", "row"]
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            // TODO: It also operates on List
            .input_output_types(vec![(Type::table(), Type::table())])
            .named("by", SyntaxShape::Int, "Number of rows to roll.", Some('b'))
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Roll table rows up."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Rolls rows up",
                "[[a b]; [1 2] [3 4] [5 6]] | roll up",
                vec![
                    test_record! { "a" => 3, "b" => 4 },
                    test_record! { "a" => 5, "b" => 6 },
                    test_record! { "a" => 1, "b" => 2 },
                ],
            ),
            Example::with_result(
                "Roll the rows up by two places",
                "[[a b]; [1 2] [3 4] [5 6]] | roll up --by 2",
                vec![
                    test_record! { "a" => 5, "b" => 6 },
                    test_record! { "a" => 1, "b" => 2 },
                    test_record! { "a" => 3, "b" => 4 },
                ],
            ),
            Example::with_result(
                "Roll a table of names up by one place",
                "[[name]; [alice] [bob] [carol]] | roll up | get name | str join ','",
                "bob,carol,alice",
            ),
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let mut input = input.into_stream_or_original(engine_state);
        let by: Option<usize> = call.get_flag(engine_state, stack, "by")?;
        let metadata = input.take_metadata();

        let value = input.into_value(call.head)?;
        let rotated_value = vertical_rotate_value(value, by, VerticalDirection::Up)?;

        Ok(rotated_value.into_pipeline_data_with_metadata(metadata))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(RollUp)
    }
}
