use std::{thread, time::Duration};

use mockito::{Matcher, Server};
use nu_protocol::shell_error;
use nu_test_support::prelude::*;

use super::unpooled_server;

#[test]
fn http_patch_is_success() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("PATCH", "/").match_body("foo").create();
    let code = r#"let url = $in; http patch $url "foo""#;
    test().run_with_data(code, server.url()).expect_value_eq("")
}

#[test]
fn http_patch_is_success_pipeline() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("PATCH", "/").match_body("foo").create();
    let code = r#"let url = $in; "foo" | http patch $url"#;
    test().run_with_data(code, server.url()).expect_value_eq("")
}

#[test]
fn http_patch_failed_due_to_server_error() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("PATCH", "/").with_status(400).create();

    let code = r#"let url = $in; http patch $url "body""#;
    let err = test()
        .run_with_data(code, server.url())
        .expect_shell_error()?;
    match err {
        ShellError::HttpError { msg, .. } => {
            assert_contains("Bad Request", msg);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn http_patch_failed_due_to_missing_body() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("PATCH", "/").create();

    let code = "let url = $in; http patch $url";
    let err = test()
        .run_with_data(code, server.url())
        .expect_shell_error()?
        .generic_error()?;
    assert_eq!(
        err,
        "Data must be provided either through pipeline or positional argument"
    );
    Ok(())
}

#[test]
fn http_patch_failed_due_to_unexpected_body() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("PATCH", "/").match_body("foo").create();

    let code = r#"let url = $in; http patch $url "bar""#;
    let err = test()
        .run_with_data(code, server.url())
        .expect_shell_error()?;

    match err {
        ShellError::HttpError { msg, .. } => {
            assert_contains("Not Implemented", msg);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn http_patch_json_list_stream_is_success() -> Result {
    let mut server = Server::new();

    let mock = server
        .mock("PATCH", "/")
        .match_body(Matcher::Json(serde_json::json!([{"a": 1}])))
        .create();

    let code = "let url = $in; [[a]; [1]] | where a == 1 | http patch -t application/json $url";

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_patch_follows_redirect() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("GET", "/bar").with_body("bar").create();
    let _mock = server
        .mock("PATCH", "/foo")
        .with_status(301)
        .with_header("Location", "/bar")
        .create();

    let code = "let url = $in; http patch $'($url)/foo' patchbody";
    test()
        .run_with_data(code, server.url())
        .expect_value_eq("bar")
}

#[test]
fn http_patch_redirect_mode_manual() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("PATCH", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = "let url = $in; http patch --redirect-mode manual $'($url)/foo' patchbody";
    test()
        .run_with_data(code, server.url())
        .expect_value_eq("foo")
}

#[test]
fn http_patch_redirect_mode_error() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("PATCH", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = "let url = $in; http patch --redirect-mode error $'($url)/foo' patchbody";

    let err = test()
        .run_with_data(code, server.url())
        .expect_shell_error()?;
    match err {
        ShellError::NetworkFailure { msg, .. } => {
            assert_eq!(
                msg,
                "Redirect encountered when redirect handling mode was 'error' (301 Moved Permanently)"
            );
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn http_patch_timeout() -> Result {
    let mut server = unpooled_server();
    let _mock = server
        .mock("PATCH", "/")
        .with_chunked_body(|w| {
            // Keep this well above `--max-time 100ms` so the client still times out.
            thread::sleep(Duration::from_millis(500));
            w.write_all(b"Delayed response!")
        })
        .create();

    let code = "let url = $in; http patch --max-time 100ms $url patchbody";
    let err = test().run_with_data(code, server.url()).expect_io_error()?;
    assert!(matches!(
        err.kind,
        shell_error::io::ErrorKind::Std(std::io::ErrorKind::TimedOut, ..)
    ));

    Ok(())
}
