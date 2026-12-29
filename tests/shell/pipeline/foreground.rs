use nix::{
    errno::Errno,
    fcntl::{FcntlArg::F_SETFD, FdFlag, fcntl},
    libc,
    pty::openpty,
    unistd::setsid,
};
use nu_test_support::prelude::*;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream, unix::process::CommandExt},
    process::Command,
    sync::Mutex,
    time::Duration,
};

// The `sh` scripts below wait for Ctrl+C in a loop of short sleeps instead of a `read`. When the
// signal arrives just before `read` blocks, the bash 3.2 that is `sh` on macOS runs the trap only
// after `read` returns, which it never does.

// Don't let another test spawn between openpty and FD_CLOEXEC.
static PTY_LOCK: Mutex<()> = Mutex::new(());

// Put a controlling terminal on stdin and capture stdout/stderr on a socket
// so terminal echo cannot satisfy assertions.
fn with_nu<T>(
    args: &[&str],
    run: impl FnOnce(&mut File, &mut UnixStream) -> io::Result<T>,
) -> io::Result<T> {
    let lock = PTY_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let pty = openpty(None, None)?;
    for fd in [&pty.master, &pty.slave] {
        fcntl(fd, F_SETFD(FdFlag::FD_CLOEXEC))?;
    }

    let (mut output, writer) = UnixStream::pair()?;
    output.set_read_timeout(Some(Duration::from_secs(15)))?;

    let mut nu = Command::new(NU.path());
    // Keep reedline from querying cursor position, and keep Nu on OSC 133 if run inside VS Code.
    nu.args(args)
        .env("TERM", "dumb")
        .env_remove("TERM_PROGRAM")
        .stdin(pty.slave)
        .stdout(OwnedFd::from(writer.try_clone()?))
        .stderr(OwnedFd::from(writer));

    // SAFETY: only set up the child's session and controlling terminal before exec.
    unsafe {
        nu.pre_exec(|| {
            setsid()?;
            Errno::result(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
            Ok(())
        });
    }

    let mut child = nu.spawn()?;
    drop(nu);
    drop(lock);

    let mut terminal = File::from(pty.master);
    let result = run(&mut terminal, &mut output);
    drop(terminal);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let value = result?;
    assert!(status.success(), "nu exited with {status}");
    Ok(value)
}

fn run_pipeline(code: &str, keys: &[u8]) -> io::Result<Vec<String>> {
    with_nu(&["-n", "-i", "-c", code], |terminal, output| {
        let mut lines = BufReader::new(output).lines();
        let ready = lines.next().transpose()?;
        if ready.as_deref() != Some("ready") {
            return Err(io::Error::other(format!("expected ready, got {ready:?}")));
        }
        terminal.write_all(keys)?;
        let mut read = Vec::new();
        for line in lines {
            match line {
                Ok(line) => read.push(line),
                Err(err) => {
                    return Err(io::Error::new(
                        err.kind(),
                        format!("{err}, read so far: {read:?}"),
                    ));
                }
            }
        }
        Ok(read)
    })
}

fn read_until(output: &mut UnixStream, stop: impl Fn(&str) -> bool) -> io::Result<String> {
    let mut buf = String::new();
    let mut chunk = [0u8; 4096];

    while !stop(&buf) {
        let n = output
            .read(&mut chunk)
            .map_err(|err| io::Error::new(err.kind(), format!("{err}, read so far: {buf:?}")))?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("EOF, read so far: {buf:?}"),
            ));
        }
        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }

    Ok(buf)
}

fn has_line(text: &str, expected: &str) -> bool {
    text.lines().any(|line| line == expected)
}

#[test]
#[deps(NU)]
fn ctrl_c_interrupts_both_external_commands() -> Result {
    // Forward readiness through the pipe so both INT traps are installed before Ctrl+C.
    let code = r#"
        ^sh -c 'trap "echo producer >&2; exit 0" INT; echo ready; while :; do sleep 0.05; done'
        | ^sh -c 'trap "echo consumer; exit 0" INT; read -r line && echo "$line"; while :; do sleep 0.05; done'
        print resumed
    "#;
    let mut lines = run_pipeline(code, b"\x03")?;
    // Nu moves on only after both commands exit, but they can print in either order.
    assert_eq!(lines.pop().as_deref(), Some("resumed"), "{lines:?}");
    lines.sort_unstable();
    assert_eq!(lines, ["consumer", "producer"]);
    Ok(())
}

#[test]
#[deps(NU)]
fn ctrl_c_interrupts_abandoned_producer_in_repl() -> Result {
    const PROMPT_END: &str = "\x1b]133;B\x1b\\";
    const CMD_START: &str = "\x1b]133;C\x1b\\";
    const CMD_END: &str = "\x1b]133;D;";

    // Disable OSC 2 window titles so they don't appear after CMD_START.
    let args = [
        "-n",
        "--no-history",
        "--no-std-lib",
        "-e",
        "$env.config.shell_integration.osc2 = false",
    ];

    with_nu(&args, |terminal, output| {
        read_until(output, |buf| buf.contains(PROMPT_END))?;

        let cmd = concat!(
            "^sh -c 'trap \"echo producer >&2; exit 0\" INT; echo ready >&2; while :; do sleep 0.05; done'",
            " | get foo\r",
        );
        terminal.write_all(cmd.as_bytes())?;

        read_until(output, |buf| {
            let Some((_, out)) = buf.split_once(CMD_START) else {
                return false;
            };
            has_line(out, "ready") && out.contains("incompatible_path_access")
        })?;

        terminal.write_all(b"\x03")?;

        read_until(output, |buf| {
            let Some((out, rest)) = buf.split_once(CMD_END) else {
                return false;
            };
            has_line(out, "producer") && rest.contains(PROMPT_END)
        })?;

        terminal.write_all(b"exit\r")?;
        io::copy(output, &mut io::sink())?;
        Ok(())
    })?;

    Ok(())
}

#[test]
#[deps(NU)]
fn ctrl_c_interrupts_abandoned_producer_before_input() -> Result {
    for flag in ["", "--reedline"] {
        let code = format!(
            r#"
                ^sh -c 'trap "echo producer >&2; exit 0" INT; echo ready >&2; while :; do sleep 0.05; done'
                | input {flag} (do {{ print waiting; 'ask: ' }})
                | print
            "#
        );

        with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
            read_until(output, |buf| {
                has_line(buf, "ready") && has_line(buf, "waiting")
            })?;

            terminal.write_all(b"\x03")?;

            read_until(output, |buf| {
                has_line(buf, "producer") && buf.contains("ask: ")
            })?;

            terminal.write_all(b"hello\r")?;

            let mut rest = String::new();
            output.read_to_string(&mut rest)?;
            assert!(has_line(&rest, "hello"), "{rest:?}");
            Ok(())
        })?;
    }

    Ok(())
}

#[test]
#[deps(NU)]
fn non_interactive_input_does_not_wait_for_producer() -> Result {
    for flag in ["", "--reedline"] {
        let dir = tempfile::tempdir()?;
        let done = dir.path().join("done");
        let done_path = done.to_str().expect("tempdir path should be UTF-8");

        // The producer stays alive until the test creates `done`, so this times out
        // if non-interactive `input` waits for it before prompting.
        let code = format!(
            r#"
                ^sh -c 'while [ ! -e "$1" ]; do sleep 0.05; done' _ '{done_path}'
                | input {flag} 'ask: '
                | print
            "#
        );

        with_nu(&["-n", "-c", &code], |terminal, output| {
            read_until(output, |buf| buf.contains("ask: "))?;

            terminal.write_all(b"hello\r")?;
            read_until(output, |buf| has_line(buf, "hello"))?;

            std::fs::write(&done, "")?;
            io::copy(output, &mut io::sink())?;
            Ok(())
        })?;
    }

    Ok(())
}

#[test]
#[deps(NU)]
fn ctrl_c_at_rm_prompt_stops_the_command() -> Result {
    // `-i` asks about each file, `-I` asks once.
    for flag in ["-i", "-I"] {
        let dir = tempfile::tempdir()?;
        let files = ["a", "b", "c", "d"].map(|name| dir.path().join(name));
        for file in &files {
            std::fs::write(file, "")?;
        }
        let path = dir.path().to_str().expect("tempdir path should be UTF-8");

        let code = format!(
            "
                cd '{path}'
                try {{ rm --permanent {flag} missing a b c d; print finished }} catch {{|e| print $e.msg }}
            "
        );

        with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
            read_until(output, |buf| buf.contains("[Y/N]: "))?;

            terminal.write_all(b"\x03")?;

            let mut rest = String::new();
            output.read_to_string(&mut rest)?;
            assert!(!rest.contains("[Y/N]"), "{flag} asked again: {rest:?}");
            assert!(rest.contains("Operation interrupted"), "{rest:?}");
            // `rm` found the missing file before it asked
            assert!(rest.contains("Not found"), "{flag} lost an error: {rest:?}");
            Ok(())
        })?;

        for file in &files {
            assert!(file.exists(), "{flag} removed {file:?}");
        }
    }

    Ok(())
}

#[test]
#[deps(NU)]
fn ctrl_c_at_verbose_rm_prompt_prints_what_was_done() -> Result {
    let dir = tempfile::tempdir()?;
    for name in ["a", "b"] {
        std::fs::write(dir.path().join(name), "")?;
    }
    let path = dir.path().to_str().expect("tempdir path should be UTF-8");

    let code = format!(
        "cd '{path}'; try {{ rm --permanent -i -v missing a b }} catch {{|e| print $e.msg }}"
    );

    with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
        read_until(output, |buf| buf.contains("[Y/N]: "))?;
        terminal.write_all(b"y")?;
        read_until(output, |buf| buf.contains("[Y/N]: "))?;
        terminal.write_all(b"\x03")?;

        let mut rest = String::new();
        output.read_to_string(&mut rest)?;
        assert!(rest.contains("rm: removed '"), "{rest:?}");
        assert!(rest.contains("rm: could not remove '"), "{rest:?}");
        assert!(rest.contains("Operation interrupted"), "{rest:?}");
        Ok(())
    })?;

    Ok(())
}

#[test]
#[deps(NU)]
fn rm_recursive_interactive_verbose_lists_confirmed_tree_and_skips_declined() -> Result {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("a/sub"))?;
    std::fs::write(dir.path().join("a/file.txt"), "")?;
    std::fs::write(dir.path().join("a/sub/nested.txt"), "")?;
    std::fs::create_dir_all(dir.path().join("b"))?;
    std::fs::write(dir.path().join("b/keep.txt"), "")?;
    let path = dir.path().to_str().expect("tempdir path should be UTF-8");

    let code = format!(
        "cd '{path}'; rm --permanent -r -i -v a b | select path deleted | to json --raw | print"
    );

    with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
        let prompt1 = read_until(output, |buf| buf.contains("[Y/N]: "))?;
        let first_is_a = prompt1.contains("/a'");
        terminal.write_all(if first_is_a { b"y" } else { b"n" })?;

        read_until(output, |buf| buf.contains("[Y/N]: "))?;
        terminal.write_all(if first_is_a { b"n" } else { b"y" })?;

        let mut rest = String::new();
        output.read_to_string(&mut rest)?;
        assert!(
            rest.contains("file.txt"),
            "missing confirmed file: {rest:?}"
        );
        assert!(
            rest.contains("nested.txt"),
            "missing confirmed nested file: {rest:?}"
        );
        assert!(
            !rest.contains("keep.txt"),
            "declined directory children should not be listed: {rest:?}"
        );
        Ok(())
    })?;

    assert!(!dir.path().join("a").exists());
    assert!(dir.path().join("b/keep.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn ctrl_c_at_recursive_verbose_rm_prompt_prints_removed_children() -> Result {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("d1/sub"))?;
    std::fs::write(dir.path().join("d1/x.txt"), "")?;
    std::fs::write(dir.path().join("d1/sub/y.txt"), "")?;
    std::fs::create_dir_all(dir.path().join("d2"))?;
    std::fs::write(dir.path().join("d2/z.txt"), "")?;
    let path = dir.path().to_str().expect("tempdir path should be UTF-8");

    let code =
        format!("cd '{path}'; try {{ rm --permanent -r -i -v d1 d2 }} catch {{|e| print $e.msg }}");

    let mut confirmed_d1 = false;
    with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
        let prompt1 = read_until(output, |buf| buf.contains("[Y/N]: "))?;
        confirmed_d1 = prompt1.contains("/d1'");
        terminal.write_all(b"y")?;

        read_until(output, |buf| buf.contains("[Y/N]: "))?;
        terminal.write_all(b"\x03")?;

        let mut rest = String::new();
        output.read_to_string(&mut rest)?;
        if confirmed_d1 {
            assert!(
                rest.contains("rm: removed '") && rest.contains("x.txt"),
                "{rest:?}"
            );
            assert!(rest.contains("y.txt"), "{rest:?}");
        } else {
            assert!(
                rest.contains("rm: removed '") && rest.contains("z.txt"),
                "{rest:?}"
            );
        }
        assert!(rest.contains("Operation interrupted"), "{rest:?}");
        Ok(())
    })?;

    if confirmed_d1 {
        assert!(!dir.path().join("d1").exists());
        assert!(dir.path().join("d2/z.txt").exists());
    } else {
        assert!(!dir.path().join("d2").exists());
        assert!(dir.path().join("d1/sub/y.txt").exists());
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn rm_recursive_interactive_once_verbose_confirm_and_decline() -> Result {
    for confirm in [true, false] {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("tree/sub"))?;
        std::fs::write(dir.path().join("tree/a.txt"), "")?;
        std::fs::write(dir.path().join("tree/sub/b.txt"), "")?;
        let path = dir.path().to_str().expect("tempdir path should be UTF-8");

        let code =
            format!("cd '{path}'; rm --permanent -r -I -v tree | get path | to json --raw | print");

        with_nu(&["-n", "-i", "-c", &code], |terminal, output| {
            read_until(output, |buf| buf.contains("[Y/N]: "))?;
            terminal.write_all(if confirm { b"y" } else { b"n" })?;

            let mut rest = String::new();
            output.read_to_string(&mut rest)?;
            if confirm {
                assert!(rest.contains("a.txt"), "{rest:?}");
                assert!(rest.contains("b.txt"), "{rest:?}");
            } else {
                assert!(rest.contains("[]"), "{rest:?}");
            }
            Ok(())
        })?;

        assert_eq!(dir.path().join("tree").exists(), !confirm);
    }

    Ok(())
}

#[test]
#[deps(NU)]
fn sigterm_runs_finally_with_interactive_flag() -> Result {
    let code = r#"^$nu.current-exe -n -i -c "try { kill --signal 15 $nu.pid; sleep 5sec } finally { print cleanup }"
        | complete
        | print $"($in.stdout | str trim) ($in.exit_code)""#;
    let output = with_nu(&["-n", "-c", code], |_, output| io::read_to_string(output))?;
    assert_eq!(output.trim_end(), "cleanup 143");
    Ok(())
}
