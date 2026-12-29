use nu_engine::command_prelude::*;
use nu_protocol::{
    engine::{CommandType, DEFAULT_OVERLAY_NAME},
    shell_error::generic::GenericError,
};

#[derive(Clone)]
pub struct OverlayHide;

impl Command for OverlayHide {
    fn name(&self) -> &str {
        "overlay hide"
    }

    fn description(&self) -> &str {
        "Hide an active overlay."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("overlay hide")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .param(Parameter::Optional(
                PositionalArg::new("name", SyntaxShape::String)
                    .desc("Overlay to hide.")
                    .completion(Completion::Builtin(BuiltinCompletion::Overlay)),
            ))
            .switch(
                "keep-custom",
                "Keep all newly added commands and aliases in the next activated overlay.",
                Some('k'),
            )
            .named(
                "keep-env",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "List of environment variables to keep in the next activated overlay.",
                Some('e'),
            )
            .category(Category::Core)
    }

    fn extra_description(&self) -> &str {
        "The current directory stays the same, and the overlay's other environment variables go away unless you name them in `--keep-env`.

This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html"
    }

    fn command_type(&self) -> CommandType {
        CommandType::Keyword
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let overlay_name: Spanned<String> = if let Some(name) = call.opt(engine_state, stack, 0)? {
            name
        } else {
            Spanned {
                item: stack.last_overlay_name()?,
                span: call.head,
            }
        };

        if !stack.is_overlay_active(&overlay_name.item) {
            return Err(ShellError::OverlayNotFoundAtRuntime {
                overlay_name: overlay_name.item,
                span: overlay_name.span,
            });
        }

        // The parser refuses this, but an indirect call, like a plugin's `call_decl`, isn't
        // parsed. The default overlay stays active so the stack always has somewhere to keep
        // environment variables.
        if overlay_name.item == DEFAULT_OVERLAY_NAME {
            return Err(GenericError::new(
                "Cannot hide default overlay.",
                "can't hide overlay",
                overlay_name.span,
            )
            .with_help(format!(
                "'{DEFAULT_OVERLAY_NAME}' is a default overlay. Default overlays cannot be hidden."
            ))
            .into());
        }

        let keep_env: Option<Vec<Spanned<String>>> =
            call.get_flag(engine_state, stack, "keep-env")?;

        let env_vars_to_keep = if let Some(env_var_names_to_keep) = keep_env {
            let mut env_vars_to_keep = vec![];

            for name in env_var_names_to_keep.into_iter() {
                match stack.get_env_var(engine_state, &name.item) {
                    Some(val) => env_vars_to_keep.push((name.item, val.clone())),
                    None => {
                        return Err(ShellError::EnvVarNotFoundAtRuntime {
                            envvar_name: name.item,
                            span: name.span,
                            help: None,
                        });
                    }
                }
            }

            env_vars_to_keep
        } else {
            vec![]
        };

        // also restore env vars which has been hidden
        let env_vars_to_restore = stack.get_hidden_env_vars(&overlay_name.item, engine_state);
        super::keep_cwd(engine_state, stack, |stack| {
            stack.remove_overlay(&overlay_name.item);
            for (name, val) in env_vars_to_restore {
                stack.add_env_var(name, val);
            }

            for (name, val) in env_vars_to_keep {
                stack.add_env_var(name, val);
            }
        });
        stack.update_config(engine_state)?;
        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Keep a custom command after hiding the overlay.",
                example: r#"module spam { export def foo [] { "foo" } }
    overlay use spam
    def bar [] { "bar" }
    overlay hide spam --keep-custom
    bar
    "#,
                result: None,
            },
            Example {
                description: "Hide an overlay created from a file.",
                example: r#"'export alias f = "foo"' | save spam.nu
    overlay use spam.nu
    overlay hide spam"#,
                result: None,
            },
            Example {
                description: "Hide the last activated overlay.",
                example: r#"module spam { export-env { $env.FOO = "foo" } }
    overlay use spam
    overlay hide"#,
                result: None,
            },
            Example {
                description: "Keep an environment variable when removing an overlay.",
                example: r#"overlay new spam
    $env.FOO = "foo"
    overlay hide --keep-env [ FOO ] spam"#,
                result: None,
            },
        ]
    }
}
