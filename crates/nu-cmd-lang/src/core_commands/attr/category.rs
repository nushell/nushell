use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrCategory;

impl Command for AttrCategory {
    fn name(&self) -> &str {
        "attr category"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr category")
            .input_output_type(Type::Nothing, Type::String)
            .allow_variants_without_examples(true)
            .required(
                "category",
                SyntaxShape::String,
                "Category of the custom command.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for adding a category to custom commands."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: String = call.req(engine_state, stack, 0)?;
        Ok(Value::string(arg, call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: String = call.req_const(stack, 0)?;
        Ok(Value::string(arg, call.head).into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Add a category to a custom command.",
                example: "# Double numbers
    @category math
    def double []: [number -> number] { $in * 2 }",
                result: None,
            },
            Example::with_result(
                "Categorize a string command and call it.",
                r#"@category strings
def shout [] { $in | str uppercase }
"hi" | shout"#,
                "HI",
            ),
            Example::with_result(
                "Categorize a math command and use it with pipeline input.",
                "@category math
def dbl [] { $in * 2 }
3 | dbl",
                6,
            ),
        ]
    }
}
