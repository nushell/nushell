use crate::util::{get_plugin_dirs, modify_plugin_file};
use nu_engine::command_prelude::*;
use nu_plugin_engine::{GetPlugin, PersistentPlugin};
use nu_protocol::{
    PluginGcConfig, PluginIdentity, PluginRegistryItem, RegisteredPlugin,
    shell_error::generic::GenericError, shell_error::io::IoError,
};
use std::{
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct PluginAdd;

impl Command for PluginAdd {
    fn name(&self) -> &str {
        "plugin add"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_type(Type::Nothing, Type::Nothing)
            // This matches the option to `nu`
            .named(
                "plugin-config",
                SyntaxShape::Filepath,
                "Use a plugin registry file other than the one set in `$nu.plugin-path`.",
                None,
            )
            .named(
                "shell",
                SyntaxShape::Filepath,
                "Use an additional shell program (cmd, sh, python, etc.) to run the plugin.",
                Some('s'),
            )
            .required(
                "filename",
                SyntaxShape::String,
                "Path to the executable for the plugin.",
            )
            .category(Category::Plugin)
    }

    fn description(&self) -> &str {
        "Add a plugin to the plugin registry file."
    }

    fn extra_description(&self) -> &str {
        "
This does not load the plugin commands into the scope - see `plugin use` for
that.

Instead, it runs the plugin to get its command signatures, and then edits the
plugin registry file (by default, `$nu.plugin-path`). The changes will be
apparent the next time `nu` is next launched with that plugin registry file.
"
        .trim()
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["load", "register", "signature"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "plugin add nu_plugin_inc",
                description: "Run the `nu_plugin_inc` plugin from the current directory or $env.NU_PLUGIN_DIRS and install its signatures.",
                result: None,
            },
            Example {
                example: "plugin add --plugin-config polars.msgpackz nu_plugin_polars",
                description: "Run the `nu_plugin_polars` plugin from the current directory or $env.NU_PLUGIN_DIRS, and install its signatures to the \"polars.msgpackz\" plugin registry file.",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let filename: Spanned<String> = call.req(engine_state, stack, 0)?;
        let shell: Option<Spanned<String>> = call.get_flag(engine_state, stack, "shell")?;
        let cwd = engine_state.cwd(Some(stack))?;

        // Check the current directory, or fall back to NU_PLUGIN_DIRS
        let filename_expanded = nu_path::locate_in_dirs(&filename.item, &cwd, || {
            get_plugin_dirs(engine_state, stack)
        })
        .map_err(|err| {
            IoError::new(
                err.not_found_as(NotFound::File),
                filename.span,
                PathBuf::from(filename.item),
            )
        })?;

        let shell_expanded = shell
            .as_ref()
            .map(|s| {
                expand_shell(&s.item, cwd.as_ref()).map_err(|err| IoError::new(err, s.span, None))
            })
            .transpose()?;

        // Parse the plugin filename so it can be used to spawn the plugin
        let identity = PluginIdentity::new(filename_expanded, shell_expanded).map_err(|_| {
            ShellError::Generic(GenericError::new(
                "Plugin filename is invalid",
                "plugin executable files must start with `nu_plugin_`",
                filename.span,
            ))
        })?;

        let custom_path = call.get_flag(engine_state, stack, "plugin-config")?;

        // Start the plugin manually, to get the freshest signatures and to not affect engine
        // state. Provide a GC config that will stop it ASAP
        let plugin = Arc::new(PersistentPlugin::new(
            identity,
            PluginGcConfig {
                enabled: true,
                stop_after: 0,
            },
        ));
        let interface = plugin.clone().get_plugin(Some((engine_state, stack)))?;
        let metadata = interface.get_metadata()?;
        let commands = interface.get_signature()?;

        modify_plugin_file(engine_state, stack, call.head, &custom_path, |contents| {
            // Update the file with the received metadata and signatures
            let item = PluginRegistryItem::new(plugin.identity(), metadata, commands);
            contents.upsert_plugin(item);
            Ok(())
        })?;

        Ok(Value::nothing(call.head).into_pipeline_data())
    }
}

/// Expand the `--shell` program into the path stored in the plugin registry.
///
/// A bare program name (e.g. `python`) is left as-is so that `std::process::Command`
/// resolves it through `PATH`. Any other path is made absolute relative to `cwd`.
fn expand_shell(item: &str, cwd: &Path) -> io::Result<PathBuf> {
    // Nu expansion can drop a final dot and `Path::components()` ignores trailing
    // separators, so only trust the original string when deciding on PATH lookup.
    let expanded = nu_path::expand_to_real_path(item);
    let mut components = expanded.components();
    let is_bare_program = !item.chars().any(std::path::is_separator)
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if is_bare_program {
        Ok(expanded)
    } else {
        nu_path::absolute_with(item, cwd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_shell_program_name_is_kept_for_path_lookup() {
        let cwd = std::env::temp_dir();
        assert_eq!(
            expand_shell("python", &cwd).unwrap(),
            PathBuf::from("python")
        );
    }

    #[test]
    fn relative_shell_path_is_made_absolute() {
        let cwd = std::env::temp_dir();
        assert_eq!(expand_shell("./bin/sh", &cwd).unwrap(), cwd.join("bin/sh"));
    }

    #[test]
    fn explicit_shell_paths_are_not_looked_up_in_path() {
        let cwd = std::env::temp_dir();
        for input in ["./python", "python/.", "python/"] {
            let resolved = expand_shell(input, &cwd).unwrap();
            assert!(resolved.is_absolute(), "{input} should be made absolute");
            assert!(resolved.starts_with(&cwd), "{input} should be under cwd");
            assert_ne!(
                resolved,
                PathBuf::from("python"),
                "{input} should not stay a bare program name"
            );
        }
    }

    #[test]
    fn absolute_shell_path_is_kept_absolute() {
        let cwd = std::env::temp_dir();
        let absolute = cwd.join("bin/python");
        assert_eq!(
            expand_shell(absolute.to_str().unwrap(), &cwd).unwrap(),
            absolute
        );
    }
}
