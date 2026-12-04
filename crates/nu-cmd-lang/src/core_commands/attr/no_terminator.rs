use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrNoTerminator;

impl Command for AttrNoTerminator {
    fn name(&self) -> &str {
        "attr no-terminator"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr no-terminator")
            .input_output_type(Type::Nothing, Type::Bool)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute saying that `--` does not end an extern's options."
    }

    fn extra_description(&self) -> &str {
        "Most programs read every word after `--` as an operand. A program that doesn't is declared with `@no-terminator`, so completion keeps offering its options after `--`."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::bool(true, call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::bool(true, call.head).into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Keep offering options after `--`.",
            example: "@no-terminator\nextern tool [--verbose, ...args: string]",
            result: None,
        }]
    }
}
