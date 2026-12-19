use nu_test_support::prelude::*;

#[test]
#[deps(NU)]
fn print_to_stdout() -> Result {
    let actual: CompleteResult = test().run(r#"nu -n -c "print 'hello world'" | complete"#)?;
    assert_contains("hello world", actual.stdout);
    assert_eq!(actual.stderr, "");
    Ok(())
}

#[test]
#[deps(NU)]
fn print_to_stderr() -> Result {
    let actual: CompleteResult = test().run(r#"nu -n -c "print -e 'hello world'" | complete"#)?;
    assert_eq!(actual.stdout, "");
    assert_contains("hello world", actual.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn print_raw() -> Result {
    let actual: CompleteResult = test().run("nu -n -c '0x[41 42 43] | print --raw' | complete")?;
    assert_eq!(actual.stdout, "ABC");
    Ok(())
}

#[test]
#[deps(NU)]
fn print_raw_stream() -> Result {
    let actual: CompleteResult =
        test().run("nu -n -c '[0x[66] 0x[6f 6f]] | bytes collect | print --raw' | complete")?;
    assert_eq!(actual.stdout, "foo");
    Ok(())
}

#[test]
#[deps(NU)]
fn print_stream_newlines() -> Result {
    for (code, stdout, stderr) in [
        // #14179: tee passes each string as a separate stream.
        (
            "[one two] | each { tee { print } } | ignore",
            "one\ntwo\n",
            "",
        ),
        // #14179: str join produces a string stream without tee.
        ("[a b] | str join | print", "ab\n", ""),
        // #14179: -n suppresses the extra newline.
        ("[a b] | str join | print -n", "ab", ""),
        // #14179: the newline follows the stream to stderr.
        ("[a b] | str join | print --stderr", "", "ab\n"),
        // #14179: raw strings still get a newline.
        ("[a b] | str join | print --raw", "ab\n", ""),
        // #14179: an existing trailing newline isn't doubled.
        (r#"["one\n"] | str join | print"#, "one\n", ""),
        (r#"["one\n"] | str join | print --raw"#, "one\n", ""),
        // #14179: an empty stream has no line to terminate.
        (r#"[""] | str join | print"#, "", ""),
        ("[] | each {} | to csv | print; print after", "after\n", ""),
        // Concurrent prints must each write the text and newline together.
        (r#""a" | tee { print } | print"#, "a\na\n", ""),
        // #14179: binary streams are printed unchanged.
        ("[a b] | str join | into binary | print --raw", "ab", ""),
        // #14179: use the test dependency as a portable external byte stream.
        (r#"^nu -n -c "print -n x" | print"#, "x", ""),
    ] {
        let actual: CompleteResult = test().run(format!("nu -n -c '{code}' | complete"))?;
        assert_eq!(actual.stdout, stdout, "{code}");
        assert_eq!(actual.stderr, stderr, "{code}");
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn print_string_stream_preserves_external_failure() -> Result {
    let actual: CompleteResult = test().run(
        r#"nu -n -c 'do { ^nu -n -c "print -n x; exit 3" | into string | print }; print after' | complete"#,
    )?;
    assert_eq!(actual.stdout, "x\n");
    assert_eq!(actual.exit_code, 3);
    Ok(())
}
