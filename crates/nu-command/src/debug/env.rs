use nu_engine::{command_prelude::*, env_to_strings};

#[derive(Clone)]
pub struct DebugEnv;

impl Command for DebugEnv {
    fn name(&self) -> &str {
        "debug env"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_type(Type::Nothing, Type::record())
            .category(Category::Debug)
    }

    fn description(&self) -> &str {
        "Show environment variables as external commands would get it."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::value(
            env_to_strings(engine_state, stack)?.into_value(call.head),
            None,
        ))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Get PATH variable that externals see.",
                example: "debug env | get PATH!",
                result: None,
            },
            Example {
                description: "Get a variable the way an external command would receive it.",
                example: "$env.MY_VAR = 'hello'; debug env | get MY_VAR",
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Numbers are converted to strings for external commands.",
                example: "$env.MY_NUM = 42; debug env | get MY_NUM | describe",
                result: Some(Value::test_string("string")),
            },
            Example {
                description: "Check that a variable is visible to external commands.",
                example: "$env.MY_VAR = 'x'; debug env | columns | any {|col| $col == 'MY_VAR' }",
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DebugEnv)
    }
}
