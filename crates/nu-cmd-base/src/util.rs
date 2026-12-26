use nu_protocol::{
    ShellError, Span, Value,
    engine::{EngineState, Stack},
    shell_error::generic::GenericError,
};

const HELP_MSG: &str = "Nushell's config files can be found with the commands: $nu.config-path and $nu.env-path. \
For more help: (https://www.nushell.sh/book/configuration.html#quickstart)";

fn get_editor_commandline(
    value: &Value,
    var_name: &str,
) -> Result<(String, Vec<String>), ShellError> {
    match value {
        Value::String { val, .. } if !val.trim().is_empty() => {
            let (tokens, err) = nu_parser::lex(val.as_bytes(), 0, &[], &[], true);
            if let Some(err) = err {
                return Err(ShellError::Generic(
                    GenericError::new(
                        format!("Invalid {var_name} command"),
                        err.to_string(),
                        value.span(),
                    )
                    .with_help(HELP_MSG),
                ));
            }

            let mut parts = tokens.into_iter().filter_map(|token| {
                let slice = val.get(token.span.start..token.span.end)?;
                Some(nu_parser::trim_quotes_str(slice).to_string())
            });

            match parts.next() {
                Some(editor) if !editor.is_empty() => Ok((editor, parts.collect())),
                _ => Err(ShellError::Generic(
                    GenericError::new(
                        "Editor executable is missing",
                        "Set the first element to an executable",
                        value.span(),
                    )
                    .with_help(HELP_MSG),
                )),
            }
        }
        Value::List { vals, .. } if !vals.is_empty() => {
            let mut editor_cmd = vals.iter().map(|l| l.coerce_string());
            match editor_cmd.next().transpose()? {
                Some(editor) if !editor.is_empty() => {
                    let params = editor_cmd.collect::<Result<_, ShellError>>()?;
                    Ok((editor, params))
                }
                _ => Err(ShellError::Generic(
                    GenericError::new(
                        "Editor executable is missing",
                        "Set the first element to an executable",
                        value.span(),
                    )
                    .with_help(HELP_MSG),
                )),
            }
        }
        Value::String { .. } | Value::List { .. } => Err(ShellError::Generic(
            GenericError::new(
                format!("{var_name} should be a non-empty string or list<String>"),
                "Specify an executable here",
                value.span(),
            )
            .with_help(HELP_MSG),
        )),
        x => Err(ShellError::CantConvert {
            to_type: "string or list<string>".into(),
            from_type: x.get_type().to_string(),
            span: value.span(),
            help: None,
        }),
    }
}

pub fn get_editor(
    engine_state: &EngineState,
    stack: &Stack,
    span: Span,
) -> Result<(String, Vec<String>), ShellError> {
    let config = stack.get_config(engine_state);

    if let Ok(buff_editor) =
        get_editor_commandline(&config.buffer_editor, "$env.config.buffer_editor")
    {
        Ok(buff_editor)
    } else if let Some(value) = stack.get_env_var(engine_state, "VISUAL") {
        get_editor_commandline(value, "$env.VISUAL")
    } else if let Some(value) = stack.get_env_var(engine_state, "EDITOR") {
        get_editor_commandline(value, "$env.EDITOR")
    } else {
        Err(ShellError::Generic(
            GenericError::new(
                "No editor configured",
                "Please specify one via `$env.config.buffer_editor` or `$env.EDITOR`/`$env.VISUAL`",
                span,
            )
            .with_help(HELP_MSG),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::get_editor_commandline;
    use nu_protocol::{Span, Value};

    fn str_val(s: &str) -> Value {
        Value::string(s, Span::test_data())
    }

    #[test]
    fn editor_string_without_args() {
        let (cmd, args) = get_editor_commandline(&str_val("nvim"), "$env.EDITOR").unwrap();
        assert_eq!(cmd, "nvim");
        assert!(args.is_empty());
    }

    #[test]
    fn editor_string_with_args() {
        let (cmd, args) = get_editor_commandline(&str_val("vi -C"), "$env.EDITOR").unwrap();
        assert_eq!(cmd, "vi");
        assert_eq!(args, vec!["-C"]);
    }

    #[test]
    fn editor_string_with_multiple_args() {
        let (cmd, args) =
            get_editor_commandline(&str_val("emacsclient -s light -t"), "$env.EDITOR").unwrap();
        assert_eq!(cmd, "emacsclient");
        assert_eq!(args, vec!["-s", "light", "-t"]);
    }

    #[test]
    fn editor_string_with_quoted_path_and_args() {
        let (cmd, args) = get_editor_commandline(
            &str_val(r#""C:\Program Files\Vim\vim.exe" -u NONE -c "set number""#),
            "$env.EDITOR",
        )
        .unwrap();
        assert_eq!(cmd, r"C:\Program Files\Vim\vim.exe");
        assert_eq!(args, vec!["-u", "NONE", "-c", "set number"]);
    }

    #[test]
    fn editor_string_with_single_quoted_executable() {
        let (cmd, args) =
            get_editor_commandline(&str_val("'/usr/local/bin/my editor' --wait"), "$env.EDITOR")
                .unwrap();
        assert_eq!(cmd, "/usr/local/bin/my editor");
        assert_eq!(args, vec!["--wait"]);
    }

    #[test]
    fn editor_string_empty_or_whitespace_errors() {
        assert!(get_editor_commandline(&str_val(""), "$env.EDITOR").is_err());
        assert!(get_editor_commandline(&str_val("   "), "$env.EDITOR").is_err());
        assert!(get_editor_commandline(&str_val(r#""""#), "$env.EDITOR").is_err());
    }

    #[test]
    fn editor_string_unclosed_quote_errors() {
        assert!(get_editor_commandline(&str_val("vi 'unclosed"), "$env.EDITOR").is_err());
    }

    #[test]
    fn editor_list_with_args() {
        let list = Value::list(vec![str_val("mg"), str_val("-n")], Span::test_data());
        let (cmd, args) = get_editor_commandline(&list, "$env.config.buffer_editor").unwrap();
        assert_eq!(cmd, "mg");
        assert_eq!(args, vec!["-n"]);
    }
}
