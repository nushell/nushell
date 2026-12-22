use std::io;
use std::process::Command as CommandSys;

/// Tries to forcefully kill a process by its PID
pub fn kill_by_pid(pid: i64) -> Result<(), KillByPidError> {
    let mut cmd = build_kill_command(true, std::iter::once(pid), None);

    let output = cmd.output().map_err(KillByPidError::Output)?;

    match output.status.success() {
        true => Ok(()),
        false => Err(KillByPidError::KillProcess),
    }
}

/// Tries to forcefully kill processes together with the processes they started.
///
/// On Unix, this kills the process group of each PID, like `kill %1` does in other shells. A
/// process that shares the process group of the calling process is killed on its own, so that
/// the caller never kills itself. Processes that moved to another group are not affected.
/// On Windows, this kills the process tree of each PID.
///
/// All PIDs are tried, even if killing one of them fails.
pub fn kill_with_descendants(pids: impl IntoIterator<Item = u32>) -> Result<(), KillByPidError> {
    #[cfg(unix)]
    {
        use nix::{
            errno::Errno,
            sys::signal::{Signal, kill, killpg},
            unistd::{Pid, getpgid, getpgrp},
        };
        use std::collections::BTreeMap;

        // The PIDs of a pipeline share a group. Look up all groups before killing anything,
        // since a killed process no longer has one.
        let own_group = getpgrp();
        let mut groups: BTreeMap<Pid, Vec<Pid>> = BTreeMap::new();
        let mut single = vec![];
        for pid in pids {
            let pid = Pid::from_raw(pid as i32);
            match getpgid(Some(pid)) {
                Ok(group) if group != own_group => groups.entry(group).or_default().push(pid),
                _ => single.push(pid),
            }
        }

        for (group, members) in groups {
            // macOS reports an error if a group only consists of exited processes that have not
            // been waited for yet. Killing them one by one works.
            if killpg(group, Signal::SIGKILL).is_err() {
                single.extend(members);
            }
        }

        let mut result = Ok(());
        for pid in single {
            match kill(pid, Signal::SIGKILL) {
                // The process has already exited.
                Ok(()) | Err(Errno::ESRCH) => {}
                Err(_) => result = Err(KillByPidError::KillProcess),
            }
        }
        result
    }

    #[cfg(not(unix))]
    {
        let mut result = Ok(());
        for pid in pids {
            let mut cmd = build_kill_command(true, std::iter::once(pid.into()), None);
            if cfg!(windows) {
                cmd.arg("/T");
            }
            let killed = match cmd.output() {
                Ok(output) if output.status.success() => Ok(()),
                Ok(_) => Err(KillByPidError::KillProcess),
                Err(err) => Err(KillByPidError::Output(err)),
            };
            result = result.and(killed);
        }
        result
    }
}

/// Error while killing a process forcefully by its PID.
pub enum KillByPidError {
    /// I/O error while capturing the output of the process.
    Output(io::Error),

    /// Killing the process failed.
    KillProcess,
}

/// Create a `std::process::Command` for the current target platform, for killing
/// the processes with the given PIDs
pub fn build_kill_command(
    force: bool,
    pids: impl Iterator<Item = i64>,
    signal: Option<u32>,
) -> CommandSys {
    if cfg!(windows) {
        let mut cmd = CommandSys::new("taskkill");

        if force {
            cmd.arg("/F");
        }

        // each pid must written as `/PID 0` otherwise
        // taskkill will act as `killall` unix command
        for id in pids {
            cmd.arg("/PID");
            cmd.arg(id.to_string());
        }

        cmd
    } else {
        let mut cmd = CommandSys::new("kill");
        if let Some(signal_value) = signal {
            cmd.arg(format!("-{signal_value}"));
        } else if force {
            cmd.arg("-9");
        }

        cmd.arg("--");
        cmd.args(pids.map(|id| id.to_string()));

        cmd
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn build_kill_command_separates_options_from_negative_pids() {
        let cmd = build_kill_command(false, std::iter::once(-9), None);
        let args = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(args, ["--", "-9"]);
    }

    #[test]
    fn build_kill_command_keeps_signal_and_pid_separator() {
        let cmd = build_kill_command(false, std::iter::once(123), Some(9));
        let args = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(args, ["-9", "--", "123"]);
    }

    #[test]
    fn kill_with_descendants_spares_own_process_group() {
        // Both children share the process group of this test.
        let sleep = || CommandSys::new("sleep").arg("30").spawn().unwrap();
        let (mut target, mut bystander) = (sleep(), sleep());

        assert!(kill_with_descendants([target.id()]).is_ok());
        assert!(!target.wait().unwrap().success());
        assert!(bystander.try_wait().unwrap().is_none());

        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }
}
