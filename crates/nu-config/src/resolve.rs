use crate::env_access::EnvAccess;
use crate::errors::{ConfigError, ConfigWarning};
use crate::overrides::CliOverrides;
use crate::paths::{ConfigPath, NushellConfigDirs};
#[cfg(unix)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// One-shot entry point for resolving all Nushell configuration paths.
///
/// Call this once at startup and store the result in `EngineState.config_dirs`.
/// Every downstream consumer (`create_nu_constant`, config-file loading,
/// history backend, etc.) reads from that struct instead of re-resolving.
///
/// # Resolution order
///
/// For each path, the priority is:
/// 1. CLI override ([`CliOverrides`])
/// 2. Corresponding XDG environment variable
/// 3. Platform default via the [`EnvAccess`] seam
///
/// # Errors
///
/// Returns [`ConfigError`] if no config directory can be determined.
/// Non-fatal warnings (e.g. an empty XDG config dir) are returned in the
/// [`ConfigWarning`] vec.
pub fn resolve_paths(
    env: &impl EnvAccess,
    cli: &CliOverrides,
) -> Result<(NushellConfigDirs, Vec<ConfigWarning>), ConfigError> {
    let mut warnings = Vec::new();

    // ── config_home ──────────────────────────────────────────────────────
    let (config_home, config_home_source) = resolve_config_home_with_source(env, cli)?;

    // ── config_file / env_file ───────────────────────────────────────────
    let config_file = config_path_from_cli(cli.config_file.as_ref(), config_home.join("config.nu"));
    let env_file = config_path_from_cli(cli.env_file.as_ref(), config_home.join("env.nu"));

    // ── data_home ────────────────────────────────────────────────────────
    let data_home = resolve_xdg_base(env, "XDG_DATA_HOME", |e| e.data_dir())
        .unwrap_or_else(|| config_home.join("data"))
        .join("nushell");

    // ── cache_home ───────────────────────────────────────────────────────
    let cache_home = resolve_xdg_base(env, "XDG_CACHE_HOME", |e| e.cache_dir())
        .unwrap_or_else(|| config_home.join("cache"))
        .join("nushell");

    // ── home_dir ─────────────────────────────────────────────────────────
    // A missing home is not fatal: a user without one can still keep config
    // under XDG_CONFIG_HOME, so leave it empty and let `$nu.home-dir` report it.
    let home_dir = env.home_dir().unwrap_or_default();

    // ── vendor_autoload_dirs ─────────────────────────────────────────────
    let vendor_autoload_dirs =
        resolve_vendor_autoload_dirs(env, option_env!("NU_VENDOR_AUTOLOAD_DIR"));

    // ── user_autoload_dirs ───────────────────────────────────────────────
    let user_autoload_dirs = vec![config_home.join("autoload")];

    // ── plugin_file ──────────────────────────────────────────────────────
    #[cfg(feature = "plugin")]
    let plugin_file = config_path_from_cli(
        cli.plugin_file.as_ref(),
        config_home.join("plugin.msgpackz"),
    );

    // ── XDG validation (moved from main.rs) ──────────────────────────────
    // Warn only when we fell back to the platform default because XDG was
    // set but unusable (relative / non-absolute). Do not warn when CLI
    // `--config-home` simply took priority over a valid XDG value.
    if matches!(config_home_source, ConfigHomeSource::PlatformDefault)
        && let Some(xdg_raw) = env.var("XDG_CONFIG_HOME")
        && !xdg_raw.is_empty()
    {
        warnings.push(ConfigWarning::XdgConfigIgnored {
            xdg: xdg_raw,
            resolved: config_home.clone(),
        });
    }

    // If XDG_CONFIG_HOME was used but the old dir still has files while
    // the new one is empty, warn about the migration.
    if matches!(config_home_source, ConfigHomeSource::Xdg)
        && let Some(old_config) = env.config_dir().map(|p| p.join("nushell"))
    {
        let new_config_empty = config_home
            .read_dir()
            .map_or(true, |mut dir| dir.next().is_none());
        let old_config_empty = old_config
            .read_dir()
            .map_or(true, |mut dir| dir.next().is_none());
        if !old_config_empty && new_config_empty {
            warnings.push(ConfigWarning::OldConfigDirHasFiles {
                old: old_config,
                new: config_home.clone(),
            });
        }
    }

    Ok((
        NushellConfigDirs {
            config_home: config_home.clone(),
            config_file,
            env_file,
            data_home,
            cache_home,
            home_dir,
            vendor_autoload_dirs,
            user_autoload_dirs,
            #[cfg(feature = "plugin")]
            plugin_file,
        },
        warnings,
    ))
}

// ─── Internal helpers ─────────────────────────────────────────────────────

/// Build a [`ConfigPath`] from an optional CLI path and a default path.
///
/// Centralizes the Default vs Override decision so resolve sites stay DRY.
fn config_path_from_cli(cli: Option<&PathBuf>, default: PathBuf) -> ConfigPath {
    match cli {
        Some(path) => ConfigPath::Override(path.clone()),
        None => ConfigPath::Default(default),
    }
}

/// Where the resolved config home came from.
///
/// Used to decide which non-fatal XDG warnings apply. CLI override must not
/// be treated as “XDG was invalid.”
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigHomeSource {
    /// `--config-home` CLI flag.
    Cli,
    /// Absolute non-empty `$XDG_CONFIG_HOME`.
    Xdg,
    /// Platform config dir fallback (dirs crate / no usable XDG).
    PlatformDefault,
}

/// Resolve the nushell config directory and record which source won.
fn resolve_config_home_with_source(
    env: &impl EnvAccess,
    cli: &CliOverrides,
) -> Result<(PathBuf, ConfigHomeSource), ConfigError> {
    // 1. CLI override takes highest priority.
    if let Some(ref home) = cli.config_home {
        return Ok((home.clone(), ConfigHomeSource::Cli));
    }

    // 2. XDG_CONFIG_HOME env var.
    if let Some(xdg) = env.var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
        && Path::new(&xdg).is_absolute()
    {
        let mut home = PathBuf::from(xdg);
        home.push("nushell");
        return Ok((home, ConfigHomeSource::Xdg));
    }

    // 3. Platform default.
    let base = env.config_dir().ok_or(ConfigError::ConfigDirNotFound)?;
    Ok((base.join("nushell"), ConfigHomeSource::PlatformDefault))
}

/// Resolve an XDG base directory (CONFIG, DATA, CACHE) with fallback.
fn resolve_xdg_base<E: EnvAccess>(
    env: &E,
    var_name: &str,
    fallback: impl FnOnce(&E) -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(val) = env.var(var_name)
        && !val.is_empty()
        && Path::new(&val).is_absolute()
    {
        return Some(PathBuf::from(val));
    }
    fallback(env)
}

/// Resolve vendor autoload directories.
///
/// Order is load order: earlier entries run first, later entries can override.
/// On Unix, `XDG_DATA_DIRS` entries are **reversed** so that earlier entries
/// in the env var have higher precedence (standard XDG behavior).
///
/// This logic was moved from `nu-protocol/src/eval_const.rs` /
/// `get_vendor_autoload_dirs()` so that all path resolution is in one place.
fn resolve_vendor_autoload_dirs(env: &impl EnvAccess, packaged: Option<&str>) -> Vec<PathBuf> {
    let into_autoload_path = |mut path: PathBuf| {
        path.push("nushell");
        path.push("vendor");
        path.push("autoload");
        path
    };

    let mut dirs = Vec::new();

    // Later entries have higher precedence, so a duplicate keeps its last
    // position: remove any earlier occurrence and push it at the end.
    let append = |dirs: &mut Vec<PathBuf>, path: PathBuf| {
        dirs.retain(|existing| existing != &path);
        dirs.push(path);
    };

    #[cfg(target_os = "macos")]
    std::iter::once("/Library/Application Support")
        .map(PathBuf::from)
        .map(&into_autoload_path)
        .for_each(|path| append(&mut dirs, path));

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let data_dirs: OsString = env
            .var_os("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                option_env!("PREFIX").map_or_else(
                    || OsString::from("/usr/local/share/:/usr/share/"),
                    |prefix| {
                        if prefix.ends_with("local") {
                            OsString::from(format!("{prefix}/share"))
                        } else {
                            OsString::from(format!("{prefix}/local/share:{prefix}/share"))
                        }
                    },
                )
            });

        // The XDG Base Directory Specification requires every entry to be
        // absolute. Ignore invalid entries rather than interpreting them
        // relative to the current working directory.
        //
        // Reverse so earlier XDG_DATA_DIRS entries load later and win.
        data_dirs
            .as_encoded_bytes()
            .split(|b| *b == b':')
            .map(|split| PathBuf::from(std::ffi::OsStr::from_bytes(split)))
            .filter(|path| path.is_absolute())
            .map(&into_autoload_path)
            .rev()
            .for_each(|path| append(&mut dirs, path));
    }

    #[cfg(windows)]
    {
        if let Some(path) = env.program_data_dir() {
            append(&mut dirs, into_autoload_path(path));
        }
    }

    // Compile-time NU_VENDOR_AUTOLOAD_DIR: baked into the binary when `nu` is
    // built (e.g. distro packaging). Inserted before the data-home path so
    // packaged vendor scripts load early. Keep any position set by XDG.
    if let Some(path) = packaged.map(PathBuf::from)
        && path.is_absolute()
        && !dirs.contains(&path)
    {
        dirs.push(path);
    }

    if let Some(data_dir) = resolve_xdg_base(env, "XDG_DATA_HOME", |e| e.data_dir()) {
        append(&mut dirs, into_autoload_path(data_dir));
    }

    // Runtime NU_VENDOR_AUTOLOAD_DIR: process environment when `nu` starts.
    // Inserted last so a user/admin can override compile-time and data-home
    // vendor dirs without rebuilding. Same path as compile-time is deduped by
    // `append`. Not the same source as `option_env!` above.
    if let Some(path) = env.var_os("NU_VENDOR_AUTOLOAD_DIR").map(PathBuf::from)
        && path.is_absolute()
    {
        append(&mut dirs, path);
    }

    // Cover platform fallbacks (including Windows ProgramData), compile-time
    // PREFIX defaults, and any future source before exposing these paths via $nu.
    dirs.retain(|path| path.is_absolute());
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_access::TestEnv;
    use std::collections::HashMap;

    /// Helper: an absolute path for use in tests, on any platform.
    fn abs_path(components: &[&str]) -> PathBuf {
        let mut p = std::env::temp_dir();
        for c in components {
            p.push(c);
        }
        p
    }

    fn test_env_with_platform(vars: HashMap<String, String>) -> TestEnv {
        let config = abs_path(&["nu-config-test-config"]);
        let data = abs_path(&["nu-config-test-data"]);
        let cache = abs_path(&["nu-config-test-cache"]);
        let home = abs_path(&["nu-config-test-home"]);
        TestEnv::new(vars)
            .with_config_dir(config)
            .with_data_dir(data)
            .with_cache_dir(cache)
            .with_home_dir(home)
    }

    #[test]
    fn test_resolve_paths_uses_xdg_config_home() {
        let xdg_base = abs_path(&["xdg-test"]);
        let xdg_str = xdg_base.to_string_lossy().to_string();

        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), xdg_str);
        let env = test_env_with_platform(vars);
        let (dirs, _warnings) =
            resolve_paths(&env, &CliOverrides::default()).expect("resolve should succeed");

        let expected_home = xdg_base.join("nushell");
        assert_eq!(dirs.config_home, expected_home);
        assert_eq!(
            dirs.config_file,
            ConfigPath::Default(expected_home.join("config.nu"))
        );
        assert_eq!(
            dirs.env_file,
            ConfigPath::Default(expected_home.join("env.nu"))
        );
        assert!(!dirs.config_file.is_override());
        assert!(!dirs.env_file.is_override());
    }

    #[test]
    fn test_resolve_paths_config_home_override() {
        let ignored = abs_path(&["xdg-ignored"]).to_string_lossy().to_string();
        let override_path = abs_path(&["my-override"]);

        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), ignored);
        let env = test_env_with_platform(vars);
        let cli = CliOverrides {
            config_home: Some(override_path.clone()),
            ..Default::default()
        };
        let (dirs, warnings) = resolve_paths(&env, &cli).expect("resolve should succeed");
        assert_eq!(dirs.config_home, override_path);
        assert_eq!(
            dirs.config_file,
            ConfigPath::Default(override_path.join("config.nu"))
        );
        assert_eq!(
            dirs.user_autoload_dirs,
            vec![override_path.join("autoload")]
        );
        // CLI wins over a valid absolute XDG — must not claim XDG was invalid.
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::XdgConfigIgnored { .. })),
            "unexpected XdgConfigIgnored with --config-home: {warnings:?}"
        );
    }

    #[test]
    fn test_cli_config_home_suppresses_xdg_ignored_even_with_relative_xdg() {
        let override_path = abs_path(&["cli-wins"]);
        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), "relative/path".into());
        let env = test_env_with_platform(vars);
        let cli = CliOverrides {
            config_home: Some(override_path.clone()),
            ..Default::default()
        };
        let (dirs, warnings) = resolve_paths(&env, &cli).expect("resolve should succeed");
        assert_eq!(dirs.config_home, override_path);
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::XdgConfigIgnored { .. })),
            "CLI override should not emit XdgConfigIgnored: {warnings:?}"
        );
    }

    #[test]
    fn test_cli_dot_config_home_has_no_curdir_in_derived_paths() {
        let cwd = abs_path(&["dot-config-home-cwd"]);
        let cli = CliOverrides::from_path_strings(
            Some("."),
            None,
            None,
            #[cfg(feature = "plugin")]
            None,
            &cwd,
        );
        let env = test_env_with_platform(HashMap::new());
        let (dirs, _) = resolve_paths(&env, &cli).expect("resolve should succeed");
        assert_eq!(dirs.config_home, cwd);
        assert_eq!(
            dirs.env_file.as_path(),
            cwd.join("env.nu").as_path(),
            "env path must not contain a /./ segment"
        );
        assert_eq!(dirs.user_autoload_dirs, vec![cwd.join("autoload")]);
        assert!(
            !dirs
                .env_file
                .as_path()
                .components()
                .any(|c| { matches!(c, std::path::Component::CurDir) })
        );
    }

    #[test]
    fn test_resolve_paths_cli_config_file_override() {
        let custom_root = abs_path(&["custom", "path"]);

        let env = test_env_with_platform(HashMap::new());
        let cli = CliOverrides {
            config_file: Some(custom_root.join("config.nu")),
            env_file: Some(custom_root.join("env.nu")),
            ..Default::default()
        };
        let (dirs, _warnings) = resolve_paths(&env, &cli).expect("resolve should succeed");
        assert_eq!(
            dirs.config_file,
            ConfigPath::Override(custom_root.join("config.nu"))
        );
        assert_eq!(
            dirs.env_file,
            ConfigPath::Override(custom_root.join("env.nu"))
        );
        assert!(dirs.config_file.is_override());
        assert!(dirs.env_file.is_override());
    }

    #[test]
    fn test_resolve_paths_empty_xdg_falls_back() {
        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), "".into());
        let env = test_env_with_platform(vars);
        let (dirs, warnings) =
            resolve_paths(&env, &CliOverrides::default()).expect("empty XDG should fall back");
        assert!(dirs.config_home.ends_with("nushell"));
        // Empty string is not non-empty invalid, so no XdgConfigIgnored
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::XdgConfigIgnored { .. }))
        );
    }

    #[test]
    fn test_resolve_paths_relative_xdg_ignored() {
        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), "relative/path".into());
        let env = test_env_with_platform(vars);
        let (dirs, warnings) =
            resolve_paths(&env, &CliOverrides::default()).expect("relative XDG should be ignored");
        assert!(dirs.config_home.ends_with("nushell"));
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::XdgConfigIgnored { .. }))
        );
    }

    #[test]
    fn test_resolve_paths_missing_config_dir_errors() {
        let env = TestEnv::new(HashMap::new()).with_home_dir(abs_path(&["home"]));
        // no config_dir set → ConfigDirNotFound
        let err = resolve_paths(&env, &CliOverrides::default()).unwrap_err();
        assert_eq!(err, ConfigError::ConfigDirNotFound);
    }

    #[test]
    fn test_resolve_paths_missing_home_keeps_xdg_config() {
        let xdg_base = abs_path(&["xdg-no-home"]);
        let mut vars = HashMap::new();
        vars.insert("XDG_CONFIG_HOME".into(), xdg_base.to_string_lossy().into());
        // no home_dir and no platform config_dir set
        let env = TestEnv::new(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default())
            .expect("missing home should not discard XDG config");
        assert_eq!(dirs.config_home, xdg_base.join("nushell"));
        assert_eq!(dirs.home_dir, PathBuf::new());
    }

    #[cfg(unix)]
    #[test]
    fn test_vendor_autoload_xdg_data_dirs_reversed() {
        let mut vars = HashMap::new();
        vars.insert("XDG_DATA_DIRS".into(), "/first/share:/second/share".into());
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();

        let first = PathBuf::from("/first/share/nushell/vendor/autoload");
        let second = PathBuf::from("/second/share/nushell/vendor/autoload");

        let first_idx = dirs
            .vendor_autoload_dirs
            .iter()
            .position(|p| p == &first)
            .expect("first dir present");
        let second_idx = dirs
            .vendor_autoload_dirs
            .iter()
            .position(|p| p == &second)
            .expect("second dir present");

        // Reversed: second appears before first so first wins when loading.
        assert!(
            second_idx < first_idx,
            "expected reverse order, got: {:?}",
            dirs.vendor_autoload_dirs
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_vendor_autoload_packaged_dir_keeps_xdg_priority() {
        let mut vars = HashMap::new();
        vars.insert("XDG_DATA_DIRS".into(), "/admin:/opt/homebrew/share".into());
        let env = test_env_with_platform(vars);
        let packaged = "/opt/homebrew/share/nushell/vendor/autoload";
        let dirs = resolve_vendor_autoload_dirs(&env, Some(packaged));
        let admin = PathBuf::from("/admin/nushell/vendor/autoload");
        let packaged = PathBuf::from(packaged);
        let selected: Vec<_> = dirs
            .iter()
            .filter(|p| **p == packaged || **p == admin)
            .collect();
        assert_eq!(selected, [&packaged, &admin]);
    }

    #[cfg(unix)]
    #[test]
    fn test_vendor_autoload_duplicate_xdg_data_dirs_keeps_highest_precedence() {
        let mut vars = HashMap::new();
        vars.insert(
            "XDG_DATA_DIRS".into(),
            "/first/share:/second/share:/first/share".into(),
        );
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();

        let first = PathBuf::from("/first/share/nushell/vendor/autoload");
        let second = PathBuf::from("/second/share/nushell/vendor/autoload");

        let selected: Vec<_> = dirs
            .vendor_autoload_dirs
            .iter()
            .filter(|path| *path == &first || *path == &second)
            .collect();
        assert_eq!(selected, [&second, &first]);
    }

    #[cfg(unix)]
    #[test]
    fn test_vendor_autoload_runtime_override_wins_over_duplicate_xdg_dir() {
        let override_dir = PathBuf::from("/first/share/nushell/vendor/autoload");
        let mut vars = HashMap::new();
        vars.insert("XDG_DATA_DIRS".into(), "/second/share:/first/share".into());
        vars.insert(
            "NU_VENDOR_AUTOLOAD_DIR".into(),
            override_dir.to_string_lossy().into_owned(),
        );
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();

        assert_eq!(dirs.vendor_autoload_dirs.last(), Some(&override_dir));
    }

    #[cfg(unix)]
    #[test]
    fn test_vendor_autoload_ignores_invalid_xdg_data_dirs() {
        let first = abs_path(&["first", "share"]);
        let second = abs_path(&["second", "share"]);
        let mut vars = HashMap::new();
        vars.insert(
            "XDG_DATA_DIRS".into(),
            format!(
                "relative:{}::./also-relative:{}:",
                first.display(),
                second.display()
            ),
        );
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();

        let first = first.join("nushell/vendor/autoload");
        let second = second.join("nushell/vendor/autoload");
        let mut expected = Vec::new();
        #[cfg(target_os = "macos")]
        expected.push(PathBuf::from(
            "/Library/Application Support/nushell/vendor/autoload",
        ));
        expected.extend([second, first]);
        if let Some(path) = option_env!("NU_VENDOR_AUTOLOAD_DIR").map(PathBuf::from)
            && path.is_absolute()
            && !expected.contains(&path)
        {
            expected.push(path);
        }
        let data_home_autoload =
            abs_path(&["nu-config-test-data", "nushell", "vendor", "autoload"]);
        if !expected.contains(&data_home_autoload) {
            expected.push(data_home_autoload);
        }
        assert_eq!(dirs.vendor_autoload_dirs, expected);
    }

    #[cfg(unix)]
    #[test]
    fn test_empty_xdg_data_dirs_uses_default() {
        let unset = test_env_with_platform(HashMap::new());
        let mut vars = HashMap::new();
        vars.insert("XDG_DATA_DIRS".into(), String::new());
        let empty = test_env_with_platform(vars);

        let (unset_dirs, _) = resolve_paths(&unset, &CliOverrides::default()).unwrap();
        let (empty_dirs, _) = resolve_paths(&empty, &CliOverrides::default()).unwrap();
        assert_eq!(
            empty_dirs.vendor_autoload_dirs,
            unset_dirs.vendor_autoload_dirs
        );
    }

    #[test]
    fn test_vendor_autoload_requires_absolute_runtime_override() {
        let mut vars = HashMap::new();
        vars.insert("NU_VENDOR_AUTOLOAD_DIR".into(), "relative/autoload".into());
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert!(
            !dirs
                .vendor_autoload_dirs
                .contains(&PathBuf::from("relative/autoload"))
        );

        let absolute = abs_path(&["vendor-autoload"]);
        let mut vars = HashMap::new();
        vars.insert(
            "NU_VENDOR_AUTOLOAD_DIR".into(),
            absolute.to_string_lossy().into_owned(),
        );
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert!(dirs.vendor_autoload_dirs.contains(&absolute));
    }

    #[cfg(windows)]
    #[test]
    fn test_relative_program_data_is_not_advertised() {
        let mut vars = HashMap::new();
        vars.insert("ProgramData".into(), ".".into());
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert!(
            dirs.vendor_autoload_dirs
                .iter()
                .all(|path| path.is_absolute())
        );
        assert!(
            !dirs
                .vendor_autoload_dirs
                .contains(&PathBuf::from("./nushell/vendor/autoload"))
        );
    }

    #[test]
    fn test_data_and_cache_use_xdg_when_absolute() {
        let xdg_data = abs_path(&["xdg-data"]);
        let xdg_cache = abs_path(&["xdg-cache"]);
        let mut vars = HashMap::new();
        vars.insert(
            "XDG_DATA_HOME".into(),
            xdg_data.to_string_lossy().into_owned(),
        );
        vars.insert(
            "XDG_CACHE_HOME".into(),
            xdg_cache.to_string_lossy().into_owned(),
        );
        let env = test_env_with_platform(vars);
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert_eq!(dirs.data_home, xdg_data.join("nushell"));
        assert_eq!(dirs.cache_home, xdg_cache.join("nushell"));
    }

    #[test]
    fn test_data_and_cache_fall_back_under_config_home() {
        let env = test_env_with_platform(HashMap::new());
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert!(dirs.data_home.ends_with("nushell"));
        assert!(dirs.cache_home.ends_with("nushell"));
        assert!(dirs.is_resolved());
    }

    #[test]
    fn test_user_autoload_is_under_config_home() {
        let env = test_env_with_platform(HashMap::new());
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert_eq!(
            dirs.user_autoload_dirs,
            vec![dirs.config_home.join("autoload")]
        );
    }

    #[test]
    fn test_config_path_from_cli_helper() {
        let default = PathBuf::from("/default/config.nu");
        assert_eq!(
            config_path_from_cli(None, default.clone()),
            ConfigPath::Default(default)
        );
        let custom = PathBuf::from("/custom.nu");
        assert_eq!(
            config_path_from_cli(Some(&custom), PathBuf::from("/unused")),
            ConfigPath::Override(custom)
        );
    }

    #[cfg(feature = "plugin")]
    #[test]
    fn test_plugin_file_default_and_override() {
        let env = test_env_with_platform(HashMap::new());
        let (dirs, _) = resolve_paths(&env, &CliOverrides::default()).unwrap();
        assert!(!dirs.plugin_file.is_override());
        assert_eq!(
            dirs.plugin_file.as_path(),
            dirs.config_home.join("plugin.msgpackz")
        );

        let custom = abs_path(&["plug", "registry.msgpackz"]);
        let cli = CliOverrides {
            plugin_file: Some(custom.clone()),
            ..Default::default()
        };
        let (dirs, _) = resolve_paths(&env, &cli).unwrap();
        assert_eq!(dirs.plugin_file, ConfigPath::Override(custom));
    }
}
