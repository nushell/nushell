use nu_protocol::{
    ShellError, Span, Value,
    engine::{EngineState, Stack},
    shell_error::generic::GenericError,
};
use std::ffi::OsStr;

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

/// Check whether `cmd` exists in the current directory or in `$env.PATH`, including
/// Windows executable extensions (e.g. `.exe` when omitted).
fn editor_exists(engine_state: &EngineState, stack: &Stack, cmd: &str) -> bool {
    let paths = nu_engine::env::path_str(engine_state, stack, Span::unknown()).ok();
    let cmd_os = OsStr::new(cmd);
    let paths_os = paths.as_deref().map(OsStr::new);
    if let Ok(cwd) = engine_state.cwd(Some(stack)) {
        which::which_in(cmd_os, paths_os, cwd).is_ok()
    } else {
        which::which_in_global(cmd_os, paths_os)
            .ok()
            .and_then(|mut i| i.next())
            .is_some()
    }
}

fn split_editor_string(
    val: &str,
    var_name: &str,
    span: Span,
) -> Result<(String, Vec<String>), ShellError> {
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
            GenericError::new(format!("Invalid {var_name} command"), problem, span)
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
                span,
            )
            .with_help(HELP_MSG),
        )),
    }
}

fn get_editor_commandline(
    value: &Value,
    var_name: &str,
    split_string: Option<(&EngineState, &Stack)>,
) -> Result<(String, Vec<String>), ShellError> {
    match value {
        Value::String { val, .. } if !val.is_empty() => {
            if let Some((engine_state, stack)) = split_string {
                let val = val.trim();
                if val.is_empty() {
                    return Err(ShellError::Generic(
                        GenericError::new(
                            format!("{var_name} should be a non-empty string or list<String>"),
                            "Specify an executable here",
                            value.span(),
                        )
                        .with_help(HELP_MSG),
                    ));
                }
                if editor_exists(engine_state, stack, val) {
                    return Ok((val.to_string(), Vec::new()));
                }
                split_editor_string(val, var_name, value.span())
            } else {
                Ok((val.to_string(), Vec::new()))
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
        get_editor_commandline(&config.buffer_editor, "$env.config.buffer_editor", None)
    {
        Ok(buff_editor)
    } else if let Some(value) = stack.get_env_var(engine_state, "VISUAL") {
        get_editor_commandline(value, "$env.VISUAL", Some((engine_state, stack)))
    } else if let Some(value) = stack.get_env_var(engine_state, "EDITOR") {
        get_editor_commandline(value, "$env.EDITOR", Some((engine_state, stack)))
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

    fn env_editor(val: &str) -> Result<(String, Vec<String>), nu_protocol::ShellError> {
        let engine_state = EngineState::new();
        let stack = Stack::new();
        get_editor_commandline(&str_val(val), "$env.EDITOR", Some((&engine_state, &stack)))
    }

    #[test]
    fn buffer_editor_string_is_not_split() {
        let mut engine_state = EngineState::new();
        let mut stack = Stack::new();
        stack.add_env_var("EDITOR".to_string(), str_val("fakeed -x"));
        engine_state.set_config(Config {
            buffer_editor: str_val("vi -C"),
            ..Default::default()
        });

        let (cmd, args) = get_editor(&engine_state, &stack, Span::test_data()).unwrap();
        assert_eq!(cmd, "vi -C");
        assert!(args.is_empty());
    }

    #[test]
    fn editor_string_without_args() {
        let (cmd, args) = env_editor("nvim").unwrap();
        assert_eq!(cmd, "nvim");
        assert!(args.is_empty());
    }

    #[test]
    fn editor_string_with_args() {
        let (cmd, args) = env_editor("vi -C").unwrap();
        assert_eq!(cmd, "vi");
        assert_eq!(args, vec!["-C"]);
    }

    #[test]
    fn editor_string_with_quoted_path_and_args() {
        let (cmd, args) =
            env_editor(r#""C:\Program Files\Vim\vim.exe" -u NONE -c "set number""#).unwrap();
        assert_eq!(cmd, r"C:\Program Files\Vim\vim.exe");
        assert_eq!(args, vec!["-u", "NONE", "-c", "set number"]);
    }

    #[test]
    fn editor_string_with_inline_quotes_in_arg() {
        let (cmd, args) = env_editor(r#"fakeed --flag="a b""#).unwrap();
        assert_eq!(cmd, "fakeed");
        assert_eq!(args, vec!["--flag=a b"]);
    }

    #[test]
    fn editor_string_unquoted_existing_path_with_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("with space");
        std::fs::create_dir(&subdir).unwrap();
        let file_name = if cfg!(windows) {
            "fakeed.exe"
        } else {
            "fakeed"
        };
        let editor_path = subdir.join(file_name);
        std::fs::write(&editor_path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&editor_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&editor_path, perms).unwrap();
        }

        let path_str = editor_path.to_str().unwrap();
        let (cmd, args) = env_editor(path_str).unwrap();
        assert_eq!(cmd, path_str);
        assert!(args.is_empty());

        #[cfg(windows)]
        {
            let without_exe = subdir.join("fakeed");
            let without_exe_str = without_exe.to_str().unwrap();
            let (cmd, args) = env_editor(without_exe_str).unwrap();
            assert_eq!(cmd, without_exe_str);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn editor_string_trailing_newline_is_trimmed() {
        let (cmd, args) = env_editor("fakeed -n\n").unwrap();
        assert_eq!(cmd, "fakeed");
        assert_eq!(args, vec!["-n"]);
    }

    #[test]
    fn editor_string_rejects_separator_and_comment_tokens() {
        assert!(env_editor("fakeed a|b").is_err());
        assert!(env_editor("fakeed -c #x").is_err());
    }

    #[test]
    fn editor_string_empty_or_whitespace_errors() {
        assert!(env_editor("").is_err());
        assert!(env_editor("   ").is_err());
        assert!(env_editor(r#""""#).is_err());
    }

    #[test]
    fn editor_string_unclosed_quote_errors() {
        assert!(env_editor("vi 'unclosed").is_err());
    }

    #[test]
    fn editor_list_with_args() {
        let list = Value::list(vec![str_val("mg"), str_val("-n")], Span::test_data());
        let (cmd, args) = get_editor_commandline(&list, "$env.config.buffer_editor", None).unwrap();
        assert_eq!(cmd, "mg");
        assert_eq!(args, vec!["-n"]);
    }
}
