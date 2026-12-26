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
    with_nu_exit(args, None, run)
}

fn with_nu_exit<T>(
    args: &[&str],
    exit_timeout: Option<Duration>,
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
    let (value, status) = if let Some(timeout) = exit_timeout {
        // The final output can precede process exit. Closing the master here
        // would hang up Nu even after a successful interaction.
        let phase = if result.is_ok() {
            "exit"
        } else {
            "interaction"
        };
        match result.and_then(|value| Ok((value, wait_for_exit(&mut child, timeout)?))) {
            Ok(done) => done,
            Err(error) => {
                drop(terminal);
                // Nu may already be exiting on hangup. Always try to reap it.
                let kill = child.kill();
                let cleanup = wait_for_exit(&mut child, timeout);
                return Err(io::Error::new(
                    error.kind(),
                    format!("{phase}: {error}; cleanup: kill={kill:?}, wait={cleanup:?}"),
                ));
            }
        }
    } else {
        drop(terminal);
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        (result?, status)
    };
    assert!(status.success(), "nu exited with {status}");
    Ok(value)
}

fn wait_for_exit(
    child: &mut std::process::Child,
    timeout: Duration,
) -> io::Result<std::process::ExitStatus> {
    let start = nu_utils::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= timeout {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Nu did not exit"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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

fn read_until(output: &mut UnixStream, mut stop: impl FnMut(&str) -> bool) -> io::Result<()> {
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
fn late_joiner_keeps_terminal_without_extending_resume() -> Result {
    use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};

    // The joiner releases the leader, but receives input only after
    // unfreeze returns. Neither a timer nor competing reads decide order.
    let code = r#"
        ^sh -c 'exec 1>&-; trap "exit 0" USR1; kill -STOP $$; while :; do :; done'
        let leader = (job list | first | get pids.0)
        [1 2] | par-each --threads 2 { |i|
            if $i == 1 {
                job unfreeze
                print returned
            } else {
                for _ in 1..500 {
                    if (job list | where type == running | is-not-empty) { break }
                    sleep 10ms
                }
                ^sh -c 'kill -USR1 "$1"; read -r x </dev/tty; echo "got-$x" >&2' _ $leader
            }
        } | ignore
        print finished
    "#;
    let mut returned = false;
    let mut got_second = false;
    let mut finished = false;
    with_nu_exit(
        &["-n", "-i", "-c", code],
        Some(Duration::from_secs(15)),
        |terminal, output| {
            read_until(output, |s| has_line(s, "returned"))?;
            returned = true;
            // Darwin drains the controlling terminal on session leader exit.
            // We read output from the socket, so no one consumes PTY echo.
            let mut attrs = tcgetattr(&*terminal)?;
            attrs
                .local_flags
                .remove(LocalFlags::ECHO | LocalFlags::ECHONL);
            tcsetattr(&*terminal, SetArg::TCSANOW, &attrs)?;
            terminal.write_all(b"second\n")?;
            read_until(output, |s| {
                got_second = has_line(s, "got-second");
                finished = has_line(s, "finished");
                got_second && finished
            })
        },
    )
    .map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("{err}; returned={returned}, got-second={got_second}, finished={finished}"),
        )
    })?;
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

#[test]
#[deps(NU)]
#[cfg(target_os = "linux")]
fn refuse_migrated_member_but_resume_original_group_without_leader() -> Result {
    // with_nu creates a separate session. The first stopped group is a
    // sentinel: even a successful but misdirected CONT must fail this test.
    for migrate in [true, false] {
        let code = r#"
            ^sh -c 'exec 1>&-; trap "echo unexpected >&2; exit 0" CONT; kill -STOP $$'
            let sentinel = (job list | first | get pids.0)
            ^sh -c 'trap "kill -STOP $$; exit 0" USR1; echo $$; exec 1>&-; while :; do :; done'
            | ^python3 -c 'import os,sys,signal
leader=int(input())
assert os.getpgrp()==leader
if int(sys.argv[2]): os.setpgid(0,int(sys.argv[1]))
assert os.getpgrp()==(int(sys.argv[1]) if int(sys.argv[2]) else leader)
print("member",os.getpid(),leader,os.getpgrp(),file=sys.stderr,flush=True)
os.kill(leader,signal.SIGUSR1)
os.close(1)
os.kill(os.getpid(),signal.SIGSTOP)
with open("/dev/tty") as tty:
    assert os.tcgetpgrp(tty.fileno()) == leader
print("resumed",file=sys.stderr,flush=True)' $sentinel MIGRATE
            for _ in 1..500 {
                if (job list | length) == 3 { break }
                sleep 10ms
            }
            let before = (job list)
            let leader = ($before | where {|j|
                let pid = $j.pids.0
                let group = (open --raw $"/proc/($pid)/stat" | split row " " | get 4 | into int)
                $pid != $sentinel and $pid == $group
            } | first | get id)
            let member = ($before | where {|j| $j.pids.0 != $sentinel and $j.id != $leader} | first | get id)
            if MIGRATE == 0 {
                job kill $leader
                job wait $leader
            }
            let ids = (job list | get id | sort)
            if MIGRATE == 1 {
                try { job unfreeze $member; print unexpected } catch { |err| print $err.msg; print rejected }
                print ((job list | get id | sort) == $ids)
            } else {
                job unfreeze $member
                print ((job list | get id | sort) == ($ids | where {|id| $id != $member}))
            }
            for id in (job list | get id) { job kill $id; job wait $id }
            print (job list | is-empty)
        "#.replace("MIGRATE", if migrate { "1" } else { "0" });
        with_nu_exit(
            &["-n", "-i", "-c", &code],
            Some(Duration::from_secs(15)),
            |_, output| {
                let mut text = String::new();
                output.read_to_string(&mut text)?;
                assert!(text.contains("member "), "{text}");
                assert!(!text.contains("unexpected"), "{text}");
                assert_eq!(has_line(&text, "rejected"), migrate, "{text}");
                assert_eq!(has_line(&text, "resumed"), !migrate, "{text}");
                if migrate {
                    assert!(text.contains("process changed group or session"), "{text}");
                }
                assert_eq!(text.lines().filter(|s| *s == "true").count(), 2, "{text}");
                Ok(())
            },
        )?;
    }
    Ok(())
}

#[test]
#[deps(NU)]
#[cfg(target_os = "linux")]
fn unfreeze_reports_only_the_member_that_stopped_again() -> Result {
    // The consumer releases the producer only after joining its group.
    // Resolve IDs from the PIDs, not the order in which the waiters ran.
    let code = r#"
        ^sh -c 'trap "kill -STOP $$; exit 7" USR1; echo $$; exec 1>&-; while :; do sleep 0.05; done'
        | ^sh -c 'read -r leader; exec 1>&-; kill -USR1 "$leader"; kill -STOP $$; kill -STOP $$'
        for _ in 1..500 {
            if (job list | length) == 2 { break }
            sleep 10ms
        }
        let before = (job list)
        let selected = ($before | where {|j|
            let pid = $j.pids.0
            let group = (open --raw $"/proc/($pid)/stat" | split row " " | get 4 | into int)
            $pid == $group
        } | first | get id)
        let other = ($before | where {|j| $j.id != $selected} | first | get id)
        print $"expected=($other)"
        try { job unfreeze $selected } catch { |err| print $"exit=($err.exit_code)" }
        print ((job list | get id) == [$other])
        job kill $other
        job wait $other
        print (job list | is-empty)
    "#;
    with_nu_exit(
        &["-n", "-i", "-c", code],
        Some(Duration::from_secs(15)),
        |_, output| {
            let mut text = String::new();
            output.read_to_string(&mut text)?;
            let expected = text
                .lines()
                .find_map(|s| s.strip_prefix("expected="))
                .unwrap();
            let messages: Vec<_> = text.lines().filter(|s| s.contains("re-frozen")).collect();
            assert_eq!(messages, [format!("Job {expected} is re-frozen")], "{text}");
            assert!(has_line(&text, "exit=7"), "{text}");
            assert_eq!(text.lines().filter(|s| *s == "true").count(), 2, "{text}");
            Ok(())
        },
    )?;
    Ok(())
}

#[test]
#[deps(NU)]
fn resume_pipeline_returns_terminal_after_every_member_exits() -> Result {
    // The producer deliberately closes its output after forwarding readiness:
    // a stopped writer retaining the pipe would independently prevent EOF.
    let code = r#"
        ^sh -c 'trap "echo producer >&2; exit 0" CONT; echo ready; exec 1>&-; while :; do sleep 0.05; done'
        | ^sh -c 'trap "echo consumer >&2; exit 0" CONT; read -r line && echo "$line"; while :; do sleep 0.05; done'
        job unfreeze
        print (job list | is-empty)
    "#;
    let lines = run_pipeline(code, b"\x1a")?;
    for member in ["producer", "consumer"] {
        assert_eq!(
            lines.iter().filter(|s| *s == member).count(),
            1,
            "{lines:?}"
        );
    }
    assert_eq!(lines.last().map(String::as_str), Some("true"), "{lines:?}");
    Ok(())
}
