use crate::{
    command,
    config_files::{self, setup_config},
};
use log::trace;
#[cfg(feature = "plugin")]
use nu_cli::read_plugin_file;
use nu_cli::{
    EvaluateCommandsOpts, end_if_stdout_is_closed, evaluate_commands, evaluate_file, evaluate_repl,
    evaluate_stdin_script,
};
use nu_config::ConfigFileKind;
use nu_engine::exit::kill_jobs_and_exit;
use nu_protocol::{
    IntoValue, PipelineData, ShellError, Span,
    engine::{EngineState, Stack},
    report_shell_error,
};
use nu_utils::perf;
use nu_utils::time::Instant;

/// Load startup config files for non-REPL invocations (`-c`, stdin scripts, and script files).
///
/// Interactive mode (`--interactive`) loads `env.nu`, `config.nu`, and autoload dirs, plus
/// `login.nu` when `--login` is also passed. When `load_login_config` is true (`-c` and stdin
/// scripts), `--login` alone also loads those files plus `login.nu`.
fn load_config(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    parsed_nu_cli_args: &command::NushellCliArgs,
    use_color: bool,
    load_login_config: bool,
) {
    // if the --no-config-file(-n) option is NOT passed, load the plugin file,
    // load the default env file or custom (depending on whether env was overridden),
    // and maybe a custom config file
    //
    // if the --no-config-file(-n) flag is passed, do not load plugin, env, or config files
    if parsed_nu_cli_args.no_config_file.is_none() {
        let start_time = Instant::now();
        let create_scaffold = !engine_state.config_dirs.config_home.exists();
        let loads_user_config = (load_login_config && parsed_nu_cli_args.login_shell.is_some())
            || parsed_nu_cli_args.interactive_shell.is_some();

        #[cfg(feature = "plugin")]
        read_plugin_file(
            engine_state,
            parsed_nu_cli_args.plugin_file.as_ref().map(|s| s.span),
        );

        perf!("read plugins", start_time, use_color);

        let start_time = Instant::now();
        nu_cli::eval_default_prompts(engine_state, stack);
        // Load user env.nu when explicitly overridden or when running in a config-loading mode.
        // Only explicit `--env-config` overrides stay strict; default env.nu errors are reported
        // and execution continues, matching the REPL, `login.nu`, and autoload scripts.
        let env_override = engine_state.config_dirs.env_file.is_override();
        if env_override || loads_user_config {
            config_files::read_config_file(
                engine_state,
                stack,
                ConfigFileKind::Env,
                create_scaffold,
                env_override,
                parsed_nu_cli_args.env_file.as_ref(),
            );
        } else {
            config_files::read_default_env_file(engine_state, stack)
        }

        perf!("read env.nu", start_time, use_color);

        let start_time = Instant::now();

        // Load user config.nu when explicitly overridden or when running in a config-loading mode.
        // Only explicit `--config` overrides stay strict; default config.nu errors are reported
        // and execution continues, matching the REPL, `login.nu`, and autoload scripts.
        let config_override = engine_state.config_dirs.config_file.is_override();
        if config_override || loads_user_config {
            config_files::read_config_file(
                engine_state,
                stack,
                ConfigFileKind::Config,
                create_scaffold,
                config_override,
                parsed_nu_cli_args.config_file.as_ref(),
            );
        }

        perf!("read config.nu", start_time, use_color);

        // If we are loading user config and `--login` was passed, read the login file.
        if loads_user_config && parsed_nu_cli_args.login_shell.is_some() {
            let start_time = Instant::now();
            config_files::read_loginshell_file(engine_state, stack, false);
            perf!("read login.nu", start_time, use_color);
        }

        // Autoload scripts are part of the login and interactive shell environment
        // just like they are in `nu --login --execute` and the interactive REPL.
        if loads_user_config {
            let start_time = Instant::now();
            config_files::read_vendor_autoload_files(engine_state, stack);
            perf!("read autoload dirs", start_time, use_color);
        }
    }
}

pub(crate) fn run_commands(
    engine_state: &mut EngineState,
    mut stack: Stack,
    parsed_cli: command::ParsedCli,
    use_color: bool,
    commands: &nu_protocol::Spanned<String>,
    input: PipelineData,
) {
    trace!("run_commands");

    let command::ParsedCli {
        nu: parsed_nu_cli_args,
        args_to_script,
        ..
    } = parsed_cli;

    load_config(
        engine_state,
        &mut stack,
        &parsed_nu_cli_args,
        use_color,
        true,
    );

    // Startup ends when the commands start running.
    engine_state.finish_startup();

    let start_time = Instant::now();
    let result = evaluate_commands(
        commands,
        engine_state,
        &mut stack,
        input,
        args_to_script,
        EvaluateCommandsOpts {
            table_mode: parsed_nu_cli_args.table_mode,
            error_style: parsed_nu_cli_args.error_style,
            no_newline: parsed_nu_cli_args.no_newline.is_some(),
        },
    );
    perf!("evaluate_commands", start_time, use_color);

    match result {
        Ok(()) => engine_state.wait_for_foreground(),
        Err(ShellError::Exit { code, .. }) => kill_jobs_and_exit(engine_state, code),
        Err(err) => {
            end_if_stdout_is_closed(engine_state, &err);
            report_shell_error(Some(&stack), engine_state, &err);
            engine_state.wait_for_foreground();
            kill_jobs_and_exit(engine_state, err.exit_code().unwrap_or(0));
        }
    }
}

/// Run a script that was read from stdin.
pub(crate) fn run_stdin_script(
    engine_state: &mut EngineState,
    mut stack: Stack,
    parsed_nu_cli_args: command::NushellCliArgs,
    use_color: bool,
    script: &[u8],
) {
    trace!("run_stdin_script");

    load_config(
        engine_state,
        &mut stack,
        &parsed_nu_cli_args,
        use_color,
        true,
    );
    run_script(
        engine_state,
        stack,
        parsed_nu_cli_args,
        use_color,
        |engine_state, stack| evaluate_stdin_script(script, engine_state, stack),
    );
}

pub(crate) fn run_file(
    engine_state: &mut EngineState,
    mut stack: Stack,
    parsed_cli: command::ParsedCli,
    use_color: bool,
    input: PipelineData,
) {
    trace!("run_file");

    let command::ParsedCli {
        nu: parsed_nu_cli_args,
        script_name,
        args_to_script,
    } = parsed_cli;

    // Capture the launch working directory before startup files run so a `cd` in
    // env.nu, config.nu, login.nu, or autoload scripts cannot redirect a relative script path.
    let initial_cwd = engine_state.cwd_as_string(Some(&stack)).ok();

    load_config(
        engine_state,
        &mut stack,
        &parsed_nu_cli_args,
        use_color,
        false,
    );

    let script_name = if std::path::Path::new(&script_name).is_relative()
        && let Some(initial_cwd) = initial_cwd
        && engine_state.cwd_as_string(Some(&stack)).ok().as_deref() != Some(initial_cwd.as_str())
        && let Ok(abs) = nu_path::absolute_with(&script_name, &initial_cwd)
        && let Ok(abs_str) = abs.into_os_string().into_string()
    {
        abs_str
    } else {
        script_name
    };

    run_script(
        engine_state,
        stack,
        parsed_nu_cli_args,
        use_color,
        |engine_state, stack| {
            evaluate_file(script_name, &args_to_script, engine_state, stack, input)
        },
    );
}

/// Apply the `--table-mode` and `--error-style` flags, which win over the config files.
fn apply_cli_config_overrides(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    args: &command::NushellCliArgs,
) {
    let mut config = engine_state.get_config().as_ref().clone();
    let mut changed = false;

    if let Some(ref t_mode) = args.table_mode
        && let Ok(s) = t_mode.coerce_str()
        && let Ok(mode) = s.parse()
    {
        config.table.mode = mode;
        changed = true;
    }

    if let Some(ref e_style) = args.error_style
        && let Ok(s) = e_style.coerce_str()
        && let Ok(style) = s.parse()
    {
        config.error_style = style;
        changed = true;
    }

    if changed {
        stack.add_env_var("config".into(), config.clone().into_value(Span::unknown()));
        engine_state.set_config(config);
    }
}

/// Evaluate a script with `evaluate`, and exit if it fails.
fn run_script(
    engine_state: &mut EngineState,
    mut stack: Stack,
    parsed_nu_cli_args: command::NushellCliArgs,
    use_color: bool,
    evaluate: impl FnOnce(&mut EngineState, &mut Stack) -> Result<(), ShellError>,
) {
    // Startup ends when the script starts running.
    engine_state.finish_startup();

    apply_cli_config_overrides(engine_state, &mut stack, &parsed_nu_cli_args);

    let start_time = Instant::now();
    let result = evaluate(engine_state, &mut stack);
    perf!("evaluate_file", start_time, use_color);

    match result {
        Ok(()) => engine_state.wait_for_foreground(),
        Err(ShellError::Exit { code, .. }) => kill_jobs_and_exit(engine_state, code),
        Err(err) => {
            end_if_stdout_is_closed(engine_state, &err);
            report_shell_error(Some(&stack), engine_state, &err);
            engine_state.wait_for_foreground();
            kill_jobs_and_exit(engine_state, err.exit_code().unwrap_or(0));
        }
    }
}

pub(crate) fn run_repl(
    engine_state: &mut EngineState,
    mut stack: Stack,
    parsed_nu_cli_args: command::NushellCliArgs,
) -> Result<(), miette::ErrReport> {
    trace!("run_repl");
    let start_time = nu_utils::time::Instant::now();

    // Create the history session id before the startup config is evaluated so
    // that `history session` reports the real id during initialization (#18321).
    if let Some(session_id) = reedline::Reedline::create_history_session_id() {
        engine_state.history_session_id = session_id.into();
    }

    if parsed_nu_cli_args.no_config_file.is_none() {
        setup_config(
            engine_state,
            &mut stack,
            parsed_nu_cli_args.login_shell.is_some(),
        );
    }

    // Reload use_color from config in case it's different from the default value
    let use_color = engine_state
        .get_config()
        .use_ansi_coloring
        .get(engine_state);
    perf!("setup_config", start_time, use_color);

    apply_cli_config_overrides(engine_state, &mut stack, &parsed_nu_cli_args);

    let start_time = Instant::now();
    let ret_val = evaluate_repl(
        engine_state,
        stack,
        parsed_nu_cli_args.execute,
        parsed_nu_cli_args.no_std_lib,
    );
    perf!("evaluate_repl", start_time, use_color);

    ret_val
}

#[cfg(feature = "lsp")]
pub(crate) fn run_lsp(
    mut engine_state: EngineState,
    parsed_nu_cli_args: command::NushellCliArgs,
    use_color: bool,
    start_time: nu_utils::time::Instant,
) -> Result<(), miette::ErrReport> {
    if parsed_nu_cli_args.no_config_file.is_none() {
        let mut stack = config_files::server_startup_stack();
        config_files::setup_config(&mut engine_state, &mut stack, false);
        // The server discards this stack and evaluates on new ones.
        engine_state.clear_runtime_overlays();
    }

    engine_state.finish_startup();
    perf!("lsp starting", start_time, use_color);
    nu_lsp::LanguageServer::initialize_stdio_connection(engine_state)?.serve_requests()
}
