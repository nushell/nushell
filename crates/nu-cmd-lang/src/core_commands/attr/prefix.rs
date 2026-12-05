use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrPrefix;

impl Command for AttrPrefix {
    fn name(&self) -> &str {
        "attr prefix"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr prefix")
            .input_output_type(Type::Nothing, Type::Bool)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute letting unique prefixes of an extern's options and subcommands stand for them."
    }

    fn extra_description(&self) -> &str {
        "With `@prefix`, `--verb` binds `--verbose` when no other long option of the command starts with `--verb`, and a unique prefix of a subcommand binds it, as getopt_long and git do."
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
            description: "Complete `--verb` as `--verbose`.",
            example: "@prefix\nextern tool [--verbose, --version]",
            result: None,
        }]
    }
}
