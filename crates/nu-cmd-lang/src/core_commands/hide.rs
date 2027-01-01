use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct Hide;

impl Command for Hide {
    fn name(&self) -> &str {
        "hide"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("hide")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .param(Parameter::Required(
                PositionalArg::new("name", SyntaxShape::String)
                    .desc("Alias, command, type alias, or module to hide.")
                    .completion(Completion::Builtin(BuiltinCompletion::Command {
                        internal_only: true,
                    })),
            ))
            .param(Parameter::Optional(
                PositionalArg::new("members", SyntaxShape::Any)
                    .desc("Which members of the module to hide.")
                    .completion(Completion::Builtin(BuiltinCompletion::ModuleExports)),
            ))
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Hide definitions in the current scope."
    }

    fn extra_description(&self) -> &str {
        "Definitions are hidden by priority: First aliases, then custom commands, then type aliases.

This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html"
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["unset"]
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
                description: "Hide the alias just defined.",
                example: "alias lll = ls -l; hide lll",
                result: None,
            },
            Example {
                description: "Hide a custom command.",
                example: "def say-hi [] { echo 'Hi!' }; hide say-hi",
                result: None,
            },
            Example {
                description: "Hide a type alias.",
                example: "type Id = int; hide Id",
                result: None,
            },
            Example {
                description: "Hide what a module brought in, with or without its prefix.",
                example: r#"module spam { export def foo [] { "foo" } }; use spam *; hide spam"#,
                result: None,
            },
        ]
    }
}
