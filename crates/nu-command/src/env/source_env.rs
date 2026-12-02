use crate::misc::sourced_file_path;
use nu_engine::{command_prelude::*, get_eval_block_with_early_return, redirect_env};
use nu_protocol::{engine::CommandType, ir::ParserInfo};
use std::path::PathBuf;

/// Source a file for environment variables.
#[derive(Clone)]
pub struct SourceEnv;

impl Command for SourceEnv {
    fn name(&self) -> &str {
        "source-env"
    }

    fn signature(&self) -> Signature {
        Signature::build("source-env")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .param(Parameter::Required(
                PositionalArg::new(
                    "filename",
                    // type is string to avoid automatically canonicalizing the path
                    SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::Nothing]),
                )
                .desc("The filepath to the script file to source the environment from (`null` for no-op).")
                .completion(Completion::Builtin(BuiltinCompletion::NuFile {
                    std_virtual_path: false,
                    // The file is read at parse time.
                    exists: true,
                })),
            ))
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Source the environment from a source file into the current environment."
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
        engine_state: &EngineState,
        caller_stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        if call.get_parser_info(caller_stack, "noop").is_some() {
            return Ok(PipelineData::empty());
        }

        // The parser puts two hidden values here: the block it compiled from the file at the 0th
        // position, and the path it found that file at. Looking the name up again here could
        // find a different file, for example after a `cd`.
        let block_id = call.req_parser_info(caller_stack, "block_id", ParserInfo::block_id)?;
        let path =
            PathBuf::from(call.req_parser_info(caller_stack, "block_id_name", ParserInfo::path)?);
        let filename: Spanned<String> = call.req(engine_state, caller_stack, 0)?;
        let file_path = sourced_file_path(engine_state, caller_stack, &path, filename.span)?;

        // Set the currently evaluated directory (file-relative PWD)
        if let Some(parent) = file_path.parent() {
            let file_pwd = Value::string(parent.to_string_lossy(), call.head);

            caller_stack.add_env_var("FILE_PWD".to_string(), file_pwd);
        }

        caller_stack.add_env_var(
            "CURRENT_FILE".to_string(),
            Value::string(file_path.to_string_lossy(), call.head),
        );

        // Evaluate the block
        let block = engine_state.get_block(block_id).clone();
        let mut callee_stack = caller_stack
            .gather_captures(engine_state, &block.captures)
            .reset_pipes();

        let eval_block_with_early_return = get_eval_block_with_early_return(engine_state);

        let result = eval_block_with_early_return(engine_state, &mut callee_stack, &block, input)
            .map(|p| p.body);

        // Merge the block's environment to the current stack
        redirect_env(engine_state, caller_stack, &callee_stack);

        // Remove the file-relative PWD
        caller_stack.remove_env_var(engine_state, "FILE_PWD");
        caller_stack.remove_env_var(engine_state, "CURRENT_FILE");

        result
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Load environment variables from a script file.",
                example: "source-env tests/fixtures/formats/source_env.nu; [$env.SPAM $env.EGGS] | to nuon",
                result: Some(Value::test_string("[eggs, spam]")),
            },
            Example {
                description: "Sourcing `null` is a no-op and keeps the current environment.",
                example: "$env.SPAM = 'eggs'; source-env null; $env.SPAM",
                result: Some(Value::test_string("eggs")),
            },
            Example {
                description: "Exported commands from the sourced file are available afterwards.",
                example: "source-env tests/fixtures/formats/activate-foo.nu; 'loaded aliases'",
                result: Some(Value::test_string("loaded aliases")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SourceEnv)
    }
}
