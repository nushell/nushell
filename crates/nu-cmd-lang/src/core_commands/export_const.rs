use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct ExportConst;

impl Command for ExportConst {
    fn name(&self) -> &str {
        "export const"
    }

    fn description(&self) -> &str {
        "Use parse-time constant from a module and export them from this module."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("export const")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
            .required(
                "const_name",
                SyntaxShape::VarWithOptType,
                "The constant name to create and export.",
            )
            .required(
                "initial_value",
                SyntaxShape::Keyword(b"=".to_vec(), Box::new(SyntaxShape::MathExpression)),
                "Equals sign followed by constant value.",
            )
            .category(Category::Core)
    }

    fn extra_description(&self) -> &str {
        "This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html"
    }

    fn command_type(&self) -> CommandType {
        CommandType::Keyword
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        _call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Re-export a constant from another module.",
                example: "module spam { export const foo = 3; }
    module eggs { export use spam foo }
    use eggs foo
    $foo
            ",
                result: Some(Value::test_int(3)),
            },
            Example {
                description: "Export a string constant and use it after importing.",
                example: r#"module spam { export const greeting = "hello" }; use spam greeting; $greeting"#,
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Use an exported constant in an expression.",
                example: "module spam { export const answer = 42 }; use spam answer; $answer + 1",
                result: Some(Value::test_int(43)),
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["reexport", "import", "module"]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ExportConst)
    }
}
