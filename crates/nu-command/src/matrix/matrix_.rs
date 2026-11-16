use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Matrix;

impl Command for Matrix {
    fn name(&self) -> &str {
        "matrix"
    }

    fn signature(&self) -> Signature {
        Signature::build("matrix")
            .category(Category::Filters)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for working with matrices."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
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

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Build an identity matrix and inspect it as nested lists",
                example: "matrix identity 2 | matrix into-nu | to nuon",
                result: Some(Value::test_string("[[1.0, 0.0], [0.0, 1.0]]")),
            },
            Example {
                description: "Turn a table of numbers into a matrix and total its elements",
                example: "[[1 2] [3 4]] | into matrix | matrix sum",
                result: Some(Value::test_float(10.0)),
            },
            Example {
                description: "Transpose a matrix to swap its rows and columns",
                example: "[[1 2] [3 4]] | into matrix | matrix transpose | matrix into-nu | to nuon",
                result: Some(Value::test_string("[[1.0, 3.0], [2.0, 4.0]]")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Matrix)
    }
}
