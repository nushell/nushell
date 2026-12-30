use nu_test_support::prelude::*;
use rstest::rstest;
use rstest_reuse::{apply, template};
#[cfg(not(windows))]
use std::fs;
#[cfg(not(windows))]
use std::path::Path;
#[cfg(windows)]
use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

#[cfg(not(windows))]
const RUNNER: &str = "let commands = $in; nu -n -c $commands | complete";

#[test]
fn removes_a_file(playground: Playground) -> Result {
    playground.empty_file("i_will_be_deleted.txt")?;

    let () = test()
        .cwd(playground.path())
        .run("rm i_will_be_deleted.txt")?;

    let path = playground.path().join("i_will_be_deleted.txt");

    assert!(!path.exists());
    Ok(())
}

#[test]
fn removes_files_with_wildcard(playground: Playground) -> Result {
    playground.at("src", |src| {
        src.empty_file("cli.rs")?;
        src.empty_file("lib.rs")?;
        src.empty_file("prelude.rs")?;
        src.at("parser", |parser| {
            parser.empty_file("parse.rs")?;
            parser.empty_file("parser.rs")?;
            parser.empty_file("parse/token_tree.rs")?;
            parser.empty_file("hir/baseline_parse.rs")?;
            parser.empty_file("hir/baseline_parse_tokens.rs")
        })
    })?;

    let () = test().cwd(playground.path()).run("rm src/*/*/*.rs")?;

    assert!(
        !playground
            .path()
            .join("src/parser/parse/token_tree.rs")
            .exists()
    );
    assert!(
        !playground
            .path()
            .join("src/parser/hir/baseline_parse.rs")
            .exists()
    );
    assert!(
        !playground
            .path()
            .join("src/parser/hir/baseline_parse_tokens.rs")
            .exists()
    );

    test()
        .cwd(playground.path())
        .run("glob 'src/*/*/*.rs' | is-empty")
        .expect_value_eq(true)
}

#[test]
fn removes_deeply_nested_directories_with_wildcard_and_recursive_flag(
    playground: Playground,
) -> Result {
    playground.at("src", |src| {
        src.empty_file("cli.rs")?;
        src.empty_file("lib.rs")?;
        src.empty_file("prelude.rs")?;
        src.at("parser", |parser| {
            parser.empty_file("parse.rs")?;
            parser.empty_file("parser.rs")?;
            parser.empty_file("parse/token_tree.rs")?;
            parser.empty_file("hir/baseline_parse.rs")?;
            parser.empty_file("hir/baseline_parse_tokens.rs")
        })
    })?;

    let () = test().cwd(playground.path()).run("rm -r src/*")?;

    assert!(!playground.path().join("src/parser/parse").exists());
    assert!(!playground.path().join("src/parser/hir").exists());
    Ok(())
}

#[test]
fn removes_directory_contents_without_recursive_flag_if_empty(playground: Playground) -> Result {
    let path = playground.path().to_path_buf();
    let () = test().run_with_data("let path = $in; rm $path", path.clone())?;

    assert!(!path.exists());
    Ok(())
}

#[test]
fn removes_directory_contents_with_recursive_flag(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jttxt")?;
    playground.empty_file("andres.txt")?;

    let path = playground.path().to_path_buf();
    let () = test().run_with_data("let path = $in; rm $path --recursive", path.clone())?;

    assert!(!path.exists());
    Ok(())
}

#[test]
fn errors_if_attempting_to_delete_a_directory_with_content_without_recursive_flag(
    playground: Playground,
) -> Result {
    playground.empty_file("some_empty_file.txt")?;
    let err = test()
        .run_with_data("let path = $in; rm $path", playground.path().to_path_buf())
        .expect_shell_error()?;

    assert!(playground.path().exists());
    assert_contains("try --recursive", err.to_string());
    Ok(())
}

#[test]
fn errors_if_attempting_to_delete_home(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("$env.HOME = 'myhome' ; rm -rf ~")
        .expect_shell_error()?;

    assert_contains("You are trying to remove your home dir", err.to_string());
    Ok(())
}

#[test]
fn errors_if_attempting_to_delete_single_dot_as_argument(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("rm .")
        .expect_shell_error()?;

    assert_contains("Cannot remove any parent directory", err.to_string());
    Ok(())
}

#[test]
fn errors_if_attempting_to_delete_two_dot_as_argument(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("rm ..")
        .expect_shell_error()?;

    assert_contains("Cannot", err.to_string());
    Ok(())
}

#[test]
fn suggests_spread_operator_for_a_list_of_paths(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;
    playground.empty_file("b.txt")?;

    let err = test()
        .cwd(playground.path())
        .run("let files = [a.txt b.txt]; rm $files")
        .expect_parse_error()?;

    match err {
        ParseError::TypeMismatchHelp(_, _, _, help) => {
            assert_contains("spread operator", help);
        }
        other => panic!("expected a type mismatch with a help message, got: {other:?}"),
    }
    Ok(())
}

#[test]
fn removes_multiple_directories(playground: Playground) -> Result {
    playground.at("src", |src| {
        src.empty_file("a.rs")?;
        src.empty_file("b.rs")?;
        src.empty_file("cli/c.rs")?;
        src.empty_file("cli/d.rs")
    })?;
    playground.empty_file("test/a_test.rs")?;
    playground.empty_file("test/b_test.rs")?;

    let () = test()
        .cwd(playground.path())
        .run("rm src test --recursive")?;

    test()
        .cwd(playground.path())
        .run("ls | is-empty")
        .expect_value_eq(true)
}

#[test]
fn removes_multiple_files(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jttxt")?;
    playground.empty_file("andres.txt")?;

    let () = test()
        .cwd(playground.path())
        .run("rm yehuda.txt jttxt andres.txt")?;

    test()
        .cwd(playground.path())
        .run("ls | is-empty")
        .expect_value_eq(true)
}

#[test]
fn removes_multiple_files_with_asterisks(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jt.txt")?;
    playground.empty_file("andres.toml")?;

    let () = test().cwd(playground.path()).run("rm *.txt *.toml")?;

    test()
        .cwd(playground.path())
        .run("ls | is-empty")
        .expect_value_eq(true)
}

#[test]
fn allows_doubly_specified_file(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jt.toml")?;

    let () = test()
        .cwd(playground.path())
        .run("rm *.txt yehuda* *.toml")?;

    test()
        .cwd(playground.path())
        .run("ls | is-empty")
        .expect_value_eq(true)
}

#[test]
fn remove_files_from_two_parents_up_using_multiple_dots_and_glob(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jt.txt")?;
    playground.empty_file("kevin.txt")?;
    playground.dir("foo/bar")?;

    let () = test()
        .cwd(playground.path().join("foo/bar"))
        .run("rm .../*.txt")?;

    assert!(!playground.path().join("yehuda.txt").exists());
    assert!(!playground.path().join("jttxt").exists());
    assert!(!playground.path().join("kevin.txt").exists());
    Ok(())
}

#[test]
fn no_errors_if_attempting_to_delete_non_existent_file_with_f_flag(
    playground: Playground,
) -> Result {
    let () = test()
        .cwd(playground.path())
        .run("rm -f non_existent_file.txt")?;
    Ok(())
}

#[test]
fn rm_wildcard_keeps_dotfiles(playground: Playground) -> Result {
    playground.empty_file("foo")?;
    playground.empty_file(".bar")?;

    let () = test().cwd(playground.path()).run("rm *")?;

    assert!(!playground.path().join("foo").exists());
    assert!(playground.path().join(".bar").exists());
    Ok(())
}

#[test]
fn rm_wildcard_leading_dot_deletes_dotfiles(playground: Playground) -> Result {
    playground.empty_file("foo")?;
    playground.empty_file(".bar")?;

    let () = test().cwd(playground.path()).run("rm .b*")?;

    assert!(playground.path().join("foo").exists());
    assert!(!playground.path().join(".bar").exists());
    Ok(())
}

#[test]
fn rm_leading_dot_glob_skips_current_and_parent_dirs(playground: Playground) -> Result {
    playground.at("parent", |parent| {
        parent.empty_file("keep.txt")?;
        parent.at("child", |child| {
            child.empty_file(".hidden")?;
            child.empty_file("visible.txt")
        })
    })?;

    let () = test().cwd(playground.path()).run("rm -r parent/child/.*")?;

    assert!(playground.path().join("parent/keep.txt").exists());
    assert!(playground.path().join("parent/child/visible.txt").exists());
    assert!(!playground.path().join("parent/child/.hidden").exists());
    Ok(())
}

#[test]
fn removes_files_with_case_sensitive_glob_matches_by_default(playground: Playground) -> Result {
    playground.empty_file("A0")?;
    playground.empty_file("a1")?;

    let () = test().cwd(playground.path()).run("rm A*")?;

    let deleted_path = playground.path().join("A0");
    let skipped_path = playground.path().join("a1");

    assert!(!deleted_path.exists());
    assert!(skipped_path.exists());
    Ok(())
}

#[test]
fn remove_takes_names_from_find(playground: Playground) -> Result {
    playground.empty_file("test.txt")?;

    test()
        .cwd(playground.path())
        .run("ls | find test | get name | rm $in.0; ls | is-empty")
        .expect_value_eq(true)
}

#[test]
fn removes_symlink(playground: Playground) -> Result {
    let symlink_target = "symlink_target";
    let symlink = "symlink";
    playground.empty_file(symlink_target)?;
    playground.symlink(symlink_target, symlink)?;

    let () = test().cwd(playground.path()).run("rm symlink")?;

    assert!(!playground.path().join(symlink).exists());
    Ok(())
}

#[test]
fn removes_symlink_pointing_to_directory(playground: Playground) -> Result {
    playground.dir("test")?;
    playground.symlink("test", "test_link")?;

    let () = test().cwd(playground.path()).run("rm test_link")?;

    assert!(!playground.path().join("test_link").exists());
    // The pointed directory should not be deleted.
    assert!(playground.path().join("test").exists());
    Ok(())
}

#[test]
fn removes_broken_symlink(playground: Playground) -> Result {
    let symlink_target = "symlink_target_does_not_exist";
    let symlink = "symlink";
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(
        playground.path().join(symlink_target),
        playground.path().join(symlink),
    )?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(
        playground.path().join(symlink_target),
        playground.path().join(symlink),
    )?;

    let () = test().cwd(playground.path()).run("rm symlink")?;

    assert!(!playground.path().join(symlink).exists());
    Ok(())
}

#[test]
fn removes_file_after_cd(playground: Playground) -> Result {
    playground.empty_file("delete.txt")?;

    let () = test()
        .cwd(playground.path())
        .run("let file = 'delete.txt'; rm $file")?;

    let path = playground.path().join("delete.txt");
    assert!(!path.exists());
    Ok(())
}

#[cfg(not(windows))]
struct Cleanup<'a> {
    dir_to_clean: &'a Path,
}

#[cfg(not(windows))]
fn set_dir_read_only(directory: &Path, read_only: bool) {
    let mut permissions = fs::metadata(directory).unwrap().permissions();
    permissions.set_readonly(read_only);
    fs::set_permissions(directory, permissions).expect("failed to set directory permissions");
}

#[cfg(not(windows))]
impl Drop for Cleanup<'_> {
    /// Restores write permissions to the given directory so that the Playground can be successfully
    /// cleaned up.
    fn drop(&mut self) {
        set_dir_read_only(self.dir_to_clean, false);
    }
}

// This test is only about verifying file names are included in rm error messages. It is easier
// to only have this work on non-windows systems (i.e., unix-like) than to try to get the
// permissions to work on all platforms.
#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn rm_prints_filenames_on_error(playground: Playground) -> Result {
    let file_names = vec!["test1.txt", "test2.txt"];
    for file_name in &file_names {
        playground.empty_file(file_name)?;
    }

    let test_dir = playground.path();

    set_dir_read_only(test_dir, true);
    let _cleanup = Cleanup {
        dir_to_clean: test_dir,
    };

    // This rm is expected to fail, and stderr output indicating so is also expected.
    let result: CompleteResult = test().cwd(test_dir).run_with_data(RUNNER, "rm test*.txt")?;

    assert!(
        file_names
            .iter()
            .all(|file_name| test_dir.join(file_name).exists())
    );
    for file_name in file_names {
        assert_contains("nu::shell::io::permission_denied", &result.stderr);
        assert_contains(file_name, &result.stderr);
    }

    Ok(())
}

#[test]
fn rm_files_inside_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.empty_file("test[]/test_file.txt")?;

    let () = test()
        .cwd(playground.path().join(sub_dir))
        .run("rm test_file.txt")?;
    assert!(
        !playground
            .path()
            .join(sub_dir)
            .join("test_file.txt")
            .exists()
    );
    Ok(())
}

#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
fn rm_files_with_glob_metachars(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.empty_file(src_name)?;

    let src = playground.path().join(src_name);

    let () = test()
        .cwd(playground.path())
        .run(format!("rm '{}'", src.display()))?;
    assert!(!src.exists());

    // test with variables
    playground.empty_file(src_name)?;
    let () = test()
        .cwd(playground.path())
        .run(format!("let f = '{}'; rm $f", src.display()))?;
    assert!(!src.exists());
    Ok(())
}

#[cfg(not(windows))]
#[rstest]
#[case("a]?c")]
#[case("a*.?c")]
// windows doesn't allow filename with `*`.
fn rm_files_with_glob_metachars_nw(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    rm_files_with_glob_metachars(playground, src_name)
}

#[test]
fn force_rm_suppress_error(playground: Playground) -> Result {
    playground.empty_file("test_file.txt")?;

    // the second rm should suppress error.
    let () = test()
        .cwd(playground.path())
        .run("rm test_file.txt; rm -f test_file.txt")?;
    Ok(())
}

#[test]
fn force_rm_ignores_path_removed_with_parent(playground: Playground) -> Result {
    // `rm -f` should ignore a child that is already gone when it gets to it (#12585).
    // `rm` visits its targets in hash order, so one call removes `dir` before
    // `dir/file.txt` only about half the time. Ten calls make a miss unlikely.
    let () = test()
        .cwd(playground.path())
        .run("for _ in 1..10 { mkdir dir; touch dir/file.txt; rm -rf dir dir/file.txt }")?;
    assert!(!playground.path().join("dir").exists());
    Ok(())
}

#[test]
fn rm_verbose_returns_deleted_record(playground: Playground) -> Result {
    playground.empty_file("test_file.txt")?;

    let code = "
            let result = (rm -v test_file.txt | first)
            [$result.deleted, ($result.error == null), ($result.path | path basename)]
        ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!([true, true, "test_file.txt"]))?;
    assert!(!playground.path().join("test_file.txt").exists());
    Ok(())
}

#[test]
fn rm_verbose_returns_error_record_without_failing_pipeline(playground: Playground) -> Result {
    playground.empty_file("present.txt")?;

    let code = "
                let result = (rm -v present.txt missing.txt | update path { path basename })
                let present = ($result | where path == present.txt | first)
                let missing = ($result | where path == missing.txt | first)
                [
                    $present.deleted,
                    $missing.deleted,
                    ($missing.error != null),
                    $present.path,
                    $missing.path,
                ]
            ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!([
            true,
            false,
            true,
            "present.txt",
            "missing.txt",
        ]))?;
    assert!(!playground.path().join("present.txt").exists());
    Ok(())
}

#[test]
fn rm_with_tilde(playground: Playground) -> Result {
    playground.empty_file("~tilde/f1.txt")?;
    playground.empty_file("~tilde/f2.txt")?;
    playground.empty_file("~tilde/f3.txt")?;

    let () = test().cwd(playground.path()).run("rm '~tilde/f1.txt'")?;
    assert!(!playground.path().join("~tilde/f1.txt").exists());

    // pass variable
    let () = test()
        .cwd(playground.path())
        .run("let f = '~tilde/f2.txt'; rm $f")?;
    assert!(!playground.path().join("~tilde/f2.txt").exists());

    // remove directory
    let () = test()
        .cwd(playground.path())
        .run("let f = '~tilde'; rm -r $f")?;
    assert!(!playground.path().join("~tilde").exists());
    Ok(())
}

#[test]
#[cfg(windows)]
fn rm_already_in_use(playground: Playground) -> Result {
    playground.empty_file("i_will_be_used.txt")?;

    let file_path = playground.path().join("i_will_be_used.txt");
    let _file = OpenOptions::new()
        .read(true)
        .write(false)
        .share_mode(0) // deny all sharing
        .open(file_path)?;

    let err = test()
        .cwd(playground.path())
        .run("rm i_will_be_used.txt")
        .expect_shell_error()?;

    assert_contains("AlreadyInUse", format!("{err:?}"));
    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn removes_literal_directory_with_recursive_flag(playground: Playground) -> Result {
    playground.empty_file("subdir/test.txt")?;

    let () = test().cwd(playground.path()).run("rm subdir --recursive")?;

    assert!(!playground.path().join("subdir").exists());
    Ok(())
}

/// What a pattern given to `rm` may delete, checked under both glob backends.
///
/// Each case lists the files it creates (parent directories are made as needed), the command,
/// the paths that must be gone afterwards, and the paths that must still be there. A `*`, `?` or
/// `**` never matches a name that starts with `.` unless the pattern spells the dot
/// out or `--all` is given.
#[template]
#[rstest]
#[case::star_keeps_dotfiles(&["foo", ".bar"], "rm *", &["foo"], &[".bar"])]
#[case::extension_keeps_dotfiles(&["a.txt", ".b.txt"], "rm *.txt", &["a.txt"], &[".b.txt"])]
#[case::question_mark_keeps_dotfiles(&["ab", ".b"], "rm ??", &["ab"], &[".b"])]
#[case::subdir_star_keeps_dotfiles(&["d/x", "d/.y"], "rm d/*", &["d/x"], &["d/.y"])]
#[case::hidden_prefix_star_keeps_dotfiles(
    &[".cache/x", ".cache/.y"],
    "rm .cache/*",
    &[".cache/x"],
    &[".cache/.y"]
)]
#[case::double_star_skips_hidden_dirs(
    &["d/x.txt", ".d/x.txt", "d/.e/x.txt", "d/.x.txt"],
    "rm **/*.txt",
    &["d/x.txt"],
    &[".d/x.txt", "d/.e/x.txt", "d/.x.txt"]
)]
#[case::all_flag_deletes_dotfiles(&["foo", ".bar"], "rm --all *", &["foo", ".bar"], &[])]
#[case::literal_dotfile(&["foo", ".bar"], "rm .bar", &[".bar"], &["foo"])]
#[case::dot_star_deletes_dotfiles(&["foo", ".bar", ".baz"], "rm .*", &[".bar", ".baz"], &["foo"])]
#[case::quoted_brackets_are_literal(&["a[1].txt", "a1.txt"], "rm 'a[1].txt'", &["a[1].txt"], &["a1.txt"])]
#[case::variable_is_literal(
    &["a[1].txt", "a1.txt"],
    "let f = 'a[1].txt'; rm $f",
    &["a[1].txt"],
    &["a1.txt"]
)]
#[case::bare_brackets_are_a_pattern(&["a[1].txt", "a1.txt"], "rm a[1].txt", &["a1.txt"], &["a[1].txt"])]
#[case::recursive_star_keeps_dotfiles(&["d/x", ".e/x"], "rm -r *", &["d"], &[".e/x"])]
// A lone `**` matches directories. dc-glob's also matches the directory it starts from, which
// `rm` leaves alone.
#[case::subdir_double_star_keeps_start_dir(
    &["d/x", "d/f/z", "d/.e/y"],
    "rm -r d/**",
    &["d/f"],
    &["d", "d/x", "d/.e/y"]
)]
#[case::double_star_keeps_current_dir(
    &["sub/x", "sub/f/z", "sub/.e/y"],
    "cd sub; rm -r **",
    &["sub/f"],
    &["sub", "sub/x", "sub/.e/y"]
)]
// A dot spelled out in one part doesn't let a `*` in another part match a hidden name.
#[case::star_before_dot_name_skips_hidden_dirs(
    &["d/.cache/x", ".v/.cache/x"],
    "rm -r */.cache",
    &["d/.cache"],
    &[".v/.cache/x"]
)]
#[case::double_star_to_dot_name_skips_hidden_dirs(
    &[".hid", "d/.hid", ".g/.hid"],
    "rm **/.hid",
    &[".hid", "d/.hid"],
    &[".g/.hid"]
)]
#[case::inside_hidden_dir_keeps_dotfiles(
    &[".cache/x", ".cache/.y"],
    "cd .cache; rm *",
    &[".cache/x"],
    &[".cache/.y"]
)]
// Without `-r`, a directory is reported and left alone while the files go, as coreutils does.
#[case::star_beside_directory_removes_only_files(
    &["foo", ".bar", "sub/x"],
    "try { rm * }",
    &["foo"],
    &[".bar", "sub/x"]
)]
fn rm_deletes_only_matches(
    #[case] files: &[&str],
    #[case] command: &str,
    #[case] gone: &[&str],
    #[case] kept: &[&str],
) {
}

#[apply(rm_deletes_only_matches)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB = false)]
fn rm_deletes_only_matches_legacy_glob(
    #[ignore] playground: Playground,
    files: &[&str],
    command: &str,
    gone: &[&str],
    kept: &[&str],
) -> Result {
    check_rm_deletes_only(playground, files, command, gone, kept)
}

#[apply(rm_deletes_only_matches)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB)]
fn rm_deletes_only_matches_dc_glob(
    #[ignore] playground: Playground,
    files: &[&str],
    command: &str,
    gone: &[&str],
    kept: &[&str],
) -> Result {
    check_rm_deletes_only(playground, files, command, gone, kept)
}

/// The body of [`rm_deletes_only_matches`], shared by both glob backends.
fn check_rm_deletes_only(
    playground: Playground,
    files: &[&str],
    command: &str,
    gone: &[&str],
    kept: &[&str],
) -> Result {
    for file in files {
        let path = playground.path().join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, "")?;
    }

    let () = test().cwd(playground.path()).run(command)?;

    // `symlink_metadata` so a dangling symlink still counts as present.
    let exists = |path: &str| playground.path().join(path).symlink_metadata().is_ok();
    for path in gone {
        assert!(!exists(path), "`{command}` should have removed {path}");
    }
    for path in kept {
        assert!(exists(path), "`{command}` should have kept {path}");
    }
    Ok(())
}

/// `rm` on a symlink to a directory removes the link, never what it points to.
#[cfg(unix)]
#[template]
#[rstest]
#[case::literal("rm link")]
#[case::pattern("rm lin*")]
#[case::recursive_pattern("rm -r lin*")]
fn rm_symlink_to_directory(#[case] command: &str) {}

#[cfg(unix)]
#[apply(rm_symlink_to_directory)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB = false)]
fn rm_symlink_to_directory_keeps_target_legacy_glob(
    #[ignore] playground: Playground,
    command: &str,
) -> Result {
    check_rm_symlink_keeps_target(playground, command)
}

#[cfg(unix)]
#[apply(rm_symlink_to_directory)]
#[nu_test_support::test]
#[exp(nu_experimental::DC_GLOB)]
fn rm_symlink_to_directory_keeps_target_dc_glob(
    #[ignore] playground: Playground,
    command: &str,
) -> Result {
    check_rm_symlink_keeps_target(playground, command)
}

/// The body of [`rm_symlink_to_directory`], shared by both glob backends.
#[cfg(unix)]
fn check_rm_symlink_keeps_target(playground: Playground, command: &str) -> Result {
    playground.empty_file("target/x")?;
    playground.symlink("target", "link")?;

    let () = test().cwd(playground.path()).run(command)?;

    assert!(playground.path().join("link").symlink_metadata().is_err());
    assert!(playground.path().join("target/x").exists());
    Ok(())
}

#[test]
fn rm_recursive_verbose_lists_all_files_and_subdirectories(playground: Playground) -> Result {
    playground.at("tree", |tree| {
        tree.empty_file("a.txt")?;
        tree.empty_file(".hidden_file")?;
        tree.empty_file("sub/b.txt")?;
        tree.empty_file("sub/deep/c.txt")?;
        tree.dir("empty_sub")?;
        tree.empty_file(".hidden_dir/d.txt")
    })?;

    let rows: Vec<Value> = test().cwd(playground.path()).run("rm -rv tree")?;

    assert!(!playground.path().join("tree").exists());

    let mut deleted_paths = Vec::new();
    for row in &rows {
        let record = row.as_record()?;
        assert!(
            record.get("deleted").is_some_and(Value::is_true),
            "expected deleted=true in row {row:?}"
        );
        assert!(
            record.get("error").is_some_and(Value::is_nothing),
            "expected error=null in row {row:?}"
        );
        let path = record
            .get("path")
            .and_then(|v| v.as_str().ok())
            .expect("path column should be a string");
        deleted_paths.push(std::path::PathBuf::from(path));
    }

    let expected = [
        "tree/a.txt",
        "tree/.hidden_file",
        "tree/sub/b.txt",
        "tree/sub/deep/c.txt",
        "tree/sub/deep",
        "tree/sub",
        "tree/empty_sub",
        "tree/.hidden_dir/d.txt",
        "tree/.hidden_dir",
        "tree",
    ]
    .map(|rel| playground.path().join(rel));

    assert_eq!(
        deleted_paths.len(),
        expected.len(),
        "rows: {deleted_paths:?}"
    );
    let pos = |rel: &str| {
        let target = playground.path().join(rel);
        deleted_paths
            .iter()
            .position(|p| p == &target)
            .unwrap_or_else(|| panic!("missing `{rel}` in {deleted_paths:?}"))
    };

    // Every child must appear before its parent directory (bottom-up deletion order).
    assert!(pos("tree/sub/deep/c.txt") < pos("tree/sub/deep"));
    assert!(pos("tree/sub/deep") < pos("tree/sub"));
    assert!(pos("tree/sub/b.txt") < pos("tree/sub"));
    assert!(pos("tree/sub") < pos("tree"));
    assert!(pos("tree/empty_sub") < pos("tree"));
    assert!(pos("tree/a.txt") < pos("tree"));
    assert!(pos("tree/.hidden_file") < pos("tree"));
    assert!(pos("tree/.hidden_dir/d.txt") < pos("tree/.hidden_dir"));
    assert!(pos("tree/.hidden_dir") < pos("tree"));
    assert_eq!(deleted_paths.last(), Some(&playground.path().join("tree")));

    Ok(())
}

#[test]
fn rm_recursive_verbose_empty_directory(playground: Playground) -> Result {
    playground.dir("empty_dir")?;

    let code = "
        let rows = (rm -rv empty_dir)
        [($rows | length), ($rows.0.deleted), ($rows.0.error == null), ($rows.0.path | path basename)]
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!([1, true, true, "empty_dir"]))?;
    assert!(!playground.path().join("empty_dir").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rm_recursive_verbose_does_not_follow_symlinks(playground: Playground) -> Result {
    playground.empty_file("outside/keep.txt")?;
    playground.symlink("outside", "top_link")?;

    // Top-level symlink to a directory: removes only the symlink and returns a single row.
    let top_rows: Vec<Value> = test().cwd(playground.path()).run("rm -rv top_link")?;
    assert_eq!(top_rows.len(), 1);
    let top_rec = top_rows[0].as_record()?;
    assert!(top_rec.get("deleted").is_some_and(Value::is_true));
    assert!(top_rec.get("error").is_some_and(Value::is_nothing));
    assert_eq!(
        top_rec.get("path").and_then(|v| v.as_str().ok()),
        Some(
            playground
                .path()
                .join("top_link")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert!(
        playground
            .path()
            .join("top_link")
            .symlink_metadata()
            .is_err()
    );
    assert!(playground.path().join("outside/keep.txt").exists());

    // Nested symlinks inside a recursively removed directory (to dir, broken, and parent loop).
    playground.empty_file("tree/file.txt")?;
    std::os::unix::fs::symlink(
        playground.path().join("outside"),
        playground.path().join("tree/link_to_dir"),
    )?;
    std::os::unix::fs::symlink(
        playground.path().join("does_not_exist"),
        playground.path().join("tree/broken_link"),
    )?;
    std::os::unix::fs::symlink("..", playground.path().join("tree/loop_link"))?;

    let rows: Vec<Value> = test().cwd(playground.path()).run("rm -rv tree")?;

    assert!(!playground.path().join("tree").exists());
    assert!(playground.path().join("outside/keep.txt").exists());

    let mut actual: Vec<std::path::PathBuf> = rows
        .iter()
        .map(|row| {
            let rec = row.as_record().expect("row should be a record");
            assert!(rec.get("deleted").is_some_and(Value::is_true));
            assert!(rec.get("error").is_some_and(Value::is_nothing));
            std::path::PathBuf::from(
                rec.get("path")
                    .and_then(|v| v.as_str().ok())
                    .expect("path column should be a string"),
            )
        })
        .collect();
    actual.sort();

    let mut expected = vec![
        playground.path().join("tree"),
        playground.path().join("tree/broken_link"),
        playground.path().join("tree/file.txt"),
        playground.path().join("tree/link_to_dir"),
        playground.path().join("tree/loop_link"),
    ];
    expected.sort();
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn rm_recursive_verbose_with_force(playground: Playground) -> Result {
    // Missing target with -rfv produces an empty table and no error.
    test()
        .cwd(playground.path())
        .run("rm -rfv nonexistent | is-empty")
        .expect_value_eq(true)?;

    // Overlapping targets with -rfv report each removed entry once without errors.
    let code = "
        for _ in 1..10 {
            mkdir dir
            touch dir/file.txt
            let rows = (rm -rfv dir dir/file.txt)
            if ($rows | length) != 2 or ($rows | any {|r| not $r.deleted or $r.error != null }) {
                error make { msg: $'unexpected rows: ($rows | to nuon)' }
            }
        }
    ";
    let () = test().cwd(playground.path()).run(code)?;
    assert!(!playground.path().join("dir").exists());
    Ok(())
}

#[test]
fn rm_recursive_verbose_overlapping_targets_listed_once(playground: Playground) -> Result {
    // Without `--force`, overlapping arguments (or globs like `**/*`) must remove children
    // before their parent so each path is reported once as deleted with no spurious error.
    let code = "
        for _ in 1..10 {
            mkdir dir/sub
            touch dir/file.txt dir/sub/nested.txt
            let rows = (rm -rv dir dir/file.txt dir/sub)
            if ($rows | length) != 4 or ($rows | any {|r| not $r.deleted or $r.error != null }) {
                error make { msg: $'unexpected rows: ($rows | to nuon)' }
            }
        }
    ";
    let () = test().cwd(playground.path()).run(code)?;
    assert!(!playground.path().join("dir").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rm_recursive_verbose_reports_error_reason_and_actual_deletions(
    playground: Playground,
) -> Result {
    use std::os::unix::fs::PermissionsExt;

    struct ModeGuard(Vec<std::path::PathBuf>);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            for path in &self.0 {
                if path.exists() {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
                }
            }
        }
    }

    playground.empty_file("tree/ok.txt")?;
    playground.empty_file("tree/locked/protected.txt")?;

    let locked = playground.path().join("tree/locked");
    let _guard = ModeGuard(vec![locked.clone()]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;

    let rows: Vec<Value> = test().cwd(playground.path()).run("rm -rv tree")?;

    let ok_path = playground.path().join("tree/ok.txt");
    let protected_path = playground.path().join("tree/locked/protected.txt");
    let tree_path = playground.path().join("tree");

    assert!(protected_path.exists());
    assert!(locked.exists());
    assert!(tree_path.exists());

    let find = |target: &Path| {
        rows.iter().find_map(|row| {
            let rec = row.as_record().ok()?;
            let path = rec.get("path")?.as_str().ok()?;
            (Path::new(path) == target).then(|| {
                (
                    rec.get("deleted").is_some_and(Value::is_true),
                    rec.get("error")
                        .and_then(|v| v.as_str().ok())
                        .map(ToOwned::to_owned),
                )
            })
        })
    };

    // `remove_dir_all` stops at the first error, so `ok.txt` is reported only if it was deleted.
    if ok_path.exists() {
        assert_eq!(find(&ok_path), None);
    } else {
        assert_eq!(find(&ok_path), Some((true, None)));
    }
    assert_eq!(find(&protected_path), None);
    assert_eq!(find(&locked), None);

    let (tree_deleted, tree_error) =
        find(&tree_path).unwrap_or_else(|| panic!("missing `tree` in rows: {rows:?}"));
    assert!(!tree_deleted);
    let tree_error = tree_error.expect("expected error message for failed tree removal");
    assert_ne!(tree_error, "I/O error");
    assert_contains("Permission denied", &tree_error);
    Ok(())
}

#[cfg(all(feature = "trash-support", target_os = "linux"))]
#[test]
#[deps(NU)]
fn rm_recursive_verbose_with_trash_preserves_dir_and_lists_entries(
    playground: Playground,
) -> Result {
    playground.dir("xdg")?;
    playground.empty_file("outside/keep.txt")?;
    playground.empty_file("tree/a.txt")?;
    playground.empty_file("tree/sub/b.txt")?;
    std::os::unix::fs::symlink(
        playground.path().join("outside"),
        playground.path().join("tree/link"),
    )?;

    let xdg = playground.path().join("xdg");
    let code = format!(
        "with-env {{ XDG_DATA_HOME: '{}' }} {{ nu -n -c 'rm -rtv tree | to json' | complete }}",
        xdg.display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // `tree` is gone from the working directory and preserved intact as a folder in Trash.
    assert!(!playground.path().join("tree").exists());
    assert!(playground.path().join("outside/keep.txt").exists());
    let trashed = xdg.join("Trash/files/tree");
    assert!(trashed.join("a.txt").exists());
    assert!(trashed.join("sub/b.txt").exists());

    // Verbose output still lists every entry under `tree` (without following `link`).
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&result.stdout).expect("valid JSON output");
    let mut actual: Vec<std::path::PathBuf> = rows
        .iter()
        .map(|row| {
            assert_eq!(row["deleted"], serde_json::Value::Bool(true));
            assert_eq!(row["error"], serde_json::Value::Null);
            std::path::PathBuf::from(row["path"].as_str().expect("path string"))
        })
        .collect();
    actual.sort();

    let mut expected = vec![
        playground.path().join("tree"),
        playground.path().join("tree/a.txt"),
        playground.path().join("tree/link"),
        playground.path().join("tree/sub"),
        playground.path().join("tree/sub/b.txt"),
    ];
    expected.sort();
    assert_eq!(actual, expected);
    Ok(())
}

#[cfg(all(feature = "trash-support", target_os = "linux"))]
#[test]
#[deps(NU)]
fn rm_recursive_verbose_with_trash_failure_reports_reason_without_listing_children(
    playground: Playground,
) -> Result {
    // Point XDG_DATA_HOME at a regular file so moving to Trash fails.
    playground.empty_file("not_a_dir")?;
    playground.empty_file("tree/a.txt")?;
    playground.empty_file("tree/sub/b.txt")?;

    let bad_xdg = playground.path().join("not_a_dir");
    let code = format!(
        "with-env {{ XDG_DATA_HOME: '{}' }} {{ nu -n -c 'rm -rtv tree | to json' | complete }}",
        bad_xdg.display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // Nothing was removed, only `tree` is reported, and `error` carries the trash reason.
    assert!(playground.path().join("tree/a.txt").exists());
    assert!(playground.path().join("tree/sub/b.txt").exists());

    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&result.stdout).expect("valid JSON output");
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(
        rows[0]["path"].as_str(),
        Some(playground.path().join("tree").to_string_lossy().as_ref())
    );
    assert_eq!(rows[0]["deleted"], serde_json::Value::Bool(false));
    let error = rows[0]["error"].as_str().expect("error string");
    assert_ne!(error, "I/O error");
    assert_contains("Try '--permanent' flag", error);
    Ok(())
}
