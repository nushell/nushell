use nu_test_support::prelude::*;

#[test]
fn mut_variable() -> Result {
    let mut tester = test();
    let () = tester.run("mut x = 0")?;
    let () = tester.run("$x = 1")?;
    tester.run("$x").expect_value_eq(1)
}

/// Regression test for #11712: under SQLite history, `history | last` during a
/// REPL command must return the previous command rather than the currently
/// running one, while space-prefixed excluded commands must not hide the
/// previous stored command.
#[cfg(all(unix, feature = "sqlite"))]
#[test]
#[deps(NU)]
fn sqlite_history_excludes_current_command_in_repl(playground: Playground) -> Result {
    use super::pipeline::foreground::{read_until, with_nu};
    use std::io::{self, Write};

    const PROMPT_END: &str = "\x1b]133;B\x1b\\";

    let history_path = playground.path().join("history.sqlite3");
    let results_path = playground.path().join("results.txt");
    let prerun = format!(
        r#"
        $env.config.history.file_format = "sqlite"
        $env.config.history.path = r#'{history}'#
        $env.config.history.ignore_space_prefixed = true
        $env.RESULTS = []
        def --env record-last [] {{
            let row = (history | last)
            $env.RESULTS = ($env.RESULTS | append (if $row == null {{ "NONE" }} else {{ $row.command }}))
        }}
        def save-results [] {{
            $env.RESULTS
            | append (history | length | into string)
            | str join "\n"
            | save --force r#'{results}'#
        }}
        "#,
        history = history_path.display(),
        results = results_path.display(),
    );

    with_nu(
        &["-n", "--no-std-lib", "-e", &prerun],
        |terminal, output| {
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            terminal.write_all(b"record-last\r")?;
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            terminal.write_all(b"1 + 1 | ignore\r")?;
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            terminal.write_all(b"record-last\r")?;
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            // Space-prefixed command is not saved to SQLite and must not exclude the previous item.
            terminal.write_all(b" record-last\r")?;
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            terminal.write_all(b"save-results; exit\r")?;
            io::copy(output, &mut io::sink())
        },
    )?;

    let results = std::fs::read_to_string(&results_path)?;
    assert_eq!(
        results.lines().collect::<Vec<_>>(),
        vec!["NONE", "1 + 1 | ignore", "record-last", "3"],
    );
    Ok(())
}
