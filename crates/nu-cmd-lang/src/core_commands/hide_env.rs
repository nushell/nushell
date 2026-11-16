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

                // Do not produce a suggestion for exact-name misses (for example when an outer
                // scope still has the same variable name). Those cases should remain a plain
                // not-found error for this scope.
                let closest_match = if all_names
                    .iter()
                    .any(|env_var| env_var_eq(env_var, &name.item))
                {
                    None
                } else {
                    did_you_mean(&all_names, &name.item)
                };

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
            Example {
                description: "Hide an environment variable.",
                example: "$env.HZ_ENV_ABC = 1; hide-env HZ_ENV_ABC; 'HZ_ENV_ABC' in $env",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "Hide more than one environment variable with separate calls.",
                example: "$env.HZ_ONE = 1; $env.HZ_TWO = 2; hide-env HZ_ONE; hide-env HZ_TWO; 'HZ_TWO' in $env",
                result: Some(Value::test_bool(false)),
            },
            Example {
                description: "Ignore a variable that is not set.",
                example: r#"hide-env --ignore-errors HZ_NEVER_SET; "done""#,
                result: Some(Value::test_string("done")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(HideEnv)
    }
}
