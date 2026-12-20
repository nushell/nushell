use crate::repl::tests::{TestResult, fail_test, run_test_std};

#[test]
fn not_loaded() -> TestResult {
    fail_test("log info", "")
}

#[test]
fn use_command() -> TestResult {
    run_test_std("use std/assert; assert true; print 'it works'", "it works")
}

/// `std-rfc` submodules must be imported by their `std-rfc/...` paths so a user
/// module with the same short name cannot shadow them (#15438).
#[test]
fn std_rfc_submodules_are_not_shadowed_by_user_modules() -> TestResult {
    let code = r#"
        module path { export def foo [] {} }
        use path
        use std-rfc
        let names = (scope modules | where name == 'std-rfc' | get commands.0.name)
        print $"($names | where $it == 'foo' | length) ($names | any {|n| $n == 'with-parent'})"
    "#;
    run_test_std(code, "0 true")
}
