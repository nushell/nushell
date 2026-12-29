use nix::{
    errno::Errno,
    fcntl::{FcntlArg::F_SETFD, FdFlag, fcntl},
    libc,
    pty::openpty,
    unistd::setsid,
};
use nu_test_support::prelude::*;
use std::{
    fs, io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
};

#[test]
#[deps(NU)]
fn ps_long_reports_controlling_tty() -> Result {
    let pty = openpty(None, None).map_err(io::Error::from)?;
    for fd in [&pty.master, &pty.slave] {
        fcntl(fd, F_SETFD(FdFlag::FD_CLOEXEC)).map_err(io::Error::from)?;
    }
    let slave_path = fs::read_link(format!("/proc/self/fd/{}", pty.slave.as_raw_fd()))?;
    let slave_path = slave_path.to_string_lossy();
    let expected_tty = slave_path.strip_prefix("/dev/").unwrap_or(&slave_path);

    let mut nu = Command::new(NU.path());
    nu.args(["-n", "-c", "ps -l | where pid == $nu.pid | first | get tty"])
        .stdin(pty.slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: only create a new session and acquire the controlling terminal before exec.
    unsafe {
        nu.pre_exec(|| {
            setsid()?;
            Errno::result(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
            Ok(())
        });
    }

    let child = nu.spawn()?;
    drop(nu);
    let output = child.wait_with_output()?;
    drop(pty.master);

    assert!(
        output.status.success(),
        "nu failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected_tty);
    Ok(())
}

#[test]
#[deps(NU)]
fn ps_long_reports_null_tty_without_controlling_terminal() -> Result {
    let mut nu = Command::new(NU.path());
    nu.args([
        "-n",
        "-c",
        "ps -l | where pid == $nu.pid | first | get tty | describe",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    // SAFETY: only start a new session without a controlling terminal before exec.
    unsafe {
        nu.pre_exec(|| {
            setsid()?;
            Ok(())
        });
    }

    let output = nu.output()?;
    assert!(
        output.status.success(),
        "nu failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "nothing");
    Ok(())
}
