use nu_engine::command_prelude::*;
use nu_protocol::{
    PluginRegistryFile,
    engine::StateWorkingSet,
    shell_error::{
        generic::GenericError,
        io::{IoError, IoErrorExt, NotFound},
    },
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::PathBuf,
};

fn get_plugin_registry_file_path(
    engine_state: &EngineState,
    stack: &mut Stack,
    span: Span,
    custom_path: &Option<Spanned<String>>,
) -> Result<PathBuf, ShellError> {
    let cwd = engine_state.cwd(Some(stack))?.into_std_path_buf();

    if let Some(custom_path) = custom_path {
        Ok(nu_path::expand_path_with(&custom_path.item, cwd, true))
    } else {
        engine_state.plugin_path.clone().ok_or_else(|| {
            ShellError::Generic(
                GenericError::new(
                    "Plugin registry file not set",
                    "pass --plugin-config explicitly here",
                    span,
                )
                .with_help("you may be running `nu` with --no-config-file"),
            )
        })
    }
}

pub(crate) fn read_plugin_file(
    engine_state: &EngineState,
    stack: &mut Stack,
    span: Span,
    custom_path: &Option<Spanned<String>>,
) -> Result<PluginRegistryFile, ShellError> {
    let path = get_plugin_registry_file_path(engine_state, stack, span, custom_path)?;

    let file_span = custom_path.as_ref().map(|p| p.span).unwrap_or(span);

    // A pipe can report length zero while it has data. Peek without consuming it.
    let reader = File::open(&path).and_then(|file| {
        let mut reader = BufReader::new(file);
        Ok((!reader.fill_buf()?.is_empty()).then_some(reader))
    });
    match reader {
        Ok(Some(reader)) => PluginRegistryFile::read_from(reader, Some(file_span)),
        Ok(None) => Ok(PluginRegistryFile::default()),
        // An unreadable regular file may still contain registered plugins.
        Err(err) if custom_path.is_some() || path.is_file() => {
            Err(IoError::new(err.not_found_as(NotFound::File), file_span, path).into())
        }
        // Startup has already reported an error on the session's own registry
        Err(_) => Ok(PluginRegistryFile::default()),
    }
}

pub(crate) fn modify_plugin_file(
    engine_state: &EngineState,
    stack: &mut Stack,
    span: Span,
    custom_path: &Option<Spanned<String>>,
    operate: impl FnOnce(&mut PluginRegistryFile) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    let plugin_registry_file_path =
        get_plugin_registry_file_path(engine_state, stack, span, custom_path)?;

    let file_span = custom_path.as_ref().map(|p| p.span).unwrap_or(span);

    // Try to read the plugin file if it exists
    let mut contents = if fs::metadata(&plugin_registry_file_path).is_ok_and(|m| m.len() > 0) {
        PluginRegistryFile::read_from(
            File::open(&plugin_registry_file_path)
                .map_err(|err| IoError::new(err, file_span, plugin_registry_file_path.clone()))?,
            Some(file_span),
        )?
    } else {
        PluginRegistryFile::default()
    };

    // Do the operation
    operate(&mut contents)?;

    // Save the modified file on success
    // First, ensure the parent directory exists
    if let Some(parent_dir) = plugin_registry_file_path.parent() {
        fs::create_dir_all(parent_dir).map_err(|err| {
            IoError::new(
                err.not_found_as(NotFound::Directory),
                file_span,
                parent_dir.to_path_buf(),
            )
        })?;
    }

    // Now create the file
    contents.write_to(
        File::create(&plugin_registry_file_path)
            .map_err(|err| IoError::new(err, file_span, plugin_registry_file_path))?,
        Some(span),
    )?;

    Ok(())
}

pub(crate) fn canonicalize_possible_filename_arg(
    engine_state: &EngineState,
    stack: &Stack,
    arg: &str,
) -> PathBuf {
    // This results in the best possible chance of a match with the plugin item
    if let Ok(cwd) = engine_state.cwd(Some(stack)) {
        let path = nu_path::expand_path_with(arg, &cwd, true);
        // Try to canonicalize
        nu_path::locate_in_dirs(arg, &cwd, || get_plugin_dirs(engine_state, stack))
            // If we couldn't locate it, return the expanded path alone
            .unwrap_or(path)
    } else {
        arg.into()
    }
}

pub(crate) fn get_plugin_dirs(
    engine_state: &EngineState,
    stack: &Stack,
) -> impl Iterator<Item = String> {
    // Get the NU_PLUGIN_DIRS from the constant and/or env var
    let working_set = StateWorkingSet::new(engine_state);
    let dirs_from_const = working_set
        .find_variable(b"$NU_PLUGIN_DIRS")
        .and_then(|var_id| working_set.get_constant(var_id).ok())
        .cloned() // TODO: avoid this clone
        .into_iter()
        .flat_map(|value| value.into_list().ok())
        .flatten()
        .flat_map(|list_item| list_item.coerce_into_string().ok());

    let dirs_from_env = stack
        .get_env_var(engine_state, "NU_PLUGIN_DIRS")
        .cloned() // TODO: avoid this clone
        .into_iter()
        .flat_map(|value| value.into_list().ok())
        .flatten()
        .flat_map(|list_item| list_item.coerce_into_string().ok());

    dirs_from_const.chain(dirs_from_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_possible_filename_arg_finds_plugin_in_plugin_dirs() {
        let temp = tempfile::tempdir().expect("create temporary directory");
        let plugins_dir = temp.path().join("plugins");
        fs::create_dir(&plugins_dir).expect("create plugin directory");
        let plugin_path = plugins_dir.join("nu_plugin_foo");
        File::create(&plugin_path).expect("create plugin file");

        let engine_state = EngineState::new();
        let mut stack = Stack::new();
        stack.add_env_var(
            "PWD".into(),
            Value::test_string(temp.path().to_string_lossy()),
        );
        stack.add_env_var(
            "NU_PLUGIN_DIRS".into(),
            Value::test_list(vec![Value::test_string(plugins_dir.to_string_lossy())]),
        );

        assert_eq!(
            canonicalize_possible_filename_arg(&engine_state, &stack, "nu_plugin_foo"),
            nu_path::canonicalize_with(&plugin_path, temp.path())
                .expect("canonicalize plugin path")
        );
    }
}
