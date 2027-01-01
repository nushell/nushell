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
use rstest::rstest;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    // File need not exist for $nu path reporting.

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

/// `$nu` reports a symlinked config dir without resolving the link, and without the
/// trailing slash that `--config-home <link>/` leaves in `config_home` (#12995).
#[test]
#[cfg(unix)]
fn nu_constant_keeps_symlinked_config_home(playground: Playground) -> Result {
    playground.dir("real/nushell")?;
    playground.empty_file("real/nushell/config.nu")?;
    playground.empty_file("real/nushell/env.nu")?;
    playground.empty_file("real/nushell/history.txt")?;
    let home = playground.symlink("real", "config_link")?.join("nushell");

    let mut tester = test();
    tester.engine_state.config_dirs = NushellConfigDirs {
        config_home: PathBuf::from(format!("{}/", home.display())),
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

    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(home.as_path())?;
    tester
        .run("$nu.config-path")
        .expect_value_eq(home.join("config.nu"))?;
    tester
        .run("$nu.env-path")
        .expect_value_eq(home.join("env.nu"))?;
    tester
        .run("$nu.history-path")
        .expect_value_eq(home.join("history.txt"))?;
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

    // This test reads the real home directory. `$nu` reports each path expanded
    // logically without following symlinks, so a symlinked config (home-manager, a
    // dotfiles repo) keeps the path it was resolved at.
    let expand = |path: PathBuf| nu_path::expand_path_with(&path, WORKSPACE_ROOT.as_path(), true);

    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(expand(dirs.config_home.clone()))?;

    tester
        .run("$nu.config-path")
        .expect_value_eq(expand(dirs.config_file.to_path_buf()))?;

    tester
        .run("$nu.env-path")
        .expect_value_eq(expand(dirs.env_file.to_path_buf()))?;

    tester
        .run("$nu.history-path")
        .expect_value_eq(expand(dirs.history_dir.join("history.txt")))?;

    tester
        .run("$nu.loginshell-path")
        .expect_value_eq(expand(dirs.config_home.join("login.nu")))?;

    #[cfg(feature = "plugin")]
    {
        tester
            .run("$nu.plugin-path")
            .expect_value_eq(expand(dirs.plugin_file.to_path_buf()))?;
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
            .run("nu -n -i -c 'echo $nu.is-interactive' | complete")?;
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
        .run("nu -n -i -c 'echo $nu.is-interactive' | complete")?;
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
    tester
        .run("$nu.default-config-dir")
        .expect_value_eq(alt_home)?;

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
    let custom_dir = playground.path().join("custom-dir");
    fs::create_dir_all(&custom_dir)?;
    let custom_file = playground.path().join("custom_history.txt");
    let scoped_file = playground.path().join("scoped_history.txt");

    let mut tester = test();

    let script = format!(
        r#"
        let before = $nu.history-path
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
        [$before, $as_file, $as_dir, $as_disabled, $as_default, $in_with_env, $after_with_env]
        "#,
        custom_file = custom_file.display(),
        custom_dir = custom_dir.display(),
        scoped_file = scoped_file.display(),
    );

    let results: Vec<String> = tester.run(&script)?;
    assert_eq!(PathBuf::from(&results[1]), custom_file);
    assert_eq!(PathBuf::from(&results[2]), custom_dir.join("history.txt"));
    assert_eq!(results[3], "");
    assert_eq!(results[4], results[0]);
    assert_eq!(PathBuf::from(&results[5]), scoped_file);
    assert_eq!(results[6], results[0]);

    Ok(())
}

#[test]
fn history_path_updates_after_set_config_without_regenerating_nu(playground: Playground) -> Result {
    let custom_file = playground.path().join("custom.sqlite3");

    let mut tester = test();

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
    let custom_file = playground.path().join("blocked.txt");

    let mut tester = test();
    tester.engine_state.history_locked_after_startup = true;

    let script = format!(
        "
        let before = $nu.history-path
        let failed = try {{ $env.config.history.path = r#'{}'#; false }} catch {{ true }}
        [$failed, $before, $nu.history-path]
        ",
        custom_file.display()
    );
    let (failed, before, after): (bool, String, String) = tester.run(&script)?;
    assert!(failed, "mutating history.path after startup must fail");
    assert_eq!(after, before);

    Ok(())
}

/// Regression test for #12071: changing `$env.config.history.file_format` in
/// `config.nu` must immediately update `$nu.history-path` for subsequent
/// expressions in `config.nu` and later startup files (`autoload/*.nu`).
#[cfg(feature = "sqlite")]
#[test]
#[deps(NU)]
fn config_nu_history_path_reflects_file_format_change(playground: Playground) -> Result {
    let xdg_config = playground.path().join("xdg-config");
    let xdg_state = playground.path().join("xdg-state");
    let nu_config_dir = xdg_config.join("nushell");
    let autoload_dir = nu_config_dir.join("autoload");
    fs::create_dir_all(&autoload_dir)?;

    fs::write(
        nu_config_dir.join("config.nu"),
        "$env.config.history.file_format = \"sqlite\"\n$env.HP_IN_CONFIG = $nu.history-path\n",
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
            "[$env.HP_IN_CONFIG, (autoload-hp)] | to json --raw",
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
    assert_eq!(values.len(), 2, "unexpected output: {values:?}");
    assert!(
        PathBuf::from(&values[0]).ends_with("xdg-state/nushell/history.sqlite3"),
        "HP_IN_CONFIG={}",
        values[0]
    );
    assert!(
        PathBuf::from(&values[1]).ends_with("xdg-state/nushell/history.sqlite3"),
        "autoload const HP={}",
        values[1]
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

/// Build a `nu` subprocess isolated from host autoload dirs and `NU_EXPERIMENTAL_OPTIONS`.
fn isolated_nu_command(playground_root: &Path) -> Result<Command> {
    let data_home = playground_root.join("isolated-xdg-data-home");
    fs::create_dir_all(&data_home)?;

    let mut cmd = Command::new(NU.path());
    cmd.arg("--no-std-lib")
        .env("XDG_DATA_HOME", data_home)
        .env_remove("NU_VENDOR_AUTOLOAD_DIR")
        .env_remove("NU_EXPERIMENTAL_OPTIONS")
        .stdin(Stdio::null());

    #[cfg(unix)]
    {
        // Must be a non-empty absolute path; empty `XDG_DATA_DIRS` falls back to
        // `/usr/local/share/:/usr/share/`.
        let data_dirs = playground_root.join("isolated-xdg-data-dirs");
        fs::create_dir_all(&data_dirs)?;
        cmd.env("XDG_DATA_DIRS", data_dirs);
    }

    Ok(cmd)
}

/// Config selects the two groups independently, before any autoload script runs.
#[rstest]
#[case::defaults("", "config vendor user")]
#[case::both(
    "$env.config.autoload = { vendor: true, user: true }",
    "config vendor user"
)]
#[case::skip_vendor("$env.config.autoload.vendor = false", "config user")]
#[case::skip_user("$env.config.autoload = { user: false }", "config vendor")]
#[case::neither("$env.config.autoload = { vendor: false, user: false }", "config")]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_autoload_settings(
    #[case] setting: &str,
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    let config_home = playground.path().join("config-home");
    let vendor = playground.path().join("vendor-autoload");
    let user = config_home.join("autoload");
    fs::create_dir_all(&vendor)?;
    fs::create_dir_all(&user)?;
    fs::write(
        config_home.join("config.nu"),
        format!("$env.TRACE = 'config'\n{setting}\n"),
    )?;
    // A vendor script cannot re-enable a group disabled in config.nu.
    fs::write(
        vendor.join("vendor.nu"),
        "$env.TRACE += ' vendor'\n$env.config.autoload.user = true\n",
    )?;
    fs::write(user.join("user.nu"), "$env.TRACE += ' user'\n")?;

    let output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .arg("--config-home")
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor)
        .args(["-i", "-c", "$env.TRACE"])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert!(stderr.is_empty(), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    Ok(())
}

/// The login REPL honors both startup files before parsing any autoload script.
#[test]
#[deps(NU)]
fn disabled_autoload_skips_parse_errors_but_preserves_paths_and_source(
    playground: Playground,
) -> Result {
    let config_home = playground.path().join("config-home");
    let vendor = playground.path().join("vendor-autoload");
    let user = config_home.join("autoload");
    fs::create_dir_all(&vendor)?;
    fs::create_dir_all(&user)?;
    fs::write(
        config_home.join("config.nu"),
        "$env.config.autoload.vendor = false\n",
    )?;
    fs::write(
        config_home.join("login.nu"),
        "$env.config.autoload.user = false\n",
    )?;
    fs::write(vendor.join("broken.nu"), "let x = (\n")?;
    fs::write(user.join("broken.nu"), "let x = (\n")?;
    fs::write(user.join("manual.nu"), "print 'sourced'\n")?;

    let output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .arg("--config-home")
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor)
        .args([
            "--login",
            "--execute",
            "print ($nu.vendor-autoload-dirs | last | path basename); source ($nu.user-autoload-dirs.0 | path join manual.nu); exit",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert!(stderr.is_empty(), "stderr={stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["vendor-autoload", "sourced"]
    );
    Ok(())
}

/// `nu -i -c` must load `env.nu`, `config.nu`, and autoload dirs without loading `login.nu`,
/// while honoring `--config` and `--no-config-file` (`-n`) (#7442).
#[test]
#[deps(NU)]
fn interactive_commands_load_config_and_autoload_without_login(playground: Playground) -> Result {
    let config_home = playground.path().join("config-home");
    let user_autoload_dir = config_home.join("autoload");
    let vendor_autoload_dir = playground.path().join("vendor-autoload");
    let custom_config = playground.path().join("custom.nu");
    fs::create_dir_all(&user_autoload_dir)?;
    fs::create_dir_all(&vendor_autoload_dir)?;

    fs::write(config_home.join("env.nu"), "$env.FROM_ENV = 'env-val'\n")?;
    fs::write(
        config_home.join("config.nu"),
        "def from-config-fn [x] { $\"config:($x)\" }\nalias from-config-alias = from-config-fn 'alias'\n",
    )?;
    fs::write(
        &custom_config,
        "def from-custom-config [] { 'custom-config' }\n",
    )?;
    fs::write(
        config_home.join("login.nu"),
        "$env.FROM_LOGIN = 'login-val'\n",
    )?;
    fs::write(
        user_autoload_dir.join("user.nu"),
        "def from-user-autoload [] { 'user-autoload' }\n",
    )?;
    fs::write(
        vendor_autoload_dir.join("vendor.nu"),
        "def from-vendor-autoload [] { 'vendor-autoload' }\n",
    )?;

    // Loads env.nu, config.nu, user & vendor autoload scripts, sets is-interactive, skips login.nu.
    let output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .args([
            "-c",
            r#"$"($env.FROM_ENV)|(from-config-alias)|(from-user-autoload)|(from-vendor-autoload)|('FROM_LOGIN' in $env)|($nu.is-interactive)""#,
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu -i -c should load env, config, and autoload; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "env-val|config:alias|user-autoload|vendor-autoload|false|true",
        "stderr={stderr}"
    );

    // `-i --config custom.nu -c` uses the override instead of default config.nu while still
    // loading env.nu and autoload dirs.
    let custom_cfg_output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "--config-home"])
        .arg(&config_home)
        .arg("--config")
        .arg(&custom_config)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .args([
            "-c",
            r#"$"($env.FROM_ENV)|(from-custom-config)|(scope aliases | where name == from-config-alias | is-empty)|(from-user-autoload)|(from-vendor-autoload)""#,
        ])
        .output()?;
    let custom_cfg_stderr = String::from_utf8_lossy(&custom_cfg_output.stderr);
    assert!(
        custom_cfg_output.status.success(),
        "nu -i --config custom.nu -c should load custom config with env and autoload; stderr={custom_cfg_stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&custom_cfg_output.stdout).trim(),
        "env-val|custom-config|true|user-autoload|vendor-autoload",
        "stderr={custom_cfg_stderr}"
    );

    // Adding `--login` also loads login.nu.
    let login_output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "-l", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .args(["-c", r#"$"($env.FROM_LOGIN)|(from-user-autoload)""#])
        .output()?;
    let login_stderr = String::from_utf8_lossy(&login_output.stderr);
    assert!(
        login_output.status.success(),
        "nu -i -l -c should also load login.nu; stderr={login_stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&login_output.stdout).trim(),
        "login-val|user-autoload",
        "stderr={login_stderr}"
    );

    // `--no-config-file` (`-n`) skips all startup files even with `-i`.
    let no_cfg_output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "-n", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .args([
            "-c",
            r#"$"('FROM_ENV' in $env)|('FROM_LOGIN' in $env)|(scope aliases | where name == from-config-alias | is-empty)|(scope commands | where name == from-user-autoload | is-empty)|(scope commands | where name == from-vendor-autoload | is-empty)""#,
        ])
        .output()?;
    let no_cfg_stderr = String::from_utf8_lossy(&no_cfg_output.stderr);
    assert!(
        no_cfg_output.status.success(),
        "nu -i -n -c should skip startup files; stderr={no_cfg_stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&no_cfg_output.stdout).trim(),
        "false|false|true|true|true",
        "stderr={no_cfg_stderr}"
    );

    Ok(())
}

/// `nu -i script.nu` must load `env.nu`, `config.nu`, and autoload dirs without loading `login.nu`,
/// load `login.nu` when combined with `-l` (while plain `-l script.nu` still skips user config),
/// and resolve relative script paths against the launch working directory even if `config.nu` runs
/// `cd` (#7442).
#[test]
#[deps(NU)]
fn interactive_script_loads_config_and_autoload_and_survives_cd(playground: Playground) -> Result {
    let config_home = playground.path().join("config-home");
    let user_autoload_dir = config_home.join("autoload");
    let vendor_autoload_dir = playground.path().join("vendor-autoload");
    let work = playground.path().join("work");
    let elsewhere = playground.path().join("elsewhere");
    fs::create_dir_all(&user_autoload_dir)?;
    fs::create_dir_all(&vendor_autoload_dir)?;
    fs::create_dir_all(&work)?;
    fs::create_dir_all(&elsewhere)?;

    fs::write(config_home.join("env.nu"), "$env.FROM_ENV = 'env-val'\n")?;
    let cd_config = format!(
        "cd r#'{}'#\ndef from-config [] {{ 'config-val' }}\n",
        elsewhere.display()
    );
    fs::write(config_home.join("config.nu"), &cd_config)?;
    fs::write(
        config_home.join("login.nu"),
        "$env.FROM_LOGIN = 'login-val'\n",
    )?;
    fs::write(
        user_autoload_dir.join("user.nu"),
        "def from-user-autoload [] { 'user-autoload' }\n",
    )?;
    fs::write(
        vendor_autoload_dir.join("vendor.nu"),
        "def from-vendor-autoload [] { 'vendor-autoload' }\n",
    )?;

    let work_script = work.join("s.nu");
    fs::write(
        &work_script,
        r#"[
    $"work|($env.FROM_ENV)|(from-config)|(from-user-autoload)|(from-vendor-autoload)|($env.FROM_LOGIN? | default 'none')|($nu.is-interactive)|($nu.is-login)"
    $env.CURRENT_FILE
    $env.FILE_PWD
] | str join "\n""#,
    )?;
    fs::write(elsewhere.join("s.nu"), "'elsewhere'\n")?;

    fs::write(work.join("which.nu"), "'work'\n")?;
    fs::write(elsewhere.join("which.nu"), "'elsewhere'\n")?;
    fs::write(
        work.join("no_config.nu"),
        r#"$"('FROM_ENV' in $env)|('FROM_LOGIN' in $env)|(scope commands | where name == from-config | is-empty)|(scope commands | where name == from-user-autoload | is-empty)|(scope commands | where name == from-vendor-autoload | is-empty)""#,
    )?;

    // `nu -i ./s.nu` runs work/s.nu (not elsewhere/s.nu) with env, config, and autoload loaded,
    // skips login.nu, and keeps `$env.CURRENT_FILE` / `$env.FILE_PWD` pointing at `work`.
    let output = isolated_nu_command(playground.path())?
        .current_dir(&work)
        .args(["-i", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .arg("./s.nu")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "nu -i ./s.nu should load config/autoload and find launch-relative script; stderr={stderr}"
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout={stdout:?}, stderr={stderr}");
    assert_eq!(
        lines[0], "work|env-val|config-val|user-autoload|vendor-autoload|none|true|false",
        "stderr={stderr}"
    );
    assert!(
        Path::new(lines[1]).is_absolute(),
        "CURRENT_FILE={}",
        lines[1]
    );
    assert!(Path::new(lines[2]).is_absolute(), "FILE_PWD={}", lines[2]);
    assert_eq!(
        fs::canonicalize(lines[1])?,
        fs::canonicalize(&work_script)?,
        "CURRENT_FILE should point to work/s.nu"
    );
    assert_eq!(
        fs::canonicalize(lines[2])?,
        fs::canonicalize(&work)?,
        "FILE_PWD should point to work"
    );

    // `nu -i -l ./s.nu` also loads `login.nu` consistently with `nu -i -l -c` and REPL.
    let login_script = isolated_nu_command(playground.path())?
        .current_dir(&work)
        .args(["-i", "-l", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .arg("./s.nu")
        .output()?;
    let login_stdout = String::from_utf8_lossy(&login_script.stdout);
    let login_stderr = String::from_utf8_lossy(&login_script.stderr);
    assert!(
        login_script.status.success(),
        "nu -i -l ./s.nu should load login.nu too; stderr={login_stderr}"
    );
    assert_eq!(
        login_stdout.lines().next(),
        Some("work|env-val|config-val|user-autoload|vendor-autoload|login-val|true|true"),
        "stderr={login_stderr}"
    );

    // Explicit `--config` with `cd` also resolves relative scripts against launch cwd.
    let explicit_cfg = isolated_nu_command(playground.path())?
        .current_dir(&work)
        .arg("--config-home")
        .arg(&config_home)
        .arg("--config")
        .arg(config_home.join("config.nu"))
        .arg("./which.nu")
        .output()?;
    let explicit_stderr = String::from_utf8_lossy(&explicit_cfg.stderr);
    assert!(
        explicit_cfg.status.success(),
        "nu --config ./which.nu should succeed; stderr={explicit_stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&explicit_cfg.stdout).trim(),
        "work",
        "stderr={explicit_stderr}"
    );

    // Plain `-l script.nu` (without `-i`) preserves existing behavior and skips user config.
    let plain_login = isolated_nu_command(playground.path())?
        .current_dir(&work)
        .args(["-l", "--config-home"])
        .arg(&config_home)
        .env("NU_VENDOR_AUTOLOAD_DIR", &vendor_autoload_dir)
        .arg("./no_config.nu")
        .output()?;
    let plain_login_stderr = String::from_utf8_lossy(&plain_login.stderr);
    assert!(
        plain_login.status.success(),
        "nu -l ./no_config.nu should succeed without loading user config; stderr={plain_login_stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&plain_login.stdout).trim(),
        "false|false|true|true|true",
        "stderr={plain_login_stderr}"
    );

    Ok(())
}

/// Prints whether the `dc-glob` experimental option is on.
const DC_GLOB_ENABLED: &str =
    "debug experimental-options | where identifier == dc-glob | get 0.enabled";

/// Interactive commands and scripts load user config, so they must respect
/// `NU_EXPERIMENTAL_OPTIONS` unless `--no-config-file` is passed (#7442).
#[rstest]
#[case::interactive_command(&["-i", "-c", DC_GLOB_ENABLED], "true")]
#[case::interactive_script(&["-i", "check_exp.nu"], "true")]
#[case::interactive_no_config(&["-i", "-n", "-c", DC_GLOB_ENABLED], "false")]
#[case::command(&["-c", DC_GLOB_ENABLED], "false")]
#[case::script(&["check_exp.nu"], "false")]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_commands_and_scripts_respect_experimental_options(
    #[case] args: &[&str],
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    let config_home = playground.path().join("config-home");
    fs::create_dir_all(&config_home)?;
    fs::write(
        playground.path().join("check_exp.nu"),
        format!("{DC_GLOB_ENABLED}\n"),
    )?;

    let output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .arg("--config-home")
        .arg(&config_home)
        .args(args)
        .env("NU_EXPERIMENTAL_OPTIONS", "dc-glob")
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        expected,
        "stderr={stderr}"
    );
    Ok(())
}

/// Interactive commands and scripts scaffold a missing new XDG config directory, so they must
/// emit the old-config-dir migration warning before doing so (#7442).
#[cfg(unix)]
#[test]
#[deps(NU)]
fn interactive_commands_and_scripts_emit_old_config_dir_migration_warning(
    playground: Playground,
) -> Result {
    let home = playground.path().join("home");
    let xdg_cmd = playground.path().join("xdg-cmd");
    #[cfg(target_os = "macos")]
    let old_config = home
        .join("Library")
        .join("Application Support")
        .join("nushell");
    #[cfg(not(target_os = "macos"))]
    let old_config = home.join(".config").join("nushell");

    fs::create_dir_all(&old_config)?;
    fs::write(old_config.join("config.nu"), "")?;

    // Plain `-c` leaves the new config dir alone and stays silent.
    let plain = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-c", "print hi"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cmd)
        .output()?;
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(plain.status.success(), "stderr={plain_stderr}");
    assert!(
        !plain_stderr.contains("XDG_CONFIG_HOME has been set"),
        "plain -c should not warn; stderr={plain_stderr}"
    );
    assert!(!xdg_cmd.join("nushell").exists());

    // `-i -n -c` skips config loading and must neither warn nor scaffold.
    let no_cfg = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "-n", "-c", "print hi"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cmd)
        .output()?;
    let no_cfg_stderr = String::from_utf8_lossy(&no_cfg.stderr);
    assert!(no_cfg.status.success(), "stderr={no_cfg_stderr}");
    assert!(
        !no_cfg_stderr.contains("XDG_CONFIG_HOME has been set"),
        "-i -n -c should not warn; stderr={no_cfg_stderr}"
    );
    assert!(!xdg_cmd.join("nushell").exists());

    // `-i -c` scaffolds the new config dir, so it must print the migration warning.
    let interactive_cmd = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .args(["-i", "-c", "print hi"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cmd)
        .output()?;
    let cmd_stderr = String::from_utf8_lossy(&interactive_cmd.stderr);
    assert!(interactive_cmd.status.success(), "stderr={cmd_stderr}");
    assert!(
        cmd_stderr.contains("XDG_CONFIG_HOME has been set"),
        "-i -c must emit migration warning; stderr={cmd_stderr}"
    );
    assert!(
        xdg_cmd.join("nushell").join("config.nu").exists(),
        "-i -c should scaffold config.nu in the new XDG config dir"
    );

    Ok(())
}

/// Broken default `env.nu` / `config.nu` must report errors and let `-i -c`, `-i script.nu`,
/// and `-l -c` continue (matching the REPL), while explicit `--config` stays strict (#7442).
#[rstest]
#[case::interactive_command(&["-i", "-c", "print hi"], true)]
#[case::interactive_script(&["-i", "hi.nu"], true)]
#[case::login_command(&["-l", "-c", "print hi"], true)]
#[case::explicit_config(&["--config", "bad.nu", "-c", "print hi"], false)]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_and_login_commands_continue_after_broken_default_config(
    #[case] args: &[&str],
    #[case] expect_success: bool,
    #[ignore] playground: Playground,
) -> Result {
    let config_home = playground.path().join("config-home");
    fs::create_dir_all(&config_home)?;
    fs::write(
        config_home.join("env.nu"),
        "let x = (error make {msg: 'boom in env.nu'})\n",
    )?;
    fs::write(
        config_home.join("config.nu"),
        "let x = (error make {msg: 'boom in config.nu'})\n",
    )?;
    fs::write(
        playground.path().join("bad.nu"),
        "let x = (error make {msg: 'boom in config.nu'})\n",
    )?;
    fs::write(playground.path().join("hi.nu"), "print hi\n")?;

    let output = isolated_nu_command(playground.path())?
        .current_dir(playground.path())
        .arg("--config-home")
        .arg(&config_home)
        .args(args)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stderr.contains("boom in config.nu"),
        "expected config.nu error; stderr={stderr}"
    );
    if expect_success {
        assert!(output.status.success(), "stderr={stderr}");
        assert!(
            stderr.contains("boom in env.nu"),
            "expected env.nu error; stderr={stderr}"
        );
        assert_eq!(stdout.trim(), "hi", "stderr={stderr}");
    } else {
        assert!(
            !output.status.success(),
            "expected strict failure; stdout={stdout}, stderr={stderr}"
        );
        assert!(
            !stdout.contains("hi"),
            "strict mode should stop before running command; stdout={stdout}"
        );
    }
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
