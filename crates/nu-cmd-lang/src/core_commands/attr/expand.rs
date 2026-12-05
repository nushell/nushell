use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrExpand;

impl Command for AttrExpand {
    fn name(&self) -> &str {
        "attr expand"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr expand")
            .input_output_type(Type::Nothing, Type::String)
            .required(
                "provider",
                SyntaxShape::String,
                "The command that expands a word, such as `git-aliases`.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute naming a provider that expands an extern's first word into others, as git aliases do."
    }

    fn extra_description(&self) -> &str {
        "The provider returns a table of `name` and `expansion`; a word that names a row is read as its expansion, so `git co ⌶` completes like `git checkout ⌶`."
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
            description: "Complete git aliases as what they stand for.",
            example: "def git-aliases [] { [[name expansion]; [co checkout]] }\n@expand git-aliases\nextern git [--version]",
            result: None,
        }]
    }
}
