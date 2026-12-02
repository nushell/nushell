use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct ExportDef;

impl Command for ExportDef {
    fn name(&self) -> &str {
        "export def"
    }

    fn description(&self) -> &str {
        "Define a custom command and export it from a module."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("export def")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .required("def_name", SyntaxShape::String, "Command name to define.")
            .required("params", SyntaxShape::Signature, "Command parameters: comma-separated list inside [].")
            .required("block", SyntaxShape::Block, "Command body: list of instructions inside {}.")
            .switch("env", "Environment: defined inside the command.", None)
            .switch("wrapped", "Unknown flags and arguments: strings that require rest-like parameter in signature.", None)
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
                description: "Define a custom command in a module and call it.",
                example: r#"module spam { export def foo [] { "foo" } }; use spam foo; foo"#,
                result: Some(Value::test_string("foo")),
            },
            Example {
                description: "Export a command with typed parameters.",
                example: "module math { export def add [a: int, b: int] { $a + $b } }; use math add; add 2 3",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Export a command that builds a string from its argument.",
                example: r#"module greet { export def hi [name: string] { $"hello ($name)" } }; use greet hi; hi nu"#,
                result: Some(Value::test_string("hello nu")),
            },
            Example {
                description: "Export a command that can change the environment with `--env`.",
                example: "module env { export def --env set-greeting [value: string] { $env.GREETING = $value } }; use env set-greeting; set-greeting hello; $env.GREETING",
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Export a `--wrapped` command that forwards unknown flags to another command.",
                example: r#"module wrap { export def --wrapped call [...args] { $args | str join " " } }; use wrap call; call --verbose --extra value"#,
                result: Some(Value::test_string("--verbose --extra value")),
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["module"]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ExportDef)
    }
}
