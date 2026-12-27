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
    use std::{
        fs::File,
        io::{self, Read, Write},
        os::unix::process::CommandExt,
        path::Path,
    };

    /// Run `code` in a terminal and return everything that was written to the terminal and the
    /// exit code. Once the output contains `ctrl_c_after`, press ctrl+c. Otherwise the code has to
    /// end by itself.
    fn run(
        code: &str,
        cwd: &Path,
        mut ctrl_c_after: Option<&str>,
    ) -> io::Result<(String, Option<i32>)> {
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
            .current_dir(cwd)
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
        let mut output = vec![];
        let mut chunk = [0; 4096];
        // Linux reports an error instead of the end once nu is gone.
        while let Ok(len @ 1..) = terminal.read(&mut chunk) {
            output.extend_from_slice(&chunk[..len]);
            if ctrl_c_after
                .take_if(|text| String::from_utf8_lossy(&output).contains(*text))
                .is_some()
            {
                terminal.write_all(b"\x03")?;
            }
        }
        let status = child.wait()?;
        Ok((String::from_utf8_lossy(&output).into_owned(), status.code()))
    }

    const ENTER: &str = "\x1b[?1049h";
    const LEAVE: &str = "\x1b[?1049l";

    #[test]
    #[deps(NU)]
    fn repeats_until_exit_and_restores_the_screen(playground: Playground) -> Result {
        let code = r#"
            watch time --interval 0sec {
                "x" | save --append --raw runs.txt
                let run = open --raw runs.txt | str length
                if $run == 4 { exit 3 }
                $"run ($run) done"
            }
        "#;
        let (output, exit_code) = run(code, playground.path(), None)?;
        let (_, output) = output.split_once(ENTER).expect("enters the screen");
        let (screen, after) = output.split_once(LEAVE).expect("leaves the screen");
        assert_contains("Every 0sec: ", screen);
        for run in 1..=3 {
            assert_contains(format!("run {run} done").as_str(), screen);
        }
        assert_eq!(after, "");
        assert_eq!(exit_code, Some(3));
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn ctrl_c_ends_the_wait_and_restores_the_screen(playground: Playground) -> Result {
        let code = "watch time --interval 1hr { 'ran' }";
        let (output, _) = run(code, playground.path(), Some("Every 1hr: "))?;
        let (_, after) = output.split_once(LEAVE).expect("leaves the screen");
        assert_contains("Operation interrupted", after);
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn shows_output_of_externals_and_goes_on_after_errors(playground: Playground) -> Result {
        let code = r#"
            watch time --interval 0sec --no-title {
                if ("ran.txt" | path exists) { exit }
                touch ran.txt
                ^sh -c "echo to stdout; echo to stderr >&2; kill -TERM $$"
            }
        "#;
        let (output, exit_code) = run(code, playground.path(), None)?;
        let (screen, _) = output.split_once(LEAVE).expect("leaves the screen");
        assert_contains("\x1b[Kto stdout", screen);
        assert_contains("\x1b[Kto stderr", screen);
        // Only ctrl+c ends the command; other signals are drawn like any error.
        assert_contains("terminated by a signal", screen);
        assert!(!screen.contains("Every"));
        assert_eq!(exit_code, Some(0));
        Ok(())
    }
}
