use nu_test_support::prelude::*;
use std::process::Stdio;

#[test]
#[deps(NU)]
fn needs_a_terminal() -> Result {
    let output = std::process::Command::new(NU.path())
        .args(["-n", "-c", "watch time { 1 }"])
        .stdin(Stdio::null())
        .output()?;
    assert!(!output.status.success());
    assert_contains("needs a terminal", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[cfg(unix)]
mod terminal {
    use super::*;
    use nix::{
        errno::Errno,
        fcntl::{FcntlArg::F_SETFD, FdFlag, fcntl},
        libc,
        pty::{Winsize, openpty},
        unistd::setsid,
    };
    use nu_utils::time::Instant;
    use std::{
        fs::File,
        io::{self, Read, Write},
        os::unix::process::CommandExt,
        sync::mpsc,
        thread,
        time::Duration,
    };

    /// Run `code` in a terminal and return everything that was written to the terminal and the
    /// exit code. Once the output contains `ctrl_c_after`, press ctrl+c.
    fn run(code: &str, ctrl_c_after: Option<&str>) -> io::Result<(String, Option<i32>)> {
        let size = Winsize {
            ws_row: 8,
            ws_col: 60,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&size), None)?;
        for fd in [&pty.master, &pty.slave] {
            fcntl(fd, F_SETFD(FdFlag::FD_CLOEXEC))?;
        }

        let mut nu = std::process::Command::new(NU.path());
        nu.args(["-n", "-c", code])
            .env("TERM", "xterm")
            .stdin(pty.slave.try_clone()?)
            .stdout(pty.slave.try_clone()?)
            .stderr(pty.slave);
        // SAFETY: only set up the child's session and controlling terminal before exec.
        unsafe {
            nu.pre_exec(|| {
                setsid()?;
                Errno::result(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        let mut child = nu.spawn()?;
        // Closes our copies of the terminal, so that reading ends when nu exits.
        drop(nu);

        let mut terminal = File::from(pty.master);
        let mut reader = terminal.try_clone()?;
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut chunk = [0; 4096];
            // Linux reports an error instead of the end once nu is gone.
            while let Ok(len @ 1..) = reader.read(&mut chunk) {
                let _ = sender.send(chunk[..len].to_vec());
            }
        });

        let mut output = String::new();
        let mut ctrl_c_after = ctrl_c_after;
        // `watch time` writes all the time, so limit the whole wait and not only the silence.
        let deadline = Instant::now() + Duration::from_secs(30);
        let ended = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left) {
                Ok(chunk) => output.push_str(&String::from_utf8_lossy(&chunk)),
                Err(err) => break err == mpsc::RecvTimeoutError::Disconnected,
            }
            if ctrl_c_after.is_some_and(|text| output.contains(text)) {
                ctrl_c_after = None;
                terminal.write_all(b"\x03")?;
            }
        };
        if !ended {
            child.kill()?;
        }
        let status = child.wait()?;
        assert!(ended && ctrl_c_after.is_none(), "output so far: {output:?}");
        Ok((output, status.code()))
    }

    const ENTER: &str = "\x1b[?1049h";
    const LEAVE: &str = "\x1b[?1049l";

    #[test]
    #[deps(NU)]
    fn repeats_and_restores_the_screen(playground: Playground) -> Result {
        let code = format!(
            r#"
                cd '{}'
                watch time --interval 10ms {{
                    "x" | save --append --raw runs.txt
                    $"run (open --raw runs.txt | str length) done"
                }}
            "#,
            playground.path().display()
        );
        let (output, _) = run(&code, Some("run 3 done"))?;
        let (_, output) = output.split_once(ENTER).expect("enters the screen");
        let (screen, after) = output.split_once(LEAVE).expect("leaves the screen");
        assert_contains("Every 10ms: ", screen);
        assert_contains("run 1 done", screen);
        assert_contains("Operation interrupted", after);
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn shows_output_of_externals_and_goes_on_after_errors() -> Result {
        let code = r#"
            watch time --interval 10ms --no-title {
                ^sh -c "echo to stdout; echo to stderr >&2"
                error make {msg: "still running"}
            }
        "#;
        let (output, _) = run(code, Some("still running"))?;
        let (screen, _) = output.split_once(LEAVE).expect("leaves the screen");
        assert_contains("\x1b[Kto stdout", screen);
        assert_contains("\x1b[Kto stderr", screen);
        assert!(!screen.contains("Every"));
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn goes_on_after_an_external_was_killed(playground: Playground) -> Result {
        let code = format!(
            r#"
                cd '{}'
                watch time --interval 10ms {{
                    "x" | save --append --raw runs.txt
                    ^sh -c 'echo run $(cat runs.txt) done; kill -TERM $$'
                }}
            "#,
            playground.path().display()
        );
        let (output, _) = run(&code, Some("run xx done"))?;
        assert_contains("terminated by a signal", output);
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn exit_in_the_closure_ends_the_command() -> Result {
        let (output, code) = run("watch time { exit 3 }", None)?;
        assert_contains(LEAVE, output);
        assert_eq!(code, Some(3));
        Ok(())
    }
}
