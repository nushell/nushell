use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrAtMostOne;

impl Command for AttrAtMostOne {
    fn name(&self) -> &str {
        "attr at-most-one"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr at-most-one")
            .input_output_type(Type::Nothing, Type::list(Type::String))
            .required(
                "flags",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "The flags of which at most one may be given.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute declaring flags of an extern of which at most one may be given."
    }

    fn extra_description(&self) -> &str {
        "A group `( --a | --b )?` in the body says the same for flags written together; `@at-most-one` is for sets that overlap, as in git log or curl."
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
            description: "Offer `--oneline` or `--format`, not both.",
            example: "@at-most-one [--oneline --format]\nextern \"git log\" [--oneline, --format: string]",
            result: None,
        }]
    }
}
