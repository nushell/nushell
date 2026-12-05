use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrBundle;

impl Command for AttrBundle {
    fn name(&self) -> &str {
        "attr bundle"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr bundle")
            .input_output_type(Type::Nothing, Type::Bool)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for an extern whose first word bundles option letters, as tar and ar do."
    }

    fn extra_description(&self) -> &str {
        "In `tar xbf 20 archive.tar` the first word holds the letters `x`, `b` and `f`, and the letters that take a value take them from the next words in order."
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
            description: "Read tar's first word as bundled letters.",
            example: "@bundle\nextern tar [-x, -c, -b: int, -f: path, ...files: path]",
            result: None,
        }]
    }
}
