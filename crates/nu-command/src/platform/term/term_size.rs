use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use nu_utils::terminal_size;

#[derive(Clone)]
pub struct TermSize;

impl Command for TermSize {
    fn name(&self) -> &str {
        "term size"
    }

    fn description(&self) -> &str {
        "Returns a record containing the number of columns (width) and rows (height) of the terminal."
    }

    fn signature(&self) -> Signature {
        Signature::build("term size")
            .effect(Effect::Reads)
            .category(Category::Platform)
            .input_output_types(vec![(
                Type::Nothing,
                Type::Record(
                    vec![("columns".into(), Type::Int), ("rows".into(), Type::Int)].into(),
                ),
            )])
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Print the width and height of the terminal in cells.",
                example: "term size",
                result: None,
            },
            Example {
                description: "Get just the width, for example to lay out a fixed-width block.",
                example: "(term size).columns",
                result: None,
            },
            Example {
                description: "Get just the height, for example to page output a screen at a time.",
                example: "(term size).rows",
                result: None,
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
        let head = call.head;

        let (cols, rows) = terminal_size().unwrap_or((0, 0));

        Ok(Value::record(
            record! {
                "columns" => Value::int(cols as i64, head),
                "rows" => Value::int(rows as i64, head),
            },
            head,
        )
        .into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(TermSize)
    }
}
