use crate::ClosureEvalOnce;
use nu_path::absolute_with;
use nu_protocol::{
    ShellError, Span, Type, Value, VarId,
    engine::{Call, EngineState, EnvName, Stack, env_var_eq},
    ir::ParserInfo,
    shell_error::generic::GenericError,
};
use std::{
    collections::HashMap,
    mem,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::Arc,
};

pub mod var {
    pub const ENV_CONVERSIONS: &str = "ENV_CONVERSIONS";
    pub const CONFIG: &str = "config";
    pub const PATH: &str = "path";
    pub const LAST_EXIT_CODE: &str = "LAST_EXIT_CODE";
    pub const AUTOMATIC_VARS: &[&str] = &["PWD", "FILE_PWD", "CURRENT_FILE"];
}

pub const DIR_VAR_PARSER_INFO: &str = "dirs_var";
// Parser info key used when `<cmd> --help` is rewritten to `help <name>` so `help`
// can render documentation for the already-resolved declaration.
pub const HELP_DECL_ID_PARSER_INFO: &str = "help_decl_id";
/// Parser info key on the `run-internal` call that the compiler makes of `%$cmd ...args`.
///
/// The parser read those arguments without the builtin's signature, and `run-internal` binds them
/// to it. A direct `run-internal` call passes its arguments on as they are.
pub const DEFERRED_ARGUMENTS_PARSER_INFO: &str = "deferred_arguments";

/// Returns whether a string, when used as the name of an environment variable,
/// is considered an automatic environment variable.
///
/// An automatic environment variable cannot be set or hidden by user code.
/// Currently there are three of them: $env.PWD, $env.FILE_PWD, $env.CURRENT_FILE.
pub fn is_automatic_env_var(var: &str) -> bool {
    var::AUTOMATIC_VARS.iter().any(|name| env_var_eq(name, var))
}

/// The automatic environment variables that name the file being evaluated.
const FILE_VARS: [&str; 2] = ["FILE_PWD", "CURRENT_FILE"];

/// The caller's `$env.FILE_PWD` and `$env.CURRENT_FILE`, saved before a command evaluates a file
/// and put back when this guard is dropped.
///
/// `source`, `source-env`, and the `export-env` block of `use`, `export use` and `overlay use`
/// set both variables to the file they evaluate. Restoring the saved values afterwards keeps
/// them from naming that file in the caller's environment.
///
/// The guard borrows the caller's stack and derefs to it, so the command works on the stack
/// through the guard. The values are restored however the command leaves the guard's scope,
/// an early return with an error included.
#[must_use = "the saved values are restored as soon as this is dropped"]
pub struct FileVarsGuard<'a> {
    engine_state: &'a EngineState,
    stack: &'a mut Stack,
    /// The topmost overlay when the values were saved.
    overlay: String,
    values: [Option<Value>; 2],
}

impl<'a> FileVarsGuard<'a> {
    /// Saves the values of `FILE_PWD` and `CURRENT_FILE` that `stack` sees.
    pub fn new(engine_state: &'a EngineState, stack: &'a mut Stack) -> Self {
        Self {
            engine_state,
            // A stack always has an active overlay. If it had none, an empty name makes
            // the restore fall back to the topmost overlay.
            overlay: stack.active_overlays.last().cloned().unwrap_or_default(),
            values: FILE_VARS.map(|name| stack.get_env_var(engine_state, name).cloned()),
            stack,
        }
    }
}

impl Deref for FileVarsGuard<'_> {
    type Target = Stack;

    fn deref(&self) -> &Self::Target {
        self.stack
    }
}

impl DerefMut for FileVarsGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stack
    }
}

impl Drop for FileVarsGuard<'_> {
    /// Puts the saved values back with [`Stack::restore_env_var`].
    fn drop(&mut self) {
        for (name, value) in FILE_VARS.into_iter().zip(mem::take(&mut self.values)) {
            self.stack
                .restore_env_var(self.engine_state, &self.overlay, name, value);
        }
    }
}

enum ConversionError {
    ShellError(ShellError),
    CellPathError,
}

impl From<ShellError> for ConversionError {
    fn from(value: ShellError) -> Self {
        Self::ShellError(value)
    }
}

/// Translate environment variables from Strings to Values.
pub fn convert_env_vars(
    stack: &mut Stack,
    engine_state: &EngineState,
    conversions: &Value,
) -> Result<(), ShellError> {
    let conversions = conversions.as_record()?;
    for (key, conversion) in conversions.into_iter() {
        if let Some(val) = stack.get_env_var(engine_state, key) {
            match val.get_type() {
                Type::String => {}
                _ => continue,
            }

            let conversion = conversion
                .as_record()?
                .get("from_string")
                .ok_or(ShellError::MissingRequiredColumn {
                    column: "from_string",
                    span: conversion.span(),
                })?
                .as_closure()?;

            let new_val =
                ClosureEvalOnce::try_new(engine_state, stack, conversion.clone(), val.span())?
                    .debug(false)
                    .run_with_value(val.clone())?
                    .into_value(val.span())?;

            stack.add_env_var(key.to_string(), new_val);
        }
    }

    ensure_path(engine_state, stack).map_or(Ok(()), Err)
}

/// Converts `value`, about to be stored as `$env.<name>`, with the `from_string` closure that
/// `$env.ENV_CONVERSIONS` has for `name`, as nushell converts the environment it starts with.
/// Like [`convert_env_vars`], a conversion applies when its name is the variable's on this platform
/// ([`env_var_eq`]). A value that isn't a string, or has no `from_string` closure, is returned as
/// it is.
pub fn convert_env_var(
    engine_state: &EngineState,
    stack: &Stack,
    name: &str,
    value: Value,
) -> Result<Value, ShellError> {
    if !matches!(value, Value::String { .. }) {
        return Ok(value);
    }
    match get_converted_value(engine_state, stack, name, &value, "from_string") {
        Ok(converted) => Ok(converted),
        Err(ConversionError::CellPathError) => Ok(value),
        Err(ConversionError::ShellError(err)) => Err(err),
    }
}

/// Translate environment variables from Strings to Values. Requires config to be already set up in
/// case the user defined custom env conversions in config.nu.
///
/// It returns Option instead of Result since we do want to translate all the values we can and
/// skip errors. This function is called in the main() so we want to keep running, we cannot just
/// exit.
pub fn convert_env_values(
    engine_state: &mut EngineState,
    stack: &mut Stack,
) -> Result<(), ShellError> {
    let mut error = None;

    let mut new_scope = HashMap::new();

    let env_vars = engine_state.render_env_vars();

    for (name, val) in env_vars {
        if let Value::String { .. } = val {
            // Only run from_string on string values
            match get_converted_value(engine_state, stack, name, val, "from_string") {
                Ok(v) => {
                    let _ = new_scope.insert(name.to_string(), v);
                }
                Err(ConversionError::ShellError(e)) => error = error.or(Some(e)),
                Err(ConversionError::CellPathError) => {
                    let _ = new_scope.insert(name.to_string(), val.clone());
                }
            }
        } else {
            // Skip values that are already converted (not a string)
            let _ = new_scope.insert(name.to_string(), val.clone());
        }
    }

    error = error.or_else(|| ensure_path(engine_state, stack));

    if let Ok(last_overlay_name) = &stack.last_overlay_name() {
        if let Some(env_vars) = Arc::make_mut(&mut engine_state.env_vars).get_mut(last_overlay_name)
        {
            for (k, v) in new_scope {
                env_vars.insert(EnvName::from(k), v);
            }
        } else {
            error = error.or_else(|| {
                Some(ShellError::NushellFailedHelp { msg: "Last active overlay not found in permanent state.".into(), help: "This error happened during the conversion of environment variables from strings to Nushell values.".into() })
            });
        }
    } else {
        error = error.or_else(|| {
            Some(ShellError::NushellFailedHelp { msg: "Last active overlay not found in stack.".into(), help: "This error happened during the conversion of environment variables from strings to Nushell values.".into() })
        });
    }

    if let Some(err) = error {
        Err(err)
    } else {
        Ok(())
    }
}

/// Translate one environment variable from Value to String
///
/// Returns Ok(None) if the env var is not
pub fn env_to_string(
    env_name: &str,
    value: &Value,
    engine_state: &EngineState,
    stack: &Stack,
) -> Result<String, ShellError> {
    match get_converted_value(engine_state, stack, env_name, value, "to_string") {
        Ok(v) => Ok(v.coerce_into_string()?),
        Err(ConversionError::ShellError(e)) => Err(e),
        Err(ConversionError::CellPathError) => match value.coerce_string() {
            Ok(s) => Ok(s),
            Err(_) => {
                // After $env.PATHEXT | append '.NU', one item may hold several
                // extensions. join_paths would quote that whole item.
                #[cfg(windows)]
                if env_var_eq(env_name, "PATHEXT")
                    && let Value::List { vals, .. } = value
                {
                    return Ok(vals
                        .iter()
                        .filter_map(|v| v.coerce_str().ok())
                        .collect::<Vec<_>>()
                        .join(";"));
                }
                if env_var_eq(env_name, var::PATH) {
                    // Try to convert PATH/Path list to a string
                    match value {
                        Value::List { vals, .. } => {
                            let paths: Vec<String> = vals
                                .iter()
                                .filter_map(|v| v.coerce_str().ok())
                                .map(|s| nu_path::expand_tilde(&*s).to_string_lossy().into_owned())
                                .collect();

                            std::env::join_paths(paths.iter().map(AsRef::<str>::as_ref))
                                .map(|p| p.to_string_lossy().to_string())
                                .map_err(|_| ShellError::EnvVarNotAString {
                                    envvar_name: env_name.to_string(),
                                    span: value.span(),
                                })
                        }
                        _ => Err(ShellError::EnvVarNotAString {
                            envvar_name: env_name.to_string(),
                            span: value.span(),
                        }),
                    }
                } else {
                    Err(ShellError::EnvVarNotAString {
                        envvar_name: env_name.to_string(),
                        span: value.span(),
                    })
                }
            }
        },
    }
}

/// Translate all environment variables from Values to Strings
pub fn env_to_strings(
    engine_state: &EngineState,
    stack: &Stack,
) -> Result<HashMap<String, String>, ShellError> {
    env_to_strings_with(engine_state, stack, None)
}

/// Reuse a variable converted during executable lookup. Its user-defined
/// conversion may have side effects and should run only once per launch.
pub fn env_to_strings_with(
    engine_state: &EngineState,
    stack: &Stack,
    converted: Option<(&str, &str)>,
) -> Result<HashMap<String, String>, ShellError> {
    let env_vars = stack.get_env_vars(engine_state);
    let mut env_vars_str = HashMap::new();
    for (env_name, val) in env_vars {
        if let Some((key, value)) = converted
            && env_var_eq(&env_name, key)
        {
            env_vars_str.insert(env_name, value.to_owned());
            continue;
        }
        match env_to_string(&env_name, &val, engine_state, stack) {
            Ok(val_str) => {
                env_vars_str.insert(env_name, val_str);
            }
            Err(ShellError::EnvVarNotAString { .. }) => {} // ignore non-string values
            Err(e) => return Err(e),
        }
    }

    Ok(env_vars_str)
}

/// Get the contents of path environment variable as a list of strings
pub fn path_str(
    engine_state: &EngineState,
    stack: &Stack,
    span: Span,
) -> Result<String, ShellError> {
    let pathval = match stack.get_env_var(engine_state, var::PATH) {
        Some(v) => Ok(v),
        None => Err(ShellError::EnvVarNotFoundAtRuntime {
            envvar_name: if cfg!(windows) {
                "Path".to_string()
            } else {
                "PATH".to_string()
            },
            span,
            help: None,
        }),
    }?;

    // The name that error messages show. A conversion for PATH is found in any case.
    let pathname = if cfg!(windows) { "Path" } else { "PATH" };

    env_to_string(pathname, pathval, engine_state, stack)
}

pub fn get_dirs_var_from_call(stack: &Stack, call: &Call) -> Option<VarId> {
    match call.get_parser_info(stack, DIR_VAR_PARSER_INFO)? {
        ParserInfo::Var(var_id) => Some(*var_id),
        _ => None,
    }
}

/// This helper function is used to find files during eval
///
/// First, the actual current working directory is selected as
///   a) the directory of a file currently being parsed
///   b) current working directory (PWD)
///
/// Then, if the file is not found in the actual cwd, NU_LIB_DIRS is checked.
/// If there is a relative path in NU_LIB_DIRS, it is assumed to be relative to the actual cwd
/// determined in the first step.
///
/// Always returns an absolute path
pub fn find_in_dirs_env(
    filename: &str,
    engine_state: &EngineState,
    stack: &Stack,
    dirs_var: Option<VarId>,
) -> Result<Option<PathBuf>, ShellError> {
    // Choose whether to use file-relative or PWD-relative path
    let cwd = if let Some(pwd) = stack.get_env_var(engine_state, "FILE_PWD") {
        let cwd = env_to_string("FILE_PWD", pwd, engine_state, stack)?;
        if Path::new(&cwd).is_absolute() {
            cwd
        } else {
            return Err(ShellError::Generic(GenericError::new(
                "Invalid current directory",
                format!(
                    "The 'FILE_PWD' environment variable must be set to an absolute path. Found: '{cwd}'"
                ),
                pwd.span(),
            )));
        }
    } else {
        engine_state.cwd_as_string(Some(stack))?
    };

    let check_dir = |lib_dirs: Option<&Value>| -> Option<PathBuf> {
        fn exists_with<P: AsRef<Path>, Q: AsRef<Path>>(path: P, relative_to: Q) -> Option<PathBuf> {
            let path = absolute_with(path, relative_to).ok()?;
            path.exists().then_some(path)
        }
        if let Some(p) = exists_with(filename, &cwd) {
            return Some(p);
        }
        let path = Path::new(filename);
        if !path.is_relative() {
            return None;
        }

        lib_dirs?
            .as_list()
            .ok()?
            .iter()
            .map(|lib_dir| -> Option<PathBuf> {
                let dir = lib_dir.to_path().ok()?;
                let dir_abs = exists_with(dir, &cwd)?;
                exists_with(filename, dir_abs)
            })
            .find(Option::is_some)
            .flatten()
    };

    let lib_dirs = dirs_var.and_then(|var_id| engine_state.get_var(var_id).const_val.as_ref());
    // TODO: remove (see #8310)
    let lib_dirs_fallback = stack.get_env_var(engine_state, "NU_LIB_DIRS");

    Ok(check_dir(lib_dirs).or_else(|| check_dir(lib_dirs_fallback)))
}

/// Runs the `direction` closure (`from_string` or `to_string`) that `$env.ENV_CONVERSIONS` has for
/// the variable `name`. The entry with the exact name wins; without one, an entry counts when its
/// name is the variable's on this platform ([`env_var_eq`]), as `Path` is for `PATH`.
fn get_converted_value(
    engine_state: &EngineState,
    stack: &Stack,
    name: &str,
    orig_val: &Value,
    direction: &str,
) -> Result<Value, ConversionError> {
    let conversions = stack
        .get_env_var(engine_state, var::ENV_CONVERSIONS)
        .ok_or(ConversionError::CellPathError)?
        .as_record()?;
    let conversion = conversions
        .get(name)
        .or_else(|| {
            conversions
                .iter()
                .find_map(|(key, conversion)| env_var_eq(key, name).then_some(conversion))
        })
        .ok_or(ConversionError::CellPathError)?
        .as_record()?
        .get(direction)
        .ok_or(ConversionError::CellPathError)?
        .as_closure()?;

    Ok(
        ClosureEvalOnce::try_new(engine_state, stack, conversion.clone(), orig_val.span())?
            .debug(false)
            .run_with_value(orig_val.clone())?
            .into_value(orig_val.span())?,
    )
}

const PATH_NAME: &str = if cfg!(windows) { "Path" } else { "PATH" };

/// Check PATH without modifying the environment.
pub fn invalid_path_error(value: &Value) -> Option<ShellError> {
    match value {
        Value::String { .. } => None,
        Value::List { vals, .. } if vals.iter().all(|v| matches!(v, Value::String { .. })) => None,
        _ => Some(ShellError::Generic(GenericError::new(
            format!("Incorrect {PATH_NAME} environment variable value"),
            format!("{PATH_NAME} must be a list of strings"),
            value.span(),
        ))),
    }
}

/// Makes a string PATH a list of its directories, as nushell does with the environment it starts
/// with. Returns an error when PATH is neither a string nor a list of strings.
pub fn ensure_path(engine_state: &EngineState, stack: &mut Stack) -> Option<ShellError> {
    let value = stack.get_env_var(engine_state, PATH_NAME)?;
    if let Value::String { val, .. } = value {
        let span = value.span();
        let paths = std::env::split_paths(val)
            .map(|p| Value::string(p.to_string_lossy().to_string(), span))
            .collect();
        stack.add_env_var(PATH_NAME.to_string(), Value::list(paths, span));
        None
    } else {
        invalid_path_error(value)
    }
}
