use nu_engine::command_prelude::*;
use nu_engine::env::is_automatic_env_var;
use nu_engine::env::var;
use nu_protocol::did_you_mean;
use nu_protocol::engine::env_var_eq;

#[derive(Clone)]
pub struct HideEnv;

impl Command for HideEnv {
    fn name(&self) -> &str {
        "hide-env"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("hide-env")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .param(Parameter::Rest(
                PositionalArg::new("name", SyntaxShape::String)
                    .desc("Environment variable names to hide.")
                    .completion(Completion::Builtin(BuiltinCompletion::EnvVar)),
            ))
            .switch(
                "ignore-errors",
                "Do not throw an error if an environment variable was not found.",
                Some('i'),
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Hide environment variables in the current scope."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["unset", "drop"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let env_var_names: Vec<Spanned<String>> = call.rest(engine_state, stack, 0)?;
        let ignore_errors = call.has_flag(engine_state, stack, "ignore-errors")?;

        for name in &env_var_names {
            if ignore_errors && !stack.has_env_var(engine_state, &name.item) {
                continue;
            } else if is_automatic_env_var(&name.item) {
                return Err(ShellError::AutomaticEnvVarSetManually {
                    envvar_name: name.item.to_owned(),
                    span: name.span,
                });
            } else if env_var_eq(&name.item, var::CONFIG) {
                return Err(ShellError::CannotHideConfigEnvVar { span: name.span });
            }
        }

        for name in env_var_names {
            if !stack.hide_env_var(engine_state, &name.item) && !ignore_errors {
                let all_names = stack.get_env_var_names(engine_state);
                let closest_match = did_you_mean(&all_names, &name.item);

                if let Some(closest_match) = closest_match {
                    return Err(ShellError::DidYouMeanCustom {
                        msg: format!("Environment variable '{}' not found", name.item),
                        suggestion: closest_match,
                        span: name.span,
                    });
                }

                return Err(ShellError::EnvVarNotFoundAtRuntime {
                    envvar_name: name.item,
                    span: name.span,
                    help: None,
                });
            }
        }

        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Hide an environment variable.",
                "$env.HZ_ENV_ABC = 1; hide-env HZ_ENV_ABC; 'HZ_ENV_ABC' in $env",
                false,
            ),
            Example::with_result(
                "Hide more than one environment variable with separate calls.",
                "$env.HZ_ONE = 1; $env.HZ_TWO = 2; hide-env HZ_ONE; hide-env HZ_TWO; 'HZ_TWO' in $env",
                false,
            ),
            Example::with_result(
                "Ignore a variable that is not set.",
                r#"hide-env --ignore-errors HZ_NEVER_SET; "done""#,
                "done",
            ),
        ]
    }
}
