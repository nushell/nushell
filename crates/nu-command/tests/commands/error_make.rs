use nu_protocol::Span;
use nu_test_support::prelude::*;
use rstest::rstest;

// Required columns present
#[test]
fn error_make_empty() -> Result {
    let err = test().run("error make {}").expect_shell_error()?;
    match err {
        ShellError::CantFindColumn { col_name, .. } => {
            assert_eq!(col_name, "msg");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn error_make_no_label_text() -> Result {
    let code = "
        error make {
            msg: no_label_text,
            label: {
                span: {
                    start: 1,
                    end: 1
                }
            }
        }
    ";

    let err = test().run(code).expect_labeled_error()?;

    assert_eq!(err.msg, "no_label_text");
    assert_eq!(err.labels[0].span, Span::new(1, 1));

    assert_ne!(err.labels[0].text, "missing `text: string` column");

    Ok(())
}

#[test]
fn error_make_no_label_span() -> Result {
    let code = "
        error make {
            msg: no_label_span,
            label: {
                text: 'testing'
            }
        }
    ";

    let err = test().run(code).expect_labeled_error()?;

    assert_ne!(err.msg, "no_label_text");
    assert_ne!(err.labels[0].span, Span::new(1, 1));

    assert_eq!(
        err.labels[0].text,
        "missing `span: record<start: int, end: int>` column"
    );

    Ok(())
}

#[test]
fn error_label_works() -> Result {
    let code = "
        let unseen = 'unseen val'
        error make {
            msg: foo,
            label: { text: unseen, span: (metadata $unseen).span }
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "foo");
    assert_eq!(err.labels[0].text, "unseen");
    Ok(())
}

#[test]
fn error_labels_list_works() -> Result {
    let code = "
        let unseen = 'unseen val'
        let hidden = 'hidden val'
        error make {
            msg: foo
            labels: [
                [text, span];
                [unseen, (metadata $unseen).span]
                [hidden, (metadata $hidden).span]
            ]
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "foo");
    assert_eq!(err.labels[0].text, "unseen");
    assert_eq!(err.labels[1].text, "hidden");
    Ok(())
}

#[test]
fn error_no_span_if_unspanned() -> Result {
    let code = "
        error make -u {
            msg: foo
            label: { text: unseen, span: (metadata 'here').span }
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "foo");
    assert!(err.labels.is_empty());
    Ok(())
}

#[rstest]
#[case::src(
    "error make -u {msg: foo, src: {text: 'foo bar'}, labels: [{text: bar, span: {start: 0, end: 3}}]}",
    false
)]
#[case::src_and_url(
    "error make -u {msg: foo, src: {text: 'foo bar'}, url: 'https://example.com', labels: [{text: bar, span: {start: 0, end: 3}}]}",
    true
)]
fn error_no_span_if_unspanned_with_external_src(
    #[case] code: &str,
    #[case] has_url: bool,
) -> Result {
    let labels = match test().run(code).expect_shell_error()? {
        ShellError::OutsideSource { labels, .. } if has_url => labels,
        ShellError::OutsideSourceNoUrl { labels, .. } if !has_url => labels,
        err => return Err(err.into()),
    };
    assert!(labels.is_empty());
    Ok(())
}

#[test]
fn error_start_bigger_than_end_should_fail() -> Result {
    let code = "
        error make {
            msg: foo
            label: {
                text: bar
                span: { start: 456 end: 123 }
            }
        }
    ";

    let mut err = match test().run(code).expect_shell_error()? {
        ShellError::Generic(err) => err,
        _ => panic!("expected a GenericError"),
    };

    assert_eq!(err.error, "Unable to parse ErrorLabel.");

    let inner_err = err.inner.pop().expect("an inner error to be present");
    assert_eq!(inner_err.clone().generic_error()?, "Unable to parse Span.");
    assert_eq!(
        inner_err.generic_msg()?,
        "`end` must not be less than `start`"
    );

    Ok(())
}

#[test]
fn error_url_works() -> Result {
    let code = "
        error make {
            msg: bar,
            url: 'https://example.com'
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.url.unwrap(), "https://example.com");
    Ok(())
}

#[test]
fn error_code_works() -> Result {
    let code = "
        error make {
            msg: bar,
            code: 'foo::bar'
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.code.unwrap(), "foo::bar");
    Ok(())
}

#[test]
fn error_check_deep() -> Result {
    let code = "
        error make {
            msg: foo,
            inner: [{
                msg: bar
            }]
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "foo");

    let inner = err.inner[0].clone().into_labeled()?;
    assert_eq!(inner.msg, "bar");

    Ok(())
}

#[test]
fn error_chained() -> Result {
    let code = "
        try {
            error make {
                msg:foo,
                inner: [{ msg:bar }]
            }
        } catch {
            error make {
                msg:baz
            }
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    // baz -> foo -> bar
    assert_eq!(err.msg, "baz");

    let inner = err.inner[0].clone().into_labeled()?;
    assert_eq!(inner.msg, "foo");

    let deep_inner = inner.inner[0].clone().into_labeled()?;
    assert_eq!(deep_inner.msg, "bar");

    Ok(())
}

#[test]
fn error_bad_label() -> Result {
    let code = "
        error make {
            msg: foo
            inner: [{ msg: bar }]
            labels: foobar
        }
    ";

    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CantConvert { .. }));
    Ok(())
}

#[test]
fn check_help_line() -> Result {
    let code = "
        error make {
            msg: foo,
            help: `Custom help line`
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.help.unwrap(), "Custom help line");
    Ok(())
}

#[test]
fn error_simple_chain() -> Result {
    let code = "
        try {
            error make foo
        } catch {
            error make bar
        }
    ";

    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "bar");

    let inner = err.inner[0].clone().into_labeled()?;
    assert_eq!(inner.msg, "foo");

    Ok(())
}

#[test]
fn error_simple_string() -> Result {
    let err = test().run("error make foo").expect_labeled_error()?;
    assert_eq!(err.msg, "foo");
    Ok(())
}

#[test]
fn error_source() -> Result {
    let code = "
        error make {
            msg: foo
            src: { text: 'foo bar' }
            labels: [{
                text: bar 
                span: { start: 0 end: 3 } 
            }]
        }
    ";

    let err = test().run(code).expect_shell_error()?;
    let ShellError::OutsideSourceNoUrl { msg, labels, .. } = err else {
        return Err(err.into());
    };

    assert_eq!(msg, "foo");
    assert_eq!(labels[0].label().unwrap(), "bar");

    Ok(())
}

#[test]
fn error_source_metadata_available_in_caught_error_json() -> Result {
    let code = "
        try {
            error make {
                msg: 'Code block not found'
                label: {
                    text: 'No nushell code block found'
                    span: { start: 0, end: 10 }
                }
                src: {
                    name: 'example.md'
                    text: 'let x = 1'
                    path: '/path/to/example.md'
                }
            }
        } catch {|err|
            let details = $err.details
            ($details.src.name == 'example.md') and ($details.src.path == '/path/to/example.md') and (($details.src | columns) == ['name', 'path']) and ($details.labels.0.location.file == 'example.md') and ($details.labels.0.location.start == 0) and ($details.labels.0.location.end == 10)
        }
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn caught_error_details_can_be_reraised() -> Result {
    let code = "
        try {
            error make {
                msg: m
                label: { text: t, span: { start: 0, end: 3 } }
                src: { name: 'a.md', text: 'abc' }
            }
        } catch {|err|
            error make $err.details
        }
    ";

    let err = test().run(code).expect_shell_error()?;
    let ShellError::OutsideSourceNoUrl { msg, .. } = err else {
        return Err(err.into());
    };
    assert_eq!(msg, "m");
    Ok(())
}

#[test]
fn caught_error_details_keep_inner_src() -> Result {
    let code = "
        try {
            error make {
                msg: outer
                inner: [{
                    msg: inner
                    label: { text: t, span: { start: 0, end: 3 } }
                    src: { name: 'a.md', text: 'abc' }
                }]
            }
        } catch {|err|
            let inner = $err.details.inner.0
            ($inner.src.name == 'a.md') and ($inner.labels.0.location.file == 'a.md')
        }
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn helpful_error_for_incorrect_label_values() -> Result {
    // sample from https://github.com/nushell/nushell/issues/4460
    let code = r#"
        def shl [] {
            let inp = $in
            if true {
                let span = (metadata $inp).span
                error make {
                    msg: "Error"
                    label: {
                        text: "error"
                        start: $span.start
                        end: $span.end
                    }
                }
            }
        }
    "#;

    let mut tester = test();
    let () = tester.run(code)?;

    let err = tester.run("2 | shl").expect_labeled_error()?;
    assert_eq!(err.src, None);
    let labels: Vec<_> = err.labels.iter().map(|label| label.text.as_str()).collect();
    assert_contains(
        "missing `span: record<start: int, end: int>` column",
        &labels,
    );

    Ok(())
}

/// A stream can't be an error, and it could take forever to end.
#[rstest]
#[case::list("")]
#[case::bytes("| to text")]
fn error_make_does_not_read_a_stream(#[case] to_bytes: &str) -> Result {
    let code = format!(
        "[1] | each {{ error make {{msg: 'was read'}} }} {to_bytes} | error make {{msg: 'oops'}}"
    );
    let err = test().run(code).expect_labeled_error()?;
    assert_eq!(err.msg, "oops");
    Ok(())
}
