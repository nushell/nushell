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

fn read_until(output: &mut UnixStream, stop: impl Fn(&str) -> bool) -> io::Result<()> {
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

    Ok(())
}

fn has_line(text: &str, expected: &str) -> bool {
    text.lines().any(|line| line == expected)
}

#[test]
#[deps(NU)]
fn externals_get_default_job_control_signals() -> Result {
    // `sh` can't trap a signal that was ignored when it started.
    let code = r#"
        ^sh -c 'echo ready; for s in QUIT TSTP TTIN TTOU; do trap "echo $s" $s; kill -$s $$; done'
    "#;
    assert_eq!(run_pipeline(code, b"")?, ["QUIT", "TSTP", "TTIN", "TTOU"]);
    Ok(())
}

#[test]
#[deps(NU)]
fn exec_gets_default_job_control_signals() -> Result {
    let code = r#"
        exec sh -c 'echo ready; for s in QUIT TSTP TTIN TTOU; do trap "echo $s" $s; kill -$s $$; done'
    "#;
    assert_eq!(run_pipeline(code, b"")?, ["QUIT", "TSTP", "TTIN", "TTOU"]);
    Ok(())
}

#[test]
#[deps(NU)]
fn background_external_terminal_read_fails_without_freezing() -> Result {
    let code = "
        print ready
        let id = job spawn { ^cat | complete | get exit_code | job send 0 }
        let deadline = (date now) + 5sec
        while ($id in (job list | get id)) and (date now) < $deadline { sleep 10ms }
        let remaining = job list
        if ($remaining | is-empty) {
            print (job recv --timeout 1sec)
        } else {
            $remaining | get id | each { |id| try { job kill $id } } | ignore
            print 'job did not finish'
        }
    ";
    assert_eq!(run_pipeline(code, b"")?, ["1"]);
    Ok(())
}

#[test]
#[deps(NU)]
fn piped_external_does_not_stop_before_it_has_the_terminal() -> Result {
    // With piped stdin an external only gets the terminal once it has started.
    let code = "
        print ready
        'x' | ^sh -c 'kill -TTIN $$; kill -TTOU $$; echo alive'
    ";
    assert_eq!(run_pipeline(code, b"")?, ["alive"]);
    Ok(())
}

// Run in a separate process so changing signal dispositions cannot affect the test runner.
#[test]
fn foreground_guard_test_child() -> io::Result<()> {
    use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
    use nix::unistd::{self, getpgid, getppid};
    use std::sync::Arc;

    let Some(state_file) = std::env::var_os("NU_TEST_FOREGROUND_GUARD_STATE") else {
        return Ok(());
    };
    std::fs::write(&state_file, std::process::id().to_string())?;
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    // SAFETY: the default disposition installs no callback in this isolated process.
    unsafe { sigaction(Signal::SIGTTOU, &default) }?;
    let was_blocked = SigSet::thread_get_mask()?.contains(Signal::SIGTTOU);
    let parent_pgrp = getpgid(Some(getppid()))?;
    assert_ne!(parent_pgrp, unistd::getpgrp());

    let state = Arc::new(nu_system::ForegroundState::new());
    let guard = nu_system::ForegroundGuard::new(parent_pgrp.as_raw() as u32, &state)?;
    assert_eq!(
        unistd::tcgetpgrp(unsafe { nu_system::stdin_fd() })?,
        parent_pgrp
    );
    drop(guard);
    assert_eq!(
        unistd::tcgetpgrp(unsafe { nu_system::stdin_fd() })?,
        unistd::getpgrp()
    );
    assert_eq!(
        SigSet::thread_get_mask()?.contains(Signal::SIGTTOU),
        was_blocked
    );
    std::fs::write(state_file, "restored")?;
    Ok(())
}

#[test]
#[deps(NU)]
fn foreground_guard_restores_terminal_from_background() -> Result {
    let dir = tempfile::tempdir()?;
    let state_file = dir.path().join("guard-state");
    let test_binary = std::env::current_exe()?;
    let code = format!(
        "
            print ready
            $env.NU_TEST_FOREGROUND_GUARD_STATE = '{}'
            $env.NU_TEST_FOREGROUND_GUARD_BINARY = '{}'
            ^$env.NU_TEST_FOREGROUND_GUARD_BINARY --exact shell::pipeline::foreground::foreground_guard_test_child
        ",
        state_file.display(),
        test_binary.display()
    );
    let result = run_pipeline(&code, b"");
    if result.is_err()
        && let Ok(pid) = std::fs::read_to_string(&state_file)
        && let Ok(pid) = pid.parse()
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    result?;
    assert_eq!(std::fs::read_to_string(state_file)?, "restored");
    Ok(())
}

#[cfg(target_os = "linux")]
fn signal_dispositions(pid: u32) -> io::Result<(u64, u64)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let field = |name: &str| {
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .ok_or_else(|| io::Error::other(format!("missing {name} in {status}")))?;
        u64::from_str_radix(value.trim(), 16).map_err(io::Error::other)
    };
    Ok((field("SigIgn:")?, field("SigCgt:")?))
}

#[cfg(target_os = "linux")]
#[test]
#[deps(NU)]
fn failed_exec_restores_repl_signal_dispositions() -> Result {
    use std::os::unix::fs::PermissionsExt;

    const PROMPT_END: &str = "\x1b]133;B\x1b\\";
    const CMD_START: &str = "\x1b]133;C\x1b\\";
    const CMD_END: &str = "\x1b]133;D;";
    let dir = tempfile::tempdir()?;
    let executable = dir.path().join("broken-executable");
    let pid_file = dir.path().join("pid");
    // Lookup finds this executable, but exec fails because the interpreter does not exist.
    std::fs::write(&executable, "#!/nonexistent-nushell-test-interpreter\n")?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;

    let (before, after) = with_nu(
        &["-n", "--no-history", "--no-std-lib"],
        |terminal, output| {
            let command_completed = |buf: &str, expected: &[&str]| {
                let Some((_, command)) = buf.split_once(CMD_START) else {
                    return false;
                };
                let Some((command, rest)) = command.split_once(CMD_END) else {
                    return false;
                };
                expected.iter().all(|text| command.contains(*text)) && rest.contains(PROMPT_END)
            };
            read_until(output, |buf| buf.contains(PROMPT_END))?;
            terminal.write_all(
                format!(
                    "$nu.pid | save '{}'; print state-ready\r",
                    pid_file.display()
                )
                .as_bytes(),
            )?;
            read_until(output, |buf| command_completed(buf, &["state-ready"]))?;
            let pid = std::fs::read_to_string(&pid_file)?
                .trim()
                .parse::<u32>()
                .map_err(io::Error::other)?;
            let before = signal_dispositions(pid)?;

            terminal.write_all(
                format!(
                    "try {{ exec '{}' }} catch {{ |err| print $err.debug }}; print recovered\r",
                    executable.display()
                )
                .as_bytes(),
            )?;
            read_until(output, |buf| {
                command_completed(buf, &["Failed to exec into new process", "recovered"])
            })?;
            let after = signal_dispositions(pid)?;
            terminal.write_all(b"exit\r")?;
            io::copy(output, &mut io::sink())?;
            Ok((before, after))
        },
    )?;

    let ignored = [
        libc::SIGQUIT,
        libc::SIGTSTP,
        libc::SIGTTIN,
        libc::SIGTTOU,
        libc::SIGPIPE,
    ]
    .into_iter()
    .fold(0, |mask, signal| mask | (1u64 << (signal - 1)));
    let term = 1u64 << (libc::SIGTERM - 1);
    assert_eq!(before.0 & ignored, ignored);
    assert_ne!(before.1 & term, 0);
    assert_eq!(after.0 & ignored, before.0 & ignored);
    assert_eq!(after.1 & term, before.1 & term);
    Ok(())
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
fn sigterm_runs_finally_with_interactive_flag() -> Result {
    let code = r#"^$nu.current-exe -n -i -c "try { kill --signal 15 $nu.pid; sleep 5sec } finally { print cleanup }"
        | complete
        | print $"($in.stdout | str trim) ($in.exit_code)""#;
    let output = with_nu(&["-n", "-c", code], |_, output| io::read_to_string(output))?;
    assert_eq!(output.trim_end(), "cleanup 143");
    Ok(())
}
