use nu_test_support::prelude::*;

#[cfg(windows)]
#[test]
#[deps(NU)]
fn exec_uses_converted_pathext_once(playground: Playground) -> Result {
    playground.file("nu_lookup.bat", "@exit /b 17")?;
    playground.file("nu_lookup.cmd", "@exit /b 23")?;
    let result: CompleteResult = test()
        .inherit_env_if_set("SystemRoot")
        .env("PATHEXT", ".EXE;.BAT;.CMD")
        .cwd(playground.path())
        .run(
            r#"nu -n -c '
            hide-env PATHEXT
            overlay new ext_test
            load-env {PathExt: ".BAT;.CMD"}
            $env.ENV_CONVERSIONS = {
                PATHEXT: {from_string: {|v| $v}, to_string: {|v| $v}}
                PathExt: {from_string: {|v| $v}, to_string: {|_| print -e converted; ".CMD;.BAT"}}
            }
            exec nu_lookup
        ' | complete"#,
        )?;
    assert_eq!(result.exit_code, 23, "{}", result.stderr);
    assert_eq!(result.stderr.trim(), "converted");
    Ok(())
}

#[cfg(windows)]
#[test]
#[deps(NU)]
fn exec_launches_powershell_script_selected_by_pathext(playground: Playground) -> Result {
    playground.file("nu_lookup.cmd", "@exit /b 17")?;
    playground.file("nu_lookup.ps1", "Write-Output $args[0]; exit 23")?;
    let result: CompleteResult = test()
        .inherit_path()
        .inherit_env_if_set("SystemRoot")
        .env("PATHEXT", ".EXE;.CMD")
        .cwd(playground.path())
        .run(r#"nu -n -c '$env.PATHEXT = ".PS1;.CMD"; exec nu_lookup "two words"' | complete"#)?;
    assert_eq!(result.exit_code, 23, "{}", result.stderr);
    assert_eq!(result.stdout.trim(), "two words");
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn basic_exec() -> Result {
    test()
        .run("nu -n -c 'exec cococo a b c'")
        .expect_value_eq("a b c")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn exec_complex_args() -> Result {
    test()
        .run("nu -n -c 'exec cococo b -- --bar=2 -sab --arwr - -DTEEE=aasd-290 -90 --'")
        .expect_value_eq("b --bar=2 -sab --arwr - -DTEEE=aasd-290 -90 --")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn exec_fail_batched_short_args() -> Result {
    let code = "
        nu -n -c 'exec cococo -ab 10'
        | complete
    ";
    let result: CompleteResult = test().run(code)?;

    assert_eq!(result.exit_code, 1);
    assert_contains("invalid option", result.stderr);
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn exec_misc_values() -> Result {
    test()
        .run(r#"nu -n -c 'let x = "abc"; exec cococo $x ...[ a b c ]'"#)
        .expect_value_eq("abc a b c")
}

// `$nu.startup-time` starts inside the new program, so after `exec nu` it can't be longer than the
// time since just before the `exec`. Measured from process creation (macOS) or from the process's
// CPU time (Linux), it would also count the program that ran before `exec` and be longer. The
// comparison holds however fast or slow the machine is, so there is no time limit.
#[cfg(unix)]
#[test]
#[deps(NU)]
fn exec_restarts_startup_time() -> Result {
    let code = r#"
        nu -n --no-std-lib -c '
            $env.BEFORE_EXEC = date now | into int
            exec nu -n --no-std-lib -c "
                ($nu.startup-time | into int) <= (date now | into int) - ($env.BEFORE_EXEC | into int)
            "
        '
        | into bool
    "#;
    test().run(code).expect_value_eq(true)
}
