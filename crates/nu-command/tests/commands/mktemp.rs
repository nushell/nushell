use nu_path::AbsolutePath;
use nu_protocol::shell_error::ErrorSite;
use nu_test_support::prelude::*;

#[test]
fn creates_temp_file(playground: Playground) -> Result {
    let output: String = test().cwd(playground.path()).run("mktemp")?;
    let loc = AbsolutePath::try_new(&output).unwrap();
    assert!(loc.exists());
    Ok(())
}

#[test]
fn creates_temp_file_with_suffix(playground: Playground) -> Result {
    let output: String = test()
        .cwd(playground.path())
        .run("mktemp --suffix .txt tempfileXXX")?;
    let loc = AbsolutePath::try_new(&output).unwrap();
    assert!(loc.exists());
    assert!(loc.is_file());
    assert!(output.ends_with(".txt"));
    assert!(output.starts_with(playground.path().to_str().unwrap()));
    Ok(())
}

#[test]
fn creates_temp_directory(playground: Playground) -> Result {
    let output: String = test().cwd(playground.path()).run("mktemp -d")?;
    let loc = AbsolutePath::try_new(&output).unwrap();
    assert!(loc.exists());
    assert!(loc.is_dir());
    Ok(())
}

#[test]
fn doesnt_create_temp_file(playground: Playground) -> Result {
    let output: String = test().cwd(playground.path()).run("mktemp --dry")?;
    let loc = AbsolutePath::try_new(&output).unwrap();
    assert!(!loc.exists());
    Ok(())
}

#[test]
fn relative_absolute(playground: Playground) -> Result {
    // #18996

    let output: String = test().cwd(playground.path()).run("mktemp --dry")?;
    let loc = AbsolutePath::try_new(&output).unwrap();

    assert_ne!(playground.path(), loc.parent().unwrap());

    let output: String = test()
        .cwd(playground.path())
        .run("mktemp --dry --directory")?;
    let loc = AbsolutePath::try_new(&output).unwrap();

    assert_ne!(playground.path(), loc.parent().unwrap());

    let output: String = test().cwd(playground.path()).run("mktemp --dry file.XXX")?;
    let loc = AbsolutePath::try_new(&output).unwrap();

    assert_eq!(playground.path(), loc.parent().unwrap());

    let output: String = test()
        .cwd(playground.path())
        .run("mktemp --dry --directory dir.XXX")?;
    let loc = AbsolutePath::try_new(&output).unwrap();

    assert_eq!(playground.path(), loc.parent().unwrap());

    Ok(())
}

#[test]
fn list_argument_to_template_has_no_spread_hint() -> Result {
    // `mktemp` is declared with an optional `template`, not a rest parameter,
    // so a list there must not be told to spread itself.
    let err = test()
        .run("def m [x] { mktemp --dry $x }; m [file.XXX]")
        .expect_shell_error()?;

    match err {
        ShellError::CantConvert { help, .. } => {
            assert!(help.is_none(), "no spread hint for an optional parameter")
        }
        other => panic!("expected a conversion error, got: {other:?}"),
    }
    Ok(())
}

#[test]
fn error_points_at_the_command() -> Result {
    let mut tester = test();
    let err = match tester.run("mktemp file.XX").expect_shell_error()? {
        ShellError::Generic(err) => err,
        other => panic!("expected a generic error, got: {other:?}"),
    };

    assert_contains("too few X's in template", &err.error);
    let ErrorSite::Span(span) = err.site else {
        panic!("expected a span in the command, got: {:?}", err.site);
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"mktemp");
    Ok(())
}
