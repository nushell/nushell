use nu_engine::{
    FileVarsGuard, command_prelude::*, find_in_dirs_env, get_dirs_var_from_call, get_eval_block,
    redirect_env,
};
use nu_parser::trim_quotes_str;
use nu_protocol::{ModuleId, engine::CommandType, ir::ParserInfo};

use super::keep_cwd;
use std::path::Path;

#[derive(Clone)]
pub struct OverlayUse;

impl Command for OverlayUse {
    fn name(&self) -> &str {
        "overlay use"
    }

    fn description(&self) -> &str {
        "Use definitions from a module as an overlay."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("overlay use")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
            .param(Parameter::Required(
                PositionalArg::new(
                    "name",
                    SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::Nothing]),
                )
                .desc("Module name to use overlay for (`null` for no-op).")
                .completion(Completion::nu_file(NuFile::Module)),
            ))
            .optional(
                "as",
                SyntaxShape::Keyword(b"as".to_vec(), Box::new(SyntaxShape::String)),
                "`as` keyword followed by a new name.",
            )
            .switch(
                "prefix",
                "Prepend module name to the imported commands and aliases.",
                Some('p'),
            )
            .switch(
                "reload",
                "If the overlay already exists, load its definitions and run its `export-env` again, even if its file didn't change.",
                Some('r'),
            )
            .category(Category::Core)
    }

    fn extra_description(&self) -> &str {
        "Running `overlay use` again reads the module's file again if it changed. Commands, constants and submodules deleted from the file go away.

The current directory stays the same unless the module's `export-env` changes it.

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
        let noop = call.get_parser_info(caller_stack, "noop");
        if noop.is_some() {
            return Ok(PipelineData::empty());
        }

        let name_arg: Spanned<String> = call.req(engine_state, caller_stack, 0)?;
        let name_arg_item = trim_quotes_str(&name_arg.item);

        let maybe_origin_module_id: Option<ModuleId> =
            if let Some(overlay_info) = call.get_parser_info(caller_stack, "overlay_expr") {
                if let ParserInfo::Overlay(module_id) = overlay_info {
                    *module_id
                } else {
                    return Err(ShellError::NushellFailedSpanned {
                        msg: "Not an overlay".to_string(),
                        label: "requires an overlay (path or a string)".to_string(),
                        span: call.head,
                    });
                }
            } else {
                return Err(ShellError::NushellFailedSpanned {
                    msg: "Missing positional".to_string(),
                    label: "missing required overlay".to_string(),
                    span: call.head,
                });
            };

        let overlay_name = if let Some(name) = call.opt(engine_state, caller_stack, 1)? {
            name
        } else if engine_state
            .find_overlay(name_arg_item.as_bytes())
            .is_some()
        {
            name_arg_item.to_string()
        } else if let Some(module_id) = maybe_origin_module_id {
            String::from_utf8_lossy(&engine_state.get_module(module_id).name).to_string()
        } else if let Some(os_str) = Path::new(name_arg_item).file_stem() {
            if let Some(name) = os_str.to_str() {
                name.to_string()
            } else {
                return Err(ShellError::NonUtf8 {
                    span: name_arg.span,
                });
            }
        } else {
            return Err(ShellError::OverlayNotFoundAtRuntime {
                overlay_name: (name_arg_item.to_string()),
                span: name_arg.span,
            });
        };

        if let Some(module_id) = maybe_origin_module_id {
            // Add environment variables only if (determined by parser):
            // a) adding a new overlay
            // b) refreshing an active overlay (the origin module changed)

            let module = engine_state.get_module(module_id);

            // Evaluate the export-env block (if any) and keep its environment
            if let Some(block_id) = module.env_block {
                // A bare overlay name isn't a path, but the module remembers its file.
                let maybe_file_path_or_dir = find_in_dirs_env(
                    name_arg_item,
                    engine_state,
                    caller_stack,
                    get_dirs_var_from_call(caller_stack, call),
                )?
                .or_else(|| module.real_file().map(Path::to_path_buf));
                let block = engine_state.get_block(block_id);
                let mut callee_stack = caller_stack
                    .gather_captures(engine_state, &block.captures)
                    .reset_pipes();

                if let Some(path) = &maybe_file_path_or_dir {
                    // Set the currently evaluated directory, if the argument is a valid path
                    let parent = if path.is_dir() {
                        path.clone()
                    } else {
                        let mut parent = path.clone();
                        parent.pop();
                        parent
                    };
                    let file_pwd = Value::string(parent.to_string_lossy(), call.head);

                    callee_stack.add_env_var("FILE_PWD".to_string(), file_pwd);
                }

                if let Some(path) = &maybe_file_path_or_dir {
                    let module_file_path = if path.is_dir() {
                        // the existence of `mod.nu` is verified in parsing time
                        // so it's safe to use it here.
                        Value::string(path.join("mod.nu").to_string_lossy(), call.head)
                    } else {
                        Value::string(path.to_string_lossy(), call.head)
                    };
                    callee_stack.add_env_var("CURRENT_FILE".to_string(), module_file_path);
                }

                let eval_block = get_eval_block(engine_state);
                let _ = eval_block(engine_state, &mut callee_stack, block, input)?;

                // Saved before the overlay is activated, so the file variables go back into
                // the overlay on top now. The guard puts them back when it's dropped at the
                // end of this block.
                let mut caller_stack = FileVarsGuard::new(engine_state, caller_stack);

                // The export-env block should see the env vars *before* activating this overlay
                keep_cwd(engine_state, &mut caller_stack, |stack| {
                    stack.add_overlay(overlay_name)
                });

                // Merge the block's environment to the current stack, apart from the file
                // variables set above for the module
                redirect_env(engine_state, &mut caller_stack, &callee_stack);
            } else {
                keep_cwd(engine_state, caller_stack, |stack| {
                    stack.add_overlay(overlay_name)
                });
            }
        } else {
            keep_cwd(engine_state, caller_stack, |stack| {
                stack.add_overlay(overlay_name)
            });
            caller_stack.update_config(engine_state)?;
        }

        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Create an overlay from a module.",
                example: r#"module spam { export def foo [] { "foo" } }
    overlay use spam
    foo"#,
                result: None,
            },
            Example {
                description: "Create an overlay from a module and rename it.",
                example: r#"module spam { export def foo [] { "foo" } }
    overlay use spam as spam_new
    foo"#,
                result: None,
            },
            Example {
                description: "Create an overlay with a prefix.",
                example: r#"module spam { export def foo [] { "foo" } }
    overlay use --prefix spam
    spam foo"#,
                result: None,
            },
            Example {
                description: "Reload an overlay after its module changed.",
                example: r#"module spam { export def foo [] { "foo" } }
    overlay use spam
    module spam { export def foo [] { "foo2" } }
    overlay use --reload spam
    foo"#,
                result: Some(Value::test_string("foo2")),
            },
            Example {
                description: "Write a module file that a later command can load with `overlay use`.",
                example: r#"'export-env { $env.FOO = "foo" }' | save --force spam.nu
    # module files are read while parsing, so run `overlay use spam.nu` in a later invocation"#,
                result: None,
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(OverlayUse)
    }
}
