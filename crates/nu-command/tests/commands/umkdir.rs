use nu_test_support::prelude::*;

#[test]
fn creates_directory(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir my_new_directory")?;

    let expected = playground.path().join("my_new_directory");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn accepts_and_creates_directories(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir dir_1 dir_2 dir_3")?;

    assert!(playground.path().join("dir_1").is_dir());
    assert!(playground.path().join("dir_2").is_dir());
    assert!(playground.path().join("dir_3").is_dir());
    Ok(())
}

#[test]
fn creates_intermediary_directories(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir some_folder/another/deeper_one")?;

    let expected = playground.path().join("some_folder/another/deeper_one");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn create_directory_two_parents_up_using_multiple_dots(playground: Playground) -> Result {
    playground.dir("foo/bar")?;

    let () = test()
        .cwd(playground.path().join("foo/bar"))
        .run("mkdir .../boo")?;

    let expected = playground.path().join("boo");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn print_created_paths(playground: Playground) -> Result {
    let actual: String = test()
        .cwd(playground.path())
        .run("mkdir -v dir_1 dir_2 dir_3 | to text")?;

    assert!(playground.path().join("dir_1").is_dir());
    assert!(playground.path().join("dir_2").is_dir());
    assert!(playground.path().join("dir_3").is_dir());

    assert_contains("dir_1", &actual);
    assert_contains("dir_2", &actual);
    assert_contains("dir_3", &actual);
    Ok(())
}

#[test]
fn creates_directory_three_dots(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir test...")?;

    let expected = playground.path().join("test...");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn creates_directory_four_dots(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir test....")?;

    let expected = playground.path().join("test....");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn creates_directory_three_dots_quotation_marks(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir 'test...'")?;

    let expected = playground.path().join("test...");

    assert!(expected.is_dir());
    Ok(())
}

#[test]
fn respects_cwd(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir 'some_folder'; cd 'some_folder'; mkdir 'another/deeper_one'")?;

    let expected = playground.path().join("some_folder/another/deeper_one");

    assert!(expected.is_dir());
    Ok(())
}

#[cfg(not(windows))]
#[test]
#[serial]
fn mkdir_umask_permission(playground: Playground) -> Result {
    use std::{fs, os::unix::fs::PermissionsExt};

    // Serial: process umask is global; parallel tests that call get_umask/mkdir
    // (uu_mkdir briefly sets umask to 0) can race this assertion.
    let () = test()
        .cwd(playground.path())
        .run("mkdir test_umask_permission")?;
    let actual = fs::metadata(playground.path().join("test_umask_permission"))
        .unwrap()
        .permissions()
        .mode();

    let umask = nu_command::get_umask();
    let default_mode = 0o40777;
    let expected: u32 = default_mode & !umask;

    assert_eq!(
        actual, expected,
        "Umask should have been applied to created folder"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[deps(NU)]
fn mkdir_inherits_default_acl_mask(playground: Playground) -> Result {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        process::Command,
    };

    // A default ACL with a named entry makes new directories carry an ACL mask
    let parent = playground.path().join("acl_parent");
    fs::create_dir(&parent).unwrap();
    let uid = fs::metadata(&parent).unwrap().uid();
    let acl = format!("d:u:{uid}:rwx,d:g::rwx,d:o::rx");
    let setfacl = Command::new("setfacl")
        .args(["-m", &acl])
        .arg(&parent)
        .status();

    if !setfacl.is_ok_and(|status| status.success()) {
        if cfg!(ci) {
            panic!("setfacl failed on CI, so this test would check nothing");
        }
        eprintln!("skipping: setfacl is unavailable or the filesystem has no ACL support");
        return Ok(());
    }

    let result: CompleteResult = test().cwd(&parent).run_with_data(
        "nu -n -c $in | complete",
        "umask rwxr-xr-x; mkdir child nested/grandchild",
    )?;
    assert_eq!(result.exit_code, 0);

    for dir in ["child", "nested", "nested/grandchild"] {
        let mode = fs::metadata(parent.join(dir)).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o070,
            0o070,
            "{dir} should inherit an rwx ACL mask from the default ACL, got mode {mode:o}"
        );
    }
    Ok(())
}

#[test]
fn mkdir_with_tilde(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir '~tilde'")?;
    assert!(playground.path().join("~tilde").is_dir());

    // pass variable
    let () = test()
        .cwd(playground.path())
        .run("let f = '~tilde2'; mkdir $f")?;
    assert!(playground.path().join("~tilde2").is_dir());
    Ok(())
}

#[test]
fn mkdir_with_interpolation_simple(playground: Playground) -> Result {
    // Test with a simple variable interpolation
    let () = test()
        .cwd(playground.path())
        .run("let x = 'test'; mkdir xxx/($x)")?;

    assert!(playground.path().join("xxx/test").is_dir());
    assert!(!playground.path().join("xxx/($x)").is_dir());
    Ok(())
}

#[test]
fn mkdir_with_interpolation(playground: Playground) -> Result {
    // Test with each command using interpolation
    let _: Value = test()
        .cwd(playground.path())
        .run("[ a b c ] | each { mkdir xxx/($in) }")?;

    assert!(playground.path().join("xxx/a").is_dir());
    assert!(playground.path().join("xxx/b").is_dir());
    assert!(playground.path().join("xxx/c").is_dir());

    // Should not create a literal directory named "($in)"
    assert!(!playground.path().join("xxx/($in)").is_dir());
    Ok(())
}

#[test]
#[cfg(not(windows))]
fn mkdir_continues_creating_directories_after_error(playground: Playground) -> Result {
    let _ = test()
        .cwd(playground.path())
        .run("mkdir before /etc/ack after")
        .expect_error()?;

    assert!(playground.path().join("before").is_dir());
    assert!(playground.path().join("after").is_dir());
    Ok(())
}

#[test]
#[cfg(not(windows))]
fn mkdir_verbose_reports_errors_without_failing(playground: Playground) -> Result {
    let _: Value = test()
        .cwd(playground.path())
        .run("mkdir -v before /etc/ack after")?;

    assert!(playground.path().join("before").is_dir());
    assert!(playground.path().join("after").is_dir());
    Ok(())
}

#[test]
fn verbose_does_not_report_existing_directory_as_created(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir already_there")?;

    let actual: String = test()
        .cwd(playground.path())
        .run("mkdir -v already_there | get 0.created | to text")?;

    assert_eq!("false", actual.trim());
    Ok(())
}

#[test]
fn verbose_reports_newly_created_directory_as_created(playground: Playground) -> Result {
    let actual: String = test()
        .cwd(playground.path())
        .run("mkdir -v brand_new | get 0.created | to text")?;

    assert!(playground.path().join("brand_new").is_dir());
    assert_eq!("true", actual.trim());
    Ok(())
}

#[test]
fn verbose_reports_the_expanded_path(playground: Playground) -> Result {
    let actual: String = test()
        .cwd(playground.path())
        .run("mkdir -v foo/bar | get 0.path | to text")?;

    // The path is expanded against the working directory before it is
    // reported, so it is the absolute path and not the argument as typed.
    let expected = playground.path().join("foo").join("bar");
    assert_eq!(expected.display().to_string(), actual.trim());
    Ok(())
}

#[test]
fn fail_if_exists_errors_on_existing_directory(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir already_there")?;

    let _ = test()
        .cwd(playground.path())
        .run("mkdir --fail-if-exists already_there")
        .expect_error()?;
    Ok(())
}

#[test]
fn fail_if_exists_creates_new_directory(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir --fail-if-exists brand_new")?;

    assert!(playground.path().join("brand_new").is_dir());
    Ok(())
}

#[test]
fn fail_if_exists_verbose_reports_existing_as_error(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("mkdir already_there")?;

    let created: String = test()
        .cwd(playground.path())
        .run("mkdir -v --fail-if-exists already_there | get 0.created | to text")?;
    assert_eq!("false", created.trim());

    // Assert the verbose `error` field so the new `--fail-if-exists` branch
    // is actually exercised (a plain existing dir reports created=false too).
    let error: String = test()
        .cwd(playground.path())
        .run("mkdir -v --fail-if-exists already_there | get 0.error | to text")?;
    assert!(
        error.contains("File exists"),
        "expected `File exists` error, got: {error:?}"
    );
    Ok(())
}

#[test]
fn mkdir_invalid_mode_fails(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("mkdir --mode abc bad_dir")
        .expect_shell_error()?;

    assert!(matches!(err, ShellError::IncorrectValue { .. }));
    assert!(!playground.path().join("bad_dir").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn mkdir_mode_respects_umask_and_keeps_parent_defaults(playground: Playground) -> Result {
    use std::{fs, os::unix::fs::PermissionsExt};

    struct UmaskReset(String);
    impl Drop for UmaskReset {
        fn drop(&mut self) {
            let _: std::result::Result<String, _> = test().run(format!("umask {}", self.0));
        }
    }

    let prev_umask: String = test().run("umask rwxr-x---")?;
    let _reset = UmaskReset(prev_umask);

    let () = test()
        .cwd(playground.path())
        .run("mkdir --mode 777 top_dir")?;
    let () = test()
        .cwd(playground.path())
        .run("mkdir -m 700 parent/child/leaf")?;
    let () = test()
        .cwd(playground.path())
        .run("mkdir --mode rwxr-x--- symbolic_dir")?;
    let () = test().cwd(playground.path()).run("mkdir default_dir")?;

    let mode_of = |name: &str| {
        fs::metadata(playground.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };

    assert_eq!(mode_of("top_dir"), 0o750);
    assert_eq!(mode_of("parent"), 0o750);
    assert_eq!(mode_of("parent/child"), 0o750);
    assert_eq!(mode_of("parent/child/leaf"), 0o700);
    assert_eq!(mode_of("symbolic_dir"), 0o750);
    assert_eq!(mode_of("default_dir"), 0o750);
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn mkdir_mode_preserves_existing_directory_and_interacts_with_flags(
    playground: Playground,
) -> Result {
    use std::{fs, os::unix::fs::PermissionsExt};

    struct UmaskReset(String);
    impl Drop for UmaskReset {
        fn drop(&mut self) {
            let _: std::result::Result<String, _> = test().run(format!("umask {}", self.0));
        }
    }

    let prev_umask: String = test().run("umask rwxr-xr-x")?;
    let _reset = UmaskReset(prev_umask);

    let existing = playground.path().join("existing");
    fs::create_dir(&existing)?;
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o700))?;

    let () = test()
        .cwd(playground.path())
        .run("mkdir --mode 755 existing")?;
    assert_eq!(fs::metadata(&existing)?.permissions().mode() & 0o777, 0o700);

    let created: String = test()
        .cwd(playground.path())
        .run("mkdir -v --mode 755 existing | get 0.created | to text")?;
    assert_eq!(created.trim(), "false");
    assert_eq!(fs::metadata(&existing)?.permissions().mode() & 0o777, 0o700);

    let _ = test()
        .cwd(playground.path())
        .run("mkdir --mode 755 --fail-if-exists existing")
        .expect_error()?;
    assert_eq!(fs::metadata(&existing)?.permissions().mode() & 0o777, 0o700);

    let () = test()
        .cwd(playground.path())
        .run("mkdir --mode 700 --fail-if-exists fresh_p/fresh_leaf")?;
    assert_eq!(
        fs::metadata(playground.path().join("fresh_p"))?
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(playground.path().join("fresh_p/fresh_leaf"))?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let () = test()
        .cwd(playground.path())
        .run("mkdir --mode 700 dot_dir/.")?;
    assert_eq!(
        fs::metadata(playground.path().join("dot_dir"))?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    Ok(())
}
