use filetime::FileTime;
use jiff::{SignedDuration, Timestamp, civil, tz::TimeZone};
use nu_test_support::prelude::*;
use rstest::rstest;
use std::path::Path;

/// Today in the system time zone.
fn today() -> civil::Date {
    jiff::ZonedDateTime::now().date()
}

/// The day `time` falls on in the system time zone.
fn local_day(time: std::time::SystemTime) -> civil::Date {
    Timestamp::try_from(time)
        .unwrap()
        .to_zoned_datetime(TimeZone::system())
        .date()
}

fn timestamp(time: FileTime) -> Timestamp {
    Timestamp::new(time.unix_seconds(), time.nanoseconds() as i32).unwrap()
}

/// A time after 1970, so its seconds and nanoseconds are both non-negative.
fn file_time(time: Timestamp) -> FileTime {
    FileTime::from_unix_time(time.as_second(), time.subsec_nanosecond() as u32)
}

// Use 1 instead of 0 because 0 has a special meaning in Windows
const TIME_ONE: FileTime = FileTime::from_unix_time(1, 0);

fn file_times(file: impl AsRef<Path>) -> (FileTime, FileTime) {
    (
        file.as_ref().metadata().unwrap().accessed().unwrap().into(),
        file.as_ref().metadata().unwrap().modified().unwrap().into(),
    )
}

fn symlink_times(path: impl AsRef<Path>) -> (filetime::FileTime, filetime::FileTime) {
    let metadata = path.as_ref().symlink_metadata().unwrap();

    (
        filetime::FileTime::from_system_time(metadata.accessed().unwrap()),
        filetime::FileTime::from_system_time(metadata.modified().unwrap()),
    )
}

// From https://github.com/nushell/nushell/pull/14214
fn setup_symlink_fs(playground: &Playground) -> Result {
    playground.dir("d")?;
    playground.empty_file("f")?;
    playground.empty_file("d/f")?;
    playground.symlink("f", "fs")?;
    playground.symlink("d", "ds")?;
    playground.symlink("d/f", "fds")?;

    // `playground.symlink` does not handle symlinks to missing files well.
    // It panics, but they are useful, and they should be tested.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(playground.path().join("m"), playground.path().join("fms"))
            .unwrap();
    }

    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(
            playground.path().join("m"),
            playground.path().join("fms"),
        )
        .unwrap();
    }

    // change the file times to a known "old" value for comparison
    filetime::set_symlink_file_times(playground.path().join("f"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("d"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("d/f"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("ds"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("fs"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("fds"), TIME_ONE, TIME_ONE)?;
    filetime::set_symlink_file_times(playground.path().join("fms"), TIME_ONE, TIME_ONE)?;

    Ok(())
}

#[test]
fn creates_a_file_when_it_doesnt_exist(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("touch i_will_be_created.txt")?;

    let path = playground.path().join("i_will_be_created.txt");
    assert!(path.exists());
    Ok(())
}

#[test]
fn creates_two_files(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch a b")?;

    let path = playground.path().join("a");
    assert!(path.exists());

    let path2 = playground.path().join("b");
    assert!(path2.exists());
    Ok(())
}

// Windows forbids file names with reserved characters
// https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file
#[test]
#[cfg(not(windows))]
fn creates_a_file_when_glob_is_quoted(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch '*.txt'")?;

    let path = playground.path().join("*.txt");
    assert!(path.exists());
    Ok(())
}

#[test]
fn fails_when_glob_has_no_matches(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("touch *.txt")
        .expect_shell_error()?;

    assert_contains("No matches found for glob *.txt", err.to_string());
    Ok(())
}

#[rstest]
#[case(false)]
#[case(true)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB)]
fn touch_glob_matches_when_dc_glob_enabled(
    #[ignore] playground: Playground,
    #[case] with_preexisting_files: bool,
) -> Result {
    if with_preexisting_files {
        playground.empty_file("one.txt")?;
        playground.empty_file("two.txt")?;
    } else {
        let () = test().cwd(playground.path()).run("touch one.txt two.txt")?;
    }

    let () = test().cwd(playground.path()).run("touch *.txt")?;

    assert!(playground.path().join("one.txt").exists());
    assert!(playground.path().join("two.txt").exists());
    assert!(!playground.path().join("*.txt").exists());
    Ok(())
}

#[test]
fn change_modified_time_of_file_to_today(playground: Playground) -> Result {
    playground.empty_file("file.txt")?;
    let path = playground.path().join("file.txt");

    // Set file.txt's times to the past before the test to make sure `touch` actually changes the mtime to today
    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -m file.txt")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());

    assert_eq!(today, mtime_day);

    // Check that atime remains unchanged
    assert_eq!(
        TIME_ONE,
        FileTime::from_system_time(metadata.accessed().unwrap())
    );
    Ok(())
}

#[test]
fn change_access_time_of_file_to_today(playground: Playground) -> Result {
    playground.empty_file("file.txt")?;
    let path = playground.path().join("file.txt");

    // Set file.txt's times to the past before the test to make sure `touch` actually changes the atime to today
    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -a file.txt")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, atime_day);

    // Check that mtime remains unchanged
    assert_eq!(
        TIME_ONE,
        FileTime::from_system_time(metadata.modified().unwrap())
    );
    Ok(())
}

#[test]
fn change_modified_and_access_time_of_file_to_today(playground: Playground) -> Result {
    playground.empty_file("file.txt")?;
    let path = playground.path().join("file.txt");

    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -a -m file.txt")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, mtime_day);
    assert_eq!(today, atime_day);
    Ok(())
}

#[test]
fn change_modified_and_access_time_of_files_matching_glob_to_today(
    playground: Playground,
) -> Result {
    playground.empty_file("file.txt")?;

    let path = playground.path().join("file.txt");
    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch *.txt")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, mtime_day);
    assert_eq!(today, atime_day);
    Ok(())
}

#[test]
fn not_create_file_if_it_not_exists(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch -c file.txt")?;

    let path = playground.path().join("file.txt");

    assert!(!path.exists());
    Ok(())
}

#[test]
fn change_file_times_if_exists_with_no_create(playground: Playground) -> Result {
    playground.empty_file("file.txt")?;
    let path = playground.path().join("file.txt");

    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -c file.txt")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, mtime_day);
    assert_eq!(today, atime_day);
    Ok(())
}

#[test]
fn creates_file_three_dots(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch file...")?;

    let path = playground.path().join("file...");
    assert!(path.exists());
    Ok(())
}

#[test]
fn creates_file_four_dots(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch file....")?;

    let path = playground.path().join("file....");
    assert!(path.exists());
    Ok(())
}

#[test]
fn creates_file_four_dots_quotation_marks(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch 'file....'")?;

    let path = playground.path().join("file....");
    assert!(path.exists());
    Ok(())
}

#[test]
fn change_file_times_to_reference_file(playground: Playground) -> Result {
    playground.empty_file("reference_file")?;
    playground.empty_file("target_file")?;

    let reference = playground.path().join("reference_file");
    let target = playground.path().join("target_file");

    // Change the times for reference
    filetime::set_file_times(&reference, FileTime::from_unix_time(1337, 0), TIME_ONE).unwrap();

    // target should have today's date since it was just created, but reference should be different
    assert_ne!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_ne!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );

    let () = test()
        .cwd(playground.path())
        .run("touch -r reference_file target_file")?;

    assert_eq!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_eq!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );
    Ok(())
}

#[test]
fn change_file_mtime_to_reference(playground: Playground) -> Result {
    playground.empty_file("reference_file")?;
    playground.empty_file("target_file")?;

    let reference = playground.path().join("reference_file");
    let target = playground.path().join("target_file");

    // Change the times for reference
    filetime::set_file_times(&reference, TIME_ONE, FileTime::from_unix_time(1337, 0)).unwrap();

    // target should have today's date since it was just created, but reference should be different
    assert_ne!(file_times(&reference), file_times(&target));

    // Save target's current atime to make sure it is preserved
    let target_original_atime = target.metadata().unwrap().accessed().unwrap();

    let () = test()
        .cwd(playground.path())
        .run("touch -mr reference_file target_file")?;

    assert_eq!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );
    assert_ne!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_eq!(
        target_original_atime,
        target.metadata().unwrap().accessed().unwrap()
    );
    Ok(())
}

// TODO when https://github.com/uutils/coreutils/issues/6629 is fixed,
// unignore this test
#[test]
#[ignore]
fn change_file_times_to_reference_file_with_date(playground: Playground) -> Result {
    playground.empty_file("reference_file")?;
    playground.empty_file("target_file")?;

    let reference = playground.path().join("reference_file");
    let target = playground.path().join("target_file");

    let now = Timestamp::now();
    let days = |n: i64| now.checked_sub(SignedDuration::from_hours(24 * n)).unwrap();

    let ref_atime = now;
    let ref_mtime = days(5);

    // Change the times for reference
    filetime::set_file_times(reference, file_time(ref_atime), file_time(ref_mtime)).unwrap();

    let () = test()
        .cwd(playground.path())
        .run(r#"touch -r reference_file -d "yesterday" target_file"#)?;

    let (got_atime, got_mtime) = file_times(target);
    let got = (timestamp(got_atime), timestamp(got_mtime));
    assert_eq!((days(1), days(6)), got);
    Ok(())
}

#[test]
fn change_file_times_to_timestamp(playground: Playground) -> Result {
    playground.empty_file("target_file")?;

    let target = playground.path().join("target_file");
    let timestamp = timestamp(TIME_ONE).to_string();

    let () = test()
        .cwd(playground.path())
        .run(format!("touch --timestamp {} target_file", timestamp))?;

    assert_eq!((TIME_ONE, TIME_ONE), file_times(target));
    Ok(())
}

#[test]
fn change_modified_time_of_dir_to_today(playground: Playground) -> Result {
    playground.dir("test_dir")?;
    let path = playground.path().join("test_dir");

    filetime::set_file_mtime(&path, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -m test_dir")?;

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(path.metadata().unwrap().modified().unwrap());

    assert_eq!(today, mtime_day);
    Ok(())
}

#[test]
fn change_access_time_of_dir_to_today(playground: Playground) -> Result {
    playground.dir("test_dir")?;
    let path = playground.path().join("test_dir");

    filetime::set_file_atime(&path, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -a test_dir")?;

    // Check only the date since the time may not match exactly
    let today = today();
    let atime_day = local_day(path.metadata().unwrap().accessed().unwrap());

    assert_eq!(today, atime_day);
    Ok(())
}

#[test]
fn change_modified_and_access_time_of_dir_to_today(playground: Playground) -> Result {
    playground.dir("test_dir")?;
    let path = playground.path().join("test_dir");

    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch -a -m test_dir")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, mtime_day);
    assert_eq!(today, atime_day);
    Ok(())
}

// TODO when https://github.com/uutils/coreutils/issues/6629 is fixed,
// unignore this test
#[test]
#[ignore]
fn change_file_times_to_date(playground: Playground) -> Result {
    playground.empty_file("target_file")?;

    let expected = Timestamp::now()
        .checked_sub(SignedDuration::from_hours(2))
        .unwrap();
    let () = test()
        .cwd(playground.path())
        .run("touch -d '-2 hours' target_file")?;

    let (got_atime, got_mtime) = file_times(playground.path().join("target_file"));
    let got_atime = timestamp(got_atime);
    let got_mtime = timestamp(got_mtime);
    let threshold = SignedDuration::from_mins(1);
    assert!(
        got_atime.duration_since(expected) < threshold
            && got_mtime.duration_since(expected) < threshold,
        "Expected: {expected}. Got: atime={got_atime}, mtime={got_mtime}"
    );
    assert!(got_mtime.duration_since(expected) < threshold);
    Ok(())
}

#[test]
fn change_dir_three_dots_times(playground: Playground) -> Result {
    playground.dir("test_dir...")?;
    let path = playground.path().join("test_dir...");

    filetime::set_file_times(&path, TIME_ONE, TIME_ONE).unwrap();

    let () = test().cwd(playground.path()).run("touch test_dir...")?;

    let metadata = path.metadata().unwrap();

    // Check only the date since the time may not match exactly
    let today = today();
    let mtime_day = local_day(metadata.modified().unwrap());
    let atime_day = local_day(metadata.accessed().unwrap());

    assert_eq!(today, mtime_day);
    assert_eq!(today, atime_day);
    Ok(())
}

#[test]
fn change_dir_times_to_reference_dir(playground: Playground) -> Result {
    playground.dir("reference_dir")?;
    playground.dir("target_dir")?;

    let reference = playground.path().join("reference_dir");
    let target = playground.path().join("target_dir");

    // Change the times for reference
    filetime::set_file_times(&reference, FileTime::from_unix_time(1337, 0), TIME_ONE).unwrap();

    // target should have today's date since it was just created, but reference should be different
    assert_ne!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_ne!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );

    let () = test()
        .cwd(playground.path())
        .run("touch -r reference_dir target_dir")?;

    assert_eq!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_eq!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );
    Ok(())
}

#[test]
fn change_dir_atime_to_reference(playground: Playground) -> Result {
    playground.dir("reference_dir")?;
    playground.dir("target_dir")?;

    let reference = playground.path().join("reference_dir");
    let target = playground.path().join("target_dir");

    // Change the times for reference
    filetime::set_file_times(&reference, FileTime::from_unix_time(1337, 0), TIME_ONE).unwrap();

    // target should have today's date since it was just created, but reference should be different
    assert_ne!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_ne!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );

    // Save target's current mtime to make sure it is preserved
    let target_original_mtime = target.metadata().unwrap().modified().unwrap();

    let () = test()
        .cwd(playground.path())
        .run("touch -ar reference_dir target_dir")?;

    assert_eq!(
        reference.metadata().unwrap().accessed().unwrap(),
        target.metadata().unwrap().accessed().unwrap()
    );
    assert_ne!(
        reference.metadata().unwrap().modified().unwrap(),
        target.metadata().unwrap().modified().unwrap()
    );
    assert_eq!(
        target_original_mtime,
        target.metadata().unwrap().modified().unwrap()
    );
    Ok(())
}

#[test]
fn create_a_file_with_tilde(playground: Playground) -> Result {
    let () = test().cwd(playground.path()).run("touch '~tilde'")?;
    assert!(playground.path().join("~tilde").exists());

    // pass variable
    let () = test()
        .cwd(playground.path())
        .run("let f = '~tilde2'; touch $f")?;

    assert!(playground.path().join("~tilde2").exists());
    Ok(())
}

#[test]
fn respects_cwd(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir 'dir'; cd 'dir'; touch 'i_will_be_created.txt'")?;

    let path = playground.path().join("dir/i_will_be_created.txt");
    assert!(path.exists());
    Ok(())
}

#[test]
fn reference_respects_cwd(playground: Playground) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("mkdir 'dir'; cd 'dir'; touch 'ref.txt'; touch --reference 'ref.txt' 'foo.txt'")?;

    let path = playground.path().join("dir/foo.txt");
    assert!(path.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn recognizes_stdout(playground: Playground) -> Result {
    let _: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data("let code; nu -n -c $code | complete", "touch -")?;

    assert!(!playground.path().join("-").exists());
    Ok(())
}

#[test]
fn follow_symlinks(playground: Playground) -> Result {
    setup_symlink_fs(&playground)?;

    let missing = playground.path().join("m");
    assert!(!missing.exists());

    let code = "
        touch fds
        touch ds
        touch fs
        touch fms
    ";
    let () = test().cwd(playground.path()).run(code)?;

    // We created the missing symlink target
    assert!(missing.exists());

    // The timestamps for files and directories were changed from TIME_ONE
    let file_times = symlink_times(playground.path().join("f"));
    let dir_times = symlink_times(playground.path().join("d"));
    let dir_file_times = symlink_times(playground.path().join("d/f"));

    assert_ne!(file_times, (TIME_ONE, TIME_ONE));
    assert_ne!(dir_times, (TIME_ONE, TIME_ONE));
    assert_ne!(dir_file_times, (TIME_ONE, TIME_ONE));

    // For symlinks, they remain (mostly) the same
    // We can't test accessed times, since to reach the target file, the symlink must be accessed!
    let file_symlink_times = symlink_times(playground.path().join("fs"));
    let dir_symlink_times = symlink_times(playground.path().join("ds"));
    let dir_file_symlink_times = symlink_times(playground.path().join("fds"));
    let file_missing_symlink_times = symlink_times(playground.path().join("fms"));

    assert_eq!(file_symlink_times.1, TIME_ONE);
    assert_eq!(dir_symlink_times.1, TIME_ONE);
    assert_eq!(dir_file_symlink_times.1, TIME_ONE);
    assert_eq!(file_missing_symlink_times.1, TIME_ONE);
    Ok(())
}

#[test]
fn no_follow_symlinks(playground: Playground) -> Result {
    setup_symlink_fs(&playground)?;

    let missing = playground.path().join("m");
    assert!(!missing.exists());

    let code = "
        touch fds -s
        touch ds -s
        touch fs -s
        touch fms -s
    ";
    let () = test().cwd(playground.path()).run(code)?;

    // We did not create the missing symlink target
    assert!(!missing.exists());

    // The timestamps for files and directories remain the same
    let file_times = symlink_times(playground.path().join("f"));
    let dir_times = symlink_times(playground.path().join("d"));
    let dir_file_times = symlink_times(playground.path().join("d/f"));

    assert_eq!(file_times, (TIME_ONE, TIME_ONE));
    assert_eq!(dir_times, (TIME_ONE, TIME_ONE));
    assert_eq!(dir_file_times, (TIME_ONE, TIME_ONE));

    // For symlinks, everything changed. (except their targets, and paths, and personality)
    let file_symlink_times = symlink_times(playground.path().join("fs"));
    let dir_symlink_times = symlink_times(playground.path().join("ds"));
    let dir_file_symlink_times = symlink_times(playground.path().join("fds"));
    let file_missing_symlink_times = symlink_times(playground.path().join("fms"));

    assert_ne!(file_symlink_times, (TIME_ONE, TIME_ONE));
    assert_ne!(dir_symlink_times, (TIME_ONE, TIME_ONE));
    assert_ne!(dir_file_symlink_times, (TIME_ONE, TIME_ONE));
    assert_ne!(file_missing_symlink_times, (TIME_ONE, TIME_ONE));
    Ok(())
}

/// The error labels the argument the failing file came from, even when a glob expands to
/// several files or `--no-create` skips an earlier one.
#[cfg(unix)]
#[rstest]
#[case::expanded_glob("touch *.txt", "*.txt")]
#[case::skipped_by_no_create("touch -c missing b.txt", "b.txt")]
#[nu_test_support::test]
fn touch_error_labels_the_failing_argument(
    #[ignore] playground: Playground,
    #[case] code: &str,
    #[case] label: &str,
) -> Result {
    playground.empty_file("a.txt")?;
    // A self-referential symlink makes metadata() fail with ELOOP.
    std::os::unix::fs::symlink("b.txt", playground.path().join("b.txt"))?;

    let mut tester = test().cwd(playground.path());
    let err = tester.run(code).expect_shell_error()?;
    let ShellError::Generic(generic) = &err else {
        panic!("a generic error: {err:?}")
    };
    let nu_protocol::shell_error::ErrorSite::Span(span) = generic.site else {
        panic!("a span: {generic:?}")
    };
    assert_eq!(
        tester.engine_state.get_span_contents(span),
        label.as_bytes()
    );
    Ok(())
}

#[test]
fn touch_invalid_mode_fails(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("touch --mode 999 bad.txt")
        .expect_shell_error()?;

    assert!(matches!(err, ShellError::IncorrectValue { .. }));
    assert!(!playground.path().join("bad.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn touch_mode_respects_umask_and_sets_new_file_permissions(playground: Playground) -> Result {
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
        .run("touch --mode 777 exec.sh")?;
    let () = test()
        .cwd(playground.path())
        .run("touch --mode 600 secret.txt")?;
    let () = test()
        .cwd(playground.path())
        .run("touch --mode rw-rw-r-- sym.txt")?;
    let () = test().cwd(playground.path()).run("touch default.txt")?;

    let mode_of = |name: &str| {
        fs::metadata(playground.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };

    assert_eq!(mode_of("exec.sh"), 0o750);
    assert_eq!(mode_of("secret.txt"), 0o600);
    assert_eq!(mode_of("sym.txt"), 0o640);
    assert_eq!(mode_of("default.txt"), 0o640);
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn touch_mode_preserves_existing_and_validates_before_creating(playground: Playground) -> Result {
    use std::{fs, os::unix::fs::PermissionsExt};

    struct UmaskReset(String);
    impl Drop for UmaskReset {
        fn drop(&mut self) {
            let _: std::result::Result<String, _> = test().run(format!("umask {}", self.0));
        }
    }

    let prev_umask: String = test().run("umask rwxr-xr-x")?;
    let _reset = UmaskReset(prev_umask);

    playground.empty_file("writable.txt")?;
    playground.empty_file("readonly.txt")?;
    let writable = playground.path().join("writable.txt");
    let readonly = playground.path().join("readonly.txt");
    filetime::set_file_times(&writable, TIME_ONE, TIME_ONE)?;
    filetime::set_file_times(&readonly, TIME_ONE, TIME_ONE)?;
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o644))?;
    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o444))?;

    let () = test()
        .cwd(playground.path())
        .run("touch --mode 600 writable.txt readonly.txt")?;

    assert_eq!(fs::metadata(&writable)?.permissions().mode() & 0o777, 0o644);
    assert_ne!(file_times(&writable), (TIME_ONE, TIME_ONE));
    assert_eq!(fs::metadata(&readonly)?.permissions().mode() & 0o777, 0o444);
    assert_ne!(file_times(&readonly), (TIME_ONE, TIME_ONE));

    let () = test()
        .cwd(playground.path())
        .run("touch --no-create --mode 600 missing.txt")?;
    assert!(!playground.path().join("missing.txt").exists());

    let _ = test()
        .cwd(playground.path())
        .run("touch --mode 600 -r nonexistent.txt should_not_exist.txt")
        .expect_error()?;
    assert!(!playground.path().join("should_not_exist.txt").exists());

    let _ = test()
        .cwd(playground.path())
        .run("touch --mode 600 -d not-a-date bad_date.txt")
        .expect_error()?;
    assert!(!playground.path().join("bad_date.txt").exists());

    let symlink_target = playground.path().join("dangling_target.txt");
    std::os::unix::fs::symlink(&symlink_target, playground.path().join("dangling_link.txt"))?;
    let () = test()
        .cwd(playground.path())
        .run("touch --mode 600 dangling_link.txt")?;
    assert_eq!(
        fs::metadata(&symlink_target)?.permissions().mode() & 0o777,
        0o600
    );

    Ok(())
}
