//! SIGTERM and SIGHUP end a script only after its `finally` blocks have run.

use nu_test_support::prelude::*;
use rstest::rstest;

const SIGTERM_EXIT_CODE: i64 = 128 + 15;

fn run_script(code: &str) -> Result<CompleteResult> {
    test()
        .inherit_path()
        .run_with_data("let code; nu -n -c $code | complete", code)
}

#[rstest]
#[case::builtin("sleep 5sec")]
#[case::loop_("loop { sleep 10ms }")]
#[case::stream("1.. | each { sleep 10ms } | ignore")]
#[case::par_each("1..1000 | par-each { sleep 10ms } | ignore")]
#[case::external_that_ends("^sh -c 'sleep 0.3'")]
#[case::return_("return (1.. | each { sleep 10ms })")]
#[nu_test_support::test]
#[deps(NU)]
fn sigterm_runs_finally_and_ends_the_script(#[case] body: &str) -> Result {
    let result = run_script(&format!(
        "def f [] {{
            try {{ kill --signal 15 $nu.pid; {body} }} catch {{ print caught }} finally {{ print cleanup }}
            print after
        }}
        f"
    ))?;
    assert_eq!(result.stdout.trim_end(), "cleanup", "{}", result.stderr);
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[test]
#[deps(NU)]
fn sigterm_runs_all_nested_finally_blocks_to_the_end() -> Result {
    let result = run_script(
        "try {
            try { kill --signal 15 $nu.pid; sleep 5sec } finally {
                try { error make {msg: oops} } catch { print handled }
                for i in 1..2 { sleep 1ms; print $i }
            }
        } finally { print outer }",
    )?;
    assert_eq!(result.stdout.trim_end(), "handled\n1\n2\nouter");
    assert_eq!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[rstest]
#[case::no_finally("try { kill --signal 15 $nu.pid; sleep 5sec } catch { print caught }")]
#[case::finally_is_over("try { } finally { }; kill --signal 15 $nu.pid; sleep 5sec")]
#[case::second_signal(
    "try { kill --signal 15 $nu.pid; sleep 5sec } finally {
        kill --signal 15 $nu.pid; sleep 5sec; print cleanup
    }"
)]
#[nu_test_support::test]
#[deps(NU)]
fn sigterm_ends_the_script_at_once_if_no_finally_waits(#[case] code: &str) -> Result {
    let result = run_script(code)?;
    assert_eq!(result.stdout, "");
    assert_ne!(result.exit_code, 0);
    assert_ne!(result.exit_code, SIGTERM_EXIT_CODE);
    Ok(())
}

#[rstest]
#[case::default("", "cleanup", 128 + 1)]
#[case::ignored_as_with_nohup("trap '' HUP;", "done\ncleanup", 0)]
#[nu_test_support::test]
#[deps(NU)]
fn sighup_runs_finally_unless_it_is_ignored(
    #[case] setup: &str,
    #[case] stdout: &str,
    #[case] exit_code: i64,
) -> Result {
    let code = "try { kill --signal 1 $nu.pid; sleep 200ms; print done } finally { print cleanup }";
    let result: CompleteResult = test().inherit_path().run_with_data(
        format!(r#"let code; ^sh -c "{setup} exec nu -n -c \"$1\"" sh $code | complete"#),
        code,
    )?;
    assert_eq!(result.stdout.trim_end(), stdout, "{}", result.stderr);
    assert_eq!(result.exit_code, exit_code);
    Ok(())
}
