use nu_test_support::prelude::*;

// #4837: report the local alias and its expansion.
#[test]
fn local_alias() -> Result {
    test().run("def helper [] { alias xaz = echo x; which xaz | select type definition | to nuon }; helper").expect_value_eq("[[type, definition]; [alias, \"echo x\"]]")
}

// #4837: a later wrapper alias must not make a missing tool look installed.
#[test]
fn later_alias_does_not_satisfy_guard() -> Result {
    test().run("def helper [] { if (which nosuchtool | is-empty) { return 'missing' }; alias nosuchtool = ^nosuchtool --flag; 'found' }; helper").expect_value_eq("missing")
}

// #4837: the outer alias remains visible until the inner alias is defined.
#[test]
fn outer_alias_before_local_shadow() -> Result {
    test().run("alias xaz = echo outer; do { let r = (which xaz | get definition.0); alias xaz = echo inner; $r }").expect_value_eq("echo outer")
}

// #4837: an imported alias can have a later span in another file.
#[test]
fn imported_alias_from_file(playground: Playground) -> Result {
    playground.file("mymod.nu", "export alias mya = echo imported")?;
    test()
        .cwd(playground.path())
        .run(
            "do { use mymod.nu mya; [(which mya | get definition.0) (view source mya)] } | to nuon",
        )
        .expect_value_eq(r#"["echo imported", "echo imported"]"#)
}

// #4837: local custom commands are visible.
#[test]
fn local_def() -> Result {
    test()
        .run("def helper [] { def xaz [] {}; which xaz | get type.0 }; helper")
        .expect_value_eq("custom")
}

// #4837: even --all excludes the shadowed alias.
#[test]
fn local_alias_shadows_global() -> Result {
    test().run("alias xaz = echo outer; do { alias xaz = echo inner; [(which xaz) (which -a xaz)] | flatten | get definition | str join ',' }").expect_value_eq("echo inner,echo inner")
}

// #4837: resolve declarations inside a closure.
#[test]
fn local_in_closure() -> Result {
    test()
        .run("[1] | each { alias xaz = echo x; which xaz | length } | first")
        .expect_value_eq(1)
}

// #4837: caller bindings are not inherited.
#[test]
fn caller_alias_is_not_visible() -> Result {
    test().run("def other [] { which xaz | length }; def helper [] { alias xaz = echo x; other }; helper").expect_value_eq(0)
}

// #4837: the name can originate outside the lookup scope.
#[test]
fn local_alias_by_variable() -> Result {
    test()
        .run("let n = 'xaz'; def helper [] { alias xaz = echo x; which $n | length }; helper")
        .expect_value_eq(1)
}

#[test]
fn which_ls() -> Result {
    test()
        .run("which ls | get type.0")
        .expect_value_eq("built-in")
}

#[test]
fn which_alias_ls() -> Result {
    test()
        .run("alias ls = ls -a; which ls | get path.0 | str trim")
        .expect_value_eq("nu-tester-0")
}

#[test]
fn which_custom_alias() -> Result {
    test()
        .run(r#"alias foo = print "foo!"; which foo | to nuon"#)
        .expect_value_eq(
            r#"[[command, path, type, definition]; [foo, "nu-tester-0", alias, "print \"foo!\""]]"#,
        )
}

#[test]
fn which_def_ls() -> Result {
    test()
        .run("def ls [] {echo def}; which ls | get type.0")
        .expect_value_eq("custom")
}

#[test]
fn correct_precedence_alias_def_custom() -> Result {
    // aliases shadow custom commands; `which` only reports the winning
    // declaration. there is no way to invoke the underlying custom command
    // when an alias exists, so returning both entries would be misleading.
    test()
        .run("def ls [] {echo def}; alias ls = echo alias; which ls | get path.0 | str trim")
        .expect_value_eq("nu-tester-0")
}

// `get_aliases_with_name` and `get_custom_commands_with_name` don't return the correct count of
// values
// I suspect this is due to the ScopeFrame getting discarded at '}' and the command is then
// executed in the parent scope
// See: parse_definition, line 2187 for reference.
#[ignore]
#[test]
fn correctly_report_of_shadowed_alias() -> Result {
    let code = "
        alias xaz = echo alias1
        def helper [] {
            alias xaz = echo alias2
            which -a xaz
        }
        helper | get path | str contains alias2
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn one_report_of_multiple_defs() -> Result {
    let code = "
        def xaz [] { echo def1 }
        def helper [] {
            def xaz [] { echo def2 }
            which -a xaz
        }
        helper | length
    ";

    test().run(code).expect_value_eq(1)
}

#[test]
fn def_only_seen_once() -> Result {
    let code = "def xaz [] {echo def1}; which -a xaz | length";
    test().run(code).expect_value_eq(1)
}

#[test]
fn do_not_show_hidden_aliases() -> Result {
    let code = "
        alias foo = echo foo
        hide foo
        which foo | length
    ";

    test().run(code).expect_value_eq(0)
}

#[test]
fn do_not_show_hidden_commands() -> Result {
    let code = "
        def foo [] { echo foo }
        hide foo
        which foo | length
    ";

    test().run(code).expect_value_eq(0)
}

#[test]
fn which_accepts_spread_list() -> Result {
    let code = "
        let apps = [ls];
        $apps | which ...$in | get command.0
    ";

    test().run(code).expect_value_eq("ls")
}

#[test]
fn which_dedup_is_less_than_all() -> Result {
    let all: i32 = test().run("which -a | length")?;
    let dedup: i32 = test().run("which | length")?;

    assert!(all >= dedup);
    Ok(())
}

#[test]
fn which_custom_command_reports_file(playground: Playground) -> Result {
    playground.file(
        "foo.nu",
        indoc::indoc! {"
        def foo [] { echo hi }
    "},
    )?;

    let code = "
        source foo.nu
        which foo
    ";

    #[derive(Debug, FromValue)]
    struct Outcome {
        path: String,
    }

    let outcome: (Outcome,) = test().cwd(playground.path()).run(code)?;
    assert_contains("foo.nu", outcome.0.path);
    Ok(())
}

#[cfg(feature = "plugin")]
#[test]
#[deps(NU_PLUGIN_EXAMPLE)]
fn which_plugin_reports_executable() -> Result {
    // `example` is the root command provided by nu_plugin_example.
    // `which example` should resolve via plugin_identity to the plugin binary path,
    // which contains "nu_plugin_example" in its filename.
    test()
        .run("which example | get 0.path")
        .expect_value_eq(NU_PLUGIN_EXAMPLE.path())
}

#[test]
#[deps(NU)]
fn which_external_command_reports_path() -> Result {
    #[derive(Debug, FromValue)]
    struct Outcome {
        path: String,
    }

    // `nu` itself should be on PATH; PATH-found binaries report a non-empty path.
    let outcome: (Outcome,) = test().run("which nu")?;
    // The path value should be non-empty (not just an empty string)
    assert!(!outcome.0.path.is_empty());

    Ok(())
}

// Regression test for #18419: on Windows, `which` must honor in-shell changes to
// `$env.PATHEXT`, the same way it already honors changes to `$env.PATH`. `.qqq`
// is not a normal executable extension, so `foo.qqq` is only found when the
// shell's `$env.PATHEXT` includes `.QQQ`.
#[cfg(windows)]
#[test]
fn which_respects_pathext_from_env(playground: Playground) -> Result {
    playground.file("foo.qqq", indoc::indoc! {""})?;
    let dir = playground.path().display().to_string();

    let found: i32 = test().cwd(playground.path()).run(format!(
        "with-env {{ Path: '{dir}', PATHEXT: '.QQQ' }} {{ which foo | length }}"
    ))?;
    assert_eq!(
        found, 1,
        "which should find foo.qqq when $env.PATHEXT has .QQQ"
    );

    let not_found: i32 = test().cwd(playground.path()).run(format!(
        "with-env {{ Path: '{dir}', PATHEXT: '.EXE' }} {{ which foo | length }}"
    ))?;
    assert_eq!(
        not_found, 0,
        "which should not find foo.qqq when $env.PATHEXT lacks .QQQ"
    );

    Ok(())
}

#[cfg(windows)]
#[test]
fn unrepresentable_pathext_does_not_hide_builtins() -> Result {
    test()
        .run("with-env {PATHEXT: null} { which ls | get 0.command }")
        .expect_value_eq("ls")
}

#[cfg(windows)]
#[test]
fn which_lists_programs_with_pathext_as_a_list(playground: Playground) -> Result {
    playground.empty_file("nu_lookup.cmd")?;
    playground.empty_file("nu_lookup.bat")?;
    test()
        .cwd(playground.path())
        .run(
            "
            with-env {Path: [$env.PWD], PATHEXT: ['無' '.CMD']} {
                which | where command starts-with 'nu_lookup.' | get command
            }
        ",
        )
        .expect_value_eq(vec!["nu_lookup.cmd"])
}

// A `PATHEXT` removed with `hide-env` must stay hidden: `which` must not fall
// back to the process `PATHEXT`, which would resurrect the hidden value (the
// process `PATHEXT` includes `.CMD` by default, so `foo.cmd` would be found
// again).
#[cfg(windows)]
#[test]
fn which_respects_hidden_pathext(playground: Playground) -> Result {
    playground.file("foo.cmd", indoc::indoc! {""})?;
    let dir = playground.path().display().to_string();

    let found: i32 = test().cwd(playground.path()).run(format!(
        "with-env {{ Path: '{dir}', PATHEXT: '.CMD' }} {{ which foo | length }}"
    ))?;
    assert_eq!(
        found, 1,
        "which should find foo.cmd when $env.PATHEXT has .CMD"
    );

    let hidden: i32 = test().cwd(playground.path()).run(format!(
        "with-env {{ Path: '{dir}', PATHEXT: '.CMD' }} {{ hide-env PATHEXT; which foo | length }}"
    ))?;
    assert_eq!(
        hidden, 0,
        "which should not resurrect a hidden $env.PATHEXT from the process environment"
    );

    Ok(())
}
