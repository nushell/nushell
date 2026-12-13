use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct ExportExtern;

impl Command for ExportExtern {
    fn name(&self) -> &str {
        "export extern"
    }

    fn description(&self) -> &str {
        "Define an extern and export it from a module."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("export extern")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .required(
                "def_name",
                SyntaxShape::String,
                "The name of the external command signature to define and export.",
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
            Example::with_result(
                "Export the signature for an external command.",
                "module git { export extern \"git status\" [] }",
                (),
            ),
            Example::with_result(
                "Import the exported signature and check it is in scope.",
                r#"module git { export extern "git status" [] }; use git *; scope externs | where name == "git status" | length"#,
                1,
            ),
            Example::with_result(
                "Export a signature with a typed positional parameter.",
                "module ext { export extern echo [text: string] }; use ext *; scope externs | where name == echo | length",
                1,
            ),
            Example::with_result(
                "Export an extern that rejects undeclared flags with `--strict`.",
                r#"module ext { export extern --strict mycmd [--known: string] }; use ext mycmd; scope externs | where name == "mycmd" | length"#,
                1,
            ),
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["signature", "module", "declare"]
    }
}
