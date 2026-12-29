//! Config path resolution and `$nu.*` path fields.
//!
//! # Layers under test
//!
//! 1. **Pure history helpers** — [`HistoryConfig::file_path`] with an explicit
//!    `history_dir` (no process spawn).
//! 2. **In-process engine** — [`NuTester`] with injected [`NushellConfigDirs`]
//!    to verify `$nu` reflects resolved dirs (no `nu` binary).
//! 3. **CLI / env subprocess** — real `nu` binary via playground / process when
//!    startup path resolution or CLI flags must be exercised.
//!
//! Prefer (1) and (2). Use (3) only for end-to-end startup behavior.

use nu_config::{
    CliOverrides, ConfigPath, ConfigWarning, NushellConfigDirs, SystemEnv, resolve_paths,
};
use nu_protocol::{Config, HistoryConfig, HistoryFileFormat, HistoryPath};
use nu_test_support::prelude::*;
use pretty_assertions::assert_eq;
use std::fs;
use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::Command;

// ─── 1. Pure HistoryConfig unit tests ─────────────────────────────────────

#[test]
fn history_config_disabled() {
    let config = HistoryConfig {
        path: HistoryPath::Disabled,
        ..Default::default()
    };
    assert_eq!(config.file_path(std::path::Path::new("/tmp")), None);
}

#[test]
fn history_config_default_path_plaintext() {
    let config_dir = PathBuf::from("/resolved/config-home");
    let config = HistoryConfig {
        path: HistoryPath::Default,
        file_format: HistoryFileFormat::Plaintext,
        ..Default::default()
    };
    assert_eq!(
        config.file_path(&config_dir),
        Some(config_dir.join("history.txt"))
    );
}

#[test]
fn history_config_default_path_sqlite() {
    let config_dir = PathBuf::from("/resolved/config-home");
    let config = HistoryConfig {
        path: HistoryPath::Default,
        file_format: HistoryFileFormat::Sqlite,
        ..Default::default()
    };
    assert_eq!(
        config.file_path(&config_dir),
        Some(config_dir.join("history.sqlite3"))
    );
}

#[test]
fn history_path_directory_appends_filename_plaintext(playground: Playground) -> Result {
    let dir = playground.path();
    let config = HistoryConfig {
        path: HistoryPath::Custom(dir.to_path_buf()),
        file_format: HistoryFileFormat::Plaintext,
        ..Default::default()
    };
    assert_eq!(
        config.file_path(std::path::Path::new("/unused")),
        Some(dir.join("history.txt"))
    );
    Ok(())
}

#[test]
fn history_path_directory_appends_filename_sqlite(playground: Playground) -> Result {
    let dir = playground.path();
    let config = HistoryConfig {
        path: HistoryPath::Custom(dir.to_path_buf()),
        file_format: HistoryFileFormat::Sqlite,
        ..Default::default()
    };
    assert_eq!(
        config.file_path(std::path::Path::new("/unused")),
        Some(dir.join("history.sqlite3"))
    );
    Ok(())
}

#[test]
fn history_path_empty_string_means_default() {
    let config = HistoryConfig {
        path: HistoryPath::Default,
        ..Default::default()
    };
    let config_dir = PathBuf::from("/cfg");
    assert_eq!(
        config.file_path(&config_dir),
        Some(config_dir.join("history.txt"))
    );
}

/// `--config-home` must be honored for default history location (no env re-resolve).
#[test]
fn history_uses_injected_history_dir_not_env() {
    let alt = PathBuf::from("/alt/config-home-only");
    let config = HistoryConfig {
        path: HistoryPath::Default,
        file_format: HistoryFileFormat::Plaintext,
        ..Default::default()
    };
    assert_eq!(
        config.file_path(&alt),
        Some(alt.join("history.txt")),
        "history must use the session history_dir, not re-read XDG/env"
    );
}

// ─── 2. In-process $nu path tests (NuTester) ──────────────────────────────

#[test]
fn nu_constant_reflects_resolved_config_dirs(playground: Playground) -> Result {
    let home = playground.path().join("nu-test-cfg-home");
    fs::create_dir_all(&home)?;

    let dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![home.join("vendor")],
        user_autoload_dirs: vec![home.join("autoload")],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();

    let default_dir: String = tester.run("$nu.default-config-dir")?;
    assert!(
        default_dir.contains("nu-test-cfg-home") || default_dir.ends_with("nu-test-cfg-home"),
        "default-config-dir={default_dir}"
    );

    let config_path: String = tester.run("$nu.config-path")?;
    assert!(
        config_path.ends_with("config.nu") || config_path.contains("config.nu"),
        "config-path={config_path}"
    );

    let env_path: String = tester.run("$nu.env-path")?;
    assert!(
        env_path.ends_with("env.nu") || env_path.contains("env.nu"),
        "env-path={env_path}"
    );

    let history_path: String = tester.run("$nu.history-path")?;
    assert!(
        history_path.contains("history"),
        "history-path={history_path}"
    );

    Ok(())
}

#[test]
fn nu_constant_config_file_override(playground: Playground) -> Result {
    let home = playground.path().join("nu-test-cfg-override-home");
    let custom = playground.path().join("nu-test-custom-config.nu");
    fs::create_dir_all(&home)?;
    // File need not exist for $nu path reporting (canonicalize falls back).

    let dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Override(custom.clone()),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home,
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(PathBuf::from("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    let config_path: String = tester.run("$nu.config-path")?;
    assert!(
        config_path.contains("nu-test-custom-config.nu"),
        "config-path={config_path}"
    );
    Ok(())
}

#[test]
fn nu_constant_history_follows_history_dir(playground: Playground) -> Result {
    let home = playground.path().join("nu-hist-config-home");
    fs::create_dir_all(&home)?;

    let dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.join("state"),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    let history_path: String = tester.run("$nu.history-path")?;
    assert!(
        PathBuf::from(&history_path).ends_with("nu-hist-config-home/state/history.txt"),
        "history-path={history_path}"
    );
    Ok(())
}

// ─── 3. Subprocess / playground (startup + CLI) ───────────────────────────

#[test]
#[env(XDG_CONFIG_HOME = "")]
fn test_default_config_path() -> Result {
    let (dirs, _) = resolve_paths(&SystemEnv, &CliOverrides::default()).unwrap();
    let mut tester = test();
    tester.engine_state.config_dirs = dirs.clone();
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();

    // This test reads the real home directory. `$nu` reports each path canonicalized
    // when it exists and as given otherwise, so a symlinked config (home-manager, a
    // dotfiles repo) shows up as its target rather than the path it was resolved at.
    let canonical =
        |path: PathBuf| nu_path::canonicalize_with(&path, WORKSPACE_ROOT.as_path()).unwrap_or(path);

    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(canonical(dirs.config_home.clone()))?;

    tester
        .run("$nu.config-path")
        .expect_value_eq(canonical(dirs.config_file.to_path_buf()))?;

    tester
        .run("$nu.env-path")
        .expect_value_eq(canonical(dirs.env_file.to_path_buf()))?;

    tester
        .run("$nu.history-path")
        .expect_value_eq(canonical(dirs.history_dir.join("history.txt")))?;

    tester
        .run("$nu.loginshell-path")
        .expect_value_eq(canonical(dirs.config_home.join("login.nu")))?;

    #[cfg(feature = "plugin")]
    {
        tester
            .run("$nu.plugin-path")
            .expect_value_eq(canonical(dirs.plugin_file.to_path_buf()))?;
    }

    Ok(())
}

#[test]
fn test_alternate_config_path() -> Result {
    let config_file = "crates/nu-config/default_files/scaffold_config.nu";
    let env_file = "crates/nu-config/default_files/scaffold_env.nu";
    let cwd = WORKSPACE_ROOT.as_path();

    let config_path = nu_path::canonicalize_with(config_file, cwd)?;
    let env_path = nu_path::canonicalize_with(env_file, cwd)?;

    let dirs = NushellConfigDirs {
        config_home: cwd.join("test-home"),
        config_file: ConfigPath::Override(config_path.clone()),
        env_file: ConfigPath::Override(env_path.clone()),
        data_home: cwd.join("data"),
        cache_home: cwd.join("cache"),
        history_dir: cwd.join("test-home"),
        home_dir: cwd.to_path_buf(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(cwd.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    tester.run("$nu.config-path").expect_value_eq(config_path)?;

    tester.run("$nu.env-path").expect_value_eq(env_path)?;

    Ok(())
}

#[test]
fn nu_home_dir_is_an_error_without_home() -> Result {
    let mut tester = test();
    tester.engine_state.config_dirs.home_dir = PathBuf::new();
    tester.engine_state.generate_nu_constant();
    let err = tester.run("$nu.home-dir").expect_shell_error()?;
    assert!(err.to_string().contains("home-dir"), "{err}");

    Ok(())
}

#[test]
fn use_last_config_path() -> Result {
    let config_file = "crates/nu-config/default_files/scaffold_config.nu";
    let env_file = "crates/nu-config/default_files/scaffold_env.nu";
    let cwd = WORKSPACE_ROOT.as_path();

    let config_path = nu_path::canonicalize_with(config_file, cwd)?;
    let env_path = nu_path::canonicalize_with(env_file, cwd)?;

    let dirs = NushellConfigDirs {
        config_home: cwd.join("test-home"),
        config_file: ConfigPath::Override(config_path.clone()),
        env_file: ConfigPath::Override(env_path.clone()),
        data_home: cwd.join("data"),
        cache_home: cwd.join("cache"),
        history_dir: cwd.join("test-home"),
        home_dir: cwd.to_path_buf(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(cwd.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    tester.run("$nu.config-path").expect_value_eq(config_path)?;

    tester.run("$nu.env-path").expect_value_eq(env_path)?;

    Ok(())
}

#[test]
#[env(XDG_CONFIG_HOME = "")]
fn test_xdg_config_empty() -> Result {
    let (dirs, warnings) = resolve_paths(&SystemEnv, &CliOverrides::default()).unwrap();
    assert!(warnings.is_empty(), "warnings={warnings:?}");

    let mut tester = test();
    tester.engine_state.config_dirs = dirs.clone();
    tester.engine_state.generate_nu_constant();

    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(dirs.config_home)?;
    Ok(())
}

#[test]
#[env(XDG_CONFIG_HOME = "mn2''6t\\/k*((*&^//k//: ")]
#[deps(NU)]
fn test_xdg_config_bad() -> Result {
    let xdg_config_home = r#"mn2''6t\/k*((*&^//k//: "#;
    let (dirs, warnings) = resolve_paths(&SystemEnv, &CliOverrides::default()).unwrap();
    assert!(
        matches!(
            warnings.as_slice(),
            [ConfigWarning::XdgConfigIgnored { xdg, .. }] if xdg == xdg_config_home
        ),
        "warnings={warnings:?}"
    );

    let mut tester = test();
    tester.engine_state.config_dirs = dirs.clone();
    tester.engine_state.generate_nu_constant();
    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(dirs.config_home)?;

    #[cfg(not(windows))]
    {
        let result: CompleteResult = test()
            .env("XDG_CONFIG_HOME", xdg_config_home)
            .inherit_env_if_set("HOME")
            .run("nu -i -c 'echo $nu.is-interactive' | complete")?;
        assert_contains("xdg_config_home_invalid", result.stderr);
    }

    Ok(())
}

/// Shouldn't complain if XDG_CONFIG_HOME is a symlink.
#[test]
#[cfg(not(windows))]
#[deps(NU)]
fn test_xdg_config_symlink(playground: Playground) -> Result {
    let config_link = "config_link";
    playground.symlink("real", config_link)?;

    let result: CompleteResult = test()
        .env(
            "XDG_CONFIG_HOME",
            playground.path().join(config_link).display().to_string(),
        )
        .inherit_env_if_set("HOME")
        .run("nu -i -c 'echo $nu.is-interactive' | complete")?;
    assert_contains_not("xdg_config_home_invalid", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn no_config_does_not_load_env_files() -> Result {
    let result: CompleteResult = test()
        .run(r#"nu -n -c "view files | where filename =~ 'env\\.nu$' | length" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "0");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn no_config_does_not_load_config_files() -> Result {
    let result: CompleteResult = test()
        .run(r#"nu -n -c "view files | where filename =~ 'config\\.nu$' | length" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "0");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn commandstring_does_not_load_config_files() -> Result {
    let result: CompleteResult = test()
        .run(r#"nu -c "view files | where filename =~ 'config\\.nu$' | length" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "0");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn commandstring_does_not_load_user_env() -> Result {
    let result: CompleteResult = test()
        .run(r#"nu -c "view files | where filename =~ '[^_]env\\.nu$' | length" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "0");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn commandstring_loads_default_env() -> Result {
    let result: CompleteResult = test()
        .run(r#"nu -c "view files | where filename =~ 'default_env\\.nu$' | length" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "1");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn commandstring_loads_default_prompts() -> Result {
    let result: CompleteResult = test().run(
        r#"nu -c "[$env.config.prompt.left $env.config.prompt.right] | each { describe } | str join ' '" | complete"#,
    )?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "closure closure");
    assert_eq!(result.stderr, "");
    Ok(())
}

/// The defaults stay Nu source so users can read and build on them.
#[test]
#[deps(NU)]
fn default_prompt_source_is_viewable() -> Result {
    let result: CompleteResult = test().run(
        r#"nu -c "view source $env.config.prompt.left | str contains 'path relative-to'" | complete"#,
    )?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "true");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn no_config_file_skips_default_prompts() -> Result {
    let result: CompleteResult =
        test().run(r#"nu -n -c "$env.config.prompt.left | describe" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "nothing");
    assert_eq!(result.stderr, "");
    Ok(())
}

/// `Config::default()` cannot hold a closure, so `config default` has to
/// report the prompts installed at startup. Assigning them back must restore
/// the default prompt rather than clear it.
#[test]
#[deps(NU)]
fn config_default_has_the_default_prompts() -> Result {
    let result: CompleteResult = test().run(
        r#"nu -c "$env.config.prompt.left = 'mine'; $env.config.prompt = (config default).prompt; [$env.config.prompt.left $env.config.prompt.right] | each { describe } | str join ' '" | complete"#,
    )?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "closure closure");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn config_default_has_no_prompts_without_config_files() -> Result {
    let result: CompleteResult =
        test().run(r#"nu -n -c "(config default).prompt.left | describe" | complete"#)?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "nothing");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn commandstring_populates_config_record() -> Result {
    let result: CompleteResult =
        test().run("nu --no-std-lib -n -c '$env.config.show_banner' | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "true");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
fn history_path_disabled_null(playground: Playground) -> Result {
    let home = playground.path().join("nu-history-null-home");
    fs::create_dir_all(&home)?;

    let dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    tester.engine_state.set_config(Config {
        history: HistoryConfig {
            path: HistoryPath::Disabled,
            ..Default::default()
        },
        ..Default::default()
    });
    tester.engine_state.generate_nu_constant();

    tester.run("$nu.history-path").expect_value_eq("")?;

    Ok(())
}

#[test]
fn history_path_custom_string(playground: Playground) -> Result {
    let home = playground.path().join("nu-history-custom-home");
    fs::create_dir_all(&home)?;
    let custom_file = home.join("my_history.txt");

    let dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    tester.engine_state.set_config(Config {
        history: HistoryConfig {
            path: HistoryPath::Custom(custom_file.clone()),
            ..Default::default()
        },
        ..Default::default()
    });
    tester.engine_state.generate_nu_constant();

    tester
        .run("$nu.history-path")
        .expect_value_eq(custom_file)?;

    Ok(())
}

#[test]
#[deps(NU)]
fn history_path_default_shows_in_config() -> Result {
    let result: CompleteResult =
        test().run("nu --no-std-lib -n -c '$env.config.history.path' | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
fn config_home_cli_affects_default_config_dir(playground: Playground) -> Result {
    let alt_home = playground.path().join("alt-config-home");
    std::fs::create_dir_all(&alt_home)?;

    let dirs = NushellConfigDirs {
        config_home: alt_home.clone(),
        config_file: ConfigPath::Default(alt_home.join("config.nu")),
        env_file: ConfigPath::Default(alt_home.join("env.nu")),
        data_home: alt_home.join("data"),
        cache_home: alt_home.join("cache"),
        history_dir: alt_home.clone(),
        home_dir: alt_home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(alt_home.join("plugin.msgpackz")),
    };

    let mut tester = test();
    tester.engine_state.config_dirs = dirs;
    #[cfg(feature = "plugin")]
    {
        tester.engine_state.plugin_path =
            Some(tester.engine_state.config_dirs.plugin_file.to_path_buf());
    }
    tester.engine_state.generate_nu_constant();
    let expected = nu_path::AbsolutePath::try_new(&alt_home)
        .expect("config home is absolute")
        .canonicalize()?;
    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(expected.as_std_path())?;

    Ok(())
}

/// The history is in the state directory (#10100). The tests in `nu-config`'s
/// `resolve.rs` cover `--config-home` and a history file in the config directory.
#[test]
#[deps(NU)]
fn history_path_uses_xdg_state_home(playground: Playground) -> Result {
    let output = std::process::Command::new(NU.path())
        .args(["--no-config-file", "--no-std-lib"])
        .args(["--commands", "$nu.history-path"])
        .env("XDG_CONFIG_HOME", playground.path().join("config"))
        .env("XDG_STATE_HOME", playground.path().join("state"))
        .output()?;
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    assert!(path.ends_with("state/nushell/history.txt"), "{path:?}");
    Ok(())
}

// ─── Dynamic $nu.history-path updates (#12071) ────────────────────────────

#[cfg(feature = "sqlite")]
#[test]
fn history_path_updates_after_file_format_change_in_same_block(playground: Playground) -> Result {
    let home = playground.path().join("nu-history-format-same-block");
    fs::create_dir_all(&home)?;
    let state = home.join("state");
    fs::create_dir_all(&state)?;

    let mut tester = test();
    tester.engine_state.config_dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: state.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };
    tester.engine_state.generate_nu_constant();

    let (before, after, from_record, from_def): (String, String, String, String) = tester.run(
        r#"
        let before = $nu.history-path
        def read_hp [] { $nu.history-path }
        $env.config.history.file_format = "sqlite"
        let after = $nu.history-path
        let from_record = ($nu | get history-path)
        let from_def = (read_hp)
        [$before, $after, $from_record, $from_def]
        "#,
    )?;

    assert_eq!(PathBuf::from(&before), state.join("history.txt"));
    let expected_sqlite = state.join("history.sqlite3");
    assert_eq!(PathBuf::from(&after), expected_sqlite);
    assert_eq!(PathBuf::from(&from_record), expected_sqlite);
    assert_eq!(PathBuf::from(&from_def), expected_sqlite);

    Ok(())
}

#[test]
fn history_path_updates_after_path_changes_in_same_block(playground: Playground) -> Result {
    let home = playground.path().join("nu-history-path-same-block");
    let custom_dir = home.join("custom-dir");
    fs::create_dir_all(&custom_dir)?;
    let custom_file = home.join("custom_history.txt");
    let scoped_file = home.join("scoped_history.txt");

    let mut tester = test();
    tester.engine_state.config_dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };
    tester.engine_state.generate_nu_constant();

    let script = format!(
        r#"
        $env.config.history.path = r#'{custom_file}'#
        let as_file = $nu.history-path
        $env.config.history.path = r#'{custom_dir}'#
        let as_dir = $nu.history-path
        $env.config.history.path = null
        let as_disabled = $nu.history-path
        $env.config.history.path = ""
        let as_default = $nu.history-path
        let in_with_env = (with-env {{ config: {{ history: {{ path: r#'{scoped_file}'# }} }} }} {{ $nu.history-path }})
        let after_with_env = $nu.history-path
        [$as_file, $as_dir, $as_disabled, $as_default, $in_with_env, $after_with_env]
        "#,
        custom_file = custom_file.display(),
        custom_dir = custom_dir.display(),
        scoped_file = scoped_file.display(),
    );

    let results: Vec<String> = tester.run(&script)?;
    assert_eq!(PathBuf::from(&results[0]), custom_file);
    assert_eq!(PathBuf::from(&results[1]), custom_dir.join("history.txt"));
    assert_eq!(results[2], "");
    assert_eq!(PathBuf::from(&results[3]), home.join("history.txt"));
    assert_eq!(PathBuf::from(&results[4]), scoped_file);
    assert_eq!(PathBuf::from(&results[5]), home.join("history.txt"));

    Ok(())
}

#[test]
fn history_path_updates_after_set_config_without_regenerating_nu(playground: Playground) -> Result {
    let home = playground.path().join("nu-history-set-config");
    fs::create_dir_all(&home)?;
    let custom_file = home.join("custom.sqlite3");

    let mut tester = test();
    tester.engine_state.config_dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };
    tester.engine_state.generate_nu_constant();

    // Update engine config without calling `generate_nu_constant()` again:
    // both runtime and parse-time `const` reads must observe the new path.
    tester.engine_state.set_config(Config {
        history: HistoryConfig {
            path: HistoryPath::Custom(custom_file.clone()),
            ..Default::default()
        },
        ..Default::default()
    });

    tester
        .run("$nu.history-path")
        .expect_value_eq(custom_file.clone())?;
    tester
        .run("const hp = $nu.history-path; $hp")
        .expect_value_eq(custom_file)?;

    Ok(())
}

#[test]
fn history_path_stays_unchanged_when_history_locked_after_startup(
    playground: Playground,
) -> Result {
    let home = playground.path().join("nu-history-locked");
    fs::create_dir_all(&home)?;
    let custom_file = home.join("blocked.txt");

    let mut tester = test();
    tester.engine_state.config_dirs = NushellConfigDirs {
        config_home: home.clone(),
        config_file: ConfigPath::Default(home.join("config.nu")),
        env_file: ConfigPath::Default(home.join("env.nu")),
        data_home: home.join("data"),
        cache_home: home.join("cache"),
        history_dir: home.clone(),
        home_dir: home.clone(),
        vendor_autoload_dirs: vec![],
        user_autoload_dirs: vec![],
        #[cfg(feature = "plugin")]
        plugin_file: ConfigPath::Default(home.join("plugin.msgpackz")),
    };
    tester.engine_state.generate_nu_constant();
    tester.engine_state.history_locked_after_startup = true;

    let script = format!(
        "
        let failed = try {{ $env.config.history.path = r#'{}'#; false }} catch {{ true }}
        [$failed, $nu.history-path]
        ",
        custom_file.display()
    );
    let (failed, history_path): (bool, String) = tester.run(&script)?;
    assert!(failed, "mutating history.path after startup must fail");
    assert_eq!(PathBuf::from(&history_path), home.join("history.txt"));

    Ok(())
}

/// Regression test for #12071: changing `$env.config.history.file_format` or
/// `$env.config.history.path` in `config.nu` must immediately update
/// `$nu.history-path` for subsequent expressions, custom commands (`open
/// $nu.history-path | query db ...`), and later startup files (`autoload/*.nu`).
#[cfg(feature = "sqlite")]
#[test]
#[deps(NU)]
fn config_nu_history_path_reflects_file_format_and_path_changes(playground: Playground) -> Result {
    let xdg_config = playground.path().join("xdg-config");
    let xdg_state = playground.path().join("xdg-state");
    let nu_config_dir = xdg_config.join("nushell");
    let autoload_dir = nu_config_dir.join("autoload");
    let nu_state_dir = xdg_state.join("nushell");
    fs::create_dir_all(&autoload_dir)?;
    fs::create_dir_all(&nu_state_dir)?;

    let custom_file = playground.path().join("custom.sqlite3");

    // Seed a real SQLite database at the XDG state history path so `config.nu`
    // can run `open $nu.history-path | query db ...` just like #12071.
    let state_db = nu_state_dir.join("history.sqlite3");
    let seed = std::process::Command::new(NU.path())
        .args(["--no-config-file", "--no-std-lib", "--commands"])
        .arg(format!(
            r#"[[command_line exit_status]; ["ok" 0] ["fail" 1]] | into sqlite r#'{}'#"#,
            state_db.display()
        ))
        .output()?;
    assert!(
        seed.status.success(),
        "failed to seed sqlite db: {}",
        String::from_utf8_lossy(&seed.stderr)
    );

    fs::write(
        nu_config_dir.join("config.nu"),
        format!(
            r#"
$env.config.history.file_format = "sqlite"
def check_history [] {{ open $nu.history-path | query db "select count(*) as cnt from main where exit_status != 0" | get 0.cnt }}
$env.HP_IN_CONFIG = $nu.history-path
$env.QUERY_COUNT = (check_history)
$env.config.history.path = r#'{custom}'#
$env.HP_CUSTOM = $nu.history-path
$env.config.history.path = null
$env.HP_DISABLED = $nu.history-path
$env.config.history.path = ""
"#,
            custom = custom_file.display()
        ),
    )?;

    fs::write(
        autoload_dir.join("check.nu"),
        "const AUTOLOAD_HP = $nu.history-path\ndef autoload-hp [] { $AUTOLOAD_HP }\n",
    )?;

    let output = std::process::Command::new(NU.path())
        .args([
            "--no-std-lib",
            "--login",
            "--commands",
            "[$env.HP_IN_CONFIG, ($env.QUERY_COUNT | into string), $env.HP_CUSTOM, $env.HP_DISABLED, (autoload-hp), $nu.history-path] | to json --raw",
        ])
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_STATE_HOME", &xdg_state)
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu failed: stdout={stdout} stderr={stderr}"
    );

    let values: Vec<String> =
        serde_json::from_str(stdout.trim()).expect("valid json output from nu");
    assert_eq!(values.len(), 6, "unexpected output: {values:?}");
    assert!(
        PathBuf::from(&values[0]).ends_with("xdg-state/nushell/history.sqlite3"),
        "HP_IN_CONFIG={}",
        values[0]
    );
    assert_eq!(values[1], "1", "QUERY_COUNT should match failing row");
    assert_eq!(PathBuf::from(&values[2]), custom_file);
    assert_eq!(values[3], "");
    assert!(
        PathBuf::from(&values[4]).ends_with("xdg-state/nushell/history.sqlite3"),
        "autoload const HP={}",
        values[4]
    );
    assert!(
        PathBuf::from(&values[5]).ends_with("xdg-state/nushell/history.sqlite3"),
        "final $nu.history-path={}",
        values[5]
    );

    Ok(())
}

/// Smoke: `resolve_paths` via system env still succeeds (no panic / empty crash).
#[test]
fn system_resolve_paths_smoke() {
    let result = resolve_paths(&SystemEnv, &CliOverrides::default());
    // On normal developer machines this succeeds; if it fails, error must be typed.
    match result {
        Ok((dirs, _)) => assert!(dirs.is_resolved() || dirs.config_home.as_os_str().is_empty()),
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("config directory") || msg.contains("home directory"),
                "unexpected error: {msg}"
            );
        }
    }
}

// ─── Broken / dangling config symlinks (#18710) ───────────────────────────

/// `nu --login -c` must load autoload scripts just like `nu --login --execute`
/// and the interactive REPL do (#15437).
#[test]
#[deps(NU)]
fn login_commands_load_autoload_scripts(playground: Playground) -> Result {
    use std::process::Command;

    let config_home = playground.path().join("config-home");
    let autoload_dir = config_home.join("autoload");
    fs::create_dir_all(&autoload_dir)?;
    fs::write(
        autoload_dir.join("greeting.nu"),
        "def autoload-greeting [] { 'loaded' }\n",
    )?;

    let output = Command::new(NU.path())
        .current_dir(playground.path())
        .arg("--login")
        .arg("--config-home")
        .arg(&config_home)
        .args(["--commands", "autoload-greeting"])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu --login -c should load autoload scripts; stderr={stderr}"
    );
    assert_eq!(stdout.trim(), "loaded", "stderr={stderr}");
    Ok(())
}

/// A config directory that can't be created must be named in the error (#15004).
#[test]
#[deps(NU)]
fn config_dir_creation_error_names_directory(playground: Playground) -> Result {
    use std::process::Command;

    // A file where the parent directory should be makes creation fail on every platform.
    let blocker = playground.path().join("blocker");
    fs::write(&blocker, "")?;
    let config_home = blocker.join("nushell");

    let output = Command::new(NU.path())
        .args(["--login", "--commands", "print ok"])
        .env("XDG_CONFIG_HOME", &blocker)
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stdout.trim(), "ok", "stderr={stderr}");
    assert!(
        stderr.contains(&format!(
            "Failed to create config directory ({})",
            config_home.display()
        )),
        "expected the directory in the error, stderr={stderr}"
    );
    Ok(())
}

/// Default `config.nu` as a dangling symlink must not block startup: use
/// built-in defaults, warn on stderr, and never remove the symlink.
#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn dangling_config_nu_uses_defaults_with_warning(playground: Playground) -> Result {
    let xdg = playground.path().join("xdg");
    let nu_dir = xdg.join("nushell");
    fs::create_dir_all(&nu_dir)?;
    playground.symlink("/nonexistent/moved-repo/config.nu", "xdg/nushell/config.nu")?;

    let output = Command::new(NU.path())
        .current_dir(playground.path())
        .args(["-l", "-c", "print ok"])
        .env("XDG_CONFIG_HOME", &xdg)
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu should start with dangling config.nu; stderr={stderr}"
    );
    assert!(
        stdout.contains("ok"),
        "expected command output, stdout={stdout}"
    );
    assert!(
        stderr.contains("broken symlink"),
        "expected broken-symlink warning, stderr={stderr}"
    );
    // Never delete or replace the user's symlink.
    assert!(
        nu_dir.join("config.nu").is_symlink(),
        "dangling config.nu symlink must be left in place"
    );
    Ok(())
}

/// Default `env.nu` as a dangling symlink: same recovery as config.nu.
#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn dangling_env_nu_uses_defaults_with_warning(playground: Playground) -> Result {
    let xdg = playground.path().join("xdg");
    let nu_dir = xdg.join("nushell");
    fs::create_dir_all(&nu_dir)?;
    playground.symlink("/nonexistent/moved-repo/env.nu", "xdg/nushell/env.nu")?;

    let output = Command::new(NU.path())
        .current_dir(playground.path())
        .args(["-l", "-c", "print ok"])
        .env("XDG_CONFIG_HOME", &xdg)
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu should start with dangling env.nu; stderr={stderr}"
    );
    assert!(stdout.contains("ok"), "stdout={stdout}");
    assert!(
        stderr.contains("broken symlink"),
        "expected broken-symlink warning, stderr={stderr}"
    );
    assert!(
        nu_dir.join("env.nu").is_symlink(),
        "dangling env.nu symlink must be left in place"
    );
    Ok(())
}

/// Explicit `--config` to a dangling path remains a hard error in strict mode.
#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn dangling_config_cli_override_still_errors(playground: Playground) -> Result {
    playground.symlink("/nonexistent/custom-config.nu", "broken-config.nu")?;
    let broken = playground.path().join("broken-config.nu");

    let output = Command::new(NU.path())
        .current_dir(playground.path())
        .arg("--config")
        .arg(&broken)
        .args(["-c", "print ok"])
        .output()?;

    assert!(
        !output.status.success(),
        "CLI --config to a missing/dangling path should fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("File not found") || stderr.contains("not found"),
        "stderr={stderr}"
    );
    assert!(
        broken.is_symlink(),
        "CLI override must not remove the broken symlink"
    );
    Ok(())
}
