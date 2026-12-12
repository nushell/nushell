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

#[test]
fn automatic_env_assignment_is_case_insensitive() -> Result {
    test()
        .run("$env.PwD = 'bad'")
        .expect_error_code_eq("nu::compile::automatic_env_var_set_manually")
}

#[rstest]
#[case::load_env("load-env { file_pwd: 'bad' }")]
#[case::hide_env("hide-env Current_File")]
#[case::with_env("with-env { pWd: 'bad' } { null }")]
fn automatic_env_commands_are_case_insensitive(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::automatic_env_var_set_manually")
}

#[rstest]
#[case::load_env("load-env { FOO: 'after', PwD: 'bad' }")]
#[case::hide_env("hide-env FOO PwD")]
fn protected_env_names_are_checked_before_mutation(#[case] command: &str) -> Result {
    let code = format!("$env.FOO = 'before'; try {{ {command} }}; $env.FOO");
    test().run(code).expect_value_eq("before")
}

#[rstest]
#[case::hide_env("hide-env CoNfIg", "nu::shell::cannot_hide_config_env_var")]
#[case::load_env("load-env { CoNfIg: 'bad' }", "nu::shell::invalid_config")]
fn config_env_validation_errors(#[case] code: &str, #[case] error_code: &str) -> Result {
    test().run(code).expect_error_code_eq(error_code)
}

#[rstest]
#[case::load_env_argument(
    "
        load-env { CoNfIg: { show_banner: false } }
        $env.config.show_banner == false and 'table' in $env.config
    "
)]
#[case::load_env_pipeline(
    "
        { CoNfIg: { show_banner: false } } | load-env
        $env.config.show_banner == false and 'table' in $env.config
    "
)]
#[case::with_env_scoped(
    "
        let before = $env.config.show_banner
        let during = with-env { CoNfIg: { show_banner: false } } {
            $env.config.show_banner == false and 'table' in $env.config
        }
        $during and $env.config.show_banner == $before
    "
)]
#[case::shorthand_record(
    "
        let cfg = { show_banner: false }
        CONFIG=$cfg do {
            $env.config.show_banner == false and 'table' in $env.config
        }
    "
)]
fn config_updates(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(true)
}

#[rstest]
#[case::load_env(
    "
        load-env { CoNfIg: { show_banner: false } }
        let names = $env | columns | where $it =~ '(?i)^config$'
        $names == [config] and ($env | get config).show_banner == false
    "
)]
#[case::with_env(
    "
        with-env { CoNfIg: { show_banner: false } } {
            let names = $env | columns | where $it =~ '(?i)^config$'
            $names == [config] and ($env | get config).show_banner == false
        }
    "
)]
fn config_update_keeps_one_env_key(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(true)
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

#[test]
fn env_var_case_insensitive() -> Result {
    let code = "
        $env.foo = 111
        let first = $env.Foo
        $env.FOO = 222
        [$first, $env.foo]
    ";

    test().run(code).expect_value_eq([111, 222])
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

#[test]
fn case_insensitive_env_load_env() -> Result {
    let code = "
        load-env {testvar: 'value1', TESTVAR: 'value2'}
        [$env.testvar, $env.TESTVAR]
    ";

    test().run(code).expect_value_eq(["value2", "value2"])
}

#[test]
fn case_insensitive_env_http_proxy() -> Result {
    test()
        .run("$env.http_proxy = 'http://proxy.example.com'; $env.HTTP_PROXY")
        .expect_value_eq("http://proxy.example.com")
}

#[test]
fn case_insensitive_env_date_locale() -> Result {
    test()
        .run("$env.lc_all = 'C'; $env.LC_ALL")
        .expect_value_eq("C")
}

#[test]
fn case_insensitive_env_record_access() -> Result {
    test()
        .run("$env.test = 'value'; $env.TEST")
        .expect_value_eq("value")
}
