use nu_test_support::prelude::*;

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

#[cfg(unix)]
#[test]
#[deps(NU)]
fn exec_preserves_relative_program_name(playground: Playground) -> Result {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let script = playground.file("test.sh", "#!/bin/sh\necho \"$0\"\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let sub_script = playground.file("sub/test.sh", "#!/bin/sh\necho \"$0\"\n")?;
    fs::set_permissions(&sub_script, fs::Permissions::from_mode(0o755))?;
    symlink("/bin/sh", playground.path().join("mysh"))?;

    let run_exec = |code: &str| -> Result<String> {
        let mut attempts = 0;
        loop {
            let result: CompleteResult = test().cwd(playground.path()).run_with_data(
                "let code = $in; nu -n --no-std-lib -c $code | complete",
                code,
            )?;
            if result.exit_code == 0 {
                return Ok(result.stdout.trim_end_matches('\n').to_owned());
            }
            attempts += 1;
            if !result.stderr.contains("Text file busy") || attempts == 5 {
                panic!("exec failed (code {}): {}", result.exit_code, result.stderr);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };

    assert_eq!(run_exec("exec ./test.sh")?, "./test.sh");
    assert_eq!(run_exec("cd sub; exec ./test.sh")?, "./test.sh");
    assert_eq!(run_exec("cd sub; exec ../test.sh")?, "../test.sh");
    assert_eq!(run_exec(r#"exec ./mysh -c 'echo "$0"'"#)?, "./mysh");
    Ok(())
}
