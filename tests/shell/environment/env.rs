use nu_test_support::prelude::*;
use pretty_assertions::assert_eq;
use rstest::rstest;

#[test]
fn env_shorthand() -> Result {
    test().run("FOO=bar echo $env.FOO").expect_value_eq("bar")
}

#[test]
fn env_shorthand_with_equals() -> Result {
    test()
        .run("RUST_LOG=my_module=info $env.RUST_LOG")
        .expect_value_eq("my_module=info")
}

#[test]
fn env_shorthand_with_interpolation() -> Result {
    let code = r#"
        let num = 123
        FOO=$"($num) bar" echo $env.FOO
    "#;

    test().run(code).expect_value_eq("123 bar")
}

#[test]
fn env_shorthand_with_expressions() -> Result {
    test().run("A=(1 + 2) $env.A").expect_value_eq(3)?;
    test().run("A=[1 2] $env.A | length").expect_value_eq(2)?;
    test().run("A={a: 1} $env.A.a").expect_value_eq(1)?;
    test().run("A=[a-z]* $env.A").expect_value_eq("[a-z]*")?;
    test().run("A={x} $env.A").expect_value_eq("{x}")?;
    Ok(())
}

#[test]
fn env_shorthand_with_comma_equals() -> Result {
    test()
        .run("RUST_LOG=info,my_module=info $env.RUST_LOG")
        .expect_value_eq("info,my_module=info")
}

#[test]
fn env_shorthand_with_comma_colons_equals() -> Result {
    test()
        .run("RUST_LOG=info,my_module=info,lib_crate::lib_mod=trace $env.RUST_LOG")
        .expect_value_eq("info,my_module=info,lib_crate::lib_mod=trace")
}

#[test]
fn env_shorthand_multi_second_with_comma_colons_equals() -> Result {
    test()
        .run("FOO=bar RUST_LOG=info,my_module=info,lib_crate::lib_mod=trace $env.FOO + $env.RUST_LOG")
        .expect_value_eq("barinfo,my_module=info,lib_crate::lib_mod=trace")
}

#[test]
fn env_shorthand_multi_first_with_comma_colons_equals() -> Result {
    test()
        .run("RUST_LOG=info,my_module=info,lib_crate::lib_mod=trace FOO=bar $env.FOO + $env.RUST_LOG")
        .expect_value_eq("barinfo,my_module=info,lib_crate::lib_mod=trace")
}

#[test]
fn env_shorthand_multi() -> Result {
    test()
        .run("FOO=bar BAR=baz $env.FOO + $env.BAR")
        .expect_value_eq("barbaz")
}

#[test]
fn env_assignment() -> Result {
    test()
        .run(r#"$env.FOOBAR = "barbaz"; $env.FOOBAR"#)
        .expect_value_eq("barbaz")
}

#[test]
fn env_assignment_with_if() -> Result {
    test()
        .run(r#"$env.FOOBAR = if 3 == 4 { "bar" } else { "baz" }; $env.FOOBAR"#)
        .expect_value_eq("baz")
}

#[test]
fn env_assignment_with_match() -> Result {
    test()
        .run("$env.FOOBAR = match 1 { 1 => { 'yes!' }, _ => { 'no!' } }; $env.FOOBAR")
        .expect_value_eq("yes!")
}

#[test]
fn mutate_env_file_pwd_env_var_fails() -> Result {
    test()
        .run("$env.FILE_PWD = 'foo'")
        .expect_error_code_eq("nu::compile::automatic_env_var_set_manually")
}

#[test]
fn load_env_file_pwd_env_var_fails() -> Result {
    test()
        .run("load-env { FILE_PWD : 'foo' }")
        .expect_error_code_eq("nu::shell::automatic_env_var_set_manually")
}

#[test]
fn load_env_pwd_env_var_fails() -> Result {
    test()
        .run("load-env { PWD : 'foo' }")
        .expect_error_code_eq("nu::shell::automatic_env_var_set_manually")
}

/// Windows ignores case in names, so this is `PWD` there. Elsewhere it's a variable of its own.
#[cfg(windows)]
#[test]
fn automatic_env_assignment_is_case_insensitive() -> Result {
    test()
        .run("$env.PwD = 'bad'")
        .expect_error_code_eq("nu::compile::automatic_env_var_set_manually")
}

/// The cases that spell a name in another case are for Windows, which ignores case in names.
#[rstest]
#[case::load_env("load-env { FILE_PWD: 'bad' }")]
#[case::hide_env("hide-env CURRENT_FILE")]
#[case::with_env("with-env { PWD: 'bad' } { null }")]
#[cfg_attr(windows, case::load_env_other_case("load-env { file_pwd: 'bad' }"))]
#[cfg_attr(windows, case::hide_env_other_case("hide-env Current_File"))]
#[cfg_attr(windows, case::with_env_other_case("with-env { pWd: 'bad' } { null }"))]
fn automatic_env_commands_reject_automatic_names(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::automatic_env_var_set_manually")
}

#[rstest]
#[case::load_env("load-env { FOO: 'after', PWD: 'bad' }")]
#[case::hide_env("hide-env FOO PWD")]
#[cfg_attr(
    windows,
    case::load_env_other_case("load-env { FOO: 'after', PwD: 'bad' }")
)]
#[cfg_attr(windows, case::hide_env_other_case("hide-env FOO PwD"))]
fn protected_env_names_are_checked_before_mutation(#[case] command: &str) -> Result {
    let code = format!("$env.FOO = 'before'; try {{ {command} }}; $env.FOO");
    test().run(code).expect_value_eq("before")
}

#[rstest]
#[case::path("load-env { FOO: 'after', PATH: 123 }")]
#[case::path_with_conversions("load-env { FOO: 'after', ENV_CONVERSIONS: {}, PATH: 123 }")]
#[case::mixed_list("load-env { FOO: 'after', path: ['/bin' 123] }")]
fn load_env_rejects_invalid_path_before_setting_vars(#[case] command: &str) -> Result {
    let code = format!(
        "$env.FOO = 'before'; $env.PATH = ['/bin']; let failed = try {{ {command}; false }} catch {{ true }}; [$failed ($env.FOO == 'before') ($env.PATH == ['/bin'])] | to nuon"
    );
    test().run(code).expect_value_eq("[true, true, true]")
}

/// A record that sets ENV_CONVERSIONS converts every variable once it's loaded, as assigning it
/// does: when a conversion fails, the loaded variables and the conversions remain.
#[test]
fn load_env_failed_conversion_keeps_env_conversions_loaded() -> Result {
    let code = "
        $env.FOO = 'before'
        let err = try {
            load-env {
                ENV_CONVERSIONS: { FOO: { from_string: {|| error make {msg: bad} } } }
                CR_KEEP: 'after'
            }
            ''
        } catch {|e| $e.msg }
        [
            ($err | str contains 'bad')
            ($env.CR_KEEP == 'after')
            ('CR_KEEP' in ($env | columns))
            ('FOO' in ($env.ENV_CONVERSIONS | columns))
        ] | to nuon
    ";

    test().run(code).expect_value_eq("[true, true, true, true]")
}

#[test]
fn load_env_keeps_valid_config_fields_on_error() -> Result {
    let code = "
        $env.config.show_banner = true
        $env.FOO = 'before'
        try { load-env { FOO: 'after', config: {show_banner: false, no_such_key: 1} } }
        [($env.FOO == 'after') $env.config.show_banner] | to nuon
    ";
    test().run(code).expect_value_eq("[true, false]")
}

#[rstest]
#[case::hide_env("hide-env config", "nu::shell::cannot_hide_config_env_var")]
#[case::load_env("load-env { config: 'bad' }", "nu::shell::invalid_config")]
#[cfg_attr(
    windows,
    case::hide_env_other_case("hide-env CoNfIg", "nu::shell::cannot_hide_config_env_var")
)]
#[cfg_attr(
    windows,
    case::load_env_other_case("load-env { CoNfIg: 'bad' }", "nu::shell::invalid_config")
)]
fn config_env_validation_errors(#[case] code: &str, #[case] error_code: &str) -> Result {
    test().run(code).expect_error_code_eq(error_code)
}

/// A spelling of `config` that is nushell's config on this platform: any case will do on Windows,
/// which ignores case in names. Elsewhere it has to be the exact name. The tests below put it in
/// place of `CONFIG_NAME`.
const CONFIG_NAME: &str = if cfg!(windows) { "CoNfIg" } else { "config" };

#[rstest]
#[case::load_env_argument(
    "
        load-env { CONFIG_NAME: { show_banner: false } }
        $env.config.show_banner == false and 'table' in $env.config
    "
)]
#[case::load_env_pipeline(
    "
        { CONFIG_NAME: { show_banner: false } } | load-env
        $env.config.show_banner == false and 'table' in $env.config
    "
)]
#[case::with_env_scoped(
    "
        let before = $env.config.show_banner
        let during = with-env { CONFIG_NAME: { show_banner: false } } {
            $env.config.show_banner == false and 'table' in $env.config
        }
        $during and $env.config.show_banner == $before
    "
)]
#[case::shorthand_record(
    "
        let cfg = { show_banner: false }
        CONFIG_NAME=$cfg do {
            $env.config.show_banner == false and 'table' in $env.config
        }
    "
)]
fn config_updates(#[case] code: &str) -> Result {
    test()
        .run(code.replace("CONFIG_NAME", CONFIG_NAME))
        .expect_value_eq(true)
}

#[rstest]
#[case::load_env(
    "
        load-env { CONFIG_NAME: { show_banner: false } }
        let names = $env | columns | where $it =~ '(?i)^config$'
        $names == [config] and ($env | get config).show_banner == false
    "
)]
#[case::with_env(
    "
        with-env { CONFIG_NAME: { show_banner: false } } {
            let names = $env | columns | where $it =~ '(?i)^config$'
            $names == [config] and ($env | get config).show_banner == false
        }
    "
)]
fn config_update_keeps_one_env_key(#[case] code: &str) -> Result {
    test()
        .run(code.replace("CONFIG_NAME", CONFIG_NAME))
        .expect_value_eq(true)
}

#[test]
#[deps(TESTBIN_ECHO_ENV)]
fn passes_with_env_env_var_to_external_process() -> Result {
    test()
        .run("with-env { FOO: foo } { echo_env FOO }")
        .expect_value_eq("foo")
}

#[cfg(any(unix, windows))]
fn non_unicode_string() -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800]) // Unpaired surrogate
    }
}

#[cfg(any(unix, windows))]
#[test]
#[deps(NU)]
fn startup_skips_non_unicode_env_vars() -> Result {
    use std::ffi::OsString;

    let invalid = non_unicode_string();
    let mut bad_name = OsString::from("NU_TEST_BAD_\n");
    bad_name.push(&invalid);
    let mut bad_value = OsString::from("private-value");
    bad_value.push(&invalid);
    let code = "
        print $env.NU_TEST_GOOD
        print ($env | columns | where $it =~ '^NU_TEST_BAD_' | length)
    ";
    let output = std::process::Command::new(NU.path())
        .env(bad_name, "private-value")
        .env("NU_TEST_BAD_VALUE", bad_value)
        .env("NU_TEST_GOOD", "café")
        .args(["-n", "-c", code])
        .output()?;

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "café\n0\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr
            .matches("Environment variable was not captured")
            .count(),
        2,
        "{stderr}"
    );
    assert!(stderr.contains("NU_TEST_BAD_\\n\u{fffd}"), "{stderr}");
    assert!(stderr.contains("NU_TEST_BAD_VALUE"), "{stderr}");
    assert!(!stderr.contains("private-value"), "{stderr}");
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
#[deps(NU, TESTBIN_ECHO_ENV)]
fn startup_keeps_valid_path_entries() -> Result {
    let path = std::env::join_paths([
        std::path::PathBuf::from("first"),
        non_unicode_string().into(),
        TESTBIN_ECHO_ENV.bin_dir(),
    ])
    .expect("valid test path list");
    let code = "
        print ($env.PATH | first)
        print ($env.PATH | length)
        ^echo_env NU_TEST_GOOD
    ";
    let output = std::process::Command::new(NU.path())
        .env("PATH", path)
        .env("NU_TEST_GOOD", "found")
        .args(["-n", "-c", code])
        .output()?;

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "first\n2\nfound\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Skipped non-Unicode directories in PATH"),
        "{stderr}"
    );
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
#[deps(NU)]
fn startup_does_not_create_an_empty_path_entry() -> Result {
    let output = std::process::Command::new(NU.path())
        .env("PATH", non_unicode_string())
        .args(["-n", "-c", "print ($env.PATH? == null)"])
        .output()?;

    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"true\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Environment variable was not captured"),
        "{stderr}"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn hides_environment_from_child() -> Result {
    let result: CompleteResult = test()
        .env("TEST", 1)
        .run(r#"nu -c 'hide-env TEST; nu -c "$env.TEST"' | complete"#)?;

    assert!(result.stdout.is_empty());
    assert!(result.stderr.contains("env_variable_not_found"));
    Ok(())
}

#[test]
#[deps(NU)]
fn has_file_pwd(playground: Playground) -> Result {
    playground.file("spam.nu", "$env.FILE_PWD")?;

    test()
        .cwd(playground.path())
        .run("nu spam.nu | to text | str trim")
        .expect_value_eq(playground.path().to_string_lossy())
}

#[test]
#[deps(NU)]
fn has_file_loc(playground: Playground) -> Result {
    playground.file("spam.nu", "$env.CURRENT_FILE")?;

    let actual: String = test()
        .cwd(playground.path())
        .run("nu spam.nu | to text | str trim")?;

    assert!(actual.ends_with("spam.nu"));
    Ok(())
}

// A file that loads another keeps its own `FILE_PWD` and `CURRENT_FILE` afterwards, and its
// caller doesn't get them, even when the loaded file activates an overlay.
#[rstest]
#[case::use_("use mods/spam.nu")]
#[case::export_use("export use mods/spam.nu")]
#[case::overlay_use("overlay use mods/spam.nu")]
#[case::overlay_use_then_hide("overlay use mods/spam.nu\noverlay hide spam")]
#[case::source_env("source-env mods/spam.nu")]
#[case::source_overlay_new("source mods/new_overlay.nu")]
#[case::source_overlay_hide("overlay new foo\nsource mods/hide_foo.nu")]
#[case::source_overlay_hide_then_use("overlay new foo\nsource mods/hide_foo.nu\noverlay use foo")]
fn file_vars_return_to_the_loading_file(
    #[case] load: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "scripts/mods/spam.nu",
        "export-env { $env.SEEN = $env.FILE_PWD }",
    )?;
    playground.file("scripts/mods/new_overlay.nu", "overlay new foo")?;
    playground.file("scripts/mods/hide_foo.nu", "overlay hide foo")?;
    playground.file(
        "scripts/outer.nu",
        format!("{load}\n$env.OUTER = [$env.FILE_PWD $env.CURRENT_FILE]"),
    )?;

    // Join one component at a time: `playground.file` keeps the `/` in its returned path,
    // while nu reports `CURRENT_FILE` with the platform separator.
    let scripts = playground.path().join("scripts");
    let mut tester = test().cwd(playground.path());
    let () = tester.run("source scripts/outer.nu")?;
    tester
        .run("$env.OUTER")
        .expect_value_eq([scripts.clone(), scripts.join("outer.nu")])?;
    tester
        .run("[$env.FILE_PWD? $env.CURRENT_FILE?]")
        .expect_value_eq([(), ()])
}

#[test]
fn hides_env_in_block() -> Result {
    let pipelines = [
        "$env.foo = 'foo'",
        "hide-env foo",
        "let b = {|| $env.foo }",
        "do $b",
    ];

    test()
        .run(pipelines.join("; "))
        .expect_error_code_eq("nu::shell::env_variable_not_found")?;

    test()
        .run_multiple(pipelines)
        .expect_error_code_eq("nu::shell::env_variable_not_found")
}

#[rstest]
#[case::plain("$env.FOO", "FOO", "$env.FOO?")]
#[case::digit("$env.P4PORT", "P4PORT", "$env.P4PORT?")]
#[case::needs_quoting(r#"$env."MY VAR""#, "MY VAR", r#"$env."MY VAR"?"#)]
#[case::nested("$env.FOO.bar", "FOO", "$env.FOO?")]
fn missing_env_var_suggests_optional_access(
    #[case] code: &str,
    #[case] name: &str,
    #[case] suggestion: &str,
) -> Result {
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime {
            envvar_name,
            help: Some(help),
            ..
        } => {
            assert_eq!(envvar_name, name);
            assert!(
                help.contains(&format!("`{suggestion}`")),
                "help should suggest {suggestion}, got: {help}"
            );
            assert!(
                help.contains("add `?` after any members that follow it"),
                "help should cover members after the key, got: {help}"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn env_var_not_var() -> Result {
    let err = test().run("echo $PWD").expect_parse_error()?;
    assert_contains("Use $env.PWD instead of $PWD", err.to_string());
    Ok(())
}

/// `hide-env` hides a variable under any spelling on Windows, and only the exact one elsewhere.
#[test]
fn hide_env_case_follows_the_platform() -> Result {
    let expected = if cfg!(windows) {
        "[null, null]"
    } else {
        "[111, null]"
    };

    test()
        .run("$env.foo = 111; $env.FOO = 222; hide-env FOO; [$env.foo? $env.FOO?] | to nuon")
        .expect_value_eq(expected)
}

/// `PATH` is the exception: it's one variable in any case on every platform. Windows keeps the
/// spelling it has there, and elsewhere it's always `PATH`.
#[rstest]
#[case::assignment("$env.Path = [/new]; show")]
#[case::load_env("load-env {path: [/new]}; show")]
#[case::with_env("with-env {pAtH: [/new]} { show }")]
#[case::hide_env("hide-env Path; [('PATH' in $env) (names)]")]
fn path_ignores_case_on_every_platform(#[case] code: &str) -> Result {
    let expected = match (code.starts_with("hide-env"), cfg!(windows)) {
        (true, _) => "[false, []]",
        (false, true) => "[[/new], [/new], 1]",
        (false, false) => "[[/new], [/new], [PATH]]",
    };
    let names = if cfg!(windows) {
        "names | length"
    } else {
        "names"
    };
    let code = format!(
        "def names [] {{ $env | columns | where $it =~ '(?i)^path$' }}
        def show [] {{ [$env.PATH $env.path ({names})] }}
        {code} | to nuon"
    );

    test().run(code).expect_value_eq(expected)
}

#[test]
fn env_conversion_on_assignment() -> Result {
    let code = r#"
        $env.FOO = "bar:baz:quox"
        $env.ENV_CONVERSIONS = { FOO: { from_string: {|| split row ":"} } }
        $env.FOO
    "#;

    test().run(code).expect_value_eq(["bar", "baz", "quox"])
}

#[test]
fn env_conversion_runs_on_plain_assignment() -> Result {
    let code = r#"
        $env.ENV_CONVERSIONS = { FOO: { from_string: {|| split row ":"} } }
        $env.FOO = "bar:baz:quox"
        $env.FOO
    "#;

    test().run(code).expect_value_eq(["bar", "baz", "quox"])
}

#[test]
fn env_conversion_failure_leaves_assigned_value_unchanged() -> Result {
    let code = r#"
        $env.ENV_CONVERSIONS = {
            FOO: { from_string: {|value|
                if $value == "bad" { error make { msg: boom } } else { $value }
            } }
        }
        $env.FOO = "keep"
        try { $env.FOO = "bad" }
        $env.FOO
    "#;

    test().run(code).expect_value_eq("keep")
}

#[test]
fn env_conversion_skips_non_string_assignment() -> Result {
    let code = "
        $env.ENV_CONVERSIONS = { FOO: { from_string: {|| error make { msg: boom } } } }
        $env.FOO = [1 2]
        $env.FOO
    ";

    test().run(code).expect_value_eq([1, 2])
}
#[rstest]
#[case::assignment("$env.ENV_CONVERSIONS = 1")]
#[case::load_env("load-env {ENV_CONVERSIONS: 1}")]
fn env_conversions_must_be_a_record(#[case] set: &str) -> Result {
    let code = format!(
        "
        try {{ {set} }}
        $env.EDITOR = 'vim'
        $env.EDITOR
    "
    );

    test().run(code).expect_value_eq("vim")
}

#[test]
#[deps(NU)]
fn std_log_env_vars_are_not_overridden() -> Result {
    let result: CompleteResult = test()
        .env("NU_LOG_FORMAT", "%MSG%")
        .env("NU_LOG_DATE_FORMAT", "%Y")
        .run(
            r#"
                nu -n -c '
                    use std/log
                    print -e $env.NU_LOG_FORMAT
                    print -e $env.NU_LOG_DATE_FORMAT
                    log error "err"
                ' | complete
            "#,
        )?;

    assert_eq!(result.stderr, "%MSG%\n%Y\nerr\n");
    Ok(())
}

#[test]
#[deps(NU)]
fn std_log_env_vars_have_defaults() -> Result {
    let result: CompleteResult = test().run(
        "
                nu -n -c '
                    use std/log
                    print -e $env.NU_LOG_FORMAT
                    print -e $env.NU_LOG_DATE_FORMAT
                ' | complete
            ",
    )?;

    assert_contains("%MSG%", &result.stderr);
    assert_contains("%Y-", &result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn env_shlvl_commandstring_does_not_increment() -> Result {
    test()
        .env("SHLVL", 5)
        .run("nu -c '$env.SHLVL | to text | str trim'")
        .expect_value_eq("5")
}

// Note: Do not use -i / --interactive in tests.
// -i attempts to acquire a terminal, and if more than one
// test tries to obtain a terminal at the same time, the
// test run will likely hang, at least for some users.
// Instead, use -e / --execute with an `exit` to test REPL
// functionality as demonstrated below.
//
// We've also learned that `-e 'exit'` is not enough to
// prevent failures entirely. For now we're going to ignore
// these tests until we can find a better solution.
#[test]
#[deps(NU)]
fn env_shlvl_in_repl() -> Result {
    let out: String = test()
        .env("SHLVL", 5)
        .run(r#"nu --no-std-lib -n -e 'print $"SHLVL:($env.SHLVL)"; exit' | to text"#)?;

    assert!(out.trim_end().ends_with("SHLVL:6"));
    Ok(())
}

#[test]
#[deps(NU)]
fn env_shlvl_in_exec_repl() -> Result {
    let out: String = test().env("SHLVL", 29).run(
        r#"nu -c 'exec nu --no-std-lib -n -e `print $"SHLVL:($env.SHLVL)"; exit`' | to text"#,
    )?;

    assert!(out.trim_end().ends_with("SHLVL:30"));
    Ok(())
}

#[test]
#[deps(NU)]
fn path_is_a_list_in_repl() -> Result {
    test()
        .run("nu --no-std-lib -n -c `print $'path:($env.pATh | describe)'; exit`")
        .expect_value_eq("path:list<string>")
}

#[test]
#[deps(NU)]
fn path_is_a_list() -> Result {
    test()
        .run("nu -c '$env.path | describe' | to text | str trim")
        .expect_value_eq("list<string>")
}

#[test]
#[deps(NU)]
fn path_is_a_list_in_script(playground: Playground) -> Result {
    playground.file("checkpath.nu", "$env.path | describe")?;

    test()
        .cwd(playground.path())
        .run("nu checkpath.nu | to text | str trim")
        .expect_value_eq("list<string>")
}

/// One record with two spellings of a name sets one variable on Windows and two elsewhere.
#[test]
fn load_env_record_with_two_spellings() -> Result {
    let code = "
        load-env {testvar: 'value1', TESTVAR: 'value2'}
        [$env.testvar, $env.TESTVAR]
    ";
    let first = if cfg!(windows) { "value2" } else { "value1" };

    test().run(code).expect_value_eq([first, "value2"])
}

/// A child process gets what `$env` has. On Windows another spelling of an inherited name is the
/// same variable, however it is set: it comes out once, under the spelling nushell inherited. On
/// other platforms it's a second variable, and the inherited one is left alone.
#[rstest]
#[case::assignment("$env.myvar = 'new'; show")]
#[case::load_env("load-env {myvar: new}; show")]
#[case::with_env("with-env {myvar: new} { show }")]
#[case::shorthand("myvar=new show")]
#[case::nested_scopes("with-env {myvar: old} { with-env {myvar: new} { show } }")]
#[case::def_env("def --env set-it [] { load-env {myvar: new} }; set-it; show")]
#[case::overlay("overlay new other; load-env {myvar: new}; show")]
#[cfg_attr(
    windows,
    case::other_case_in_nested_scopes("with-env {myvar: old} { with-env {MyVar: new} { show } }")
)]
#[cfg_attr(
    windows,
    case::after_hiding("hide-env myvar; load-env {myvar: new}; show")
)]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV)]
fn env_var_spellings_reach_child_as_the_platform_has_them(#[case] code: &str) -> Result {
    let mut tester = test().env("MYVAR", "orig");
    let () = tester.run(
        "def show [] {
            let names = [($env | columns) (debug env | columns)]
            | each { where ($it | str lowercase) == myvar | sort }
            {upper: (echo_env MYVAR), lower: (echo_env myvar), names: $names}
        }",
    )?;

    let expected = if cfg!(windows) {
        test_value!({
            upper: "new",
            lower: "new",
            names: [["MYVAR"], ["MYVAR"]]
        })
    } else {
        test_value!({
            upper: "orig",
            lower: "new",
            names: [["MYVAR", "myvar"], ["MYVAR", "myvar"]]
        })
    };
    tester.run(code).expect_value_eq(expected)
}

/// A list that ENV_CONVERSIONS can't turn back into a string isn't passed on at all, so on
/// Windows, which ignores case in names, the conversion has to be found for both spellings.
#[cfg(windows)]
#[rstest]
#[case::inherited("")]
#[case::changed("$env.DIRS = [a b];")]
#[case::load_env("load-env {DIRS: 'a:b'};")]
fn env_conversion_to_string_ignores_case(#[case] set: &str) -> Result {
    let code = format!(
        "$env.ENV_CONVERSIONS = {{
            DIRS: {{ from_string: {{ split row ':' }}, to_string: {{ str join ':' }} }}
        }}
        {set}
        [$env.dirs, (debug env | get dirs)]"
    );

    test()
        .env("dirs", "a:b")
        .run(code)
        .expect_value_eq(test_value!([["a", "b"], "a:b"]))
}

/// An ENV_CONVERSIONS entry with the variable's exact name wins over one in another case,
/// whichever comes first in the record.
#[rstest]
#[case::exact_last("{Path: (conv other), PATH: (conv exact)}")]
#[case::exact_first("{PATH: (conv exact), Path: (conv other)}")]
fn env_conversion_with_the_exact_name_wins(#[case] conversions: &str) -> Result {
    let code = format!(
        "def conv [name] {{ {{ from_string: {{ [$name] }}, to_string: {{ $name }} }} }}
        $env.ENV_CONVERSIONS = {conversions}
        $env.PATH = [/bin]
        debug env | get PATH"
    );

    test().run(code).expect_value_eq("exact")
}

/// Where names are case-sensitive, an `env_change` hook under a name that only another spelling
/// of a variable has never runs. Adding one reports that, once.
#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn env_change_hook_in_another_case_is_reported() -> Result {
    let code = "
        nu -n -c '
            $env.config.hooks.env_change.pwd = [{|| null }]
            $env.config.hooks.env_change.PWD = [{|| null }]
            $env.config.hooks.env_change.no_such_var = [{|| null }]
            $env.config.show_banner = false
        ' | complete | get stderr | lines | where $it =~ `will not run`
    ";

    let reports: Vec<String> = test().run(code)?;
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_contains("`pwd`", &reports[0]);
    Ok(())
}
