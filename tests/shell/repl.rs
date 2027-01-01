use nu_test_support::prelude::*;

#[test]
fn mut_variable() -> Result {
    let mut tester = test();
    let () = tester.run("mut x = 0")?;
    let () = tester.run("$x = 1")?;
    tester.run("$x").expect_value_eq(1)
}

/// With SQLite history, `history` leaves out the running command (#11712). A space-prefixed line
/// isn't stored, so it must not hide the command before it.
#[cfg(all(unix, feature = "sqlite"))]
#[test]
#[deps(NU)]
fn sqlite_history_excludes_current_command_in_repl(playground: Playground) -> Result {
    use super::pipeline::foreground::{read_until, with_nu};
    use std::io::{self, Write};

    let dir = playground.path().display();
    let setup = format!(
        "cd '{dir}'; $env.config.history = {{file_format: sqlite, path: '{dir}/history.sqlite3'}}"
    );
    let lines = [
        "history | length | save --append out",
        "history | last | get command | save --append out",
        " history | last | get command | save --append out",
        "exit",
    ];

    with_nu(&["-n", "--no-std-lib", "-e", &setup], |terminal, output| {
        for line in lines {
            read_until(output, |buf| buf.contains("\x1b]133;B\x1b\\"))?;
            terminal.write_all(format!("{line}\r").as_bytes())?;
        }
        io::copy(output, &mut io::sink())
    })?;

    let out = std::fs::read_to_string(playground.path().join("out"))?;
    assert_eq!(out, format!("0{}{}", lines[0], lines[1]));
    Ok(())
}
