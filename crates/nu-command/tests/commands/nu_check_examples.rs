use nu_test_support::prelude::*;

#[test]
fn reports_pass_fail_and_error(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "adds one" { 1 | add-one } --result 2
            @example "wrong result" { 1 | add-one } --result 3
            @example "fails to run" { "a" | add-one } --result 2
            @example "has no result" { 1 | add-one }
            export def add-one [] { $in + 1 }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | select command description status")
        .expect_value_eq(test_table![
            ["command", "description", "status"];
            ["mymod add-one", "adds one", "pass"],
            ["mymod add-one", "wrong result", "fail"],
            ["mymod add-one", "fails to run", "error"],
        ])
}

#[test]
fn result_null_is_checked(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "is null" { nothing-here } --result null
            @example "is not null" { 5 } --result null
            export def nothing-here [] { null }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get status")
        .expect_value_eq(["pass", "fail"])
}

#[test]
fn examples_cannot_change_the_session(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "defines and sets" { def leaked [] { 1 }; $env.LEAKED = 1; leaked } --result 1
            export def probe [] { }
        "#},
    )?;

    let code = "
        let statuses = nu-check examples mymod.nu | get status
        {
            statuses: $statuses
            command_leaked: (scope commands | where name == leaked | is-not-empty)
            env_leaked: ('LEAKED' in $env)
        }
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!({
            statuses: ["pass"],
            command_leaked: false,
            env_leaked: false,
        }))
}

// A config file is the only way to put a config into the engine, not just onto the stack, so
// this runs a child `nu`.
#[test]
#[deps(NU)]
fn examples_ignore_the_callers_config(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "table" { [1] | table } --result "╭───┬───╮\n│ 0 │ 1 │\n╰───┴───╯\n"
            @example "config" { $env.config.float_precision } --result 2
            export def probe [] { }
        "#},
    )?;
    playground.file(
        "config.nu",
        indoc::indoc! {"
            $env.config.table.mode = 'none'
            $env.config.use_ansi_coloring = true
            $env.config.float_precision = 7
        "},
    )?;

    let code = "
        nu --config config.nu -c 'nu-check examples mymod.nu | get status | to nuon'
        | from nuon
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["pass", "pass"])
}

#[test]
fn line_endings_do_not_count(playground: Playground) -> Result {
    // A multi-line `--result` in a file with CRLF line endings, as a Windows checkout writes it.
    playground.file(
        "mymod.nu",
        "@example \"lf output\" { [a b] | str join \"\\n\" } --result \"a\r\nb\"\r\n\
         @example \"crlf output\" { [a b] | str join \"\\r\\n\" } --result \"a\nb\"\r\n\
         @example \"other text\" { [a c] | str join \"\\n\" } --result \"a\r\nb\"\r\n\
         export def probe [] { }\r\n",
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get status")
        .expect_value_eq(["pass", "pass", "fail"])
}

#[test]
fn closures_come_back_as_source_text(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "returns a closure" { {|| 1 } } --result 1
            export def probe [] { }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get 0.actual")
        .expect_value_eq("{|| 1 }")
}

#[test]
fn names_submodule_commands_by_their_path(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            export module sub {
                @example "doubles" { 2 | sub double } --result 4
                export def double [] { $in * 2 }
            }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | select command status")
        .expect_value_eq(test_table![
            ["command", "status"];
            ["mymod sub double", "pass"],
        ])
}

#[test]
fn checks_a_std_module_by_name() -> Result {
    test()
        .run("nu-check examples std/iter | all {|row| $row.status == pass }")
        .expect_value_eq(true)
}

#[test]
fn exports_take_the_place_of_other_commands(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "runs the module's length" { [1 2 3] | length } --result "mine"
            export def length [] { "mine" }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get status")
        .expect_value_eq(["pass"])
}

#[test]
fn export_env_runs_once(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            export-env { $env.LOADS = ($env.LOADS? | default [] | append "load") }
            @example "loaded once" { $env.LOADS } --result ["load"]
            export def probe [] { }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get status")
        .expect_value_eq(["pass"])
}

#[test]
fn glob_imported_constants_are_visible(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            export const X = 5
            @example "bare constant" { $X } --result 5
            @example "constant in a closure" { [1] | each {|| $X } } --result [5]
            export def probe [] { }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu | get status")
        .expect_value_eq(["pass", "pass"])
}

#[test]
fn examples_see_the_callers_environment(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "caller's variable" { $env.FROM_CALLER? } --result 1
            @example "default config" { $env.config.float_precision } --result 2
            export def probe [] { }
        "#},
    )?;

    let code = "
        $env.FROM_CALLER = 1
        $env.config.float_precision = 7
        nu-check examples mymod.nu | get status
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["pass", "pass"])
}

// `source` sets FILE_PWD and CURRENT_FILE to the sourced file, as running a script does.
#[test]
fn examples_do_not_see_the_callers_file(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            @example "caller's file" { [$env.FILE_PWD? $env.CURRENT_FILE?] } --result [null null]
            export def probe [] { }
        "#},
    )?;
    playground.file("caller.nu", "nu-check examples mymod.nu | get status\n")?;

    test()
        .cwd(playground.path())
        .run("source caller.nu")
        .expect_value_eq(["pass"])
}

#[test]
fn failing_export_env_is_an_error(playground: Playground) -> Result {
    playground.file(
        "mymod.nu",
        indoc::indoc! {r#"
            export-env { error make {msg: "env failed"} }
            @example "one" { 1 } --result 1
            export def probe [] { }
        "#},
    )?;

    let err = test()
        .cwd(playground.path())
        .run("nu-check examples mymod.nu")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.error, "Failed to load module");
    // The help holds the report, which shows where in the module the error is.
    let help = err.help.unwrap_or_default();
    assert_contains("env failed", help.as_ref());
    assert_contains("mymod.nu:1:", help.as_ref());
    Ok(())
}

#[test]
fn module_parse_error_shows_where_it_is(playground: Playground) -> Result {
    playground.file("bad.nu", "export def probe [] { }\nlet x =\n")?;

    let err = test()
        .cwd(playground.path())
        .run("nu-check examples bad.nu")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.error, "Failed to load module");
    assert_contains("bad.nu:2:", err.help.unwrap_or_default().as_ref());
    Ok(())
}

#[test]
fn missing_module_is_an_error() -> Result {
    let err = test()
        .run("nu-check examples does-not-exist.nu")
        .expect_shell_error()?;
    assert_contains("Failed to load module", err.generic_error()?);
    Ok(())
}
