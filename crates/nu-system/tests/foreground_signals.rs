#![cfg(unix)]

use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nu_system::{ForegroundChild, ForegroundState};
use std::{
    env,
    process::{Command, Stdio},
    sync::Arc,
};

// Keep this test in its own binary because signal dispositions are process-wide.
#[test]
fn child_resets_ignored_signals() -> std::io::Result<()> {
    const CHILD: &str = "NU_TEST_FOREGROUND_SIGNAL_CHILD";
    let signals = [
        Signal::SIGQUIT,
        Signal::SIGTSTP,
        Signal::SIGTTIN,
        Signal::SIGTTOU,
        Signal::SIGTERM,
    ];
    let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
    let mut non_default = Vec::new();
    for signal in signals {
        // SAFETY: SIG_IGN installs no callback. In the child, inspect the previous
        // disposition to find out what survived exec.
        let previous = unsafe { sigaction(signal, &ignore) }?;
        if !matches!(previous.handler(), SigHandler::SigDfl) {
            non_default.push(signal);
        }
    }

    if env::var_os(CHILD).is_some() {
        assert!(
            non_default.is_empty(),
            "expected SIG_DFL for {non_default:?}"
        );
        return Ok(());
    }

    let mut command = Command::new(env::current_exe()?);
    command
        .env(CHILD, "1")
        .args(["--exact", "child_resets_ignored_signals", "--nocapture"])
        .stdout(Stdio::null());
    // Use the shared job-control hook even when the test runner has no terminal.
    let state = Arc::new(ForegroundState::new());
    let mut child = ForegroundChild::spawn(command, false, true, &state)?;
    assert!(child.as_mut().wait()?.success());
    Ok(())
}
