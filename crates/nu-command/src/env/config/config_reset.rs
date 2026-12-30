use nu_config::ConfigFileKind;
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::io::{IoError, NotFound};

#[derive(Clone)]
pub struct ConfigReset;

impl Command for ConfigReset {
    fn name(&self) -> &str {
        "config reset"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .switch("nu", "Reset only nu config, config.nu.", Some('n'))
            .switch("env", "Reset only env config, env.nu.", Some('e'))
            .switch("without-backup", "Do not make a backup.", Some('w'))
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
            .category(Category::Env)
    }

    fn description(&self) -> &str {
        "Reset nushell environment configurations to default, and saves old config files in the config location as oldconfig.nu and oldenv.nu."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Reset nushell configuration files.",
                example: "config reset",
                result: None,
            },
            Example {
                description: "Reset only `config.nu`, keeping `env.nu` untouched.",
                example: "config reset --nu",
                result: None,
            },
            Example {
                description: "Reset only `env.nu`, keeping `config.nu` untouched.",
                example: "config reset --env",
                result: None,
            },
            Example {
                description: "Reset the configuration files without making backups.",
                example: "config reset --without-backup",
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
        let only_nu = call.has_flag(engine_state, stack, "nu")?;
        let only_env = call.has_flag(engine_state, stack, "env")?;
        let no_backup = call.has_flag(engine_state, stack, "without-backup")?;
        let span = call.head;
        let config_path = &engine_state.config_dirs.config_home;
        // Both "only" switches together mean the same as neither: reset both files.
        let reset_nu = only_nu || !only_env;
        let reset_env = only_env || !only_nu;
        for (reset, kind, backup_prefix) in [
            (reset_nu, ConfigFileKind::Config, "oldconfig"),
            (reset_env, ConfigFileKind::Env, "oldenv"),
        ] {
            if !reset {
                continue;
            }
            let file_path = config_path.join(kind.path());
            if !no_backup {
                let backup_path = config_path.join(format!(
                    "{backup_prefix}-{}.nu",
                    jiff::ZonedDateTime::now().strftime("%F-%H-%M-%S"),
                ));
                std::fs::rename(&file_path, &backup_path).map_err(|err| {
                    ShellError::Io(IoError::new_with_additional_context(
                        err.not_found_as(NotFound::Directory),
                        span,
                        backup_path,
                        format!("{} could not be backed up", kind.path()),
                    ))
                })?;
            }
            std::fs::write(&file_path, format!("{}\n", kind.scaffold())).map_err(|err| {
                ShellError::Io(IoError::new_with_additional_context(
                    err.not_found_as(NotFound::Directory),
                    span,
                    file_path,
                    format!("{} could not be written to", kind.path()),
                ))
            })?;
        }
        Ok(PipelineData::empty())
    }
}
