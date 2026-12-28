use nu_experimental::PIPE_FAIL;
use nu_test_support::prelude::*;
use rstest::rstest;

const ZIP_POWERED_TEST_ASSERTION_COMMAND: &str = "
export def expect [
    left,
    --to-eq,
    right
] {
    $left | zip $right | all {|row|
        $row.name.0 == $row.name.1 and $row.commits.0 == $row.commits.1
    }
}
";

#[test]
fn zips_two_tables() -> Result {
    let mut tester = test();
    let _: () = tester.run(ZIP_POWERED_TEST_ASSERTION_COMMAND)?;
    let code = "
        let contributors = ([
            [name, commits];
            [andres,    10]
            [    jt,    20]
        ]);

        let actual = ($contributors | upsert commits {|i| ($i.commits + 10) });
        expect $actual --to-eq [[name, commits]; [andres, 20], [jt, 30]]
    ";

    tester.run(code).expect_value_eq(true)
}

#[test]
fn zips_two_lists() -> Result {
    let code = "
        echo [0 2 4 6 8]
        | zip [1 3 5 7 9]
        | flatten
        | into string
        | str join '-'
    ";

    test().run(code).expect_value_eq("0-1-2-3-4-5-6-7-8-9")
}

#[test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL)]
fn failed_external_in_closure_stops_the_next_statement() -> Result {
    test()
        .run("[1] | zip { fail }; 'continued'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[test]
#[exp(PIPE_FAIL = false)]
#[deps(TESTBIN_FAIL)]
fn last_external_in_closure_is_checked_without_pipefail() -> Result {
    test()
        .run("[1] | zip { fail }; 'continued'")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

/// `do -i` ignores the failure. A failed external before the last command of the closure's last
/// pipeline is ignored too, as in `let`.
#[rstest]
#[case::do_ignore_errors("[1] | zip { do -i { fail } }; 'continued'")]
#[case::before_the_last_command("[1] | zip { fail | relay }; 'continued'")]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
#[deps(TESTBIN_FAIL, TESTBIN_RELAY)]
fn ignored_failure_in_closure(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("continued")
}

#[cfg(unix)]
#[test]
fn yields_pairs_before_the_failure() -> Result {
    let code = "
        [1 2]
        | zip { ^sh -c 'echo a; exit 3' }
        | each {|item| try { $item | ignore; $item.1 | str trim } catch {|e| $e.exit_code } }
    ";
    test().inherit_path().run(code).expect_value_eq(("a", 3))
}

/// `zip` stops at the end of its input, so it never reads up to the failure.
#[cfg(unix)]
#[test]
fn failure_after_the_last_pair_is_not_reached() -> Result {
    let code = "[1] | zip { ^sh -c 'echo a; exit 3' } | each { $in.1 | str trim }";
    test().inherit_path().run(code).expect_value_eq(["a"])
}
