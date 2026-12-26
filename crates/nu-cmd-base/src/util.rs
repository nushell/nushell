use nu_protocol::{
    ShellError, Span, Value,
    engine::{EngineState, Stack},
    shell_error::generic::GenericError,
};

const HELP_MSG: &str = "Nushell's config files can be found with the commands: $nu.config-path and $nu.env-path. \
For more help: (https://www.nushell.sh/book/configuration.html#quickstart)";

/// Removes the quotes around each quoted part of `word`, without unescaping.
fn unquote_word(word: &str) -> String {
    let mut quote = None;
    word.chars()
        .filter(|&c| match quote {
            Some(q) if c == q => {
                quote = None;
                false
            }
            None if matches!(c, '"' | '\'' | '`') => {
                quote = Some(c);
                false
            }
            _ => true,
        })
        .collect()
}

fn get_editor_commandline(
    value: &Value,
    var_name: &str,
) -> Result<(String, Vec<String>), ShellError> {
    match value {
        Value::String { val, .. } if !val.trim().is_empty() => {
            let val = val.trim();
            let path = std::path::Path::new(val);
            if path.is_absolute() && path.is_file() {
                return Ok((val.to_string(), Vec::new()));
            }

            let (tokens, err) = nu_parser::lex(val.as_bytes(), 0, &[], &[], false);
            let problem = err.map(|err| err.to_string()).or_else(|| {
                let token = tokens
                    .iter()
                    .find(|t| t.contents != nu_parser::TokenContents::Item)?;
                let text = val
                    .get(token.span.start..token.span.end)
                    .unwrap_or("<token>");
                Some(format!("Unexpected token `{text}` in editor command"))
            });
            if let Some(problem) = problem {
                return Err(ShellError::Generic(
                    GenericError::new(format!("Invalid {var_name} command"), problem, value.span())
                        .with_help(HELP_MSG),
                ));
            }

            let mut parts = tokens.into_iter().filter_map(|token| {
                let slice = val.get(token.span.start..token.span.end)?;
                Some(unquote_word(slice))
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

    let buffer_editor = get_editor_commandline(&config.buffer_editor, "$env.config.buffer_editor");

    if buffer_editor.is_ok()
        || matches!(&config.buffer_editor, Value::String { val, .. } if !val.trim().is_empty())
    {
        buffer_editor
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
    use super::{get_editor, get_editor_commandline};
    use nu_protocol::{
        Config, Span, Value,
        engine::{EngineState, Stack},
    };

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
    fn editor_string_with_inline_quotes_in_arg() {
        let (cmd, args) =
            get_editor_commandline(&str_val(r#"fakeed --flag="a b""#), "$env.EDITOR").unwrap();
        assert_eq!(cmd, "fakeed");
        assert_eq!(args, vec!["--flag=a b"]);
    }

    #[test]
    fn editor_string_unquoted_existing_path_with_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("with space");
        std::fs::create_dir(&subdir).unwrap();
        let editor_path = subdir.join("fakeed");
        std::fs::write(&editor_path, "").unwrap();

        let path_str = editor_path.to_str().unwrap();
        let (cmd, args) = get_editor_commandline(&str_val(path_str), "$env.EDITOR").unwrap();
        assert_eq!(cmd, path_str);
        assert!(args.is_empty());
    }

    #[test]
    fn editor_string_trailing_newline_is_trimmed() {
        let (cmd, args) = get_editor_commandline(&str_val("fakeed -n\n"), "$env.EDITOR").unwrap();
        assert_eq!(cmd, "fakeed");
        assert_eq!(args, vec!["-n"]);
    }

    #[test]
    fn editor_string_rejects_separator_and_comment_tokens() {
        assert!(get_editor_commandline(&str_val("fakeed a|b"), "$env.EDITOR").is_err());
        assert!(get_editor_commandline(&str_val("fakeed -c #x"), "$env.EDITOR").is_err());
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

    #[test]
    fn get_editor_reports_invalid_buffer_editor_instead_of_falling_back() {
        let mut engine_state = EngineState::new();
        let mut stack = Stack::new();
        stack.add_env_var("EDITOR".to_string(), str_val("fakeed -x"));

        for invalid in ["fakeed a|b", r#"fakeed "-n"#] {
            engine_state.set_config(Config {
                buffer_editor: str_val(invalid),
                ..Default::default()
            });
            let err = get_editor(&engine_state, &stack, Span::test_data()).unwrap_err();
            assert!(
                err.to_string().contains("$env.config.buffer_editor"),
                "expected buffer_editor error for {invalid:?}, got: {err}"
            );
        }

        for empty in [str_val(""), Value::nothing(Span::test_data())] {
            engine_state.set_config(Config {
                buffer_editor: empty,
                ..Default::default()
            });
            let (cmd, args) = get_editor(&engine_state, &stack, Span::test_data()).unwrap();
            assert_eq!(cmd, "fakeed");
            assert_eq!(args, vec!["-x"]);
        }
    }
}
