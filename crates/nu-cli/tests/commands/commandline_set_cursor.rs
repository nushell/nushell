use nu_protocol::shell_error::ErrorSite;
use nu_test_support::prelude::*;

#[test]
fn missing_argument_error_points_at_the_command() -> Result {
    let mut tester = test();
    let err = match tester.run("commandline set-cursor").expect_shell_error()? {
        ShellError::Generic(err) => err,
        other => panic!("expected a generic error, got: {other:?}"),
    };

    let ErrorSite::Span(span) = err.site else {
        panic!("expected a span in the command, got: {:?}", err.site);
    };
    assert_eq!(
        tester.engine_state.get_span_contents(span),
        b"commandline set-cursor"
    );
    Ok(())
}
