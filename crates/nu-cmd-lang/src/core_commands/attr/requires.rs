use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrRequires;

impl Command for AttrRequires {
    fn name(&self) -> &str {
        "attr requires"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr requires")
            .input_output_type(Type::Nothing, Type::record())
            .required(
                "when",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "The flag(s) that trigger the requirement.",
            )
            .required(
                "needs",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "The flag(s) of which at least one must also be given.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute declaring that giving one flag of an extern requires another."
    }

    fn extra_description(&self) -> &str {
        "With `@requires [--tls-key] [--tls-cert]`, passing `--tls-key` obliges `--tls-cert` to appear too; completion offers the required flag while pending and `extern --strict` flags its absence."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let when: Value = call.req(engine_state, stack, 0)?;
        let needs: Value = call.req(engine_state, stack, 1)?;
        Ok(
            Value::record(record! { "when" => when, "needs" => needs }, call.head)
                .into_pipeline_data(),
        )
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let when: Value = call.req_const(stack, 0)?;
        let needs: Value = call.req_const(stack, 1)?;
        Ok(
            Value::record(record! { "when" => when, "needs" => needs }, call.head)
                .into_pipeline_data(),
        )
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Require `--tls-cert` whenever `--tls-key` is given.",
            example: "@requires [--tls-key] [--tls-cert]\nextern serve [--tls-key: path, --tls-cert: path]",
            result: None,
        }]
    }
}
