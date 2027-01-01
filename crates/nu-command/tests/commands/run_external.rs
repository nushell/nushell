use std::fs;

use nu_test_support::prelude::*;
use rstest::rstest;
use rstest_reuse::{apply, template};

// Windows .ps1 tests run with NuTester's intentionally minimal environment.
// Keep the environment narrow but sufficient:
// PATHEXT is loaded by NuTester so .ps1 is treated as executable, PATH is inherited where
// PowerShell must be resolved, and SystemRoot is inherited for Windows/PowerShell process startup
// in an otherwise stripped environment.

// Template for run-external test to ensure tests work when calling
// the binary directly, using the caret operator, and when using
// the run-external command
#[template]
#[rstest]
#[case::bare("")]
#[case::caret("^")]
#[case::run_external("run-external ")]
fn run_external_prefixes(#[case] prefix: &str) {}

// Template for tests that only cover direct binary calls and the caret operator.
// Use this when `run-external` would change argument parsing semantics.
#[template]
#[rstest]
#[case::bare("")]
#[case::caret("^")]
fn direct_external_prefixes(#[case] prefix: &str) {}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn better_empty_redirection(prefix: &str) -> Result {
    let code = format!("ls | each {{ |it| {prefix}cococo $it.name }} | ignore");

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(())
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn explicit_glob(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.empty_file("D&D_volume_1.txt")?;
    playground.empty_file("D&D_volume_2.txt")?;
    playground.empty_file("foo.sh")?;

    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo ('*.txt' | into glob)"))?;

    assert_contains("D&D_volume_1.txt", &actual);
    assert_contains("D&D_volume_2.txt", actual);
    Ok(())
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn bare_word_expand_path_glob(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.empty_file("D&D_volume_1.txt")?;
    playground.empty_file("D&D_volume_2.txt")?;
    playground.empty_file("foo.sh")?;

    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo *.txt"))?;

    assert_contains("D&D_volume_1.txt", &actual);
    assert_contains("D&D_volume_2.txt", actual);
    Ok(())
}

/// A glob written with a leading `./` keeps it in the expanded arguments. Expanding the literal
/// prefix used to drop it, so `./src/*.rs` arrived as `src/lib.rs` and tools like `go build`
/// couldn't tell it from a package name.
// End-to-end check that the parser hands `./sub/*` to expand_glob unchanged.
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn glob_keeps_leading_dot_slash(playground: Playground) -> Result {
    playground.dir("sub")?;
    playground.empty_file("sub/a.txt")?;

    let actual: String = test().cwd(playground.path()).run("^cococo ./sub/*")?;

    assert_eq!(
        actual,
        cfg_select! {
            windows => r".\sub\a.txt",
            _ => "./sub/a.txt",
        }
    );
    Ok(())
}

/// With dc-glob, braces alternate in an argument that is a glob. A word with braces but no `*`,
/// `?` or `[` isn't a glob, so it reaches the program unchanged. Glob matches come in
/// filesystem order, so the arguments are sorted before comparing.
#[apply(direct_external_prefixes)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB)]
#[deps(TESTBIN_COCOCO)]
fn dc_glob_braces_in_external_arguments(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.empty_file("a.rs")?;
    playground.empty_file("b.toml")?;
    playground.empty_file("c.txt")?;

    test()
        .cwd(playground.path())
        .run(format!(
            "{prefix}cococo *.{{rs,toml}} HEAD@{{1}} x{{a,b}} | split row ' ' | sort"
        ))
        .expect_value_eq(["HEAD@{1}", "a.rs", "b.toml", "x{a,b}"])
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn backtick_expand_path_glob(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.empty_file("D&D_volume_1.txt")?;
    playground.empty_file("D&D_volume_2.txt")?;
    playground.empty_file("foo.sh")?;

    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo `*.txt`"))?;

    assert_contains("D&D_volume_1.txt", &actual);
    assert_contains("D&D_volume_2.txt", actual);
    Ok(())
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn single_quote_does_not_expand_path_glob(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("D&D_volume_1.txt")?;
    playground.empty_file("D&D_volume_2.txt")?;
    playground.empty_file("foo.sh")?;

    test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo '*.txt'"))
        .expect_value_eq("*.txt")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn double_quote_does_not_expand_path_glob(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("D&D_volume_1.txt")?;
    playground.empty_file("D&D_volume_2.txt")?;
    playground.empty_file("foo.sh")?;

    test()
        .cwd(playground.path())
        .run(format!(r#"{prefix}cococo "*.txt""#))
        .expect_value_eq("*.txt")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_FAIL)]
fn failed_command_with_semicolon_will_not_execute_following_cmds(
    #[ignore] playground: Playground,
    prefix: &str,
) -> Result {
    let code = format!("try {{ {prefix}fail; echo done }} catch {{ 'stopped' }}");

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("stopped")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_args_with_quoted(prefix: &str, #[ignore] playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run(format!(r#"{prefix}cococo "foo=bar 'hi'""#))
        .expect_value_eq("foo=bar 'hi'")
}

#[apply(direct_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_arg_with_option_like_embedded_quotes(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo -- --foo='bar' -foo='bar'"))
        .expect_value_eq("--foo=bar -foo=bar")
}

// FIXME: parser complains about invalid characters after single quote
#[apply(direct_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_arg_with_non_option_like_embedded_quotes(
    #[ignore] playground: Playground,
    prefix: &str,
) -> Result {
    test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo foo='bar' 'foo'=bar"))
        .expect_value_eq("foo=bar foo=bar")
}

// FIXME: parser bug prevents expressions from appearing within GlobPattern substrings
#[apply(direct_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_arg_with_string_interpolation(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    let code = format!(r#"{prefix}cococo foo=(2 + 2) $"foo=(2 + 2)" foo=$"(2 + 2)""#);

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("foo=4 foo=4 foo=4")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_NONU)]
fn external_arg_with_variable_name(prefix: &str, #[ignore] playground: Playground) -> Result {
    let code = format!(
        r#"
                let dump_command = "PGPASSWORD='db_secret' pg_dump -Fc -h 'db.host' -p '$db.port' -U postgres -d 'db_name' > '/tmp/dump_name'"
                {prefix}nonu $dump_command
            "#
    );

    test().cwd(playground.path()).run(code).expect_value_eq(
            "PGPASSWORD='db_secret' pg_dump -Fc -h 'db.host' -p '$db.port' -U postgres -d 'db_name' > '/tmp/dump_name'",
        )
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_escape_args(prefix: &str, #[ignore] playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run(format!(r#"{prefix}cococo "\"abcd""#))
        .expect_value_eq(r#""abcd"#)
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_ndots_args(prefix: &str) -> Result {
    let code = format!(
        "{prefix}cococo foo/. foo/.. foo/... foo/./bar foo/../bar foo/.../bar ./bar ../bar .../bar"
    );

    test().run(code).expect_value_eq(cfg_select! {
        windows => {
            // Windows is a bit weird right now, where if ndots has to fix something it's going to
            // change everything to backslashes too. Would be good to fix that
            r"foo/. foo/.. foo\..\.. foo/./bar foo/../bar foo\..\..\bar ./bar ../bar ..\..\bar"
        }
        _ => "foo/. foo/.. foo/../.. foo/./bar foo/../bar foo/../../bar ./bar ../bar ../../bar",
    })
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_ndots_leading_dot_slash(prefix: &str) -> Result {
    // Don't expand ndots with a leading `./`
    test()
        .run(format!("{prefix}cococo ./... ./...."))
        .expect_value_eq("./... ./....")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_dots_inside_component_args(prefix: &str) -> Result {
    // `...` at the end of a component (git revision ranges) is not ndots, so the arg is passed
    // through untouched: no separator rewrite, no collapsed `//`
    test()
        .run(format!(
            "{prefix}cococo origin/main... origin//main... a.../b"
        ))
        .expect_value_eq("origin/main... origin//main... a.../b")
}

// #13381
#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_bazel_targets(prefix: &str) -> Result {
    test()
        .run(format!("{prefix}cococo //... //foo/... @repo//..."))
        .expect_value_eq("//... //foo/... @repo//...")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_command_url_args(prefix: &str) -> Result {
    // If ndots is not handled correctly, we can lose the double forward slashes that are needed
    // here
    let code = format!("{prefix}cococo http://example.com http://example.com/.../foo //foo");

    test()
        .run(code)
        .expect_value_eq("http://example.com http://example.com/.../foo //foo")
}

#[apply(run_external_prefixes)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only runs on Linux, where controlling the HOME var is reliable"
)]
#[nu_test_support::test]
#[deps(NU, TESTBIN_COCOCO)]
fn external_command_expand_tilde(prefix: &str, #[ignore] playground: Playground) -> Result {
    // Make a copy of the testbin that can be found through tilde expansion.
    let testbin_path = playground.path().join("test_cococo");
    fs::copy(TESTBIN_COCOCO.path(), &testbin_path)?;

    // For this to work the process needs to have the `HOME` env set,
    // but we only get the path via the playground, so we cannot attribute this test function.
    test()
        .env("HOME", playground.path())
        .run(format!("nu -n -c '{prefix}~/test_cococo hello'"))
        .expect_value_eq("hello")
}

// FIXME: parser bug prevents expressions from appearing within GlobPattern substrings
#[apply(direct_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn external_arg_expand_tilde(prefix: &str, #[ignore] playground: Playground) -> Result {
    let home = dirs::home_dir().expect("failed to find home dir");
    test()
        .cwd(playground.path())
        .run(format!("{prefix}cococo ~/foo ~/(2 + 2)"))
        .expect_value_eq(format!(
            "{} {}",
            home.join("foo").display(),
            home.join("4").display()
        ))
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_NONU)]
fn external_command_not_expand_tilde_with_quotes(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    test()
        .cwd(playground.path())
        .run(format!(r#"{prefix}nonu "~""#))
        .expect_value_eq("~")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_NONU)]
fn external_command_expand_tilde_with_back_quotes(
    #[ignore] playground: Playground,
    prefix: &str,
) -> Result {
    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}nonu `~`"))?;
    assert_contains_not("~", actual);
    Ok(())
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_INPUT_BYTES_LENGTH)]
fn external_command_receives_raw_binary_data(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    test()
        .cwd(playground.path())
        .run(format!("0x[deadbeef] | {prefix}input_bytes_length"))
        .expect_value_eq("4")
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_cmd_files(#[ignore] playground: Playground, prefix: &str) -> Result {
    playground.file(
        "foo.cmd",
        "
                @echo off
                echo Hello World
            ",
    )?;

    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}foo.cmd"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_batch_files(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.file(
        "foo.bat",
        indoc::indoc! {"
            @echo off
            echo Hello World
        "},
    )?;

    let actual: String = test()
        .cwd(playground.path())
        .run(format!("{prefix}foo.bat"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_batch_files_without_cmd_extension(
    #[ignore] playground: Playground,
    prefix: &str,
) -> Result {
    playground.file(
        "foo.cmd",
        indoc::indoc! {"
            @echo off
            echo Hello World
        "},
    )?;

    let actual: String = test().cwd(playground.path()).run(format!("{prefix}foo"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_batch_files_without_bat_extension(
    #[ignore] playground: Playground,
    prefix: &str,
) -> Result {
    playground.file(
        "foo.bat",
        indoc::indoc! {"
            @echo off
            echo Hello World
        "},
    )?;

    let actual: String = test().cwd(playground.path()).run(format!("{prefix}foo"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn quotes_trimmed_when_shelling_out(prefix: &str) -> Result {
    // Regression test for a bug where quotes around string args weren't trimmed before shelling out to cmd.exe.
    test()
        .run(format!(r#"{prefix}cococo "foo""#))
        .expect_value_eq("foo")
}

#[apply(run_external_prefixes)]
#[nu_test_support::test]
#[deps(TESTBIN_ECHO_ENV_MIXED)]
fn redirect_combine(prefix: &str, #[ignore] playground: Playground) -> Result {
    let code = format!("{prefix}echo_env_mixed out-err FOO BAR o+e>| str join ''");

    let actual: String = test()
        .env("FOO", "Foo")
        .env("BAR", "Bar")
        .cwd(playground.path())
        .run(code)?;

    assert_eq!(actual, "Foo\nBar\n");
    Ok(())
}

#[cfg(windows)]
#[nu_test_support::test]
fn external_keeps_existing_extensions_after_append(playground: Playground) -> Result {
    playground.file("nu_lookup.cmd", "@exit /b 23")?;
    let result: CompleteResult = test()
        .inherit_env_if_set("SystemRoot")
        .cwd(playground.path())
        .run("$env.PATHEXT = '.BAT;.CMD' | append '.NU'; ^nu_lookup | complete")?;
    assert_eq!(result.exit_code, 23, "{}", result.stderr);
    Ok(())
}

#[cfg(windows)]
#[rstest]
#[case::hidden("hide-env PATHEXT")]
#[case::empty("$env.PATHEXT = ''")]
#[nu_test_support::test]
#[deps(NU)]
fn external_falls_back_to_process_pathext(
    #[case] setup: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("nu_lookup.cmd", "@exit /b 23")?;
    let result: CompleteResult = test()
        .inherit_env_if_set("SystemRoot")
        .env("PATHEXT", ".EXE;.CMD")
        .cwd(playground.path())
        .run_with_data(
            "let code; nu -n -c $code | complete",
            format!("{setup}; ^nu_lookup"),
        )?;
    assert_eq!(result.exit_code, 23, "{}", result.stderr);
    Ok(())
}

// The process PATHEXT cannot satisfy both orders. Resolve the same name twice
// to check that a previous lookup doesn't cache the order either (#7171).
#[cfg(windows)]
#[nu_test_support::test]
fn external_uses_shell_pathext(playground: Playground) -> Result {
    playground.file("nu_lookup.bat", "@exit /b 17")?;
    playground.file("nu_lookup.cmd", "@exit /b 23")?;

    let codes: Vec<i64> = test()
        .inherit_env_if_set("SystemRoot")
        .cwd(playground.path())
        .run(
            "
            hide-env -i PATHEXT
            overlay new ext_test
            load-env {PathExt: '.BAT;.CMD'}
            let first = with-env {PATHEXT: '.CMD;.BAT'} { ^nu_lookup | complete }
            let second = with-env {PATHEXT: '.BAT;.CMD'} { ^nu_lookup | complete }
            [$first.exit_code $second.exit_code]
        ",
        )?;
    assert_eq!(codes, [23, 17]);
    Ok(())
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_ps1_files(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.file("foo.ps1", "Write-Host Hello World")?;

    let actual: String = test()
        .inherit_path()
        .inherit_env_if_set("SystemRoot")
        .cwd(playground.path())
        .run(format!("{prefix}foo.ps1"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

#[cfg(windows)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn can_run_ps1_files_with_space_in_path(prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.dir("path with space")?;
    playground.file("path with space/foo.ps1", "Write-Host Hello World")?;

    let actual: String = test()
        .inherit_path()
        .inherit_env_if_set("SystemRoot")
        .cwd(playground.path().join("path with space"))
        .run(format!("{prefix}foo.ps1"))?;
    assert_contains("Hello World", actual);
    Ok(())
}

// Scripts run through their file association (#19584). Windows associates `.vbs`
// with WScript by default and `.VBS` is in the default PATHEXT, so no registry
// change is needed.
//
// rstest names each `#[values]` case after its text, e.g. `name_1_____hello_vbs__`,
// which `non_snake_case` rejects; the lint is allowed for the whole module.
#[cfg(windows)]
#[allow(
    non_snake_case,
    reason = "rstest names the cases after the script paths"
)]
mod file_association {
    use super::*;
    use std::path::Path;

    /// Writes `ran.txt` next to the script, proving that it ran.
    const MARKER_VBS: &str = r#"Set fso = CreateObject("Scripting.FileSystemObject")
fso.CreateTextFile(fso.GetParentFolderName(WScript.ScriptFullName) & "\ran.txt", True).Close
"#;

    /// Runs `code` in `cwd` and reports whether the `.vbs` script wrote its
    /// marker file into `marker_dir`.
    fn run_marker_script(cwd: &Path, marker_dir: &Path, code: &str) -> Result<bool> {
        let marker = marker_dir.join("ran.txt");
        let _: Value = test()
            .inherit_path()
            .inherit_env_if_set("SystemRoot")
            .cwd(cwd)
            .run(code)?;
        // `cmd /C` normally waits for WScript, but give it a moment just in case.
        let ran = (0..50).any(|_| {
            marker.exists() || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                marker.exists()
            }
        });
        Ok(ran)
    }

    #[rstest]
    #[case::builtin("dir")]
    #[case::special_chars("R&D")]
    #[nu_test_support::test]
    #[deps(NU)]
    fn exec_runs_the_selected_script(
        #[case] name: &str,
        #[ignore] playground: Playground,
    ) -> Result {
        let script = format!(
            r#"If WScript.Arguments.Count <> 2 Then WScript.Quit 1
If WScript.Arguments(0) <> "" Or WScript.Arguments(1) <> "two words" Then WScript.Quit 1
{MARKER_VBS}"#
        );
        playground.file(format!("tools/{name}.vbs"), script)?;
        let code = format!(
            r#"nu -n -c '
            $env.PATH = $env.PATH | prepend ($env.PWD | path join tools)
            $env.PATHEXT = ".VBS;.CMD"
            exec "{name}" "" "two words"
        '"#
        );
        let cwd = playground.path();
        assert!(run_marker_script(cwd, &cwd.join("tools"), &code)?);
        Ok(())
    }

    // `./script.vbs` used to reach cmd.exe as typed, and cmd.exe parsed it as
    // the command `.`.
    #[apply(run_external_prefixes)]
    #[nu_test_support::test]
    fn can_run_file_associated_scripts_with_forward_slashes(
        prefix: &str,
        #[values(
            "./hello.vbs",
            "./hello",
            "./sub/hello.vbs",
            "./sub/./hello.vbs",
            r".\sub\hello.vbs"
        )]
        name: &str,
        #[ignore] playground: Playground,
    ) -> Result {
        playground.file("hello.vbs", MARKER_VBS)?;
        playground.file("sub/hello.vbs", MARKER_VBS)?;

        // The script writes its marker next to itself, i.e. in the name's parent dir.
        let script_dir = Path::new(name).parent().unwrap_or(Path::new("."));
        let ran = run_marker_script(
            playground.path(),
            &playground.path().join(script_dir),
            &format!("{prefix}{name}"),
        )?;
        assert!(ran, "{prefix}{name} did not run the script");
        Ok(())
    }

    // Only the name as typed may reach cmd.exe's parser, not the cwd: spaces or
    // `&` in the directory name must not break running a file-associated script.
    #[apply(run_external_prefixes)]
    #[nu_test_support::test]
    fn can_run_file_associated_scripts_in_dirs_with_cmd_special_chars(
        prefix: &str,
        #[values("John Doe", "R&D")] dir: &str,
        #[values(r".\hello.vbs", "./hello.vbs", r#".\hello.vbs "a b""#)] name: &str,
        #[ignore] playground: Playground,
    ) -> Result {
        playground.file(format!("{dir}/hello.vbs"), MARKER_VBS)?;
        let cwd = playground.path().join(dir);

        let ran = run_marker_script(&cwd, &cwd, &format!("{prefix}{name}"))?;
        assert!(ran, "{prefix}{name} did not run the script in {dir:?}");
        Ok(())
    }
}

#[rstest]
#[case::caret("^")]
#[case::run_external("run-external ")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn can_run_external_without_path_env(
    #[case] prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    let bin = TESTBIN_COCOCO.path().to_string_lossy().into_owned();
    let code = format!(
        "
                hide-env -i PATH
                hide-env -i Path
                let bin = $in
                {prefix}$bin
            "
    );

    test()
        .cwd(playground.path())
        .run_with_data(code, bin)
        .expect_value_eq("cococo")
}

#[rstest]
#[case::caret("^")]
#[case::run_external("run-external ")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO, TESTBIN_MEOW)]
fn expand_command_if_list(#[case] prefix: &str, #[ignore] playground: Playground) -> Result {
    playground.file("foo.txt", "Hello World")?;
    let actual: String = test()
        .cwd(playground.path())
        .run(format!("let cmd = ['meow']; {prefix}$cmd foo.txt"))?;

    assert_contains("Hello World", actual);
    Ok(())
}

#[rstest]
#[case::caret("^")]
#[case::run_external("run-external ")]
#[nu_test_support::test]
fn error_when_command_list_empty(#[case] prefix: &str, #[ignore] playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run(format!("let cmd = []; {prefix}$cmd"))
        .expect_shell_error()?;

    assert_contains("Missing parameter", err.to_string());
    Ok(())
}

/// Writes an executable `name` with `content` in the playground and returns its path.
#[cfg(unix)]
fn write_executable(
    playground: &Playground,
    name: &str,
    content: &str,
    mode: u32,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = playground.path().join(name);
    fs::write(&path, content).expect("write the script");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("set permissions");
    path
}

/// Runs `code` in the playground and returns the shell error it fails with.
///
/// A script that was just written can fail to start with "Text file busy" when another test
/// forks while its file is still open for writing, so that is retried
/// (see https://github.com/rust-lang/rust/issues/114554).
#[cfg(unix)]
fn run_expecting_start_error(playground: &Playground, code: &str) -> Result<ShellError> {
    use nu_protocol::shell_error::io::ErrorKind;

    let mut attempts = 0;
    loop {
        let err = test()
            .cwd(playground.path())
            .run(code)
            .expect_shell_error()?;
        let busy = matches!(
            &err,
            ShellError::Io(err) if matches!(err.kind, ErrorKind::Std(std::io::ErrorKind::ExecutableFileBusy, ..))
        );
        attempts += 1;
        if !busy || attempts == 5 {
            return Ok(err);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn missing_shebang_interpreter_error(prefix: &str, #[ignore] playground: Playground) -> Result {
    write_executable(
        &playground,
        "script.sh",
        "#!/nonexistent/interpreter\necho hi\n",
        0o755,
    );

    let err = run_expecting_start_error(&playground, &format!("{prefix}./script.sh"))?;

    match err {
        ShellError::ExternalCommand { label, help, .. } => {
            assert_eq!(label, "`./script.sh` exists but could not be started");
            assert_contains("`#!/nonexistent/interpreter`", &help);
            assert_contains("was not found", &help);
            assert_contains("No such file or directory", &help);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[cfg(unix)]
#[apply(run_external_prefixes)]
#[nu_test_support::test]
fn non_executable_shebang_interpreter_error(
    prefix: &str,
    #[ignore] playground: Playground,
) -> Result {
    use nu_protocol::shell_error::io::ErrorKind;

    let interpreter = write_executable(&playground, "interpreter", "not a program\n", 0o644);
    let script = write_executable(
        &playground,
        "script.sh",
        &format!("#!{}\necho hi\n", interpreter.display()),
        0o755,
    );

    let err = run_expecting_start_error(&playground, &format!("{prefix}./script.sh"))?;

    match err {
        // Not an internal error that points at a line of Rust code.
        ShellError::Io(err) => {
            assert!(matches!(
                err.kind,
                ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
            ));
            assert_eq!(err.path, Some(script));
            assert!(err.location.is_none());
            Ok(())
        }
        err => Err(err.into()),
    }
}

/// `sleep` keeps the pipe open after `sh` has exited, so without the interrupt these would wait
/// for it (#18113). It holds only one of stdout and stderr, or `complete` would wait for the other.
#[cfg(unix)]
#[rstest]
#[case::ignore("2>", "SH | ignore")]
#[case::ignore_both("2>", "SH out+err>| ignore")]
#[case::lines("2>", "SH | lines")]
#[case::collect("2>", "SH | str length")]
#[case::complete("2>", "SH | complete")]
#[case::do_capture_stderr(">", "do -c { SH } | complete")]
#[case::save_stderr(">", "SH | save -f /dev/null")]
#[nu_test_support::test]
#[deps(NU)]
fn interrupt_ends_waiting_for_a_pipe_left_open(
    #[case] redirect: &str,
    #[case] pipeline: &str,
) -> Result {
    let sh = format!("^sh -c 'sleep 15 {redirect} /dev/null & kill -INT $PPID'");
    let code = pipeline.replace("SH", &sh);

    let start = nu_utils::time::Instant::now();
    let result: CompleteResult = test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)?;
    assert_contains("Operation interrupted", result.stderr);
    assert!(start.elapsed() < std::time::Duration::from_secs(12));
    Ok(())
}

#[test]
fn command_with_non_breaking_space_gets_hint() -> Result {
    // A non-breaking space before `select` isn't a separator, so it becomes part of the
    // command name (#19122).
    let err = test()
        .run("[{a: 1}] |\u{a0}select a")
        .expect_shell_error()?;

    match err {
        ShellError::ExternalCommand { label, help, .. } => {
            assert_eq!(label, "Command `\u{a0}select` not found");
            assert_eq!(
                help,
                "The command name contains a non-breaking space (U+00A0). \
                 Replace it with a normal space: `select`"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}
