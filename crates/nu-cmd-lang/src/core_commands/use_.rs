use nu_engine::{
    FileVarsGuard, command_prelude::*, find_in_dirs_env, get_dirs_var_from_call, get_eval_block,
    redirect_env,
};
use nu_protocol::{engine::CommandType, ir::ParserInfo, shell_error::generic::GenericError};
use std::path::Path;

#[derive(Clone)]
pub struct Use;

impl Command for Use {
    fn name(&self) -> &str {
        "use"
    }

    fn description(&self) -> &str {
        "Use definitions from a module, making them available in your shell."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("use")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
            .param(Parameter::Required(
                PositionalArg::new(
                    "module",
                    SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::Nothing]),
                )
                .desc("Module or module file (`null` for no-op).")
                .completion(Completion::Builtin(BuiltinCompletion::NuFile {
                    std_virtual_path: true,
                })),
            ))
            .param(Parameter::Rest(
                PositionalArg::new("members", SyntaxShape::Any)
                    .desc("Which members of the module to import.")
                    .completion(Completion::Builtin(BuiltinCompletion::ModuleExports)),
            ))
            .category(Category::Core)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["module", "import", "include", "scope"]
    }

    fn extra_description(&self) -> &str {
        "See `help std` for the standard library module.
See `help modules` to list all available modules.

Running `use` again reads the module's file again if it changed. Commands, constants and submodules deleted from the file go away.

This command is a parser keyword. For details, check:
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
        let Some(ParserInfo::ImportPattern(import_pattern)) =
            call.get_parser_info(caller_stack, "import_pattern")
        else {
            return Err(ShellError::Generic(GenericError::new(
                "Unexpected import",
                "import pattern not supported",
                call.head,
            )));
        };

        // Necessary so that we can modify the stack.
        let import_pattern = import_pattern.as_ref().clone();

        if let Some(module_id) = import_pattern.head.id {
            // Add constants
            for var_id in &import_pattern.constants {
                let var = engine_state.get_var(*var_id);

                if let Some(constval) = &var.const_val {
                    caller_stack.add_var(*var_id, constval.clone());
                } else {
                    return Err(ShellError::NushellFailedSpanned {
                        msg: "Missing Constant".to_string(),
                        label: "constant not added by the parser".to_string(),
                        span: var.declaration_span,
                    });
                }
            }

            // Evaluate the export-env block if there is one
            let module = engine_state.get_module(module_id);

            if !module.env_blocks.is_empty() {
                // See if the module is a file
                let module_arg_str = String::from_utf8_lossy(
                    engine_state.get_span_contents(import_pattern.head.span),
                );

                let maybe_file_path_or_dir = find_in_dirs_env(
                    &module_arg_str,
                    engine_state,
                    caller_stack,
                    get_dirs_var_from_call(caller_stack, call),
                )?
                // A bare module name isn't a path, but the module remembers its file.
                .or_else(|| module.real_file().map(Path::to_path_buf));
                let callee_stack = eval_env_blocks(
                    engine_state,
                    caller_stack,
                    module,
                    maybe_file_path_or_dir.as_deref(),
                    call.head,
                    input,
                )?;

                // Merge the block's environment to the current stack, apart from the file
                // variables set above for the module. The guard puts those back when it's
                // dropped at the end of this block.
                let mut caller_stack = FileVarsGuard::new(engine_state, caller_stack);
                redirect_env(engine_state, &mut caller_stack, &callee_stack);
            }
        } else {
            return Err(ShellError::Generic(GenericError::new(
                format!(
                    "Could not import from '{}'",
                    String::from_utf8_lossy(&import_pattern.head.name)
                ),
                "module does not exist",
                import_pattern.head.span,
            )));
        }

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
                description: "Define a custom command that participates in the environment in a module and call it.",
                example: r#"module foo { export def --env bar [] { $env.FOO_BAR = "BAZ" } }; use foo bar; bar; $env.FOO_BAR"#,
                result: Some(Value::test_string("BAZ")),
            },
            Example {
                description: "Use a plain module name to import its definitions qualified by the module name.",
                example: r#"module spam { export def foo [] { "foo" }; export def bar [] { "bar" } }; use spam; (spam foo) + (spam bar)"#,
                result: Some(Value::test_string("foobar")),
            },
            Example {
                description: "Specify * to use all definitions in a module.",
                example: r#"module spam { export def foo [] { "foo" }; export def bar [] { "bar" } }; use spam *; (foo) + (bar)"#,
                result: Some(Value::test_string("foobar")),
            },
            Example {
                description: "To use commands with spaces, like subcommands, surround them with quotes.",
                example: r#"module spam { export def 'foo bar' [] { "baz" } }; use spam 'foo bar'; foo bar"#,
                result: Some(Value::test_string("baz")),
            },
            Example {
                description: "To use multiple definitions from a module, wrap them in a list.",
                example: r#"module spam { export def foo [] { "foo" }; export def 'foo bar' [] { "baz" } }; use spam ['foo', 'foo bar']; (foo) + (foo bar)"#,
                result: Some(Value::test_string("foobaz")),
            },
        ]
    }
}

/// Run all `export-env` blocks in declaration order on one stack so later blocks
/// see earlier environment changes. Set `FILE_PWD` and `CURRENT_FILE` for file
/// modules and pass the input only to the first block. On any error, return
/// immediately without giving the caller a stack to merge.
pub(super) fn eval_env_blocks(
    engine_state: &EngineState,
    caller: &Stack,
    module: &nu_protocol::Module,
    path: Option<&Path>,
    span: Span,
    input: PipelineData,
) -> Result<Stack, ShellError> {
    let blocks = module
        .env_blocks
        .iter()
        .map(|id| engine_state.get_block(*id));
    let captures: Vec<_> = blocks
        .clone()
        .flat_map(|block| block.captures.iter().copied())
        .collect();
    let mut stack = caller
        .gather_captures(engine_state, &captures)
        .reset_pipes();
    if let Some(path) = path {
        let file = if path.is_dir() {
            path.join("mod.nu")
        } else {
            path.to_path_buf()
        };
        if let Some(parent) = file.parent() {
            stack.add_env_var(
                "FILE_PWD".into(),
                Value::string(parent.to_string_lossy(), span),
            );
        }
        stack.add_env_var(
            "CURRENT_FILE".into(),
            Value::string(file.to_string_lossy(), span),
        );
    }
    let eval_block = get_eval_block(engine_state);
    let mut input = Some(input);
    for block in blocks {
        let _ = eval_block(
            engine_state,
            &mut stack,
            block,
            input.take().unwrap_or_else(PipelineData::empty),
        )?;
    }
    Ok(stack)
}

#[cfg(test)]
mod test {
    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::Use;
        nu_test_support::test().examples(Use)
    }
}
