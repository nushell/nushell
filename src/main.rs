mod command;
mod command_context;
mod config_files;
mod experimental_options;
mod ide;
#[cfg(target_os = "linux")]
mod locale;
mod logger;
mod run;
mod signals;
#[cfg(unix)]
mod terminal;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "lsp")]
use crate::run::run_lsp;
use crate::{
    command::{ParsedCli, RunMode, parse_cli_args_from_env},
    logger::{configure, logger},
};
use log::{Level, trace};
use miette::Result;
use nu_cli::gather_parent_env_vars;
use nu_cmd_base::prompt::FORMERLY_SEEDED_PROMPT_VARIABLES;
use nu_config::{CliOverrides, ConfigError, ConfigWarning, SystemEnv, resolve_paths};
use nu_engine::{
    convert_env_values,
    exit::{kill_all_jobs, kill_jobs_and_exit},
};
#[cfg(feature = "plugin")]
use nu_path::absolute_with;
use nu_protocol::{
    ByteStream, Config, IntoValue, PipelineData, ShellError, Span, Spanned, Type, Value,
    engine::{EngineState, Stack},
    record, report_shell_error,
};
use nu_std::load_standard_library;
use nu_utils::perf;
use run::{run_commands, run_file, run_repl, run_stdin_script};
use signals::ctrlc_protection;
use std::{
    borrow::Cow,
    io::{Read, Write},
    path::PathBuf,
    str::FromStr,
    sync::Arc,
};

/// Get the directory where the Nushell executable is located.
fn current_exe_directory() -> PathBuf {
    let mut path = std::env::current_exe().expect("current_exe() should succeed");
    path.pop();
    path
}

/// Resolve the initial working directory from OS `current_dir` and `PWD`, stripping any
/// non-root trailing slashes so `EngineState::cwd` invariants hold on startup.
fn resolve_current_dir(
    cwd: std::io::Result<PathBuf>,
    pwd: std::result::Result<String, std::env::VarError>,
) -> PathBuf {
    let dir = match (cwd, pwd) {
        // If current_dir and PWD are the same then use PWD
        // so the path isn't unnecessarily canonicalized on Unix systems.
        (Ok(cwd), Ok(pwd)) => {
            if matches!(same_file::is_same_file(&cwd, &pwd), Ok(true)) {
                pwd.into()
            } else {
                cwd
            }
        }
        // Otherwise prefer current_dir in case it has diverged from PWD
        (Ok(cwd), _) => cwd,
        (_, Ok(pwd)) => pwd.into(),
        _ => {
            if let Some(home) = nu_path::home_dir() {
                home.into_std_path_buf()
            } else {
                current_exe_directory()
            }
        }
    };
    nu_path::strip_trailing_slash(&dir).into_owned()
}

/// Get the current working directory from the environment.
fn current_dir_from_environment() -> PathBuf {
    resolve_current_dir(std::env::current_dir(), std::env::var("PWD"))
}

/// Mirror of miette's private `Panic` diagnostic so we keep the
/// `RUST_BACKTRACE=1` help text and backtrace rendering when reporting a panic.
#[derive(Debug)]
struct Panic(String);

impl std::fmt::Display for Panic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backtrace = std::backtrace::Backtrace::capture();
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            write!(f, "{}\n{backtrace}", self.0)
        } else {
            write!(f, "{}", self.0)
        }
    }
}

impl std::error::Error for Panic {}

impl miette::Diagnostic for Panic {
    fn help<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        Some(Box::new(
            "set the `RUST_BACKTRACE=1` environment variable to display a backtrace.",
        ))
    }
}

fn main() -> Result<()> {
    // `$nu.startup-time` runs from here to the moment the shell is ready: the first prompt in the
    // REPL, the start of evaluation for `-c` and script runs, or the start of serving for the
    // `--lsp`, `--mcp` and `--dap` servers. It starts inside the shell, as bash's and zsh's timers
    // do, rather than at process creation: the process keeps its creation time and CPU time across
    // `exec`, so after `exec nu` those would also count the program that ran before.
    let entire_start_time = nu_utils::time::Instant::now();
    let mut start_time = entire_start_time;
    // Replicated from `miette::set_panic_hook`, but writes via `writeln!(io::stderr(), …)`
    // instead of `eprintln!`. `eprintln!`/`println!` panic on a broken stderr/stdout
    // (parent terminal/pty closed), so when our parent (Codex, Ghostty, an MCP host, …)
    // exits and closes our pipes, the original hook re-panics from inside the panic
    // handler — and Rust escalates the double-panic to `abort()`, producing a crash
    // report for what should be a clean shutdown.
    std::panic::set_hook(Box::new(|info| {
        // Completion sources are isolated and convert their panics into ShellErrors. The hook
        // runs before catch_unwind, so do not print a second, misleading prompt-level panic.
        if nu_cli::completion_source_is_active() {
            return;
        }
        use miette::Context;

        // Best-effort terminal restore; never panic from inside the hook.
        let _ = crossterm::terminal::disable_raw_mode();

        let mut message = "Something went wrong".to_string();
        let payload = info.payload();
        if let Some(msg) = payload.downcast_ref::<&str>() {
            message = (*msg).to_string();
        } else if let Some(msg) = payload.downcast_ref::<String>() {
            message.clone_from(msg);
        }

        let mut report: miette::Result<()> = Err(Panic(message).into());
        if let Some(loc) = info.location() {
            report = report
                .with_context(|| format!("at {}:{}:{}", loc.file(), loc.line(), loc.column()));
        }
        if let Err(err) = report.with_context(|| "Main thread panicked.".to_string()) {
            let mut err = format!("{err:?}");
            if err.ends_with('\n') {
                err.pop();
            }
            let _ = writeln!(std::io::stderr(), "Error: {err}");
        }
    }));

    let mut engine_state = EngineState::new();
    engine_state.set_startup_start(entire_start_time);

    // Parse commandline args very early and load experimental options to allow loading different
    // commands based on experimental options.
    let parsed = parse_cli_args_from_env().unwrap_or_else(|err| {
        report_shell_error(None, &engine_state, &err.into());
        std::process::exit(1)
    });
    let mut run_mode = parsed.run_mode();
    // Read this before Nu starts to handle Ctrl+C, so that Ctrl+C can end a wait for the input.
    if run_mode.is_repl() && parsed.nu.runs_stdin() {
        let mut script = Vec::new();
        if let Err(err) = std::io::stdin().read_to_end(&mut script) {
            let err = nu_protocol::shell_error::io::IoError::new_internal(
                err,
                "Could not read the script from stdin",
            );
            report_shell_error(None, &engine_state, &err.into());
            std::process::exit(1)
        }
        run_mode = RunMode::StdinScript(script);
    }
    let is_repl = run_mode.is_repl();
    let parsed_nu_cli_args = parsed.nu;
    let script_name = parsed.script_name;
    let args_to_script = parsed.args_to_script;

    // A login shell loads the config for a script from stdin, so it keeps the options too, like `-c`.
    let has_script = !script_name.is_empty()
        || (matches!(run_mode, RunMode::StdinScript(_))
            && parsed_nu_cli_args.login_shell.is_none());
    experimental_options::load(&engine_state, &parsed_nu_cli_args, has_script);

    let mut engine_state = command_context::add_command_context(engine_state);
    // Logged once the logger exists, below.
    let engine_setup_elapsed = start_time.elapsed();

    // Provide `version` with data of this nu binary
    let version = env!("CARGO_PKG_VERSION")
        .parse()
        .expect("cargo sets valid version");
    nu_cmd_lang::VERSION.set(version).expect("VERSION is unset");

    let cargo_features = env!("NU_FEATURES").split(",").map(Cow::Borrowed).collect();
    nu_cmd_lang::VERSION_NU_FEATURES
        .set(cargo_features)
        .expect("VERSION_NU_FEATURES is unset");

    // Get the current working directory from the environment.
    let init_cwd = current_dir_from_environment();

    if !parsed_nu_cli_args.is_mcp() {
        ctrlc_protection(&mut engine_state, is_repl);
    }

    #[cfg(all(feature = "rustls-tls", feature = "network"))]
    nu_command::tls::CRYPTO_PROVIDER.default();

    // ── Resolve all config paths ──────────────────────────────────────────
    // Path ownership (read this before changing startup):
    //   1. CliOverrides::from_path_strings — only place that absolute-izes CLI paths
    //   2. resolve_paths — only place that reads XDG/env/platform dirs
    //   3. engine_state.config_dirs — single source of truth for the rest of the process
    // Do not call free path helpers (env / dirs) after this block.
    let cli_overrides = CliOverrides::from_path_strings(
        parsed_nu_cli_args
            .config_home
            .as_ref()
            .map(|s| s.item.as_str()),
        parsed_nu_cli_args
            .config_file
            .as_ref()
            .map(|s| s.item.as_str()),
        parsed_nu_cli_args
            .env_file
            .as_ref()
            .map(|s| s.item.as_str()),
        #[cfg(feature = "plugin")]
        parsed_nu_cli_args
            .plugin_file
            .as_ref()
            .map(|s| s.item.as_str()),
        &init_cwd,
    );

    let (config_dirs, warnings) = match resolve_paths(&SystemEnv, &cli_overrides) {
        Ok(result) => result,
        Err(ConfigError::ConfigDirNotFound) => {
            report_shell_error(
                None,
                &engine_state,
                &ShellError::ConfigDirNotFound {
                    span: Span::unknown(),
                },
            );
            // Minimal fallback so the engine can still start
            (nu_config::NushellConfigDirs::empty(), vec![])
        }
    };

    // Emit non-fatal warnings via their Display impl (single message source).
    for w in &warnings {
        match w {
            ConfigWarning::XdgConfigIgnored { xdg, resolved } => {
                // Keep the structured shell error so existing tests/matchers work.
                let err = ShellError::InvalidXdgConfig {
                    xdg: xdg.clone(),
                    default: resolved.display().to_string(),
                };
                report_shell_error(None, &engine_state, &err);
            }
            ConfigWarning::OldConfigDirHasFiles { .. } | ConfigWarning::DotConfigIgnored { .. } => {
                // Commands and scripts leave the config directory alone unless `--login` or
                // `--interactive` loads it (except `plugin add` and `history import`). Every other
                // mode can put files there, and then the warning never comes back.
                let is_command_or_script = matches!(
                    run_mode,
                    RunMode::Commands(_) | RunMode::Script | RunMode::StdinScript(_)
                );
                let loads_user_config = parsed_nu_cli_args.login_shell.is_some()
                    || parsed_nu_cli_args.interactive_shell.is_some();
                if is_repl
                    || (parsed_nu_cli_args.no_config_file.is_none()
                        && (!is_command_or_script || loads_user_config))
                {
                    eprintln!("{w}");
                }
            }
        }
    }

    engine_state.config_dirs = config_dirs;
    // Do NOT set `engine_state.plugin_path` here.
    //
    // `plugin_path` is only set when the plugin registry is actually loaded
    // (`read_plugin_file` / `add_plugin_file`), which is skipped under
    // `--no-config-file` (`-n`). Leaving it `None` in that case preserves the
    // existing `plugin use` error ("Plugin registry file not set") and matches
    // pre-`nu-config` behavior.
    //
    // `$nu.plugin-path` still reports the resolved default via
    // `config_dirs.plugin_file` when `plugin_path` is unset (see `create_nu_constant`).

    // Begin: Default NU_LIB_DIRS, NU_PLUGIN_DIRS
    let default_nushell_completions_path = engine_state.config_dirs.data_home.join("completions");
    let mut default_nu_lib_dirs_path = engine_state.config_dirs.config_home.clone();
    default_nu_lib_dirs_path.push("scripts");

    // Parse include paths from -I flag
    let include_paths = &parsed_nu_cli_args.include_path;

    let mut default_nu_plugin_dirs_path = engine_state.config_dirs.config_home.clone();
    default_nu_plugin_dirs_path.push("plugins");
    engine_state.add_env_var("NU_PLUGIN_DIRS".to_string(), Value::test_list(vec![]));
    let mut working_set = nu_protocol::engine::StateWorkingSet::new(&engine_state);
    // No source span — this is a built-in variable defined at startup
    let var_id = working_set.add_variable(
        b"$NU_PLUGIN_DIRS".into(),
        Span::unknown(),
        Type::List(Box::new(Type::String)),
        false,
    );
    working_set.set_variable_const_val(
        var_id,
        Value::test_list(vec![
            Value::test_string(default_nu_plugin_dirs_path.to_string_lossy()),
            Value::test_string(current_exe_directory().to_string_lossy()),
        ]),
    );
    engine_state.merge_delta(working_set.render())?;
    // End: Default NU_LIB_DIRS, NU_PLUGIN_DIRS

    // This is the real secret sauce to having an in-memory sqlite db. You must
    // start a connection to the memory database in main so it will exist for the
    // lifetime of the program. If it's created with how MEMORY_DB is defined
    // you'll be able to access this open connection from anywhere in the program
    // by using the identical connection string.
    //
    // Initialize the process-wide shared in-memory SQLite connection. The static
    // connection is the lifetime anchor for `mode=memory&cache=shared` and is the
    // only connection used by `stor` / memdb `query db` (serialized via a mutex).
    #[cfg(feature = "sqlite")]
    nu_command::init_shared_memory_db()?;

    engine_state.is_lsp = parsed_nu_cli_args.is_lsp();
    // Here, not in the `--dap` and `--mcp` branches at the end: `generate_nu_constant()`
    // below bakes `$nu.is-dap` and `$nu.is-mcp`, and those branches' startup files must see them.
    engine_state.is_dap = parsed_nu_cli_args.is_dap();
    engine_state.is_mcp = parsed_nu_cli_args.is_mcp();
    engine_state.is_interactive = parsed_nu_cli_args.interactive_shell.is_some() || is_repl;
    engine_state.is_repl = is_repl;

    engine_state.is_login = parsed_nu_cli_args.login_shell.is_some();
    engine_state.history_enabled = parsed_nu_cli_args.no_history.is_none();

    let use_color = engine_state
        .get_config()
        .use_ansi_coloring
        .get(&engine_state);

    // Set up logger
    start_time = nu_utils::time::Instant::now();
    let level_opt = parsed_nu_cli_args
        .log_level
        .as_ref()
        .map(|level| level.item.clone());
    let target_opt = parsed_nu_cli_args
        .log_target
        .as_ref()
        .map(|target| target.item.clone());
    let file_opt = parsed_nu_cli_args.log_file.as_ref().map(|f| f.item.clone());

    // Preliminary validation of combinations that should fail regardless of
    // whether a log level is provided.
    if file_opt.is_some() && target_opt.as_deref() != Some("file") {
        eprintln!("ERROR: --log-file requires --log-target file");
        std::process::exit(1);
    }

    if target_opt.as_deref() == Some("file") && file_opt.is_none() {
        eprintln!("ERROR: --log-target file requires --log-file");
        std::process::exit(1);
    }

    // Enforce that when logging to a file with a custom path, the user must also specify a log level.
    if target_opt.as_deref() == Some("file") && file_opt.is_some() && level_opt.is_none() {
        eprintln!("ERROR: --log-target file with --log-file requires --log-level");
        std::process::exit(1);
    }

    if let Some(level) = level_opt {
        let level = if level == "perf" || Level::from_str(&level).is_ok() {
            level
        } else {
            eprintln!(
                "ERROR: log library did not recognize log level '{level}', using default 'info'"
            );
            "info".to_string()
        };
        let target = target_opt.unwrap_or_else(|| "stderr".to_string());

        let make_filters = |filters: Option<&[Spanned<String>]>| {
            filters.map(|filters| {
                filters
                    .iter()
                    .map(|filter| filter.item.clone())
                    .collect::<Vec<String>>()
            })
        };
        let filters = logger::Filters {
            include: make_filters(parsed_nu_cli_args.log_include.as_deref()),
            exclude: make_filters(parsed_nu_cli_args.log_exclude.as_deref()),
        };

        // logger now expects the closure to return a `Result` so that we can surface configuration errors such as missing `--log-file` when the target is `file`.
        logger(|builder| configure(&level, &target, file_opt.as_deref(), filters, builder))?;
        // info!("start logging {}:{}:{}", file!(), line!(), column!());
        perf!("start logging", start_time, use_color);
        // Phases that ran before the logger existed.
        perf!(
            "create engine state, parse args, register commands",
            elapsed: engine_setup_elapsed,
            use_color
        );
    }

    // Config paths are now resolved by `resolve_paths()` above.
    // The old `set_config_path()` calls are no longer needed because
    // `NushellConfigDirs` is stored directly in `engine_state.config_dirs`.

    #[cfg(unix)]
    {
        start_time = nu_utils::time::Instant::now();
        terminal::acquire(engine_state.is_interactive);
        // At the prompt, a signal that ends Nu does so right away.
        if !is_repl && !parsed_nu_cli_args.is_mcp() {
            signals::run_finally_before_ending(&engine_state);
        }
        perf!("acquire_terminal", start_time, use_color);
    }

    start_time = nu_utils::time::Instant::now();
    // No source span — default config is synthesized at startup
    engine_state.add_env_var(
        "config".into(),
        Config::default().into_value(Span::unknown()),
    );
    perf!("$env.config setup", start_time, use_color);

    engine_state.add_env_var(
        "ENV_CONVERSIONS".to_string(),
        Value::record(record! {}, Span::unknown()),
    );

    start_time = nu_utils::time::Instant::now();
    // First, set up env vars as strings only
    gather_parent_env_vars(&mut engine_state, init_cwd.as_ref());
    #[cfg(target_os = "linux")]
    if engine_state.is_login {
        // A later line of the file replaces an earlier one.
        for (name, value) in locale::system_locale() {
            engine_state.add_env_var(name.to_string(), Value::string(value, Span::unknown()));
        }
    }
    perf!("gather env vars", start_time, use_color);

    let mut stack = Stack::new();
    start_time = nu_utils::time::Instant::now();
    let config = engine_state.get_config();
    let use_color = config.use_ansi_coloring.get(&engine_state);
    // Translate environment variables from Strings to Values
    if let Err(e) = convert_env_values(&mut engine_state, &mut stack) {
        report_shell_error(None, &engine_state, &e);
    }
    perf!("Convert path to list", start_time, use_color);

    // Set up NU_LIB_DIRS: constant = defaults + env + -I, env = env + -I
    start_time = nu_utils::time::Instant::now();
    {
        /// Parse a string into a list of paths, splitting on the given separators.
        fn parse_path_list(value: &str, separators: &[char]) -> Vec<String> {
            value
                .split(|c| separators.contains(&c))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        }

        // Get user-set paths from NU_LIB_DIRS env var (after conversion to Values)
        let mut user_lib_dirs: Vec<String> =
            if let Some(val) = engine_state.get_env_var("NU_LIB_DIRS") {
                match val {
                    Value::List { vals, .. } => vals
                        .iter()
                        .filter_map(|v| v.as_str().ok())
                        .map(|s| s.to_string())
                        .collect(),
                    Value::String { val, .. } => {
                        // Split on platform-specific path separators
                        parse_path_list(val, if cfg!(windows) { &[';'] } else { &[':'] })
                    }
                    _ => vec![],
                }
            } else {
                vec![]
            };

        // Append paths from -I flag, which can contain multiple paths separated by :, ;, or \x1e for backwards compatibility
        if let Some(spanned) = include_paths {
            let paths = parse_path_list(&spanned.item, &[':', ';', '\x1e']);
            user_lib_dirs.extend(paths);
        }

        // Combine default paths with user-set paths
        let default_paths = vec![
            default_nu_lib_dirs_path.to_string_lossy().to_string(),
            default_nushell_completions_path
                .to_string_lossy()
                .to_string(),
        ];
        let all_lib_dirs: Vec<String> = user_lib_dirs.into_iter().chain(default_paths).collect();

        // Convert to Value list for setting env vars and constants
        // No source span — these are startup-computed library directory paths
        let all_lib_dir_values: Vec<Value> = all_lib_dirs
            .iter()
            .map(|s| Value::string(s.clone(), Span::unknown()))
            .collect();

        // Set $env.NU_LIB_DIRS to the full list (defaults + user-set)
        // No source span — startup env var setup
        engine_state.add_env_var(
            "NU_LIB_DIRS".to_string(),
            Value::list(all_lib_dir_values.clone(), Span::unknown()),
        );

        // Set $NU_LIB_DIRS as a constant with the same full list
        let mut working_set = nu_protocol::engine::StateWorkingSet::new(&engine_state);
        // No source span — built-in constant defined at startup
        let var_id = working_set.add_variable(
            b"$NU_LIB_DIRS".into(),
            Span::unknown(),
            Type::List(Box::new(Type::String)),
            false, // is_mutable
        );
        working_set
            .set_variable_const_val(var_id, Value::list(all_lib_dir_values, Span::unknown()));
        engine_state.merge_delta(working_set.render())?;
    }
    perf!("$env.NU_LIB_DIRS/$NU_LIB_DIRS setup", start_time, use_color);

    // No source span — startup constant
    engine_state.add_env_var(
        "NU_VERSION".to_string(),
        Value::string(env!("CARGO_PKG_VERSION"), Span::unknown()),
    );

    if parsed_nu_cli_args.no_std_lib.is_none() {
        start_time = nu_utils::time::Instant::now();
        load_standard_library(&mut engine_state)?;
        perf!("load standard library", start_time, use_color);
    }

    start_time = nu_utils::time::Instant::now();
    // Set up the $nu constant before the IDE commands and the config files, which both read it
    engine_state.generate_nu_constant();
    perf!("create_nu_constant", start_time, use_color);

    // IDE commands
    if let Some(ide_goto_def) = parsed_nu_cli_args.ide_goto_def {
        ide::goto_def(&mut engine_state, &script_name, &ide_goto_def);

        return Ok(());
    } else if let Some(ide_hover) = parsed_nu_cli_args.ide_hover {
        ide::hover(&mut engine_state, &script_name, &ide_hover);

        return Ok(());
    } else if let Some(ide_complete) = parsed_nu_cli_args.ide_complete {
        let cwd = std::env::current_dir().expect("Could not get current working directory.");
        engine_state.add_env_var("PWD".into(), Value::test_string(cwd.to_string_lossy()));

        ide::complete(Arc::new(engine_state), &script_name, &ide_complete);

        return Ok(());
    } else if let Some(max_errors) = parsed_nu_cli_args.ide_check {
        ide::check(&mut engine_state, &script_name, &max_errors)?;

        return Ok(());
    } else if parsed_nu_cli_args.ide_ast.is_some() {
        ide::ast(&mut engine_state, &script_name);

        return Ok(());
    }

    start_time = nu_utils::time::Instant::now();
    let input = if let Some(redirect_stdin) = &parsed_nu_cli_args.redirect_stdin {
        trace!("redirecting stdin");
        PipelineData::byte_stream(ByteStream::stdin(redirect_stdin.span)?, None)
    } else {
        trace!("not redirecting stdin");
        PipelineData::empty()
    };
    perf!("redirect stdin", start_time, use_color);

    #[cfg(feature = "plugin")]
    if let Some(plugins) = &parsed_nu_cli_args.plugins {
        use nu_plugin_engine::{GetPlugin, PluginDeclaration};
        use nu_protocol::{ErrSpan, PluginIdentity, RegisteredPlugin, engine::StateWorkingSet};

        // Load any plugins specified with --plugins
        start_time = nu_utils::time::Instant::now();

        let mut working_set = StateWorkingSet::new(&engine_state);
        for plugin_filename in plugins {
            // Make sure the plugin filenames are absolute
            let filename = absolute_with(&plugin_filename.item, &init_cwd)
                .map_err(|err| {
                    nu_protocol::shell_error::io::IoError::new_internal_with_path(
                        err,
                        "Could not resolve plugin path",
                        PathBuf::from(&plugin_filename.item),
                    )
                })
                .map_err(ShellError::from)?;

            let identity = PluginIdentity::new(&filename, None)
                .err_span(plugin_filename.span)
                .map_err(ShellError::from)?;

            // Create the plugin and add it to the working set
            let plugin = nu_plugin_engine::add_plugin_to_working_set(&mut working_set, &identity)?;

            // Spawn the plugin to get the metadata and signatures
            let interface = plugin.clone().get_plugin(None)?;

            // Set its metadata
            plugin.set_metadata(Some(interface.get_metadata()?));

            // Add the commands from the signature to the working set
            for signature in interface.get_signature()? {
                let decl = PluginDeclaration::new(plugin.clone(), signature);
                working_set.add_decl(Box::new(decl));
            }
        }
        engine_state.merge_delta(working_set.render())?;

        perf!("load plugins specified in --plugins", start_time, use_color)
    }

    match run_mode {
        #[cfg(feature = "mcp")]
        RunMode::Mcp => {
            start_time = nu_utils::time::Instant::now();
            // Preserve the converted environment before MCP creates fresh configuration and
            // evaluation stacks, including when configuration files are disabled.
            if let Err(err) = engine_state.merge_env(&mut stack) {
                report_shell_error(Some(&stack), &engine_state, &err);
            }
            let mcp_transport_kind = parsed_nu_cli_args
                .mcp_transport
                .as_ref()
                .map(|value| value.item.as_str());
            let is_stdio_transport = !matches!(mcp_transport_kind, Some("http"));

            if parsed_nu_cli_args.no_config_file.is_none() {
                let mut stack = if is_stdio_transport {
                    config_files::server_startup_stack()
                } else {
                    nu_protocol::engine::Stack::new()
                };
                config_files::setup_config(
                    &mut engine_state,
                    &mut stack,
                    parsed_nu_cli_args.login_shell.is_some(),
                );
                // The server discards this stack and evaluates on new ones.
                engine_state.clear_runtime_overlays();
            }
            let transport = match mcp_transport_kind {
                Some("http") => nu_mcp::McpTransport::http(
                    parsed_nu_cli_args.mcp_host.clone(),
                    parsed_nu_cli_args.mcp_port,
                )
                .with_allowed_hosts(
                    parsed_nu_cli_args
                        .mcp_allowed_hosts
                        .map(|hosts| hosts.into_iter().map(|s| s.item).collect()),
                )
                .with_allowed_origins(
                    parsed_nu_cli_args
                        .mcp_allowed_origins
                        .map(|origins| origins.into_iter().map(|s| s.item).collect()),
                ),
                _ => nu_mcp::McpTransport::Stdio,
            };
            engine_state.finish_startup();
            perf!("mcp started", start_time, use_color);
            nu_mcp::initialize_mcp_server(engine_state, transport)?;
            Ok(())
        }

        #[cfg(feature = "lsp")]
        RunMode::Lsp => {
            start_time = nu_utils::time::Instant::now();
            // The language server reads configuration on a fresh stack.
            if let Err(err) = engine_state.merge_env(&mut stack) {
                report_shell_error(Some(&stack), &engine_state, &err);
            }
            run_lsp(engine_state, parsed_nu_cli_args, use_color, start_time)
        }

        // `nu --dap`: hand the fully built engine to the Debug Adapter Protocol
        // server. It owns process stdio from here (the DAP wire is stdout), and
        // clones this engine for each debug run, so nothing else in `main`
        // applies — return as soon as the DAP client disconnects.
        #[cfg(feature = "dap")]
        RunMode::Dap => {
            start_time = nu_utils::time::Instant::now();
            // Configuration loading and debug runs both start with fresh stacks.
            if let Err(err) = engine_state.merge_env(&mut stack) {
                report_shell_error(Some(&stack), &engine_state, &err);
            }

            // Debugged scripts should see the same shell the user has: aliases and
            // custom commands from config.nu, `$env` from env.nu, and `$env.config`
            // — which also drives how the adapter renders values in the variables
            // pane.
            if parsed_nu_cli_args.no_config_file.is_none() {
                let mut config_stack = config_files::server_startup_stack();
                config_files::setup_config(
                    &mut engine_state,
                    &mut config_stack,
                    parsed_nu_cli_args.login_shell.is_some(),
                );
                // Each debug run starts from a fresh `Stack`, so whatever the
                // startup files left on this one has to be folded into the engine
                // or the debuggee would never see it.
                if let Err(err) = engine_state.merge_env(&mut config_stack) {
                    report_shell_error(Some(&config_stack), &engine_state, &err);
                }
                // This has to follow `merge_env`, which records the stack's overlays again.
                engine_state.clear_runtime_overlays();
            }
            perf!("dap setup_config", start_time, use_color);

            engine_state.finish_startup();
            nu_dap::run_stdio(engine_state);
            Ok(())
        }

        RunMode::Repl => {
            // Environment variables that apply only when in REPL
            //
            // No `PROMPT_*` variable is seeded here any more. Seeding one would pin
            // every session to the variable, which still wins over the config key.
            // The ones that used to be overwritten here are hidden instead: a
            // parent nushell exports its string indicators, so without this a
            // nested session would take the parent's over its own config. The
            // other transient variables were always inherited and still are.
            for name in FORMERLY_SEEDED_PROMPT_VARIABLES {
                stack.hide_env_var(&engine_state, name);
            }
            let mut shlvl = engine_state
                .get_env_var("SHLVL")
                .map(|x| x.as_str().unwrap_or("0").parse::<i64>().unwrap_or(0))
                .unwrap_or(0);
            shlvl += 1;
            // No source span — startup env var
            engine_state.add_env_var("SHLVL".to_string(), Value::int(shlvl, Span::unknown()));

            let result = run_repl(&mut engine_state, stack, parsed_nu_cli_args);

            // The REPL exits Nu itself, so this only returns when the REPL can't keep running (for
            // example, when stdin isn't a terminal), with no prompt left to warn about jobs at.
            kill_all_jobs(&engine_state.jobs);
            engine_state.temp_files.delete_all();
            result
        }
        RunMode::Commands(commands) => {
            run_commands(
                &mut engine_state,
                stack,
                ParsedCli {
                    nu: parsed_nu_cli_args,
                    script_name,
                    args_to_script,
                },
                use_color,
                &commands,
                input,
            );

            // Commands exit when done, even with `-i`: their jobs must not outlive Nu.
            kill_jobs_and_exit(&engine_state, 0)
        }
        RunMode::Script => {
            run_file(
                &mut engine_state,
                stack,
                ParsedCli {
                    nu: parsed_nu_cli_args,
                    script_name,
                    args_to_script,
                },
                use_color,
                input,
            );

            // Scripts exit when done, even with `-i`: their jobs must not outlive Nu.
            kill_jobs_and_exit(&engine_state, 0)
        }
        RunMode::StdinScript(script) => {
            run_stdin_script(
                &mut engine_state,
                stack,
                parsed_nu_cli_args,
                use_color,
                &script,
            );

            kill_jobs_and_exit(&engine_state, 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_current_dir;

    #[test]
    fn resolve_current_dir_strips_trailing_slash_from_inherited_pwd() {
        let tempdir = tempfile::tempdir().unwrap();
        let canonical = tempdir.path().canonicalize().unwrap();
        let with_slash = format!("{}{}", canonical.display(), std::path::MAIN_SEPARATOR);

        assert_eq!(
            resolve_current_dir(Ok(canonical.clone()), Ok(with_slash)),
            canonical
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_current_dir_preserves_root_and_symlink_without_trailing_slash() {
        use std::path::Path;

        let tempdir = tempfile::tempdir().unwrap();
        let real = tempdir.path().join("real");
        let link = tempdir.path().join("link");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(
            resolve_current_dir(Ok(real), Ok(format!("{}/", link.display()))),
            link
        );
        assert_eq!(
            resolve_current_dir(Ok(Path::new("/").to_path_buf()), Ok("/".to_string())),
            Path::new("/")
        );
    }
}
