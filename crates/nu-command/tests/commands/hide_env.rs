use nu_protocol::Record;
use nu_test_support::prelude::*;

#[test]
fn hide_env_in_def_env_after_local_assignment() -> Result {
    let code = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        }
        $env.VARNAME = 123
        let inside = (dropvar)
        [$inside, ('VARNAME' in $env)]
    ";
    test().run(code).expect_value_eq([false, false])?;

    let read_code = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
        }
        $env.VARNAME = 123
        dropvar
        $env.VARNAME
    ";
    match test().run(read_code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { envvar_name, .. } if envvar_name == "VARNAME" => {
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn hide_env_in_plain_def_after_local_assignment_keeps_parent() -> Result {
    let code = "
        def dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        }
        $env.VARNAME = 123
        let inside = (dropvar)
        { inside: $inside, outside: $env.VARNAME }
    ";
    let res: Record = test().run(code)?;
    assert_eq!(res.get("inside"), Some(&Value::test_bool(false)));
    assert_eq!(res.get("outside"), Some(&Value::test_int(123)));
    Ok(())
}

#[test]
fn hide_env_in_do_and_do_env_after_local_assignment() -> Result {
    let plain_do = "
        $env.VARNAME = 123
        let inside = (do {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        })
        { inside: $inside, outside: $env.VARNAME }
    ";
    let res: Record = test().run(plain_do)?;
    assert_eq!(res.get("inside"), Some(&Value::test_bool(false)));
    assert_eq!(res.get("outside"), Some(&Value::test_int(123)));

    let env_do = "
        $env.VARNAME = 123
        let inside = (do --env {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        })
        [$inside, ('VARNAME' in $env)]
    ";
    test().run(env_do).expect_value_eq([false, false])
}

#[test]
fn hide_env_in_nested_def_env_after_reassignments() -> Result {
    let code = "
        def --env inner [] {
            $env.VARNAME = 3
            hide-env VARNAME
            'VARNAME' in $env
        }
        def --env mid [] {
            $env.VARNAME = 2
            let in_inner = (inner)
            [$in_inner, ('VARNAME' in $env)]
        }
        $env.VARNAME = 1
        let nested = (mid)
        $nested | append ('VARNAME' in $env)
    ";
    test().run(code).expect_value_eq([false, false, false])
}

#[test]
fn hide_env_in_def_env_hides_engine_state_baseline_after_assignment() -> Result {
    let direct = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        }
        let inside = (dropvar)
        [$inside, ('VARNAME' in $env)]
    ";
    test()
        .env("VARNAME", "base")
        .run(direct)
        .expect_value_eq([false, false])?;

    let with_outer_override = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            'VARNAME' in $env
        }
        $env.VARNAME = 123
        let inside = (dropvar)
        [$inside, ('VARNAME' in $env)]
    ";
    test()
        .env("VARNAME", "base")
        .run(with_outer_override)
        .expect_value_eq([false, false])
}

#[test]
fn hide_env_twice_errors_and_ignore_errors_succeeds() -> Result {
    let twice_error = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            hide-env VARNAME
        }
        $env.VARNAME = 123
        dropvar
    ";
    match test().run(twice_error).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { envvar_name, .. } if envvar_name == "VARNAME" => {}
        err => return Err(err.into()),
    }

    let twice_ignored = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env VARNAME
            hide-env -i VARNAME
        }
        $env.VARNAME = 123
        dropvar
        'VARNAME' in $env
    ";
    test().run(twice_ignored).expect_value_eq(false)
}

/// Windows ignores case in names, so there all three spellings are one variable.
#[cfg(windows)]
#[test]
fn hide_env_case_insensitive_in_def_env_after_assignment() -> Result {
    let code = "
        def --env dropvar [] {
            $env.VARNAME = 0
            hide-env varname
            'VARNAME' in $env
        }
        $env.VarName = 123
        let inside = (dropvar)
        [$inside, ('VarName' in $env)]
    ";
    test().run(code).expect_value_eq([false, false])
}

#[test]
fn hide_env_in_def_env_with_multiple_overlays() -> Result {
    let commands = [
        "overlay new spam",
        "$env.FOO = 'from_spam'",
        "overlay new eggs",
        "$env.FOO = 'from_eggs'",
        "def --env drop_eggs_foo [] { $env.FOO = 'inner_eggs'; hide-env FOO; $env.FOO }",
        "let inside = (drop_eggs_foo)",
        "[$inside, $env.FOO]",
    ];

    test()
        .run(commands.join("; "))
        .expect_value_eq(["from_spam", "from_spam"])?;
    test()
        .run_multiple(commands)
        .expect_value_eq(["from_spam", "from_spam"])?;

    let hide_both_commands = [
        "overlay new spam",
        "$env.FOO = 'from_spam'",
        "overlay new eggs",
        "$env.FOO = 'from_eggs'",
        "def --env drop_all_foo [] { $env.FOO = 'inner_eggs'; hide-env FOO; hide-env FOO; 'FOO' in $env }",
        "let inside = (drop_all_foo)",
        "[$inside, ('FOO' in $env)]",
    ];

    test()
        .run(hide_both_commands.join("; "))
        .expect_value_eq([false, false])?;
    test()
        .run_multiple(hide_both_commands)
        .expect_value_eq([false, false])?;

    Ok(())
}

#[test]
fn hide_env_in_def_env_does_not_pollute_top_overlay_from_lower_overlay() -> Result {
    let commands = [
        "overlay new a",
        "$env.FOO = 1",
        "overlay new b",
        "$env.FOO = 2",
        "def --env f [] { hide-env FOO }",
        "f",
        "overlay hide a",
        "'FOO' in $env",
    ];

    test().run(commands.join("; ")).expect_value_eq(false)?;
    test().run_multiple(commands).expect_value_eq(false)?;

    let with_reassignment = [
        "overlay new a",
        "$env.FOO = 1",
        "overlay new b",
        "$env.FOO = 2",
        "def --env f [] { $env.FOO = 22; hide-env FOO }",
        "f",
        "overlay hide a",
        "'FOO' in $env",
    ];

    test()
        .run(with_reassignment.join("; "))
        .expect_value_eq(false)?;
    test()
        .run_multiple(with_reassignment)
        .expect_value_eq(false)
}

#[test]
fn hide_env_across_two_overlays_requires_only_two_hides() -> Result {
    let direct_hide = [
        "overlay new a",
        "$env.FOO = 1",
        "overlay new b",
        "$env.FOO = 2",
        "def --env f [] { hide-env FOO }",
        "f",
        "hide-env FOO",
        "'FOO' in $env",
    ];

    test().run(direct_hide.join("; ")).expect_value_eq(false)?;
    test().run_multiple(direct_hide).expect_value_eq(false)?;

    let with_reassignment = [
        "overlay new a",
        "$env.FOO = 1",
        "overlay new b",
        "$env.FOO = 2",
        "def --env f [] { $env.FOO = 22; hide-env FOO }",
        "f",
        "hide-env FOO",
        "'FOO' in $env",
    ];

    test()
        .run(with_reassignment.join("; "))
        .expect_value_eq(false)?;
    test()
        .run_multiple(with_reassignment)
        .expect_value_eq(false)
}

#[test]
fn nested_def_env_hides_two_overlays_sequentially() -> Result {
    let commands = [
        "overlay new a",
        "$env.FOO = 1",
        "overlay new b",
        "$env.FOO = 2",
        "def --env inner [] { hide-env FOO }",
        "def --env mid [] { inner; hide-env FOO; 'FOO' in $env }",
        "let inside = (mid)",
        "[$inside, ('FOO' in $env)]",
    ];

    test()
        .run(commands.join("; "))
        .expect_value_eq([false, false])?;
    test()
        .run_multiple(commands)
        .expect_value_eq([false, false])
}

#[test]
fn def_env_load_env_mixed_case_override_is_deterministic() -> Result {
    let commands = [
        "$env.Foo = 1",
        "def --env f [] { load-env { FOO: 2 } }",
        "f",
        "$env.FOO",
    ];

    for _ in 0..10 {
        test().run(commands.join("; ")).expect_value_eq(2)?;
        test().run_multiple(commands).expect_value_eq(2)?;
    }

    Ok(())
}

#[test]
fn hide_env_in_with_env_after_outer_assignment() -> Result {
    let single_line = "$env.X = 1; with-env {X: 2} { hide-env X; $env.X? | default \"<gone>\" }";
    test().run(single_line).expect_value_eq("<gone>")?;

    let commands = [
        "$env.X = 1",
        "let inside = (with-env {X: 2} { hide-env X; $env.X? | default \"<gone>\" })",
        "{ inside: $inside, outside: $env.X }",
    ];

    let single: Record = test().run(commands.join("; "))?;
    assert_eq!(single.get("inside"), Some(&Value::test_string("<gone>")));
    assert_eq!(single.get("outside"), Some(&Value::test_int(1)));

    let multi: Record = test().run_multiple(commands)?;
    assert_eq!(multi.get("inside"), Some(&Value::test_string("<gone>")));
    assert_eq!(multi.get("outside"), Some(&Value::test_int(1)));

    Ok(())
}
