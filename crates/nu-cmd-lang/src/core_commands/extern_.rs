use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct Extern;

impl Command for Extern {
    fn name(&self) -> &str {
        "extern"
    }

    fn description(&self) -> &str {
        "Define a signature for an external command."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("extern")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .required(
                "def_name",
                SyntaxShape::String,
                "The name of the external command signature to define.",
            )
            .required(
                "params",
                SyntaxShape::ExternalSignature,
                "The parameters for the external command signature.",
            )
            .switch(
                "strict",
                "Reject flags the signature doesn't declare (`--help` still reaches the command).",
                None,
            )
            .category(Category::Core)
    }

    fn extra_description(&self) -> &str {
        "This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html

`--strict` checks flags when the call is parsed. A count like `-10`, a flag spelled at run time \
(`-$x`, `--(expr)`) and the items of a list spread (`...$args`) still pass through unchecked."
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
                description: "Write a signature for an external command.",
                example: "extern echo [text: string]",
                result: None,
            },
            Example {
                description: "Make flags the signature doesn't declare a parse error.",
                example: r#"extern --strict "git status" [--short(-s)]"#,
                result: None,
            },
            Example {
                description: "Check that a declared external appears in the scope.",
                example: "extern grep [pattern: string]; scope externs | where name == grep | length",
                result: Some(Value::test_int(1)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Extern)
    }
}
