use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrAlias;

impl Command for AttrAlias {
    fn name(&self) -> &str {
        "attr alias"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr alias")
            .input_output_type(Type::Nothing, Type::list(Type::String))
            .required(
                "names",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Other names of the command's last word.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute giving an extern's last word other names."
    }

    fn extra_description(&self) -> &str {
        "`@alias [neww]` on `extern \"tmux new-window\"` lets `tmux neww` complete like `tmux new-window`."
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
            description: "Declare a short name for a subcommand.",
            example: "@alias [neww]\nextern \"tmux new-window\" [-d, -n: string]",
            result: None,
        }]
    }
}
