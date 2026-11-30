use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

/// Parser keyword: `export complete <cmd...> { ... }`.
#[derive(Clone)]
pub struct ExportCompleteKeyword;

impl Command for ExportCompleteKeyword {
    fn name(&self) -> &str {
        "export complete"
    }

    fn description(&self) -> &str {
        "Declare a completion specification for a command and export it from a module."
    }

    fn signature(&self) -> Signature {
        Signature::build("export complete")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .rest(
                "body",
                SyntaxShape::Any,
                "Command path and completion specification body.",
            )
            .category(Category::Core)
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
}

/// Parser keyword: `export syntax <name> { ... }`.
#[derive(Clone)]
pub struct ExportSyntaxKeyword;

impl Command for ExportSyntaxKeyword {
    fn name(&self) -> &str {
        "export syntax"
    }

    fn description(&self) -> &str {
        "Declare a regular micro-grammar for structured arguments and export it from a module."
    }

    fn signature(&self) -> Signature {
        Signature::build("export syntax")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .rest("body", SyntaxShape::Any, "Grammar name and rules block.")
            .category(Category::Core)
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
}
