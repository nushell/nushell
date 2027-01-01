// all tests in here are marked as serial in CI to reduce load while testing
// this improves the stability of these tests

use nu_test_support::prelude::*;
use rstest::rstest;
use std::time::Duration;

#[cfg(unix)]
mod unfreeze {
    use super::*;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use nu_protocol::{
        JobId, Signals, Span,
        engine::Jobs,
        process::{ChildProcess, PostWaitCallback},
    };
    use nu_system::ForegroundChild;
    use nu_test_support::tester::NuTester;
    use std::{
        process::{ChildStdin, Command, Stdio},
        sync::{Arc, Mutex, mpsc},
    };

    // Use the real waiter, including in tests: the command must never reap.
    struct FrozenProcess {
        jobs: Arc<Mutex<Jobs>>,
        id: JobId,
        pid: u32,
    }

    impl FrozenProcess {
        fn new(tester: &mut NuTester, freezes: usize) -> Result<Self> {
            let script = "kill -STOP $$;".repeat(freezes);
            Ok(Self::group(tester, &[&script], 0)?.remove(0).0)
        }

        fn group(
            tester: &mut NuTester,
            scripts: &[&str],
            leader: usize,
        ) -> Result<Vec<(Self, ChildStdin)>> {
            let state = Arc::default();
            let mut children = Vec::new();
            // Spawn the leader first, then publish stops in job ID order.
            let mut scripts = scripts.to_vec();
            scripts.swap(0, leader);
            // Spawn all members before releasing any foreground leases.
            for script in scripts {
                let mut command = Command::new("sh");
                command
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                children.push(ForegroundChild::spawn(command, false, true, &state)?);
            }
            children.swap(0, leader);
            let mut result = Vec::new();
            for mut child in children {
                let input = child.as_mut().stdin.take().unwrap();
                let jobs = tester.engine_state.jobs.clone();
                let id = jobs.lock().unwrap().next_id();
                let pid = child.pid();
                let callback = PostWaitCallback::for_job_control(
                    &tester.engine_state,
                    Some(pid),
                    Some("sh".into()),
                );
                ChildProcess::new(child, None, false, Span::test_data(), Some(callback))?.wait()?;
                result.push((Self { jobs, id, pid }, input));
            }
            Ok(result)
        }
    }

    impl Drop for FrozenProcess {
        fn drop(&mut self) {
            if let Ok(jobs) = self.jobs.lock()
                && let Some(job) = jobs.lookup(self.id)
            {
                let _ = job.kill();
            }
        }
    }

    #[rstest]
    #[case("job unfreeze 1")]
    #[case("job unfreeze 2")]
    #[case("job unfreeze")]
    #[nu_test_support::test]
    #[cfg_attr(ci, serial)]
    fn resumes_group_and_keeps_refrozen_identity(
        #[case] command: &str,
        #[values(0, 1)] leader: usize,
    ) -> Result {
        let mut tester = test();
        // Job 2 stops twice, either as leader or as the last remaining member.
        let mut scripts = ["kill -STOP $$;"; 4];
        scripts[1] = "kill -STOP $$; kill -STOP $$;";
        let _group = FrozenProcess::group(&mut tester, &scripts, leader)?;
        tester.run::<()>(command)?;
        tester.run("job list | get id").expect_value_eq([2])?;
        tester
            .run("job list | get description | first")
            .expect_value_eq("sh")?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | is-empty").expect_value_eq(true)
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn resumes_leader_immediately_after_killing_member() -> Result {
        let mut tester = test();
        let _group = FrozenProcess::group(&mut tester, &["kill -STOP $$;"; 2], 0)?;
        tester.run::<()>("job kill 2; job unfreeze 1")?;
        tester.run("job list | is-empty").expect_value_eq(true)
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn continued_member_rejoins_the_active_foreground_group() -> Result {
        let mut tester = test();
        let independent = FrozenProcess::new(&mut tester, 1)?;
        let scripts = [
            "kill -STOP $$; kill -STOP $$; read -r x; exit 7",
            "kill -STOP $$; read -r x; exit 0",
        ];
        let mut members = FrozenProcess::group(&mut tester, &scripts, 0)?;
        let (b, release_b) = members.pop().unwrap();
        let (a, release_a) = members.pop().unwrap();
        let table = a.jobs.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut jobs = table.lock().unwrap();
        let changed = jobs.job_removed();
        let timeout = Duration::from_secs(5);
        let _guard = jobs.resume_group(a.id, None, None, tx)?;
        let (mut jobs, timed) = changed
            .wait_timeout_while(jobs, timeout, |jobs| !jobs.is_frozen(a.id))
            .unwrap();
        assert!(!timed.timed_out());
        // A has stopped again, but B still holds their group open. A is
        // frozen and otherwise selectable, so this tests the group claim.
        let (duplicate, _) = std::sync::mpsc::channel();
        assert!(jobs.resume_group(a.id, None, None, duplicate).is_err());
        assert!(jobs.is_frozen(a.id));
        let (other, completed) = std::sync::mpsc::channel();
        let _other_guard = jobs.resume_group(independent.id, None, None, other)?;
        drop(jobs);
        let (status, refrozen) = completed
            .recv_timeout(timeout)
            .expect("independent group blocked")?;
        assert!(matches!(status, Some(nu_system::ExitStatus::Exited(0))));
        assert!(refrozen.is_empty());
        let jobs = table.lock().unwrap();
        assert!(jobs.lookup(independent.id).is_none());
        assert!(jobs.is_frozen(a.id));
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(jobs);
        kill(Pid::from_raw(a.pid as i32), Signal::SIGCONT).unwrap();
        let (jobs, timed) = changed
            .wait_timeout_while(table.lock().unwrap(), timeout, |jobs| jobs.is_frozen(a.id))
            .unwrap();
        assert!(!timed.timed_out());
        drop(release_b);
        let (jobs, timed) = changed
            .wait_timeout_while(jobs, timeout, |jobs| jobs.lookup(b.id).is_some())
            .unwrap();
        assert!(!timed.timed_out());
        assert!(jobs.lookup(a.id).is_some());
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(jobs);
        drop(release_a);
        let (status, refrozen) = rx.recv_timeout(timeout).expect("resume did not finish")?;
        assert!(matches!(status, Some(nu_system::ExitStatus::Exited(7))));
        assert!(refrozen.is_empty());
        assert!(table.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn failed_terminal_claim_preserves_frozen_order() -> Result {
        let mut tester = test();
        let first = FrozenProcess::new(&mut tester, 1)?;
        let second = FrozenProcess::new(&mut tester, 1)?;
        let mut command = Command::new("sleep");
        command.arg("30");
        let state = Arc::default();
        let mut other = ForegroundChild::spawn(command, false, true, &state)?;
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut jobs = first.jobs.lock().unwrap();
        let result = jobs.resume_group(first.id, Some(&state), None, tx);
        other.abort_start()?;
        assert!(result.is_err());
        assert_eq!(jobs.most_recent_frozen_job_id(), Some(second.id));
        assert!(jobs.lookup(first.id).is_some());
        drop(jobs);
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | get id").expect_value_eq([1])?;
        tester.run::<()>("job unfreeze")?;
        Ok(())
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn external_continue_immediately_stopping_again_keeps_same_job() -> Result {
        let mut tester = test();
        let first = FrozenProcess::new(&mut tester, 2)?;
        let other = FrozenProcess::new(&mut tester, 1)?;
        // Hold the publication lock until both signals have been sent. The
        // first child immediately stops itself again on return from SIGCONT.
        let jobs = first.jobs.lock().unwrap();
        assert_eq!(jobs.most_recent_frozen_job_id(), Some(other.id));
        kill(Pid::from_raw(first.pid as i32), Signal::SIGCONT).unwrap();
        let changed = jobs.job_removed();
        let (jobs, timeout) = changed
            .wait_timeout_while(jobs, Duration::from_secs(5), |jobs| {
                jobs.most_recent_frozen_job_id() != Some(first.id)
            })
            .unwrap();
        assert!(!timeout.timed_out());
        drop(jobs);
        tester
            .run("job wait 1")
            .expect_error_code_eq("nu::shell::job::already_frozen")?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | get id").expect_value_eq([2])?;
        tester.run::<()>("job unfreeze")?;
        Ok(())
    }

    #[rstest]
    #[case(false)]
    #[case(true)]
    #[nu_test_support::test]
    #[cfg_attr(ci, serial)]
    fn wait_tracks_external_continue_until_exit_or_refreeze(#[case] refreeze: bool) -> Result {
        let mut tester = test();
        let script = if refreeze {
            "kill -STOP $$; read -r line; kill -STOP $$; exit 0"
        } else {
            "kill -STOP $$; read -r line; exit 0"
        };
        let (child, stdin) = FrozenProcess::group(&mut tester, &[script], 0)?.remove(0);
        let (id, pid) = (child.id, child.pid);
        kill(Pid::from_raw(pid as i32), Signal::SIGCONT).unwrap();
        let jobs = child.jobs.lock().unwrap();
        let changed = jobs.job_removed();
        let (jobs, timeout) = changed
            .wait_timeout_while(jobs, Duration::from_secs(5), |jobs| jobs.is_frozen(id))
            .unwrap();
        assert!(!timeout.timed_out());
        assert!(jobs.lookup(id).is_some());
        drop(jobs);
        tester
            .run("job list | first | get type")
            .expect_value_eq("running")?;
        tester
            .run("try { 'hello' | job send 1; false } catch { |e| $e.msg == 'External job 1 has no mailbox' }")
            .expect_value_eq(true)?;
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(stdin);
        });
        if refreeze {
            tester
                .run("job wait 1")
                .expect_error_code_eq("nu::shell::job::already_frozen")?;
            tester
                .run("job list | first | get type")
                .expect_value_eq("frozen")?;
            tester
                .run("'hello' | job send 1")
                .expect_error_code_eq("nu::shell::job::already_frozen")?;
            tester.run::<()>("job unfreeze 1")?;
        } else {
            tester.run::<()>("job wait 1")?;
        }
        release.join().unwrap();
        tester.run("job list | is-empty").expect_value_eq(true)?;
        assert!(kill(Pid::from_raw(pid as i32), None).is_err());
        Ok(())
    }

    // Interrupt only this wait if the killed external is never reaped.
    fn wait_for_killed_job(tester: &mut NuTester, command: &str) -> Result {
        let previous = tester.engine_state.signals().clone();
        let signals = Signals::new(Arc::default());
        tester.engine_state.set_signals(signals.clone());
        let result = std::thread::scope(|scope| {
            // Dropping the sender when the command returns cancels the timer.
            let (_done, timer) = mpsc::channel::<()>();
            scope.spawn(move || {
                if let Err(mpsc::RecvTimeoutError::Timeout) =
                    timer.recv_timeout(Duration::from_secs(5))
                {
                    signals.trigger();
                }
            });
            tester.run(command)
        });
        let timed_out = tester.engine_state.signals().interrupted();
        tester.engine_state.set_signals(previous);
        assert!(!timed_out, "timed out running {command}");
        result
    }

    #[rstest]
    #[case(true)]
    #[case(false)]
    #[nu_test_support::test]
    #[cfg_attr(ci, serial)]
    fn resumes_remaining_jobs_after_latest_is_removed(#[case] kill_latest: bool) -> Result {
        let mut tester = test();
        let _first = FrozenProcess::new(&mut tester, 1)?;
        let _second = FrozenProcess::new(&mut tester, 1)?;
        let _third = FrozenProcess::new(&mut tester, 1)?;

        if kill_latest {
            tester.run::<()>("job kill 3")?;
        } else {
            tester.run::<()>("job unfreeze 3")?;
            tester
                .run("job list | get id | sort")
                .expect_value_eq([1, 2])?;
        }

        tester.run::<()>("job unfreeze")?;
        if kill_latest {
            wait_for_killed_job(&mut tester, "job wait 3")?;
        }
        tester.run("job list | get id").expect_value_eq([1])?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | is-empty").expect_value_eq(true)?;
        tester
            .run("job unfreeze")
            .expect_error_code_eq("nu::shell::job::none_to_unfreeze")
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn resumes_jobs_in_refreeze_order() -> Result {
        let mut tester = test();
        let _first = FrozenProcess::new(&mut tester, 2)?;
        let _second = FrozenProcess::new(&mut tester, 2)?;
        let _third = FrozenProcess::new(&mut tester, 1)?;

        // Re-freezing preserves job IDs, but changes their recency to 3, 2, 1.
        tester.run::<()>("job unfreeze 2; job unfreeze 1")?;
        tester.run::<()>("job unfreeze")?;
        tester
            .run("job list | get id | sort")
            .expect_value_eq([2, 3])?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | get id").expect_value_eq([3])?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | is-empty").expect_value_eq(true)
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn skips_removed_older_jobs_and_thread_jobs() -> Result {
        let mut tester = test();
        let _first = FrozenProcess::new(&mut tester, 1)?;
        let _second = FrozenProcess::new(&mut tester, 1)?;
        let _third = FrozenProcess::new(&mut tester, 1)?;

        // Bound the receiver's lifetime if the test exits before killing it.
        tester.run::<()>("job kill 2; let background = job spawn { job recv --timeout 30sec }")?;
        tester.run::<()>("job unfreeze")?;
        wait_for_killed_job(&mut tester, "job wait 2")?;
        tester
            .run("job list | get id | sort")
            .expect_value_eq([1, 4])?;
        tester.run::<()>("job unfreeze")?;
        tester.run("job list | get id").expect_value_eq([4])?;
        tester.run::<()>("job kill $background")?;
        tester
            .run("job unfreeze")
            .expect_error_code_eq("nu::shell::job::none_to_unfreeze")
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn frozen_job_is_not_a_thread_job() -> Result {
        let mut tester = test();
        let _frozen = FrozenProcess::new(&mut tester, 1)?;

        // A frozen job is a stopped external and can't run `commandline set-prompt`, so it must
        // not keep the REPL's repainter installed.
        let jobs = tester
            .engine_state
            .jobs
            .lock()
            .expect("jobs lock is poisoned");
        assert!(!jobs.is_empty());
        assert!(!jobs.has_thread_jobs());
        Ok(())
    }

    #[test]
    #[cfg_attr(ci, serial)]
    fn job_wait_on_frozen_job_errors() -> Result {
        let mut tester = test();
        let _frozen = FrozenProcess::new(&mut tester, 1)?;

        tester
            .run("job wait 1")
            .expect_error_code_eq("nu::shell::job::already_frozen")
    }
}

#[rstest]
#[case(None)]
#[case(Some("-k"))]
#[case(Some("--auto-kill"))]
#[nu_test_support::test]
#[cfg_attr(ci, serial)]
fn job_list_reports_auto_kill(#[case] auto_kill_flag: Option<&str>) -> Result {
    let is_auto_kill = auto_kill_flag.is_some();

    let spawn_command = match auto_kill_flag {
        Some(auto_kill_flag) => format!("job spawn {auto_kill_flag} {{ job recv }}"),
        None => "job spawn { job recv }".to_owned(),
    };

    let code = format!(
        "
        let id = {spawn_command}
        let auto_kill = job list | where id == $id | get auto_kill.0
        job kill $id
        $auto_kill
    "
    );

    test().run(&code).expect_value_eq(is_auto_kill)
}

#[test]
fn job_spawn_runs_with_empty_pipeline_not_null_value() -> Result {
    let code = "
        job spawn { peek | metadata | job send 0 }
        (job recv --timeout 1sec).peek.type
    ";
    // `null | peek | metadata | get peek.type` is `nothing`
    test().run(code).expect_value_eq("empty")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_root_job_works() -> Result {
    let code = "
        job spawn { 'beep' | job send 0 }
        job recv --timeout 10sec
    ";

    test().run(code).expect_value_eq("beep")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_background_job_works() -> Result {
    let code = "
        let job = job spawn { job recv | job send 0 }
        'boop' | job send $job
        job recv --timeout 10sec
    ";

    test().run(code).expect_value_eq("boop")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_to_dead_mailbox_reports_error() -> Result {
    use nu_protocol::{
        Signals,
        engine::{Job, ThreadJob},
    };
    use std::sync::mpsc::channel;

    let mut tester = test();

    // A job can stay in the jobs table after its mailbox receiver is gone: MCP promotes
    // long-running evaluations to background jobs this way. `job list` still advertises
    // the id, but nobody can receive messages sent to it.
    let (sender, receiver) = channel();
    drop(receiver);
    let id = tester
        .engine_state
        .jobs
        .lock()
        .expect("jobs lock is poisoned")
        .add_job(Job::Thread(ThreadJob::new(
            Signals::EMPTY,
            None,
            false,
            sender,
        )));

    tester
        .run("job list | get id")
        .expect_value_eq([id.get() as i64])?;

    tester
        .run(format!("'hello' | job send {id}"))
        .expect_error_code_eq("nu::shell::job::mailbox_closed")?;

    // A send to an id that is not in the jobs table still reports a missing job.
    tester
        .run(format!("'hello' | job send {}", id.get() + 1))
        .expect_error_code_eq("nu::shell::job::not_found")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            job recv | try { do $in } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ 1 + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_zip_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { [1 2 3] | zip $closure } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_each_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            job recv | try { $in | each $in } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_tee_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { [1 2 3] | tee $closure | ignore } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_par_each_returns_one_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { [1 2 3] | par-each $closure | ignore } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_record_each_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { {a: 1} | record each $closure | ignore } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |key, value| {($key): $value} } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_view_source_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { view source $closure | ignore } catch { |err| $err | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec | get msg")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_describe_detailed_does_not_panic() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { $closure | describe --detailed | get type | job send 0 } catch { |err| $err.msg | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec")
        .expect_value_eq("closure")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_debug_profile_does_not_leave_debugger_active() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { debug profile $closure | ignore } catch { |err| $err.msg | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    // Once the error arrives, the `debug profile` call has finished. Its failure
    // must not leave the profiler installed: the debugger slot is shared with
    // the job, so a leaked profiler shows up here as a non-Noop debugger.
    let msg = tester.run::<String>("job recv --timeout 10sec")?;
    assert_eq!(msg, "Closure cannot be evaluated");

    let debugger = tester
        .engine_state
        .debugger
        .lock()
        .expect("debugger lock is poisoned");
    assert!(
        format!("{debugger:?}").contains("NoopDebugger"),
        "debug profile left an active debugger installed: {debugger:?}"
    );
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_job_spawn_is_catchable() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { job spawn $closure | ignore; '' } catch { |err| $err.msg } | job send 0
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_error_labels_render() -> Result {
    let mut tester = test();

    // The stale closure's own span points into source this job's engine state
    // does not have. Errors must label themselves with a call-site span
    // instead, or the label fails to render (`OutOfBounds`).
    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            [
                (try { [{a: 1}] | update a $closure | ignore; '' } catch { |err| $err | to text })
                (try { [1 2 3] | tee $closure | ignore; '' } catch { |err| $err | to text })
                (try { ['b'] | str replace 'b' $closure | ignore; '' } catch { |err| $err | to text })
                (try { 5 | default (job recv) | ignore; '' } catch { |err| $err | to text })
            ] | job send 0
        }
    ",
    )?;

    // The second closure feeds the inline `(job recv)` in the `default` site.
    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;
    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    let rendered: Vec<String> = tester.run("job recv --timeout 10sec")?;
    for text in &rendered {
        assert!(
            text.contains("Closure cannot be evaluated"),
            "error not rendered: {text}"
        );
        // A label span pointing into the sender's source fails to render.
        assert!(
            !text.contains("OutOfBounds"),
            "error label failed to render: {text}"
        );
    }
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_default_returns_an_error() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            try { 5 | default (job recv) | ignore; '' } catch { |err| $err.msg } | job send 0
        }
    ",
    )?;

    tester.run::<()>("{ 1 + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec")
        .expect_value_eq("Closure cannot be evaluated")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_other_consumers_return_errors() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            [
                (try { with-env {X: 1} $closure | ignore; '' } catch { |err| $err.msg })
                (try { explain $closure | ignore; '' } catch { |err| $err.msg })
                (try { generate $closure 1 | ignore; '' } catch { |err| $err.msg })
                (try { {a: 1} | record where $closure | ignore; '' } catch { |err| $err.msg })
                (try { {a: {b: 1}} | record walk $closure | ignore; '' } catch { |err| $err.msg })
                (try { [2 1] | sort-by $closure | ignore; '' } catch { |err| $err.msg })
            ] | job send 0
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester
        .run("job recv --timeout 10sec")
        .expect_value_eq(vec!["Closure cannot be evaluated"; 6])
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_closure_parsed_after_spawn_to_text_serialize_does_not_panic() -> Result {
    let mut tester = test();

    tester.run::<()>(
        "
        let queue = job spawn {
            let closure = job recv
            try { $closure | to text --serialize | str starts-with 'unable to retrieve' | job send 0 } catch { |err| $err.msg | job send 0 }
        }
    ",
    )?;

    tester.run::<()>("{ |it| $it + 1 } | job send $queue")?;

    tester.run("job recv --timeout 10sec").expect_value_eq(true)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_to_self_works() -> Result {
    let code = r#"
        "meep" | job send 0
        job recv
    "#;

    test().run(code).expect_value_eq("meep")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_send_to_self_from_background_works() -> Result {
    let code = "
        job spawn {
            'beep' | job send (job id)
            job recv | job send 0
        }

        job recv --timeout 10sec
    ";

    test().run(code).expect_value_eq("beep")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_id_of_root_job_is_zero() -> Result {
    test().run("job id").expect_value_eq(0)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_id_of_background_jobs_works() -> Result {
    let code = "
        let job1 = job spawn { job id | job send 0 }
        let id1 = job recv --timeout 5sec

        let job2 = job spawn { job id | job send 0 }
        let id2 = job recv --timeout 5sec

        let job3 = job spawn { job id | job send 0 }
        let id3 = job recv --timeout 5sec

        [($job1 == $id1) ($job2 == $id2) ($job3 == $id3)]

    ";

    test().run(code).expect_value_eq([true, true, true])
}

#[test]
#[cfg_attr(ci, serial)]
fn untagged_job_recv_accepts_tagged_messages() -> Result {
    let code = r#"
        job spawn { "boop" | job send 0 --tag 123 }
        job recv --timeout 10sec
    "#;

    test().run(code).expect_value_eq("boop")
}

#[test]
#[cfg_attr(ci, serial)]
fn tagged_job_recv_filters_untagged_messages() -> Result {
    let code = r#"
        job spawn { "boop" | job send 0 }
        job recv --tag 123 --timeout 1sec
    "#;

    let err = test().run(code).expect_shell_error()?;

    assert_contains("requested time interval", err.to_string());
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn tagged_job_recv_filters_badly_tagged_messages() -> Result {
    let code = r#"
        job spawn { "boop" | job send 0 --tag 321 }
        job recv  --tag 123 --timeout 1sec
    "#;

    let err = test().run(code).expect_shell_error()?;

    assert_contains("requested time interval", err.to_string());
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn tagged_job_recv_accepts_properly_tagged_messages() -> Result {
    let code = r#"
        job spawn { "boop" | job send 0 --tag 123 }
        job recv --tag 123 --timeout 5sec
    "#;

    test().run(code).expect_value_eq("boop")
}

#[test]
#[cfg_attr(ci, serial)]
fn filtered_messages_are_not_erased() -> Result {
    let code = r#"
        "msg1" | job send 0 --tag 123
        "msg2" | job send 0 --tag 456
        "msg3" | job send 0 --tag 789

        let first  = job recv --tag 789 --timeout 5sec
        let second = job recv --timeout 1sec
        let third  = job recv --timeout 1sec


        [($first) ($second) ($third)]
    "#;

    test().run(code).expect_value_eq(["msg3", "msg1", "msg2"])
}

#[test]
#[cfg_attr(ci, serial)]
fn job_recv_timeout_works() -> Result {
    // Sleep longer than the recv timeout so the timeout path is exercised; keep both short so
    // this serial CI test does not add seconds of idle wait on every run.
    let code = r#"
        job spawn {
            sleep 300ms
            "boop" | job send 0
        }

        job recv --timeout 150ms
    "#;

    let err = test().run(code).expect_shell_error()?;

    assert_contains("requested time interval", err.to_string());
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_recv_timeout_zero_works() -> Result {
    let code = r#"
        "hi there" | job send 0
        job recv --timeout 0sec
    "#;

    test().run(code).expect_value_eq("hi there")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_flush_clears_messages() -> Result {
    let code = r#"
        "SALE!!!" | job send 0
        "[HYPERLINK BLOCKED]" | job send 0

        job flush

        job recv --timeout 1sec
    "#;

    let err = test().run(code).expect_shell_error()?;

    assert_contains("requested time interval", err.to_string());
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_flush_clears_filtered_messages() -> Result {
    let code = r#"
        "msg1" | job send 0 --tag 123
        "msg2" | job send 0 --tag 456
        "msg3" | job send 0 --tag 789

        job recv --tag 789 --timeout 1sec

        job flush

        job recv --timeout 1sec
    "#;

    let err = test().run(code).expect_shell_error()?;

    assert_contains("requested time interval", err.to_string());
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_flush_with_tag() -> Result {
    let code = r#"
        "spam" | job send 0 --tag 404
        "not" | str reverse | job send 0 --tag 505
        "still alive" | job send 0 --tag 606
        "spam" | job send 0 --tag 404

        job recv --tag 505 --timeout 1sec

        job flush --tag 404

        job recv --timeout 1sec
    "#;

    test().run(code).expect_value_eq("still alive")
}

#[test]
#[cfg_attr(ci, serial)]
fn first_job_id_is_one() -> Result {
    test().run("job spawn {}").expect_value_eq(1)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_list_adds_jobs_correctly() -> Result {
    let code = "
        let list0 = job list | get id;
        let job1 = job spawn { job recv };
        let list1 = job list | get id;
        let job2 = job spawn { job recv };
        let list2 = job list | get id;
        let job3 = job spawn { job recv };
        let list3 = job list | get id;
        [
            ($list0 == []),
            ($list1 == [$job1]),
            (($list2 | sort) == ([$job1, $job2] | sort)),
            (($list3 | sort) == ([$job1, $job2, $job3] | sort)),
        ]
    ";

    test().run(code).expect_value_eq([true, true, true, true])
}

#[rstest]
#[case("exit 42")]
#[case("exit --abort")]
#[nu_test_support::test]
#[cfg_attr(ci, serial)]
fn exit_in_background_job_does_not_kill_other_jobs(#[case] command: &str) -> Result {
    let code = r#"
        let keeper = job spawn { job recv | job send 0 }
        let exiting = job spawn { EXIT_COMMAND }
        let deadline = (date now) + 10sec
        while (job list | where id == $exiting | is-not-empty) {
            if (date now) > $deadline {
                error make { msg: "exit job did not finish" }
            }
            sleep 10ms
        }
        'still running' | job send $keeper
        job recv --timeout 10sec
    "#
    .replace("EXIT_COMMAND", command);

    test().run(code).expect_value_eq("still running")
}

#[test]
#[cfg_attr(ci, serial)]
fn jobs_get_removed_from_list_after_termination() -> Result {
    let code = r#"
        let job = job spawn { job recv };

        let list0 = job list | get id;

        "die!" | job send $job

        sleep 0.2sec

        let list1 = job list | get id;

        [($list0 == [$job]) ($list1 == [])]
    "#;

    test().run(code).expect_value_eq([true, true])
}

// TODO: find way to communicate between process in windows
// so these tests can fail less often
#[test]
#[serial]
#[deps(NU)]
fn job_list_shows_pids() -> Result {
    let code = r#"
        let job1 = job spawn { nu -c "sleep 1sec" | nu -c "sleep 2sec" };
        sleep 500ms;
        let list0 = job list | where id == $job1 | first | get pids;
        sleep 1sec;
        let list1 = job list | where id == $job1 | first | get pids;
        [(($list0 | length) == 2), (($list1 | length) == 1), ($list1.0 in $list0)]
    "#;

    test().run(code).expect_value_eq([true, true, true])
}

#[test]
#[cfg_attr(ci, serial)]
fn killing_job_removes_it_from_table() -> Result {
    let code = "
        let job1 = job spawn { job recv }
        let job2 = job spawn { job recv }
        let job3 = job spawn { job recv }

        let list_before = job list | get id

        job kill $job1
        let list_after_kill_1 = job list | get id

        job kill $job2
        let list_after_kill_2 = job list | get id

        job kill $job3
        let list_after_kill_3 = job list | get id

        [
            (($list_before | sort) == ([$job1 $job2 $job3] | sort)),
            (($list_after_kill_1 | sort) == ([$job2 $job3] | sort)),
            (($list_after_kill_2 | sort) == ([$job3] | sort)),
            ($list_after_kill_3 == []),
        ]
    ";

    test().run(code).expect_value_eq([true, true, true, true])
}

// this test is unreliable on the macOS CI, but it worked fine for a couple months.
// still works on other operating systems.
#[rstest]
#[timeout(Duration::from_secs(3))]
#[nu_test_support::test]
#[serial]
#[deps(NU)]
fn killing_job_kills_pids() -> Result {
    let code = r#"
        def wait-until [condition: closure, timeout: duration] {
            let deadline = (date now) + $timeout

            loop {
                if (do $condition) {
                    break
                }

                if (date now) >= $deadline {
                    error make { msg: "timed out waiting for condition" }
                }

                # Only prevents busy-spinning. Correctness doesn't depend on it.
                sleep 1ms
            }
        }

        # These remain blocked until the job is killed.
        let job1 = job spawn {
            nu -c "job recv" | nu -c "job recv"
        }

        # Wait until both processes have actually been registered.
        wait-until {
            (
                job list
                | where id == $job1
                | first
                | get pids
                | length
            ) == 2
        } 5sec

        let pids = (
            job list
            | where id == $job1
            | first
            | get pids
        )

        job kill $job1

        # Check the specific processes rather than all children of this Nu process.
        wait-until { ps | where pid in $pids | is-empty } 5sec
        true
    "#;

    test().run(code).expect_value_eq(true)
}

#[cfg(unix)]
#[rstest]
#[case::single("^sh -c $script")]
#[case::pipeline("^sh -c $script | ^cat")]
#[nu_test_support::test]
#[cfg_attr(ci, serial)]
fn killing_job_kills_processes_started_by_externals(#[case] external: &str) -> Result {
    // `sh` writes the PID of the `sleep` it starts to a file, then waits for it.
    let code = r#"
        let file = mktemp --tmpdir
        let script = $"sleep 30 & echo $! > '($file)'; wait"
        let job = job spawn { EXTERNAL }

        mut pid = -1
        for _ in 0..50 {
            let content = open --raw $file | str trim
            if ($content | is-not-empty) {
                $pid = $content | into int
                break
            }
            sleep 20ms
        }
        rm $file
        let pid = $pid
        let was_running = ps | where pid == $pid | is-not-empty

        job kill $job

        mut is_running = true
        for _ in 0..50 {
            $is_running = ps | where pid == $pid and status != "Zombie" | is-not-empty
            if not $is_running { break }
            sleep 20ms
        }
        [$was_running $is_running]
    "#
    .replace("EXTERNAL", external);

    test()
        .inherit_path()
        .run(code)
        .expect_value_eq([true, false])
}

#[test]
#[serial]
#[deps(NU)]
fn exiting_nushell_kills_jobs() -> Result {
    let code = r#"
        let result = nu -c "let job = job spawn { nu -c 'sleep 1sec' };
                sleep 100ms;
                let child_pid = job list | where id == $job | get pids | first;
                [$nu.pid $child_pid] | to nuon"

        let info = $result | from nuon
        let child_pid = $info.0
        let grandchild_pid = $info.1

        ps | where pid == $grandchild_pid | where { $in.ppid in [$child_pid, 1] } | length
    "#;

    test().run(code).expect_value_eq(0)
}

#[cfg(unix)]
#[test]
#[serial]
#[deps(NU)]
fn jobs_get_group_id_right() -> Result {
    let code = r#"
        let job1 = job spawn { nu -c "sleep 0.5sec" | nu -c "sleep 0.5sec"; }

        mut pids = []
        for _ in 0..50 {
            let jobs = job list | where id == $job1
            if ($jobs | is-not-empty) {
                $pids = ($jobs | first | get pids)
                if (($pids | length) >= 2) {
                    break
                }
            }
            sleep 20ms
        }

        let pid1 = $pids.0
        let pid2 = $pids.1

        mut groups = []
        for _ in 0..50 {
            $groups = ps --long | select pid process_group_id | rename PID PGID
            if (($groups | where PID == $nu.pid | is-not-empty)
                and ($groups | where PID == $pid1 | is-not-empty)
                and ($groups | where PID == $pid2 | is-not-empty)) {
                break
            }
            sleep 20ms
        }

        let my_group = $groups | where PID == $nu.pid | first | get PGID
        let group1 = $groups | where PID == $pid1 | first | get PGID
        let group2 = $groups | where PID == $pid2 | first | get PGID

        [($my_group != $group1) ($my_group != $group2) ($group1 == $group2)]
    "#;

    test().run(code).expect_value_eq([true, true, true])
}

#[test]
#[cfg_attr(ci, serial)]
#[deps(NU)]
fn job_extern_output_is_silent() -> Result {
    let result: CompleteResult = test().run_with_data(
        "nu -n -c $in | complete",
        r#" job spawn { nu -c "'hi'" }; sleep 1sec"#,
    )?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
#[deps(NU)]
fn job_print_is_not_silent() -> Result {
    let result: CompleteResult = test().run_with_data(
        "nu -n -c $in | complete",
        r#" job spawn { print "hi" }; sleep 1sec"#,
    )?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "hi");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[serial]
#[deps(NU)]
fn job_extern_into_value_is_not_silent() -> Result {
    let result: CompleteResult = test().run_with_data(
        "nu -n -c $in | complete",
        r#" job spawn { print (nu -c "'hi'") }; sleep 1sec"#,
    )?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "hi");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[serial]
#[deps(NU)]
fn job_extern_into_pipe_is_not_silent() -> Result {
    let code = r#"
        job spawn {
            print (nu -c "10" | nu --stdin -c "($in | into int) + 1")
        }
        sleep 1sec
    "#;

    let result: CompleteResult = test().run_with_data("nu -n -c $in | complete", code)?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "11");
    assert_eq!(result.stderr, "");
    Ok(())
}

#[test]
#[cfg_attr(ci, serial)]
fn job_list_returns_no_description_when_job_is_undescribed() -> Result {
    let code = "
        job spawn { sleep 10sec }
        job spawn { sleep 10sec }
        job spawn { sleep 10sec }

        ('description' in (job list | columns))
    ";

    test().run(code).expect_value_eq(false)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_list_returns_description_when_job_is_spawned_with_description() -> Result {
    let code = "
        job spawn { sleep 10sec } --description abc
        job list | where id == 1 | get description.0
    ";

    test().run(code).expect_value_eq("abc")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_describe_modifies_descriptionless_job_desc() -> Result {
    let code = "
        job spawn { sleep 10sec }

        job describe 1 beep

        job list | where id == 1 | get description.0
    ";

    test().run(code).expect_value_eq("beep")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_describe_modifies_described_job_description() -> Result {
    let code = "
        job spawn { sleep 10sec } --description abc

        job describe 1 beep

        job list | where id == 1 | get description.0
    ";

    test().run(code).expect_value_eq("beep")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_blocks_until_job_finishes() -> Result {
    let code = "
        let id = job spawn { sleep 300ms; 'done' | job send 0 }
        job wait $id
        [(job recv --timeout 0sec) (job list | is-empty)]
    ";

    test().run(code).expect_value_eq(("done", true))
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_returns_nothing() -> Result {
    let code = "job wait (job spawn { 'unused' }) | describe";

    test().run(code).expect_value_eq("nothing")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_on_finished_job_returns_immediately() -> Result {
    let code = "
        let id = job spawn { }
        job wait $id
        job wait $id
        job list | is-empty
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_ends_when_job_fails() -> Result {
    let code = "
        let id = job spawn { sleep 100ms; error make { msg: 'failed' } }
        job wait $id
        job list | is-empty
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_ends_when_job_is_killed() -> Result {
    let code = "
        let id = job spawn { job recv }
        let waiter = job spawn { job wait $id; 'waited' | job send 0 }
        sleep 200ms
        job kill $id
        job recv --timeout 10sec
    ";

    test().run(code).expect_value_eq("waited")
}

#[test]
#[cfg_attr(ci, serial)]
fn killing_a_waiting_job_interrupts_job_wait() -> Result {
    let code = "
        let id = job spawn { job recv }
        let waiter = job spawn {
            try { job wait $id } finally { 'interrupted' | job send 0 }
        }
        sleep 200ms
        job kill $waiter
        let message = job recv --timeout 10sec
        let still_running = $id in (job list | get id)
        job kill $id
        [$message $still_running]
    ";

    test().run(code).expect_value_eq(("interrupted", true))
}

#[rstest]
#[case::never_spawned("job wait 1")]
#[case::not_spawned_yet("job wait (job spawn { }); job wait 2")]
#[nu_test_support::test]
#[cfg_attr(ci, serial)]
fn job_wait_on_unknown_job_errors(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::job::not_found")
}

#[test]
#[cfg_attr(ci, serial)]
fn job_wait_on_itself_errors() -> Result {
    let code = "
        job spawn { try { job wait (job id) } catch { |err| $err.details.code | job send 0 } }
        job recv --timeout 10sec
    ";

    test()
        .run(code)
        .expect_value_eq("nu::shell::job::wait_for_self")?;
    test()
        .run("job wait 0")
        .expect_error_code_eq("nu::shell::job::wait_for_self")
}

#[cfg(unix)]
mod dispatch {
    use super::*;
    use std::{
        fs,
        process::{Command, Stdio},
    };

    fn fifo(playground: &Playground) -> Result<std::path::PathBuf> {
        let path = playground.path().join("fifo");
        assert!(Command::new("mkfifo").arg(&path).status()?.success());
        Ok(path)
    }

    #[test]
    #[deps(NU)]
    fn keeps_running_after_the_shell_exits(playground: Playground) -> Result {
        let fifo = fifo(&playground)?;
        // The command waits for a reader of the FIFO, and there is none before the shell has ended.
        let shell = Command::new(NU.path())
            .current_dir(playground.path())
            .args(["-n", "-c", "job dispatch sh -c 'echo alive > fifo'"])
            .stdout(Stdio::null())
            .status()?;
        assert!(shell.success());
        assert_eq!(fs::read_to_string(fifo)?, "alive\n");
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn writes_output_to_a_file(playground: Playground) -> Result {
        let fifo = fifo(&playground)?;
        let reader = std::thread::spawn(|| fs::read_to_string(fifo));
        // The flags are for the command, and the process ID doesn't end up in the file.
        let shell = Command::new(NU.path())
            .current_dir(playground.path())
            .args(["-n", "-c", "job dispatch printf '%s|' --foo -x o> fifo"])
            .output()?;
        assert!(shell.status.success());
        assert_eq!(String::from_utf8_lossy(&shell.stdout), "");
        assert_eq!(reader.join().expect("reader panicked")?, "--foo|-x|");
        Ok(())
    }
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn dispatch_returns_a_process_id_without_a_job() -> Result {
    let mut tester = test();
    let pid: i64 = tester.run("job dispatch cococo")?;
    assert!(pid > 0, "{pid}");
    tester.run("job list | is-empty").expect_value_eq(true)
}

#[test]
fn dispatch_unknown_command() -> Result {
    test()
        .run("job dispatch nonexistent_command_xyz")
        .expect_error_code_eq("nu::shell::external_command")
}
