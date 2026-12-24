use std::{thread, time::Duration};

use mockito::{Matcher, Server, ServerOpts};
use nu_protocol::shell_error;
use nu_test_support::prelude::*;

use super::unpooled_server;

#[test]
fn http_post_is_success() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("POST", "/").match_body("foo").create();
    let code = r#"let url = $in; http post $url "foo""#;
    test().run_with_data(code, server.url()).expect_value_eq("")
}
#[test]
fn http_post_is_success_pipeline() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("POST", "/").match_body("foo").create();
    let code = r#"let url = $in; "foo" | http post $url"#;
    test().run_with_data(code, server.url()).expect_value_eq("")
}

#[test]
fn http_post_accepts_null_content_type() -> Result {
    let mut server = Server::new();
    let _mock = server
        .mock("POST", "/")
        .match_header("content-type", Matcher::Missing)
        .match_body("foo")
        .create();

    let code = format!(
        "def post [url: string --ct: string] {{ http post $url \"foo\" --content-type=$ct }}; post {url}",
        url = server.url()
    );

    test().run(code).expect_value_eq("")
}

#[test]
fn http_post_failed_due_to_server_error() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("POST", "/").with_status(400).create();

    let code = r#"let url = $in; http post $url "body""#;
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
fn http_post_failed_due_to_missing_body() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("POST", "/").create();

    let code = "let url = $in; http post $url";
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
fn http_post_failed_due_to_unexpected_body() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("POST", "/").match_body("foo").create();

    let code = r#"let url = $in; http post $url "bar""#;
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

const JSON: &str = r#"{
  "foo": "bar"
}"#;

#[test]
fn http_post_json_is_success() -> Result {
    let mut server = Server::new();

    let mock = server.mock("POST", "/").match_body(JSON).create();

    let code = "let url = $in; http post -t 'application/json' $url {foo: 'bar'}";

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_post_json_string_is_success() -> Result {
    let mut server = Server::new();

    let mock = server.mock("POST", "/").match_body(JSON).create();

    let code = r#"let url = $in; http post -t 'application/json' $url '{"foo":"bar"}'"#;

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

const JSON_LIST: &str = r#"[
  {
    "foo": "bar"
  }
]"#;

#[test]
fn http_post_json_list_is_success() -> Result {
    let mut server = Server::new();

    let mock = server.mock("POST", "/").match_body(JSON_LIST).create();

    let code = r#"let url = $in; http post -t 'application/json' $url [{foo: "bar"}]"#;

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_post_list_stream_preserves_content_type_metadata() -> Result {
    let mut server = Server::new();

    let mock = server
        .mock("POST", "/")
        .match_body(Matcher::Json(serde_json::json!([{"a": 1}])))
        .create();

    let code = "let url = $in; [[a]; [1]] | where a == 1 | metadata set --content-type application/json | http post $url";

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_post_list_stream_propagates_stream_error() -> Result {
    let mut server = Server::new();
    let mock = server.mock("POST", "/").create();

    let code = r#"let url = $in; 1..3 | each {|x| if $x == 2 { error make {msg: "boom"} } else { $x }} | http post -t application/json $url"#;
    let err = test()
        .run_with_data(code, server.url())
        .expect_shell_error()?;
    assert_eq!(err.to_string(), "boom");
    assert!(!mock.matched(), "no POST request should be sent");
    Ok(())
}

#[test]
fn http_post_json_int_is_success() -> Result {
    let mut server = Server::new();

    let mock = server.mock("POST", "/").match_body("50").create();

    let code = "let url = $in; http post -t 'application/json' $url 50";

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_post_json_raw_string_is_success() -> Result {
    let mut server = Server::new();

    let mock = server.mock("POST", "/").match_body(r#""test""#).create();

    let code = r#"let url = $in; http post -t 'application/json' $url "test""#;

    test()
        .run_with_data(code, server.url())
        .expect_value_eq("")?;
    mock.assert();
    Ok(())
}

#[test]
fn http_post_follows_redirect() -> Result {
    let mut server = Server::new();

    let _mock = server.mock("GET", "/bar").with_body("bar").create();
    let _mock = server
        .mock("POST", "/foo")
        .with_status(301)
        .with_header("Location", "/bar")
        .create();

    let code = "let url = $in; http post $'($url)/foo' postbody";
    test()
        .run_with_data(code, server.url())
        .expect_value_eq("bar")
}

#[test]
fn http_post_redirect_mode_manual() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("POST", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = format!(
        "http post --redirect-mode manual {url}/foo postbody",
        url = server.url()
    );
    test().run(code).expect_value_eq("foo")
}

#[test]
fn http_post_redirect_mode_error() -> Result {
    let mut server = Server::new();

    let _mock = server
        .mock("POST", "/foo")
        .with_status(301)
        .with_body("foo")
        .with_header("Location", "/bar")
        .create();

    let code = format!(
        "http post --redirect-mode error {url}/foo postbody",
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
fn http_post_multipart_is_success() -> Result {
    let mut server = Server::new_with_opts(ServerOpts {
        assert_on_drop: true,
        ..Default::default()
    });
    let _mock = server
        .mock("POST", "/")
        .match_header(
            "content-type",
            Matcher::Regex("multipart/form-data; boundary=.*".to_string()),
        )
        .match_body(Matcher::AllOf(vec![
            Matcher::Regex(r#"(?m)^Content-Disposition: form-data; name="foo""#.to_string()),
            Matcher::Regex("(?m)^Content-Type: application/octet-stream".to_string()),
            Matcher::Regex("(?m)^Content-Length: 3".to_string()),
            Matcher::Regex("(?m)^bar".to_string()),
        ]))
        .with_status(200)
        .create();

    let code = format!(
        "http post --content-type multipart/form-data {url} {{foo: ('bar' | into binary) }}",
        url = server.url()
    );

    test().run(code).expect_value_eq("")
}

#[test]
fn http_post_timeout() -> Result {
    let mut server = unpooled_server();
    let _mock = server
        .mock("POST", "/")
        .with_chunked_body(|w| {
            // Keep this well above `--max-time 100ms` so the client still times out.
            thread::sleep(Duration::from_millis(500));
            w.write_all(b"Delayed response!")
        })
        .create();

    let code = format!(
        "http post --max-time 100ms {url} postbody",
        url = server.url()
    );
    let err = test().run(code).expect_io_error()?;
    assert!(matches!(
        err.kind,
        shell_error::io::ErrorKind::Std(std::io::ErrorKind::TimedOut, ..)
    ));
    Ok(())
}

/// Test that http post -e with invalid body type (closure) still errors.
#[test]
fn http_post_allow_errors_invalid_body_type_still_errors() -> Result {
    let mut server = Server::new();
    let _mock = server.mock("POST", "/").with_status(200).create();

    let code = format!(
        "http post -e -t application/json {url} {{|| 1}}",
        url = server.url()
    );

    let err = test().run(code).expect_error()?;
    // Should be a type mismatch error, not swallowed by --allow-errors
    assert!(
        format!("{err:?}").contains("TypeMismatch") || format!("{err:?}").contains("type_mismatch")
    );
    Ok(())
}

/// Test that http post -e with header timeout returns nothing.
#[test]
fn http_post_header_timeout_with_allow_errors_returns_nothing() -> Result {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("could not bind test listener");
    let addr = listener
        .local_addr()
        .expect("could not get test listener address");
    std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            std::thread::sleep(Duration::from_secs(10));
            drop(stream);
        }
    });

    let code = format!("http post --allow-errors --max-time 100ms http://{addr} 'body' | describe");

    test().run(code).expect_value_eq("nothing")
}
