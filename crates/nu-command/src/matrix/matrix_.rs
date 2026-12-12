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
            Example::with_result(
                "Build an identity matrix and inspect it as nested lists",
                "matrix identity 2 | matrix into-nu | to nuon",
                "[[1.0, 0.0], [0.0, 1.0]]",
            ),
            Example::with_result(
                "Turn a table of numbers into a matrix and total its elements",
                "[[1 2] [3 4]] | into matrix | matrix sum",
                10.0,
            ),
            Example::with_result(
                "Transpose a matrix to swap its rows and columns",
                "[[1 2] [3 4]] | into matrix | matrix transpose | matrix into-nu | to nuon",
                "[[1.0, 3.0], [2.0, 4.0]]",
            ),
        ]
    }
}
