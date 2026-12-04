use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrLastWins;

impl Command for AttrLastWins {
    fn name(&self) -> &str {
        "attr last-wins"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr last-wins")
            .input_output_type(Type::Nothing, Type::list(Type::String))
            .required(
                "flags",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "The flags whose later value replaces the earlier one.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute declaring flags of an extern whose later value replaces the earlier one."
    }

    fn extra_description(&self) -> &str {
        "For a flag that opens a section, such as iptables' `-m`, only the section of the last value stays open."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let value: Value = call.req(engine_state, stack, 0)?;
        Ok(value.into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let value: Value = call.req_const(stack, 0)?;
        Ok(value.into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Keep only the last `-m` section open.",
            example: "@last-wins [-m]\nextern iptables [--match(-m)*: string]",
            result: None,
        }]
    }
}
