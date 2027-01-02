use std::{thread, time::Duration};

use mockito::Server;
use nu_protocol::shell_error;
use nu_test_support::prelude::*;

use super::unpooled_server;

#[test]
fn http_delete_is_success() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("DELETE", "/").create();
    let code = format!("http delete {url}", url = server.url());
    test().run(code).expect_value_eq("")
}

#[test]
fn http_delete_is_success_pipeline() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("DELETE", "/").create();
    let code = format!(r#""foo" | http delete {url}"#, url = server.url());
    test().run(code).expect_value_eq("")
}

#[test]
fn http_delete_failed_due_to_server_error() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("DELETE", "/").with_status(400).create();
    let code = format!("http delete {url}", url = server.url());
    let err = test().run(code).expect_error()?;
    match err {
        ShellError::HttpError { msg, .. } => {
            assert_contains("Bad Request", msg);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn http_delete_follows_redirect() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("GET", "/bar").with_body("bar").create();
    let _mock = server
        .mock("DELETE", "/foo")
        .with_status(301)
        .with_header("Location", "/bar")
        .create();

    let code = format!("http delete {url}/foo", url = server.url());
    test().run(code).expect_value_eq("bar")
}

#[test]
fn http_delete_redirect_mode_manual() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("DELETE", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = format!(
        "http delete --redirect-mode manual {url}/foo",
        url = server.url()
    );

    test().run(code).expect_value_eq("foo")
}

#[test]
fn http_delete_redirect_mode_error() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("DELETE", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = format!(
        "http delete --redirect-mode error {url}/foo",
        url = server.url()
    );

    let err = test().run(code).expect_shell_error()?;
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
fn http_delete_does_not_retry_redirect_failed() -> Result {
    let mut server = Server::new();

    let mock = server
        .mock("DELETE", "/foo")
        .with_status(307)
        .with_header("Location", "/bar")
        .with_body("moved")
        .expect(1)
        .create();

    let code = format!("http delete --full {url}/foo", url = server.url());
    let err = test().run(code).expect_shell_error()?;
    match err {
        ShellError::NetworkFailure { msg, .. } => {
            assert_contains("redirect failed", msg);
            mock.assert();
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn http_delete_timeout() -> Result {
    let mut server = unpooled_server();

    let _mock = server
        .mock("DELETE", "/")
        .with_chunked_body(|w| {
            // Keep this well above `--max-time 100ms` so the client still times out.
            thread::sleep(Duration::from_millis(500));
            w.write_all(b"Delayed response!")
        })
        .create();

    let code = format!("http delete --max-time 100ms {url}", url = server.url());

    let err = test().run(code).expect_io_error()?;
    assert!(matches!(
        err.kind,
        shell_error::io::ErrorKind::Std(std::io::ErrorKind::TimedOut, ..)
    ));

    Ok(())
}

#[test]
fn http_delete_rejects_list_stream_without_content_type() -> Result {
    let mut server = Server::new();
    let mock = server.mock("DELETE", "/").create();
    let code = format!("1..3 | each {{|x| $x}} | http delete {}", server.url());
    let err = test().run(code).expect_shell_error()?;
    let ShellError::TypeMismatch { err_message, .. } = err else {
        return Err(err.into());
    };
    assert_contains("Accepted types: [binary, string]", err_message);
    assert!(!mock.matched(), "no DELETE request should be sent");
    Ok(())
}
